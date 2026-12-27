//! Standalone Sleep Timer & "Stop after episode" controller with smooth 15-second
//! equal-power audio fade-out and leak-free pre-fade volume restoration.
//!
//! Fade steps write strictly to the live playback engine (`MediaEngine` or WebView)
//! without mutating `OverlayRuntimeState::modifiers`, `base_global_modifiers`, or
//! marking `UserPreferences` dirty, so crashing or quitting mid-fade always preserves
//! the user's true configured volume.

use std::f64::consts::FRAC_PI_2;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use mpv_bridge::{
    PartialAudioSettings, PartialVideoModifiers, PlaybackBackend, VOLUME_MAX, VOLUME_MIN,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tracing::debug;

use crate::state::AppState;

/// Default audio fade-out window before sleep timer triggers (15 seconds).
pub const SLEEP_FADE_DURATION_SEC: f64 = 15.0;

/// Tick cadence for countdown updates and smooth volume fade steps.
pub const SLEEP_FADE_TICK_MS: u64 = 250;

/// Short delay after pausing before restoring pre-fade volume to eliminate audio blips.
pub const SLEEP_TRIGGER_RESTORE_DELAY_MS: u64 = 150;

/// Maximum supported countdown duration (24 hours).
pub const SLEEP_TIMER_MAX_DURATION_SEC: u64 = 24 * 60 * 60;

/// Tauri event name carrying [`SleepTimerStateDto`] updates.
pub const SLEEP_TIMER_EVENT: &str = "floatplay://sleep-timer";

/// Operating mode of the sleep timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SleepTimerMode {
    #[default]
    Off,
    Countdown,
    EndOfEpisode,
}

/// Action executed when the sleep timer reaches zero or the current episode finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SleepTimerAction {
    #[default]
    Pause,
    Stop,
    Minimize,
    CloseApp,
}

/// Frontend-synchronized sleep timer snapshot emitted on `floatplay://sleep-timer`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SleepTimerStateDto {
    pub mode: SleepTimerMode,
    pub action: SleepTimerAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_sec: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_sec: Option<u64>,
    pub fading_out: bool,
    pub fade_progress: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_epoch_ms: Option<i64>,
    pub triggered: bool,
}

impl Default for SleepTimerStateDto {
    fn default() -> Self {
        Self {
            mode: SleepTimerMode::Off,
            action: SleepTimerAction::Pause,
            total_sec: None,
            remaining_sec: None,
            fading_out: false,
            fade_progress: 0.0,
            target_epoch_ms: None,
            triggered: false,
        }
    }
}

/// Computes perceptual equal-power fade gain in `[0.0, 1.0]`.
///
/// Returns `1.0` when `remaining_sec >= fade_duration_sec`, `0.0` at or below `0.0`,
/// and `sin((remaining / fade) * pi/2)^2` in between for a smooth ear-friendly curve.
#[must_use]
pub fn compute_fade_gain(remaining_sec: f64, fade_duration_sec: f64) -> f64 {
    if !fade_duration_sec.is_finite() || fade_duration_sec <= 0.0 {
        return 0.0;
    }
    if !remaining_sec.is_finite() {
        return 1.0;
    }
    if remaining_sec >= fade_duration_sec {
        return 1.0;
    }
    if remaining_sec <= 0.0 {
        return 0.0;
    }
    let ratio = (remaining_sec / fade_duration_sec).clamp(0.0, 1.0);
    let s = (ratio * FRAC_PI_2).sin();
    (s * s).clamp(0.0, 1.0)
}

/// Computes the effective fade-out duration for a countdown timer so short test timers
/// still fade smoothly instead of snapping abruptly to zero.
#[must_use]
pub fn effective_fade_window_sec(total_sec: Option<u64>, configured_fade_sec: f64) -> f64 {
    let base = if configured_fade_sec.is_finite() && configured_fade_sec > 0.0 {
        configured_fade_sec
    } else {
        SLEEP_FADE_DURATION_SEC
    };
    match total_sec {
        Some(total) if total > 0 => (total as f64).min(base),
        _ => base,
    }
}

#[derive(Debug, Default)]
struct SleepTimerInner {
    mode: SleepTimerMode,
    action: SleepTimerAction,
    total_sec: Option<u64>,
    remaining_sec: Option<u64>,
    fading_out: bool,
    fade_progress: f64,
    target_instant: Option<Instant>,
    target_epoch_ms: Option<i64>,
    triggered: bool,
    pre_fade_volume: Option<f64>,
    last_applied_fade_volume: Option<f64>,
    user_volume_seq: u64,
    generation: u64,
    task_abort: Option<tokio::task::AbortHandle>,
    last_emitted_remaining_sec: Option<u64>,
    last_emitted_fading: bool,
}

impl SleepTimerInner {
    fn to_dto(&self) -> SleepTimerStateDto {
        SleepTimerStateDto {
            mode: self.mode,
            action: self.action,
            total_sec: self.total_sec,
            remaining_sec: self.remaining_sec,
            fading_out: self.fading_out,
            fade_progress: self.fade_progress,
            target_epoch_ms: self.target_epoch_ms,
            triggered: self.triggered,
        }
    }

