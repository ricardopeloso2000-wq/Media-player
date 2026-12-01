//! Deterministic Smart Silence Skipper state machine and `silencedetect` log parser.
//!
//! Coordinates `base_speed`, `lavfi` `silencedetect` silence triggers, Hold-to-Boost,
//! and a `40ms` speech-return attack/debounce guard without ever overwriting the
//! user's configured `base_speed`.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use mpv_bridge::{EngineEvent, SilenceSkipConfig, SPEED_MAX, SPEED_MIN};
use regex::Regex;
use serde::{Deserialize, Serialize};

/// Default hold-to-boost speed multiplier (`2.5x`).
pub const DEFAULT_HOLD_BOOST_MULTIPLIER: f64 = 2.5;

/// Default speech-return attack/debounce guard (`40ms`).
pub const DEFAULT_SPEECH_RETURN_GUARD: Duration = Duration::from_millis(40);

/// Maximum effective speed when silence skipping (`16.0x` matches `SilenceSkipConfig::skip_speed`).
pub const EFFECTIVE_SPEED_MAX: f64 = 16.0;

const SPEED_EPSILON: f64 = 1e-6;

/// Parsed event emitted by `ffmpeg`/`mpv` `lavfi=[silencedetect=...]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SilenceDetectEvent {
    SilenceStart {
        time_sec: f64,
    },
    SilenceEnd {
        time_sec: f64,
        duration_sec: Option<f64>,
    },
}

/// Snapshot of [`SilenceSkipper`] state for UI/RPC synchronization.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SilenceSkipperState {
    pub base_speed: f64,
    pub effective_speed: f64,
    pub silence_active: bool,
    pub hold_boost_active: bool,
    pub hold_boost_multiplier: f64,
    pub speech_return_pending: bool,
}

/// Result returned by state transitions so callers only dispatch `mpv.set_speed` on changes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpeedTransition {
    pub previous_effective_speed: f64,
    pub new_effective_speed: f64,
    pub speed_changed: bool,
    pub state: SilenceSkipperState,
}

/// Deterministic state machine coordinating manual speed, Hold-to-Boost, and Silence Skipper.
#[derive(Debug, Clone)]
pub struct SilenceSkipper {
    config: SilenceSkipConfig,
    base_speed: f64,
    silence_active: bool,
    hold_boost_active: bool,
    hold_boost_multiplier: f64,
    speech_return_guard: Duration,
    pending_speech_return_since: Option<Instant>,
}

impl Default for SilenceSkipper {
    fn default() -> Self {
        Self::new(SilenceSkipConfig::default())
    }
}

impl SilenceSkipper {
    /// Creates a new [`SilenceSkipper`] initialized at `1.0x` base speed.
    pub fn new(config: SilenceSkipConfig) -> Self {
        Self {
            config: config.clamp(),
            base_speed: 1.0,
            silence_active: false,
            hold_boost_active: false,
            hold_boost_multiplier: DEFAULT_HOLD_BOOST_MULTIPLIER,
            speech_return_guard: DEFAULT_SPEECH_RETURN_GUARD,
            pending_speech_return_since: None,
        }
    }

    /// Overrides the speech-return debounce duration (default `40ms`).
    #[must_use]
    pub fn with_speech_return_guard(mut self, guard: Duration) -> Self {
        self.speech_return_guard = guard;
        self
    }

    /// Overrides the Hold-to-Boost multiplier (default `2.5x`, clamped to `[1.0, 8.0]`).
    #[must_use]
    pub fn with_hold_boost_multiplier(mut self, multiplier: f64) -> Self {
        if multiplier.is_finite() {
            self.hold_boost_multiplier = multiplier.clamp(1.0, SPEED_MAX);
        }
        self
    }

    pub fn config(&self) -> SilenceSkipConfig {
        self.config
    }

    pub fn base_speed(&self) -> f64 {
        self.base_speed
    }

    pub fn silence_active(&self) -> bool {
        self.silence_active
    }

    pub fn hold_boost_active(&self) -> bool {
        self.hold_boost_active
    }

    pub fn hold_boost_multiplier(&self) -> f64 {
        self.hold_boost_multiplier
    }

    pub fn speech_return_guard(&self) -> Duration {
        self.speech_return_guard
    }

    pub fn is_speech_return_pending(&self) -> bool {
        self.pending_speech_return_since.is_some()
    }

    /// Returns the instant at which a pending 40ms speech-return guard expires, if active.
    pub fn next_guard_deadline(&self) -> Option<Instant> {
        self.pending_speech_return_since
            .map(|since| since + self.speech_return_guard)
    }

    /// Computes the current effective playback speed without mutating `base_speed`.
    pub fn effective_speed(&self) -> f64 {
        let mut target = self.base_speed;
        if self.hold_boost_active {
            target = target.max(self.base_speed * self.hold_boost_multiplier);
        }
        if self.config.enabled && self.silence_active {
            target = target.max(self.config.skip_speed);
        }
        if target.is_finite() {
            target.clamp(SPEED_MIN, EFFECTIVE_SPEED_MAX)
        } else {
            self.base_speed
        }
    }

    /// Returns a snapshot of the state machine's current state.
    pub fn state(&self) -> SilenceSkipperState {
        SilenceSkipperState {
            base_speed: self.base_speed,
            effective_speed: self.effective_speed(),
            silence_active: self.silence_active,
            hold_boost_active: self.hold_boost_active,
            hold_boost_multiplier: self.hold_boost_multiplier,
            speech_return_pending: self.pending_speech_return_since.is_some(),
        }
    }

    fn finish_transition(&self, prev_speed: f64) -> SpeedTransition {
        let new_speed = self.effective_speed();
        SpeedTransition {
            previous_effective_speed: prev_speed,
            new_effective_speed: new_speed,
            speed_changed: (prev_speed - new_speed).abs() > SPEED_EPSILON,
            state: self.state(),
        }
    }

    /// Updates [`SilenceSkipConfig`]. Disabling silence skip clears active silence immediately.
    pub fn set_config(&mut self, config: SilenceSkipConfig) -> SpeedTransition {
        let prev = self.effective_speed();
        self.config = config.clamp();
        if !self.config.enabled {
            self.silence_active = false;
            self.pending_speech_return_since = None;
        }
        self.finish_transition(prev)
    }

    /// Sets the user's `base_speed` without clearing active silence or hold-boost states.
    pub fn set_base_speed(&mut self, speed: f64) -> SpeedTransition {
        let prev = self.effective_speed();
        if speed.is_finite() {
            self.base_speed = speed.clamp(SPEED_MIN, SPEED_MAX);
        }
        self.finish_transition(prev)
    }

    /// Adds `delta` to `base_speed` (clamped to `[SPEED_MIN, SPEED_MAX]`).
    pub fn adjust_base_speed(&mut self, delta: f64) -> SpeedTransition {
        if delta.is_finite() {
            self.set_base_speed(self.base_speed + delta)
        } else {
            let prev = self.effective_speed();
            self.finish_transition(prev)
        }
    }

    /// Engages or releases Hold-to-Boost without mutating `base_speed`.
    pub fn set_hold_boost(&mut self, active: bool) -> SpeedTransition {
        let prev = self.effective_speed();
        self.hold_boost_active = active;
        self.finish_transition(prev)
    }

    /// Updates the Hold-to-Boost speed multiplier (clamped to `[1.0, SPEED_MAX]`).
    pub fn set_hold_boost_multiplier(&mut self, multiplier: f64) -> SpeedTransition {
        let prev = self.effective_speed();
        if multiplier.is_finite() {
            self.hold_boost_multiplier = multiplier.clamp(1.0, SPEED_MAX);
        }
        self.finish_transition(prev)
    }

    /// Processes a `silencedetect` `silence_start` trigger at timestamp `now`.
    pub fn on_silence_start_at(&mut self, _now: Instant) -> SpeedTransition {
        let prev = self.effective_speed();
        if self.config.enabled {
            // Cancel any pending speech-return debounce so brief clicks do not oscillate speed.
            self.pending_speech_return_since = None;
            self.silence_active = true;
        }
        self.finish_transition(prev)
    }