    fn reset_runtime(&mut self, triggered: bool, abort_task: bool) {
        if let Some(handle) = self.task_abort.take() {
            if abort_task {
                handle.abort();
            }
        }
        self.mode = SleepTimerMode::Off;
        self.total_sec = None;
        self.remaining_sec = None;
        self.fading_out = false;
        self.fade_progress = 0.0;
        self.target_instant = None;
        self.target_epoch_ms = None;
        self.triggered = triggered;
        self.last_applied_fade_volume = None;
        self.last_emitted_remaining_sec = None;
        self.last_emitted_fading = false;
    }
}

/// Manages Sleep Timer countdowns, `EndOfEpisode` arming, 15s volume fade-out,
/// and exact pre-fade volume restoration across Tauri IPC and engine events.
pub struct SleepTimerController {
    inner: Mutex<SleepTimerInner>,
    fade_duration_sec: f64,
    restore_delay: Duration,
}

impl Default for SleepTimerController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SleepTimerController {
    fn drop(&mut self) {
        self.cancel_sync();
    }
}

impl SleepTimerController {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(SleepTimerInner::default()),
            fade_duration_sec: SLEEP_FADE_DURATION_SEC,
            restore_delay: Duration::from_millis(SLEEP_TRIGGER_RESTORE_DELAY_MS),
        }
    }

    /// Creates a controller with custom fade window and post-pause restore delay for tests.
    #[cfg(test)]
    pub fn with_timing_for_testing(fade_duration_sec: f64, restore_delay: Duration) -> Self {
        Self {
            inner: Mutex::new(SleepTimerInner::default()),
            fade_duration_sec: fade_duration_sec.max(0.05),
            restore_delay,
        }
    }

    /// Returns the current [`SleepTimerStateDto`] snapshot.
    pub fn state_dto(&self) -> SleepTimerStateDto {
        self.inner.lock().map(|g| g.to_dto()).unwrap_or_default()
    }

    /// Returns `true` when armed to stop after the current episode/video finishes.
    pub fn is_end_of_episode(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.mode == SleepTimerMode::EndOfEpisode)
            .unwrap_or(false)
    }

    /// Returns `true` while actively attenuating playback volume.
    pub fn is_fading(&self) -> bool {
        self.inner.lock().map(|g| g.fading_out).unwrap_or(false)
    }

    /// Returns and clears any captured pre-fade volume (e.g. during graceful shutdown).
    pub fn take_pre_fade_volume(&self) -> Option<f64> {
        self.inner
            .lock()
            .ok()
            .and_then(|mut g| g.pre_fade_volume.take())
    }

    /// Aborts any active countdown task synchronously without performing async engine I/O.
    pub fn cancel_sync(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.generation = g.generation.wrapping_add(1);
            g.reset_runtime(false, true);
        }
    }

    /// Emits `floatplay://sleep-timer` to all Tauri windows when running inside Tauri.
    pub fn emit_state(app: Option<&AppHandle>, dto: &SleepTimerStateDto) {
        if let Some(app_handle) = app {
            let _ = app_handle.emit(SLEEP_TIMER_EVENT, dto);
        }
    }

    /// Records a manual volume change by the user so an active fade scales smoothly
    /// from the new level and restores that latest level when cancelled or completed.
    pub fn on_user_volume_change(&self, new_volume: f64) {
        if !new_volume.is_finite() {
            return;
        }
        let clamped = new_volume.clamp(VOLUME_MIN, VOLUME_MAX);
        if let Ok(mut g) = self.inner.lock() {
            g.user_volume_seq = g.user_volume_seq.wrapping_add(1);
            if g.pre_fade_volume.is_some() {
                g.pre_fade_volume = Some(clamped);
                g.last_applied_fade_volume = None;
            }
        }
    }

    /// Starts or replaces the active sleep timer (`Countdown`, `EndOfEpisode`, or `Off`).
    pub async fn start(
        &self,
        app: Option<&AppHandle>,
        state: &Arc<AppState>,
        mode: SleepTimerMode,
        duration_sec: Option<u64>,
        action: Option<SleepTimerAction>,
    ) -> Result<SleepTimerStateDto, String> {
        match mode {
            SleepTimerMode::Off => Ok(self.cancel(app, state).await),
            SleepTimerMode::EndOfEpisode => {
                let restore_vol = {
                    let mut g = self
                        .inner
                        .lock()
                        .map_err(|_| "sleep timer lock poisoned".to_string())?;
                    g.generation = g.generation.wrapping_add(1);
                    if let Some(handle) = g.task_abort.take() {
                        handle.abort();
                    }
                    let restore = g.pre_fade_volume.take();
                    g.mode = SleepTimerMode::EndOfEpisode;
                    g.action = action.unwrap_or(SleepTimerAction::Pause);
                    g.total_sec = None;
                    g.remaining_sec = None;
                    g.fading_out = false;
                    g.fade_progress = 0.0;
                    g.target_instant = None;
                    g.target_epoch_ms = None;
                    g.triggered = false;
                    g.last_applied_fade_volume = None;
                    g.last_emitted_remaining_sec = None;
                    g.last_emitted_fading = false;
                    restore
                };
                if let Some(vol) = restore_vol {
                    apply_engine_volume_only(app, state, vol).await;
                }
                let dto = self.state_dto();
                Self::emit_state(app, &dto);
                Ok(dto)
            }
            SleepTimerMode::Countdown => {
                let raw_sec = duration_sec.ok_or_else(|| {
                    "durationSec is required for countdown sleep timer mode".to_string()
                })?;
                if raw_sec == 0 {
                    return Err("durationSec must be at least 1 second".to_string());
                }
                let total_sec = raw_sec.min(SLEEP_TIMER_MAX_DURATION_SEC);
                let target_instant = Instant::now() + Duration::from_secs(total_sec);
                let target_epoch_ms =
                    Utc::now().timestamp_millis() + (total_sec.saturating_mul(1000) as i64);

                let (my_gen, restore_vol, dto) = {
                    let mut g = self
                        .inner
                        .lock()
                        .map_err(|_| "sleep timer lock poisoned".to_string())?;
                    g.generation = g.generation.wrapping_add(1);
                    let my_gen = g.generation;
                    if let Some(handle) = g.task_abort.take() {
                        handle.abort();
                    }
                    let restore = g.pre_fade_volume.take();
                    g.mode = SleepTimerMode::Countdown;
                    g.action = action.unwrap_or(SleepTimerAction::Pause);
                    g.total_sec = Some(total_sec);
                    g.remaining_sec = Some(total_sec);
                    g.fading_out = false;
                    g.fade_progress = 0.0;
                    g.target_instant = Some(target_instant);
                    g.target_epoch_ms = Some(target_epoch_ms);
                    g.triggered = false;
                    g.last_applied_fade_volume = None;
                    g.last_emitted_remaining_sec = Some(total_sec);
                    g.last_emitted_fading = false;
                    (my_gen, restore, g.to_dto())
                };

                if let Some(vol) = restore_vol {
                    apply_engine_volume_only(app, state, vol).await;
                }

                let state_clone = Arc::clone(state);
                let app_clone = app.cloned();
                let join = tokio::spawn(async move {
                    run_countdown_loop(app_clone, state_clone, my_gen).await;
                });
                let stale_abort = {
                    match self.inner.lock() {
                        Ok(mut g) if g.generation == my_gen => {
                            g.task_abort = Some(join.abort_handle());
                            false
                        }
                        _ => true,
                    }
                };
                if stale_abort {
                    join.abort();
                }

                Self::emit_state(app, &dto);
                Ok(dto)
            }
        }
    }

    /// Extends an active `Countdown` sleep timer by `extra_sec`, cancelling fade-out
    /// and restoring pre-fade volume cleanly if the new remaining time exits the fade window.
    pub async fn extend(
        &self,
        app: Option<&AppHandle>,
        state: &Arc<AppState>,
        extra_sec: u64,
    ) -> Result<SleepTimerStateDto, String> {
        if extra_sec == 0 {
            return Ok(self.state_dto());
        }
        let now_inst = Instant::now();
        let max_dur = Duration::from_secs(SLEEP_TIMER_MAX_DURATION_SEC);
        let (restore_vol, dto) = {
            let mut g = self
                .inner
                .lock()
                .map_err(|_| "sleep timer lock poisoned".to_string())?;
            if g.mode != SleepTimerMode::Countdown {
                return Err("cannot extend sleep timer when no countdown is active".to_string());
            }
            let base_target = g.target_instant.unwrap_or(now_inst).max(now_inst);
            let unclamped_remaining =
                base_target.saturating_duration_since(now_inst) + Duration::from_secs(extra_sec);
            let next_remaining = unclamped_remaining.min(max_dur);
            let next_target = now_inst + next_remaining;
            let next_rem_secs = next_remaining.as_secs_f64().ceil() as u64;
            g.target_instant = Some(next_target);
            g.target_epoch_ms =
                Some(Utc::now().timestamp_millis() + (next_remaining.as_millis() as i64));
            g.total_sec = Some(
                g.total_sec
                    .unwrap_or(0)
                    .saturating_add(extra_sec)
                    .min(SLEEP_TIMER_MAX_DURATION_SEC),
            );
            g.remaining_sec = Some(next_rem_secs);

            let effective_fade = effective_fade_window_sec(g.total_sec, self.fade_duration_sec);
            let restore = if next_remaining.as_secs_f64() > effective_fade {
                let prev = g.pre_fade_volume.take();
                g.fading_out = false;
                g.fade_progress = 0.0;
                g.last_applied_fade_volume = None;
                prev
            } else {
                None
            };
            g.last_emitted_remaining_sec = Some(next_rem_secs);
            g.last_emitted_fading = g.fading_out;
            (restore, g.to_dto())
        };

        if let Some(vol) = restore_vol {
            apply_engine_volume_only(app, state, vol).await;
        }
        Self::emit_state(app, &dto);
        Ok(dto)
    }

    /// Cancels any active sleep timer, aborts background ticking, and restores pre-fade volume.
    pub async fn cancel(
        &self,
        app: Option<&AppHandle>,
        state: &Arc<AppState>,
    ) -> SleepTimerStateDto {
        let (restore_vol, dto) = {
            match self.inner.lock() {
                Ok(mut g) => {
                    g.generation = g.generation.wrapping_add(1);
                    let restore = g.pre_fade_volume.take();
                    g.reset_runtime(false, true);
                    (restore, g.to_dto())
                }
                Err(_) => (None, SleepTimerStateDto::default()),
            }
        };
        if let Some(vol) = restore_vol {
            apply_engine_volume_only(app, state, vol).await;
        }
        Self::emit_state(app, &dto);
        dto
    }

    /// Drives fade-out (and backward-seek un-fade) for `SleepTimerMode::EndOfEpisode` from
    /// engine `TimePos` updates.
    pub async fn on_time_pos(
        &self,
        app: Option<&AppHandle>,
        state: &Arc<AppState>,
        time_pos_sec: f64,
        duration_sec: f64,
        is_live: bool,
        paused: bool,
    ) {
        if is_live
            || paused
            || !duration_sec.is_finite()
            || duration_sec <= 20.0
            || !time_pos_sec.is_finite()
            || time_pos_sec < 0.0
        {
            return;
        }
        let fade_window = self.fade_duration_sec;
        let remaining = (duration_sec - time_pos_sec).max(0.0);

        // Quick unlocked-style check to avoid locking engine state outside the fade window.
        let (needs_update, needs_capture) = {
            let Ok(g) = self.inner.lock() else {
                return;
            };
            if g.mode != SleepTimerMode::EndOfEpisode {
                return;
            }
            if remaining <= fade_window {
                (true, g.pre_fade_volume.is_none())
            } else {
                (g.fading_out, false)
            }
        };
        if !needs_update {
            return;
        }

        let captured_vol = if needs_capture {
            Some(read_baseline_volume(state).await)
        } else {
            None
        };

        let mut vol_to_apply: Option<f64> = None;
        let mut dto_to_emit: Option<SleepTimerStateDto> = None;
        if let Ok(mut g) = self.inner.lock() {
            if g.mode != SleepTimerMode::EndOfEpisode {
                return;
            }
            if remaining <= fade_window {
                let base_vol = *g
                    .pre_fade_volume
                    .get_or_insert_with(|| captured_vol.unwrap_or(100.0));
                let gain = compute_fade_gain(remaining, fade_window);
                let target_vol = (base_vol * gain).clamp(VOLUME_MIN, VOLUME_MAX);
                let rounded_rem = remaining.ceil() as u64;
                let was_fading = g.fading_out;
                g.fading_out = true;
                g.fade_progress = (1.0 - gain).clamp(0.0, 1.0);
                g.remaining_sec = Some(rounded_rem);

                let delta = g
                    .last_applied_fade_volume
                    .map(|prev| (prev - target_vol).abs())
                    .unwrap_or(f64::INFINITY);
                if delta >= 0.5 || target_vol == 0.0 {
                    g.last_applied_fade_volume = Some(target_vol);
                    vol_to_apply = Some(target_vol);
                }

                if !was_fading || g.last_emitted_remaining_sec != Some(rounded_rem) {
                    g.last_emitted_remaining_sec = Some(rounded_rem);
                    g.last_emitted_fading = true;
                    dto_to_emit = Some(g.to_dto());
                }
            } else if g.fading_out {
                let restore = g.pre_fade_volume.take();
                g.fading_out = false;
                g.fade_progress = 0.0;
                g.remaining_sec = None;
                g.last_applied_fade_volume = None;
                g.last_emitted_remaining_sec = None;
                g.last_emitted_fading = false;
                vol_to_apply = restore;
                dto_to_emit = Some(g.to_dto());
            }
        }

        if let Some(vol) = vol_to_apply {
            apply_engine_volume_only(app, state, vol).await;
        }
        if let Some(ref dto) = dto_to_emit {
            Self::emit_state(app, dto);
        }
    }

    /// Invoked on clean `EngineEvent::Eof { reason_error: None }`.
    /// Returns `true` when `EndOfEpisode` claimed the EOF (preventing queue auto-advance
    /// and Stremio Next Episode from running).
    pub async fn on_eof_clean(&self, app: Option<&AppHandle>, state: &Arc<AppState>) -> bool {
        let claimed = {
            let Ok(mut g) = self.inner.lock() else {
                return false;
            };
            if g.mode != SleepTimerMode::EndOfEpisode {
                return false;
            }
            g.generation = g.generation.wrapping_add(1);
            let my_gen = g.generation;
            let vol_seq = g.user_volume_seq;
            let expected_faded_vol = g.last_applied_fade_volume;
            let action = g.action;
            let restore_vol = g.pre_fade_volume.take();
            g.reset_runtime(true, true);
            let dto = g.to_dto();
            (
                my_gen,
                vol_seq,
                expected_faded_vol,
                action,
                restore_vol,
                dto,
            )
        };

        let (my_gen, vol_seq, expected_faded_vol, action, restore_vol, dto) = claimed;
        Self::emit_state(app, &dto);
        execute_sleep_action(
            app,
            state,
            action,
            restore_vol,
            expected_faded_vol,
            my_gen,
            vol_seq,
            self.restore_delay,
        )
        .await;
        true
    }

    /// Clears any residual `EndOfEpisode` fade state when media is closed manually so volume
    /// is restored cleanly while keeping the armed mode intact.
    pub async fn on_media_closed(&self, app: Option<&AppHandle>, state: &Arc<AppState>) {
        self.on_playback_resumed_or_opened(app, state).await;
    }

    /// Clears any residual `EndOfEpisode` fade state when new media is opened so playback
    /// starts cleanly at the user's configured pre-fade volume.
    pub async fn on_playback_resumed_or_opened(
        &self,
        app: Option<&AppHandle>,
        state: &Arc<AppState>,
    ) {
        let (restore_vol, dto_to_emit) = {
            let Ok(mut g) = self.inner.lock() else {
                return;
            };
            if g.mode != SleepTimerMode::EndOfEpisode || !g.fading_out {
                return;
            }
            let restore = g.pre_fade_volume.take();
            g.fading_out = false;
            g.fade_progress = 0.0;
            g.remaining_sec = None;
            g.last_applied_fade_volume = None;
            g.last_emitted_remaining_sec = None;
            g.last_emitted_fading = false;
            (restore, Some(g.to_dto()))
        };
        if let Some(vol) = restore_vol {
            apply_engine_volume_only(app, state, vol).await;
        }
        if let Some(ref dto) = dto_to_emit {
            Self::emit_state(app, dto);
        }
    }

    fn current_generation(&self) -> Option<u64> {
        self.inner.lock().ok().map(|g| g.generation)
    }

    fn should_restore_after_delay(&self, gen: u64, captured_vol_seq: u64) -> bool {
        self.inner
            .lock()
            .map(|g| g.generation == gen && g.user_volume_seq == captured_vol_seq)
            .unwrap_or(false)
    }
}