    /// Processes a `silencedetect` `silence_end` trigger at timestamp `now`,
    /// arming the `40ms` speech-return attack guard.
    pub fn on_silence_end_at(&mut self, now: Instant) -> SpeedTransition {
        let prev = self.effective_speed();
        if self.config.enabled && self.silence_active {
            if self.speech_return_guard.is_zero() {
                self.pending_speech_return_since = None;
                self.silence_active = false;
            } else {
                self.pending_speech_return_since.get_or_insert(now);
            }
        }
        self.finish_transition(prev)
    }

    /// Advances the `40ms` speech-return debounce timer to `now`.
    pub fn tick(&mut self, now: Instant) -> SpeedTransition {
        let prev = self.effective_speed();
        if let Some(since) = self.pending_speech_return_since {
            if now.saturating_duration_since(since) >= self.speech_return_guard {
                self.pending_speech_return_since = None;
                self.silence_active = false;
            }
        }
        self.finish_transition(prev)
    }

    /// Parses a `lavfi`/`ffmpeg`/`mpv` log line and updates state if it contains a `silencedetect` event.
    pub fn on_log_line_at(&mut self, line: &str, now: Instant) -> Option<SpeedTransition> {
        let event = parse_silencedetect_line(line)?;
        Some(match event {
            SilenceDetectEvent::SilenceStart { .. } => self.on_silence_start_at(now),
            SilenceDetectEvent::SilenceEnd { .. } => self.on_silence_end_at(now),
        })
    }

    /// Consumes an [`mpv_bridge::EngineEvent`] at timestamp `now` and handles `SilenceLog` events.
    pub fn on_engine_event_at(
        &mut self,
        event: &EngineEvent,
        now: Instant,
    ) -> Option<SpeedTransition> {
        match event {
            EngineEvent::SilenceLog { text, .. } => self.on_log_line_at(text, now),
            _ => None,
        }
    }

    /// Runtime helper calling [`Self::on_engine_event_at`] with [`Instant::now()`].
    pub fn on_engine_event(&mut self, event: &EngineEvent) -> Option<SpeedTransition> {
        self.on_engine_event_at(event, Instant::now())
    }

    /// Runtime helper calling [`Self::on_silence_start_at`] with [`Instant::now()`].
    pub fn on_silence_start(&mut self) -> SpeedTransition {
        self.on_silence_start_at(Instant::now())
    }

    /// Runtime helper calling [`Self::on_silence_end_at`] with [`Instant::now()`].
    pub fn on_silence_end(&mut self) -> SpeedTransition {
        self.on_silence_end_at(Instant::now())
    }

    /// Runtime helper calling [`Self::tick`] with [`Instant::now()`].
    pub fn poll(&mut self) -> SpeedTransition {
        self.tick(Instant::now())
    }

    /// Runtime helper calling [`Self::on_log_line_at`] with [`Instant::now()`].
    pub fn on_log_line(&mut self, line: &str) -> Option<SpeedTransition> {
        self.on_log_line_at(line, Instant::now())
    }

    /// Clears transient silence and hold-boost states on media close/switch while keeping `base_speed` and `config`.
    pub fn reset_playback(&mut self) -> SpeedTransition {
        let prev = self.effective_speed();
        self.silence_active = false;
        self.hold_boost_active = false;
        self.pending_speech_return_since = None;
        self.finish_transition(prev)
    }
}

/// Parses `ffmpeg`/`mpv` `silencedetect` log lines (`silence_start:`, `silence_end:`).
pub fn parse_silencedetect_line(line: &str) -> Option<SilenceDetectEvent> {
    static START_RE: OnceLock<Regex> = OnceLock::new();
    static END_RE: OnceLock<Regex> = OnceLock::new();

    let start_re = START_RE.get_or_init(|| {
        Regex::new(r"silence_start:\s*([-+]?\d+(?:\.\d+)?(?:[eE][-+]?\d+)?)")
            .expect("valid silence_start regex")
    });
    let end_re = END_RE.get_or_init(|| {
        Regex::new(
            r"silence_end:\s*([-+]?\d+(?:\.\d+)?(?:[eE][-+]?\d+)?)(?:\s*\|\s*silence_duration:\s*([-+]?\d+(?:\.\d+)?(?:[eE][-+]?\d+)?))?",
        )
        .expect("valid silence_end regex")
    });

    if let Some(caps) = end_re.captures(line) {
        let time_sec: f64 = caps.get(1)?.as_str().parse().ok()?;
        if !time_sec.is_finite() {
            return None;
        }
        let duration_sec = caps
            .get(2)
            .and_then(|m| m.as_str().parse::<f64>().ok())
            .filter(|v| v.is_finite());
        return Some(SilenceDetectEvent::SilenceEnd {
            time_sec,
            duration_sec,
        });
    }

    if let Some(caps) = start_re.captures(line) {
        let time_sec: f64 = caps.get(1)?.as_str().parse().ok()?;
        if !time_sec.is_finite() {
            return None;
        }
        return Some(SilenceDetectEvent::SilenceStart { time_sec });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled_config(skip_speed: f64) -> SilenceSkipConfig {
        SilenceSkipConfig {
            enabled: true,
            threshold_db: -35.0,
            min_silence_sec: 0.35,
            skip_speed,
        }
    }

    #[test]
    fn parses_ffmpeg_and_mpv_silencedetect_lines() {
        assert_eq!(
            parse_silencedetect_line("[silencedetect @ 0x7f8b1c004a00] silence_start: 12.345"),
            Some(SilenceDetectEvent::SilenceStart { time_sec: 12.345 })
        );
        assert_eq!(
            parse_silencedetect_line("[ffmpeg/af/silencedetect] silence_start: -0.021"),
            Some(SilenceDetectEvent::SilenceStart { time_sec: -0.021 })
        );
        assert_eq!(
            parse_silencedetect_line(
                "[silencedetect @ 000001a2b3c4] silence_end: 15.678 | silence_duration: 3.333"
            ),
            Some(SilenceDetectEvent::SilenceEnd {
                time_sec: 15.678,
                duration_sec: Some(3.333),
            })
        );
        assert_eq!(
            parse_silencedetect_line("silence_end: 1.5e2"),
            Some(SilenceDetectEvent::SilenceEnd {
                time_sec: 150.0,
                duration_sec: None,
            })
        );
        assert_eq!(
            parse_silencedetect_line("[vd] Using hardware decoding"),
            None
        );
    }

    #[test]
    fn speech_return_40ms_debounce_and_retrigger_cancellation() {
        let mut skipper = SilenceSkipper::new(enabled_config(3.0));
        let t0 = Instant::now();

        let tr = skipper
            .on_log_line_at("[silencedetect @ 0x1] silence_start: 10.0", t0)
            .unwrap();
        assert!(tr.speed_changed);
        assert_eq!(tr.new_effective_speed, 3.0);
        assert!(skipper.silence_active());

        // Speech returns at +100ms: 40ms guard holds silence_active until +140ms.
        let t_end = t0 + Duration::from_millis(100);
        let tr = skipper
            .on_log_line_at(
                "[silencedetect @ 0x1] silence_end: 10.1 | silence_duration: 0.1",
                t_end,
            )
            .unwrap();
        assert!(!tr.speed_changed);
        assert!(skipper.silence_active());
        assert!(skipper.is_speech_return_pending());
        assert_eq!(
            skipper.next_guard_deadline(),
            Some(t_end + Duration::from_millis(40))
        );

        // At +39ms, guard has not elapsed yet.
        let tr = skipper.tick(t_end + Duration::from_millis(39));
        assert!(!tr.speed_changed);
        assert!(skipper.silence_active());

        // If another silence_start arrives before 40ms, debounce cancels without speed dip.
        let tr = skipper.on_silence_start_at(t_end + Duration::from_millis(25));
        assert!(!tr.speed_changed);
        assert!(!skipper.is_speech_return_pending());
        assert!(skipper.silence_active());
        let tr = skipper.tick(t_end + Duration::from_millis(60));
        assert!(skipper.silence_active());
        assert_eq!(tr.new_effective_speed, 3.0);

        // Now complete a real 40ms speech-return transition.
        let t_end2 = t_end + Duration::from_millis(100);
        skipper.on_silence_end_at(t_end2);
        let tr = skipper.tick(t_end2 + Duration::from_millis(40));
        assert!(tr.speed_changed);
        assert_eq!(tr.new_effective_speed, 1.0);
        assert!(!skipper.silence_active());
        assert!(!skipper.is_speech_return_pending());
    }

    #[test]
    fn hold_boost_and_manual_speed_change_during_silence_preserve_base_speed() {
        let mut skipper = SilenceSkipper::new(enabled_config(3.0));
        let t0 = Instant::now();

        // User starts at 1.25x base speed.
        skipper.set_base_speed(1.25);
        assert_eq!(skipper.effective_speed(), 1.25);

        // Silence enters -> jumps to 3.0x while base_speed stays 1.25x.
        skipper.on_silence_start_at(t0);
        assert_eq!(skipper.base_speed(), 1.25);
        assert_eq!(skipper.effective_speed(), 3.0);

        // User holds Space (2.5x * 1.25x = 3.125x) during silence!
        let tr = skipper.set_hold_boost(true);
        assert!(tr.speed_changed);
        assert!((tr.new_effective_speed - 3.125).abs() < 1e-6);
        assert_eq!(skipper.base_speed(), 1.25);

        // User adjusts base speed manually to 1.6x while STILL in silence + hold boost.
        // Hold boost becomes 1.6 * 2.5 = 4.0x, base_speed becomes 1.6x.
        let tr = skipper.set_base_speed(1.6);
        assert!(tr.speed_changed);
        assert!((tr.new_effective_speed - 4.0).abs() < 1e-6);
        assert_eq!(skipper.base_speed(), 1.6);

        // Release Space while still in silence -> drops cleanly to silence skip speed 3.0x.
        let tr = skipper.set_hold_boost(false);
        assert!(tr.speed_changed);
        assert_eq!(tr.new_effective_speed, 3.0);
        assert_eq!(skipper.base_speed(), 1.6);

        // User pushes base speed to 3.5x (> skip_speed) during silence -> effective speed rises to 3.5x.
        let tr = skipper.set_base_speed(3.5);
        assert_eq!(tr.new_effective_speed, 3.5);

        // Change back to 1.6x during silence, then speech returns + 40ms -> restores 1.6x!
        skipper.set_base_speed(1.6);
        let t_end = t0 + Duration::from_millis(200);
        skipper.on_silence_end_at(t_end);
        let tr = skipper.tick(t_end + Duration::from_millis(40));
        assert!(tr.speed_changed);
        assert_eq!(tr.new_effective_speed, 1.6);
        assert_eq!(skipper.base_speed(), 1.6);
    }

    #[test]
    fn silence_ending_while_hold_boost_active_transitions_smoothly() {
        let mut skipper = SilenceSkipper::new(enabled_config(3.0));
        let t0 = Instant::now();

        skipper.on_silence_start_at(t0);
        skipper.set_hold_boost(true);
        // base=1.0, boost=2.5, silence=3.0 -> effective=3.0
        assert_eq!(skipper.effective_speed(), 3.0);

        // Silence ends while Space is still held -> transitions to hold_boost (2.5x).
        let t_end = t0 + Duration::from_millis(50);
        skipper.on_silence_end_at(t_end);
        let tr = skipper.tick(t_end + Duration::from_millis(40));
        assert!(tr.speed_changed);
        assert_eq!(tr.new_effective_speed, 2.5);
        assert!(skipper.hold_boost_active());
        assert!(!skipper.silence_active());

        // Release Space -> restores base_speed (1.0x).
        let tr = skipper.set_hold_boost(false);
        assert!(tr.speed_changed);
        assert_eq!(tr.new_effective_speed, 1.0);
    }

    #[test]
    fn disabling_config_clears_active_silence_immediately() {
        let mut skipper = SilenceSkipper::new(enabled_config(3.0));
        let t0 = Instant::now();
        skipper.on_silence_start_at(t0);
        assert!(skipper.silence_active());
        assert_eq!(skipper.effective_speed(), 3.0);

        let tr = skipper.set_config(SilenceSkipConfig {
            enabled: false,
            ..enabled_config(3.0)
        });
        assert!(tr.speed_changed);
        assert!(!skipper.silence_active());
        assert_eq!(tr.new_effective_speed, 1.0);
    }
}