async fn run_countdown_loop(app: Option<AppHandle>, state: Arc<AppState>, my_gen: u64) {
    let tick_interval = Duration::from_millis(SLEEP_FADE_TICK_MS);
    loop {
        tokio::time::sleep(tick_interval).await;
        if state
            .shutting_down
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }

        let (target_instant, total_sec, need_capture) = {
            let Ok(g) = state.sleep_timer.inner.lock() else {
                return;
            };
            if g.generation != my_gen || g.mode != SleepTimerMode::Countdown {
                return;
            }
            let Some(target) = g.target_instant else {
                return;
            };
            let fade_window =
                effective_fade_window_sec(g.total_sec, state.sleep_timer.fade_duration_sec);
            let rem = target
                .saturating_duration_since(Instant::now())
                .as_secs_f64();
            let capture = rem <= fade_window && rem > 0.0 && g.pre_fade_volume.is_none();
            (target, g.total_sec, capture)
        };

        let captured_vol = if need_capture {
            Some(read_baseline_volume(&state).await)
        } else {
            None
        };

        let remaining_dur = target_instant.saturating_duration_since(Instant::now());
        let remaining_f = remaining_dur.as_secs_f64();
        let fade_window = effective_fade_window_sec(total_sec, state.sleep_timer.fade_duration_sec);

        if remaining_f <= 0.0 {
            let triggered = {
                let Ok(mut g) = state.sleep_timer.inner.lock() else {
                    return;
                };
                if g.generation != my_gen || g.mode != SleepTimerMode::Countdown {
                    return;
                }
                let action = g.action;
                let vol_seq = g.user_volume_seq;
                let expected_faded_vol = g.last_applied_fade_volume;
                let restore_vol = g.pre_fade_volume.take();
                // Do not abort our own running task before `execute_sleep_action` completes!
                g.reset_runtime(true, false);
                let dto = g.to_dto();
                (action, vol_seq, expected_faded_vol, restore_vol, dto)
            };
            let (action, vol_seq, expected_faded_vol, restore_vol, dto) = triggered;
            SleepTimerController::emit_state(app.as_ref(), &dto);
            execute_sleep_action(
                app.as_ref(),
                &state,
                action,
                restore_vol,
                expected_faded_vol,
                my_gen,
                vol_seq,
                state.sleep_timer.restore_delay,
            )
            .await;
            return;
        }

        let mut vol_to_apply: Option<f64> = None;
        let mut dto_to_emit: Option<SleepTimerStateDto> = None;
        let rounded_rem = remaining_f.ceil() as u64;

        if let Ok(mut g) = state.sleep_timer.inner.lock() {
            if g.generation != my_gen || g.mode != SleepTimerMode::Countdown {
                return;
            }
            g.remaining_sec = Some(rounded_rem);
            if remaining_f <= fade_window {
                let base_vol = *g
                    .pre_fade_volume
                    .get_or_insert_with(|| captured_vol.unwrap_or(100.0));
                let gain = compute_fade_gain(remaining_f, fade_window);
                let target_vol = (base_vol * gain).clamp(VOLUME_MIN, VOLUME_MAX);
                let was_fading = g.fading_out;
                g.fading_out = true;
                g.fade_progress = (1.0 - gain).clamp(0.0, 1.0);

                let delta = g
                    .last_applied_fade_volume
                    .map(|prev| (prev - target_vol).abs())
                    .unwrap_or(f64::INFINITY);
                if delta >= 0.5 || target_vol == 0.0 {
                    g.last_applied_fade_volume = Some(target_vol);
                    vol_to_apply = Some(target_vol);
                }
                if !was_fading || g.last_emitted_remaining_sec != Some(rounded_rem) {
                    g.last_emitted_remaining_sec = Some(rounded_rem);
                    g.last_emitted_fading = true;
                    dto_to_emit = Some(g.to_dto());
                }
            } else if g.last_emitted_remaining_sec != Some(rounded_rem) || g.last_emitted_fading {
                g.fading_out = false;
                g.fade_progress = 0.0;
                g.last_emitted_remaining_sec = Some(rounded_rem);
                g.last_emitted_fading = false;
                dto_to_emit = Some(g.to_dto());
            }
        }

        if let Some(vol) = vol_to_apply {
            apply_engine_volume_only(app.as_ref(), &state, vol).await;
        }
        if let Some(ref dto) = dto_to_emit {
            SleepTimerController::emit_state(app.as_ref(), dto);
        }
    }
}

async fn read_baseline_volume(state: &AppState) -> f64 {
    let overlay_vol = state
        .overlay
        .read()
        .ok()
        .map(|ov| ov.modifiers.audio.volume)
        .filter(|v| v.is_finite());
    if let Some(v) = overlay_vol {
        return v.clamp(VOLUME_MIN, VOLUME_MAX);
    }
    let eng_vol = state.engine.state().await.modifiers.audio.volume;
    if eng_vol.is_finite() {
        eng_vol.clamp(VOLUME_MIN, VOLUME_MAX)
    } else {
        100.0
    }
}

/// Applies a live volume update strictly to the active playback backend without modifying
/// `OverlayRuntimeState::modifiers`, `base_global_modifiers`, or `UserPreferences`.
async fn apply_engine_volume_only(app: Option<&AppHandle>, state: &AppState, volume: f64) {
    let clamped = volume.clamp(VOLUME_MIN, VOLUME_MAX);
    let is_webview = state
        .overlay
        .read()
        .map(|ov| ov.playback_backend == PlaybackBackend::Webview)
        .unwrap_or(false);
    if is_webview {
        if let Some(app_handle) = app {
            crate::web_player::dispatch_web_player_command(
                app_handle,
                crate::web_player::WebPlayerCommand::SetVolume(clamped),
            );
        }
        return;
    }
    let patch = PartialVideoModifiers {
        audio: Some(PartialAudioSettings {
            volume: Some(clamped),
            ..Default::default()
        }),
        ..Default::default()
    };
    if let Err(err) = state.engine.apply_modifiers(patch).await {
        debug!(error = %err, volume = clamped, "sleep timer failed to apply live volume");
    }
}

async fn pause_active_backend(app: Option<&AppHandle>, state: &Arc<AppState>) {
    let is_webview = state
        .overlay
        .read()
        .map(|ov| ov.playback_backend == PlaybackBackend::Webview)
        .unwrap_or(false);
    if is_webview {
        if let Some(app_handle) = app {
            crate::web_player::dispatch_web_player_command(
                app_handle,
                crate::web_player::WebPlayerCommand::SetPaused(true),
            );
        }
    } else if let Err(err) = state.engine.set_paused(true).await {
        debug!(error = %err, "sleep timer failed to pause engine");
    }
    crate::player::emit_state_and_rpc(app, state).await;
}

async fn should_apply_delayed_restore(
    state: &AppState,
    my_gen: u64,
    captured_vol_seq: u64,
    expected_faded_vol: Option<f64>,
) -> bool {
    if !state
        .sleep_timer
        .should_restore_after_delay(my_gen, captured_vol_seq)
    {
        return false;
    }
    let is_webview = state
        .overlay
        .read()
        .map(|ov| ov.playback_backend == PlaybackBackend::Webview)
        .unwrap_or(false);
    if !is_webview {
        if let Some(faded) = expected_faded_vol {
            let live_vol = state.engine.state().await.modifiers.audio.volume;
            if live_vol.is_finite() && (live_vol - faded).abs() > 1.0 {
                return false;
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
async fn execute_sleep_action(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    action: SleepTimerAction,
    restore_vol: Option<f64>,
    expected_faded_vol: Option<f64>,
    my_gen: u64,
    captured_vol_seq: u64,
    restore_delay: Duration,
) {
    match action {
        SleepTimerAction::Pause => {
            pause_active_backend(app, state).await;
            if !restore_delay.is_zero() {
                tokio::time::sleep(restore_delay).await;
            }
            if let Some(vol) = restore_vol {
                if should_apply_delayed_restore(state, my_gen, captured_vol_seq, expected_faded_vol)
                    .await
                {
                    apply_engine_volume_only(app, state, vol).await;
                }
            }
        }
        SleepTimerAction::Minimize => {
            pause_active_backend(app, state).await;
            if !restore_delay.is_zero() {
                tokio::time::sleep(restore_delay).await;
            }
            if let Some(vol) = restore_vol {
                if should_apply_delayed_restore(state, my_gen, captured_vol_seq, expected_faded_vol)
                    .await
                {
                    apply_engine_volume_only(app, state, vol).await;
                }
            }
            if let Some(app_handle) = app {
                if let Some(inspector) = app_handle.get_webview_window("inspector") {
                    let _ = inspector.hide();
                }
                if let Some(main) = app_handle.get_webview_window("main") {
                    let _ = main.minimize();
                }
            }
        }
        SleepTimerAction::Stop => {
            if let Err(err) = crate::player::close_media_internal(app, state).await {
                debug!(error = %err, "sleep timer failed to stop active media");
            }
            if let Some(vol) = restore_vol {
                if should_apply_delayed_restore(state, my_gen, captured_vol_seq, expected_faded_vol)
                    .await
                {
                    apply_engine_volume_only(app, state, vol).await;
                }
            }
        }
        SleepTimerAction::CloseApp => {
            if let Some(vol) = restore_vol {
                apply_engine_volume_only(app, state, vol).await;
            }
            if let Some(app_handle) = app {
                crate::begin_graceful_shutdown(app_handle);
            } else {
                let _ = state.engine.set_paused(true).await;
            }
        }
    }
    let _ = state.sleep_timer.current_generation();
}

#[cfg(test)]
mod tests {
    use super::*;
    use local_rpc::{AuthConfig, OriginAuthStore, YtDlpManager};
    use media_intel::ProfileStore;
    use mpv_bridge::{MediaEngine, MockMpvEngine, OpenMediaPayload};
    use overlay_win32::{MockGameHookBackend, NoopOverlayHost};

    async fn make_test_state(initial_volume: f64) -> Arc<AppState> {
        let engine = Arc::new(MockMpvEngine::new());
        engine
            .load_media(OpenMediaPayload {
                url: "https://example.com/ep1.mkv".to_string(),
                ..Default::default()
            })
            .await
            .unwrap();
        engine
            .apply_modifiers(PartialVideoModifiers {
                audio: Some(PartialAudioSettings {
                    volume: Some(initial_volume),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();

        let dir = std::env::temp_dir().join(format!(
            "floatplay_sleep_test_{}_{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let mut store = ProfileStore::new(dir.join("floatplay_store.json"));
        store.preferences_mut().modifiers.audio.volume = initial_volume;
        Arc::new(
            AppState::new(
                engine,
                dir.clone(),
                dir.join("shaders"),
                Box::new(NoopOverlayHost::default()),
                Box::new(MockGameHookBackend::default()),
                store,
                OriginAuthStore::in_memory(AuthConfig::default()),
                Arc::new(YtDlpManager::new(&dir)),
                None,
            )
            .unwrap(),
        )
    }

    #[test]
    fn fade_curve_is_monotonic_and_bounded() {
        assert_eq!(compute_fade_gain(20.0, 15.0), 1.0);
        assert_eq!(compute_fade_gain(15.0, 15.0), 1.0);
        assert_eq!(compute_fade_gain(0.0, 15.0), 0.0);
        assert_eq!(compute_fade_gain(-5.0, 15.0), 0.0);

        let g_high = compute_fade_gain(12.0, 15.0);
        let g_mid = compute_fade_gain(7.5, 15.0);
        let g_low = compute_fade_gain(2.0, 15.0);
        assert!(g_high > g_mid && g_mid > g_low);
        assert!((g_mid - 0.5).abs() < 1e-6);
    }

    #[tokio::test]
    async fn end_of_episode_fades_unfades_on_backward_seek_and_restores_volume_on_eof() {
        let state = make_test_state(80.0).await;
        let timer = &state.sleep_timer;
        let started = timer
            .start(
                None,
                &state,
                SleepTimerMode::EndOfEpisode,
                None,
                Some(SleepTimerAction::Pause),
            )
            .await
            .unwrap();
        assert_eq!(started.mode, SleepTimerMode::EndOfEpisode);

        // Outside 15s window: volume untouched.
        timer
            .on_time_pos(None, &state, 50.0, 100.0, false, false)
            .await;
        assert!((state.engine.state().await.modifiers.audio.volume - 80.0).abs() < 0.1);
        assert!(!timer.is_fading());

        // Inside 15s window (7.5s left -> ~50% gain -> ~40 volume).
        timer
            .on_time_pos(None, &state, 92.5, 100.0, false, false)
            .await;
        assert!(timer.is_fading());
        let mid_vol = state.engine.state().await.modifiers.audio.volume;
        assert!((mid_vol - 40.0).abs() < 1.0, "expected ~40, got {mid_vol}");
        // Overlay modifiers & saved preferences remain untouched at 80.
        assert!((state.overlay.read().unwrap().modifiers.audio.volume - 80.0).abs() < 0.1);

        // Backward seek exits fade window -> restores pre-fade volume cleanly.
        timer
            .on_time_pos(None, &state, 60.0, 100.0, false, false)
            .await;
        assert!(!timer.is_fading());
        assert!((state.engine.state().await.modifiers.audio.volume - 80.0).abs() < 0.1);

        // Re-enter fade and trigger clean EOF.
        timer
            .on_time_pos(None, &state, 98.0, 100.0, false, false)
            .await;
        assert!(state.engine.state().await.modifiers.audio.volume < 10.0);
        assert!(timer.on_eof_clean(None, &state).await);

        let after = state.engine.state().await;
        assert!(after.paused);
        assert!((after.modifiers.audio.volume - 80.0).abs() < 0.1);
        let dto = timer.state_dto();
        assert_eq!(dto.mode, SleepTimerMode::Off);
        assert!(dto.triggered);
        assert!(!dto.fading_out);
    }

    #[tokio::test]
    async fn user_volume_change_mid_fade_updates_restored_target() {
        let state = make_test_state(90.0).await;
        let timer = &state.sleep_timer;
        timer
            .start(
                None,
                &state,
                SleepTimerMode::EndOfEpisode,
                None,
                Some(SleepTimerAction::Pause),
            )
            .await
            .unwrap();

        timer
            .on_time_pos(None, &state, 92.5, 100.0, false, false)
            .await;
        timer.on_user_volume_change(55.0);
        let dto = timer.cancel(None, &state).await;
        assert_eq!(dto.mode, SleepTimerMode::Off);
        assert!(!dto.triggered);
        assert!((state.engine.state().await.modifiers.audio.volume - 55.0).abs() < 0.1);
    }

    #[tokio::test]
    async fn countdown_expiry_completes_without_self_abort_and_restores_volume() {
        let state = make_test_state(85.0).await;
        let timer = &state.sleep_timer;
        let started = timer
            .start(
                None,
                &state,
                SleepTimerMode::Countdown,
                Some(1),
                Some(SleepTimerAction::Pause),
            )
            .await
            .unwrap();
        assert_eq!(started.mode, SleepTimerMode::Countdown);

        // Wait past the 1s countdown + 150ms post-pause restore delay + tick jitter.
        tokio::time::sleep(Duration::from_millis(1650)).await;

        let after = state.engine.state().await;
        assert!(after.paused, "countdown timer should pause playback");
        assert!(
            (after.modifiers.audio.volume - 85.0).abs() < 0.1,
            "expected pre-fade volume 85.0 to be restored after countdown expiry, got {}",
            after.modifiers.audio.volume
        );
        let dto = timer.state_dto();
        assert_eq!(dto.mode, SleepTimerMode::Off);
        assert!(dto.triggered);
        assert!(!dto.fading_out);
    }

    #[tokio::test]
    async fn user_volume_change_during_post_pause_delay_is_not_overwritten() {
        let state = make_test_state(80.0).await;
        let timer = &state.sleep_timer;
        timer
            .start(
                None,
                &state,
                SleepTimerMode::Countdown,
                Some(1),
                Some(SleepTimerAction::Pause),
            )
            .await
            .unwrap();

        // Wait until timer fires and enters the 150ms post-pause restore window.
        let mut fired = false;
        for _ in 0..40 {
            if timer.state_dto().triggered {
                fired = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(fired, "countdown should have fired");

        // User changes volume during the 150ms post-pause window.
        timer.on_user_volume_change(42.0);
        apply_engine_volume_only(None, &state, 42.0).await;
        tokio::time::sleep(Duration::from_millis(300)).await;

        let vol = state.engine.state().await.modifiers.audio.volume;
        assert!(
            (vol - 42.0).abs() < 0.1,
            "manual volume tweak (42.0) during restore delay should win, got {vol}"
        );
    }

    #[tokio::test]
    async fn on_media_closed_restores_end_of_episode_fade_volume() {
        let state = make_test_state(77.0).await;
        let timer = &state.sleep_timer;
        timer
            .start(
                None,
                &state,
                SleepTimerMode::EndOfEpisode,
                None,
                Some(SleepTimerAction::Pause),
            )
            .await
            .unwrap();

        timer
            .on_time_pos(None, &state, 96.0, 100.0, false, false)
            .await;
        assert!(timer.is_fading());
        assert!(state.engine.state().await.modifiers.audio.volume < 30.0);

        timer.on_media_closed(None, &state).await;
        assert!(!timer.is_fading());
        assert_eq!(timer.state_dto().mode, SleepTimerMode::EndOfEpisode);
        assert!((state.engine.state().await.modifiers.audio.volume - 77.0).abs() < 0.1);
    }
}
