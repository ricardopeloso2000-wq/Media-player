//! Client-side Watch-Together sync controller, drift-correction state machine,
//! NTP-style clock offset estimator, echo-loop suppression, and reconnect manager.
//!
//! Designed as a standalone, host-agnostic module driven through
//! [`WatchTogetherHostAdapter`] so every state transition and sync edge case is
//! unit-testable without a Tauri runtime or live `libmpv` handle.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use local_rpc::watch_together::{
    build_room_invite_uri, detect_lan_ipv4, format_room_code_display, is_valid_room_code,
    normalize_room_code, parse_room_invite_uri, sanitize_display_name, sanitize_room_position,
    sanitize_room_speed, spawn_watch_together_relay, validate_relay_url,
    validate_watch_together_media, RelayBindMode, RoomActionNotice, RoomControlAction,
    RoomControlMode, RoomNoticeKind, RoomParticipant, RoomPlaybackSnapshot, StateSyncReason,
    WatchTogetherClient, WatchTogetherClientEvent, WatchTogetherMedia, WatchTogetherRelayConfig,
    WatchTogetherRelayHandle, WtClientMessage, WtServerMessage, WATCH_TOGETHER_DEFAULT_PORT,
    WATCH_TOGETHER_PROTOCOL_VERSION,
};
use mpv_bridge::PlaybackState;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, Mutex};
use tracing::{debug, info, warn};

/// Drift below this threshold is ignored completely (smooth, jitter-free playback).
pub const DRIFT_IGNORE_SEC: f64 = 0.35;

/// Drift above this threshold triggers an immediate hard seek back to target.
pub const DRIFT_HARD_SEEK_SEC: f64 = 1.50;

/// Deadband hysteresis for releasing an active speed nudge without oscillating around `0.35s`.
pub const DRIFT_RELEASE_DEADBAND_SEC: f64 = 0.12;

/// Fractional speed adjustment (`±5%`) applied while gently catching up or slowing down.
pub const DRIFT_NUDGE_FACTOR: f64 = 0.05;

/// Minimum interval between consecutive speed-nudge updates sent to `libmpv`.
pub const NUDGE_MIN_CHANGE_INTERVAL_MS: i64 = 400;

/// Post-seek settle window suppressing drift checks and transient buffering broadcasts.
pub const POST_SEEK_SETTLE_MS: i64 = 800;

/// Continuous buffering threshold before notifying the room to auto-pause.
pub const BUFFERING_DEBOUNCE_MS: i64 = 400;

/// Echo suppression window for pause/resume commands (`600ms`).
pub const ECHO_PAUSE_WINDOW_MS: i64 = 600;

/// Echo suppression window for playback speed commands (`600ms`).
pub const ECHO_SPEED_WINDOW_MS: i64 = 600;

/// Echo suppression window for seek commands (`1000ms`).
pub const ECHO_SEEK_WINDOW_MS: i64 = 1000;

/// Echo suppression window for remote media open commands (`3000ms`).
pub const ECHO_MEDIA_WINDOW_MS: i64 = 3000;

/// Number of NTP probe samples retained for minimum-RTT clock offset selection.
pub const CLOCK_SAMPLE_WINDOW: usize = 5;

/// Interval between periodic NTP-style clock offset probes while connected.
pub const CLOCK_PROBE_INTERVAL: Duration = Duration::from_secs(10);

/// Interval between client drift ticks.
pub const SYNC_TICK_INTERVAL: Duration = Duration::from_millis(250);

/// Interval between client heartbeats while connected.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);

/// Maximum reconnect attempts before transitioning to `error`.
pub const MAX_RECONNECT_ATTEMPTS: u32 = 10;

/// Duration tolerance (seconds) when matching a guest's local file against the room's file.
pub const LOCAL_FILE_DURATION_MATCH_TOLERANCE_SEC: f64 = 2.0;

const RECONNECT_BACKOFF_MS: &[u64] = &[
    500, 1_000, 2_000, 4_000, 8_000, 10_000, 10_000, 10_000, 10_000, 10_000,
];

fn now_epoch_ms() -> i64 {
    Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// Frontend DTOs (`floatplay://watch-together` + Tauri Commands)
// ---------------------------------------------------------------------------

/// Connection lifecycle state emitted to the desktop HUD and Inspector panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchTogetherStatus {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
    Error,
}

/// Active drift correction action surfaced for diagnostics/status pills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncCorrectionKind {
    #[default]
    None,
    NudgeUp,
    NudgeDown,
    HardSeek,
}

/// Short-lived toast emitted on room playback actions (e.g. "Alex paused at 24:10").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchTogetherToastDto {
    pub id: String,
    pub kind: RoomNoticeKind,
    pub actor_name: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_sec: Option<f64>,
    pub timestamp_ms: i64,
}

impl From<RoomActionNotice> for WatchTogetherToastDto {
    fn from(notice: RoomActionNotice) -> Self {
        Self {
            id: notice.id,
            kind: notice.kind,
            actor_name: notice.actor_name,
            message: notice.message,
            position_sec: notice.position_sec,
            timestamp_ms: notice.server_time_ms,
        }
    }
}

/// Prompt displayed when the room expects a local file or unavailable stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchTogetherMediaMismatchDto {
    pub media: WatchTogetherMedia,
    pub expected_label: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_file_name: Option<String>,
}

/// Complete Watch-Together state pushed over `floatplay://watch-together`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchTogetherStateDto {
    pub status: WatchTogetherStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_room_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_id: Option<String>,
    pub is_host: bool,
    pub using_builtin_relay: bool,
    pub lan_exposed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_lan_ip: Option<String>,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_relay_url: Option<String>,
    pub control_mode: RoomControlMode,
    pub require_token: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_token: Option<String>,
    pub participants: Vec<RoomParticipant>,
    pub buffering_peers: Vec<String>,
    pub room_paused: bool,
    pub user_paused: bool,
    pub room_speed: f64,
    pub room_position_sec: f64,
    pub drift_ms: i64,
    pub sync_correction: SyncCorrectionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<WatchTogetherMedia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_mismatch: Option<WatchTogetherMediaMismatchDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_toast: Option<WatchTogetherToastDto>,
    pub reconnect_attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Default for WatchTogetherStateDto {
    fn default() -> Self {
        Self {
            status: WatchTogetherStatus::Disconnected,
            room_code: None,
            display_room_code: None,
            invite_uri: None,
            relay_url: None,
            peer_id: None,
            is_host: false,
            using_builtin_relay: false,
            lan_exposed: false,
            detected_lan_ip: detect_lan_ipv4().map(|ip| ip.to_string()),
            display_name: "Guest".to_string(),
            custom_relay_url: None,
            control_mode: RoomControlMode::Anyone,
            require_token: true,
            join_token: None,
            participants: Vec::new(),
            buffering_peers: Vec::new(),
            room_paused: false,
            user_paused: false,
            room_speed: 1.0,
            room_position_sec: 0.0,
            drift_ms: 0,
            sync_correction: SyncCorrectionKind::None,
            media: None,
            media_mismatch: None,
            last_toast: None,
            reconnect_attempt: 0,
            rtt_ms: None,
            error: None,
        }
    }
}

/// Parameters accepted by `create_watch_together_room`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateWatchTogetherRoomOptions {
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub control_mode: RoomControlMode,
    #[serde(default = "default_true")]
    pub require_token: bool,
    #[serde(default)]
    pub expose_lan: bool,
    #[serde(default)]
    pub advertise_host: Option<String>,
    #[serde(default)]
    pub custom_relay_url: Option<String>,
    #[serde(default)]
    pub relay_port: Option<u16>,
}

/// Parameters accepted by `join_watch_together_room`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinWatchTogetherRoomOptions {
    /// Accepts either a full `floatplay://room?...` invite URI or a raw room code (`K7M-9P2`).
    pub invite_or_code: String,
    #[serde(default)]
    pub relay_url: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
}

fn default_true() -> bool {
    true
}

// ---------------------------------------------------------------------------
// Pure Clock Offset Estimator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockSample {
    pub rtt_ms: i64,
    pub offset_ms: i64,
}

/// NTP-style minimum-RTT sliding-window clock offset estimator.
#[derive(Debug, Clone, Default)]
pub struct ClockOffsetEstimator {
    samples: VecDeque<ClockSample>,
    best_offset_ms: i64,
    best_rtt_ms: Option<u32>,
}

impl ClockOffsetEstimator {
    /// Records one ping/pong exchange (`t0` = client send, `t1` = server time, `t2` = client recv).
    pub fn record_probe(&mut self, t0_client_ms: i64, t1_server_ms: i64, t2_client_ms: i64) {
        let rtt_ms = (t2_client_ms - t0_client_ms).max(0);
        let midpoint = t0_client_ms + rtt_ms / 2;
        let offset_ms = t1_server_ms - midpoint;
        if self.samples.len() >= CLOCK_SAMPLE_WINDOW {
            self.samples.pop_front();
        }
        self.samples.push_back(ClockSample { rtt_ms, offset_ms });
        if let Some(best) = self.samples.iter().min_by_key(|s| s.rtt_ms) {
            self.best_offset_ms = best.offset_ms;
            self.best_rtt_ms = u32::try_from(best.rtt_ms.min(60_000)).ok();
        }
    }

    /// Seeds initial offset from a handshake reply when no probe has completed yet.
    pub fn seed_if_empty(&mut self, server_time_ms: i64, local_now_ms: i64) {
        if self.samples.is_empty() {
            self.best_offset_ms = server_time_ms - local_now_ms;
        }
    }

    #[must_use]
    pub fn offset_ms(&self) -> i64 {
        self.best_offset_ms
    }

    #[must_use]
    pub fn best_rtt_ms(&self) -> Option<u32> {
        self.best_rtt_ms
    }

    #[must_use]
    pub fn server_now_ms(&self, local_now_ms: i64) -> i64 {
        local_now_ms + self.best_offset_ms
    }

    /// Projects the authoritative playback position from `snapshot` at `local_now_ms`.
    #[must_use]
    pub fn project_position_sec(&self, snapshot: &RoomPlaybackSnapshot, local_now_ms: i64) -> f64 {
        let base = sanitize_room_position(snapshot.position_sec);
        if snapshot.paused {
            return base;
        }
        let server_now = self.server_now_ms(local_now_ms);
        let elapsed_sec = ((server_now - snapshot.anchor_server_ms).max(0) as f64) / 1000.0;
        let speed = sanitize_room_speed(snapshot.speed);
        (base + elapsed_sec * speed).max(0.0)
    }

    pub fn reset(&mut self) {
        self.samples.clear();
        self.best_offset_ms = 0;
        self.best_rtt_ms = None;
    }
}

// ---------------------------------------------------------------------------
// Pure Drift-Correction State Machine
// ---------------------------------------------------------------------------

/// Input snapshot evaluated by [`DriftController::evaluate`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DriftInput {
    pub local_pos_sec: f64,
    pub target_pos_sec: f64,
    pub room_speed: f64,
    pub room_paused: bool,
    pub local_buffering: bool,
    pub local_idle: bool,
    pub is_live: bool,
    pub media_matched: bool,
    pub force_hard_seek: bool,
    pub now_ms: i64,
}

/// Action recommended by [`DriftController::evaluate`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DriftDecision {
    Ignore {
        drift_sec: f64,
    },
    SetNudge {
        drift_sec: f64,
        effective_speed: f64,
        kind: SyncCorrectionKind,
    },
    ClearNudge {
        drift_sec: f64,
        effective_speed: f64,
    },
    HardSeek {
        drift_sec: f64,
        target_sec: f64,
        reset_speed: f64,
    },
}

/// Pure, hysteresis-stabilized drift-correction controller.
///
/// Policy:
/// - `|drift| < 0.35s`: ignore (`0.12s` release deadband when already nudging).
/// - `0.35s <= |drift| <= 1.50s`: gentle `±5%` speed nudge (min `400ms` change cadence).
/// - `|drift| > 1.50s` or `force_hard_seek`: immediate hard seek + `800ms` settle guard.
#[derive(Debug, Clone, Default)]
pub struct DriftController {
    active_nudge: SyncCorrectionKind,
    last_nudge_change_ms: Option<i64>,
    settle_until_ms: Option<i64>,
}

impl DriftController {
    #[must_use]
    pub fn active_correction(&self) -> SyncCorrectionKind {
        self.active_nudge
    }

    #[must_use]
    pub fn is_settling(&self, now_ms: i64) -> bool {
        self.settle_until_ms.is_some_and(|until| now_ms < until)
    }

    pub fn mark_seek_settle(&mut self, now_ms: i64) {
        self.settle_until_ms = Some(now_ms + POST_SEEK_SETTLE_MS);
    }

    pub fn reset(&mut self) {
        self.active_nudge = SyncCorrectionKind::None;
        self.last_nudge_change_ms = None;
        self.settle_until_ms = None;
    }

    pub fn evaluate(&mut self, input: DriftInput) -> DriftDecision {
        let base_speed = sanitize_room_speed(input.room_speed);

        if input.local_idle || input.is_live || !input.media_matched {
            if self.active_nudge != SyncCorrectionKind::None {
                self.active_nudge = SyncCorrectionKind::None;
                self.last_nudge_change_ms = Some(input.now_ms);
                return DriftDecision::ClearNudge {
                    drift_sec: 0.0,
                    effective_speed: base_speed,
                };
            }
            return DriftDecision::Ignore { drift_sec: 0.0 };
        }

        // Positive drift means local player is BEHIND the room target and should catch up.
        let drift_sec = input.target_pos_sec - input.local_pos_sec;
        if !drift_sec.is_finite() {
            return DriftDecision::Ignore { drift_sec: 0.0 };
        }

        if input.force_hard_seek {
            self.active_nudge = SyncCorrectionKind::None;
            self.last_nudge_change_ms = Some(input.now_ms);
            self.settle_until_ms = Some(input.now_ms + POST_SEEK_SETTLE_MS);
            return DriftDecision::HardSeek {
                drift_sec,
                target_sec: sanitize_room_position(input.target_pos_sec),
                reset_speed: base_speed,
            };
        }

        if input.room_paused {
            if self.active_nudge != SyncCorrectionKind::None {
                self.active_nudge = SyncCorrectionKind::None;
                self.last_nudge_change_ms = Some(input.now_ms);
                return DriftDecision::ClearNudge {
                    drift_sec,
                    effective_speed: base_speed,
                };
            }
            return DriftDecision::Ignore { drift_sec };
        }

        if input.local_buffering || self.is_settling(input.now_ms) {
            return DriftDecision::Ignore { drift_sec };
        }

        let abs_drift = drift_sec.abs();
        if abs_drift > DRIFT_HARD_SEEK_SEC {
            self.active_nudge = SyncCorrectionKind::None;
            self.last_nudge_change_ms = Some(input.now_ms);
            self.settle_until_ms = Some(input.now_ms + POST_SEEK_SETTLE_MS);
            return DriftDecision::HardSeek {
                drift_sec,
                target_sec: sanitize_room_position(input.target_pos_sec),
                reset_speed: base_speed,
            };
        }

        let can_change_nudge = self
            .last_nudge_change_ms
            .map(|prev| input.now_ms - prev >= NUDGE_MIN_CHANGE_INTERVAL_MS)
            .unwrap_or(true);

        match self.active_nudge {
            SyncCorrectionKind::None | SyncCorrectionKind::HardSeek => {
                if abs_drift >= DRIFT_IGNORE_SEC && can_change_nudge {
                    let (kind, mult) = if drift_sec > 0.0 {
                        (SyncCorrectionKind::NudgeUp, 1.0 + DRIFT_NUDGE_FACTOR)
                    } else {
                        (SyncCorrectionKind::NudgeDown, 1.0 - DRIFT_NUDGE_FACTOR)
                    };
                    self.active_nudge = kind;
                    self.last_nudge_change_ms = Some(input.now_ms);
                    DriftDecision::SetNudge {
                        drift_sec,
                        effective_speed: base_speed * mult,
                        kind,
                    }
                } else {
                    DriftDecision::Ignore { drift_sec }
                }
            }
            SyncCorrectionKind::NudgeUp => {
                if drift_sec <= DRIFT_RELEASE_DEADBAND_SEC && can_change_nudge {
                    self.active_nudge = SyncCorrectionKind::None;
                    self.last_nudge_change_ms = Some(input.now_ms);
                    DriftDecision::ClearNudge {
                        drift_sec,
                        effective_speed: base_speed,
                    }
                } else {
                    DriftDecision::Ignore { drift_sec }
                }
            }
            SyncCorrectionKind::NudgeDown => {
                if drift_sec >= -DRIFT_RELEASE_DEADBAND_SEC && can_change_nudge {
                    self.active_nudge = SyncCorrectionKind::None;
                    self.last_nudge_change_ms = Some(input.now_ms);
                    DriftDecision::ClearNudge {
                        drift_sec,
                        effective_speed: base_speed,
                    }
                } else {
                    DriftDecision::Ignore { drift_sec }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Pure Echo-Loop Suppression Guard
// ---------------------------------------------------------------------------

/// Secondary echo-suppression guard complementing `PlaybackCommandSource::Remote`.
#[derive(Debug, Clone, Default)]
pub struct EchoGuard {
    pause_expected: Option<(bool, i64)>,
    speed_expected: Option<(f64, i64)>,
    seek_expected: Option<(f64, i64)>,
    media_expected: Option<(String, i64)>,
}

impl EchoGuard {
    pub fn suppress_pause(&mut self, paused: bool, now_ms: i64) {
        self.pause_expected = Some((paused, now_ms + ECHO_PAUSE_WINDOW_MS));
    }

    pub fn should_suppress_pause(&mut self, observed: bool, now_ms: i64) -> bool {
        if let Some((expected, until)) = self.pause_expected {
            if now_ms <= until && expected == observed {
                self.pause_expected = None;
                return true;
            }
            if now_ms > until {
                self.pause_expected = None;
            }
        }
        false
    }

    pub fn suppress_speed(&mut self, speed: f64, now_ms: i64) {
        self.speed_expected = Some((speed, now_ms + ECHO_SPEED_WINDOW_MS));
    }

    pub fn should_suppress_speed(&mut self, observed: f64, now_ms: i64) -> bool {
        if let Some((expected, until)) = self.speed_expected {
            if now_ms <= until && (expected - observed).abs() <= 0.02 {
                self.speed_expected = None;
                return true;
            }
            if now_ms > until {
                self.speed_expected = None;
            }
        }
        false
    }

    pub fn suppress_seek(&mut self, target_sec: f64, now_ms: i64) {
        self.seek_expected = Some((target_sec, now_ms + ECHO_SEEK_WINDOW_MS));
    }

    pub fn should_suppress_seek(&mut self, observed_sec: f64, now_ms: i64) -> bool {
        if let Some((target, until)) = self.seek_expected {
            if now_ms <= until && (target - observed_sec).abs() <= 1.25 {
                self.seek_expected = None;
                return true;
            }
            if now_ms > until {
                self.seek_expected = None;
            }
        }
        false
    }

    pub fn suppress_media(&mut self, media_key: String, now_ms: i64) {
        self.media_expected = Some((media_key, now_ms + ECHO_MEDIA_WINDOW_MS));
    }

    pub fn should_suppress_media(&mut self, observed_key: &str, now_ms: i64) -> bool {
        if let Some((expected, until)) = self.media_expected.as_ref() {
            if now_ms <= *until && expected == observed_key {
                self.media_expected = None;
                return true;
            }
            if now_ms > *until {
                self.media_expected = None;
            }
        }
        false
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

// ---------------------------------------------------------------------------
// Pure Buffering Debounce & Reconnect Backoff
// ---------------------------------------------------------------------------

/// Debounces transient seek stalls before broadcasting `buffering: true` to the room.
#[derive(Debug, Clone, Default)]
pub struct BufferingDebounce {
    pending_since_ms: Option<i64>,
    reported_buffering: bool,
}

impl BufferingDebounce {
    /// Returns `Some(true|false)` only when a new buffering edge should be emitted to the relay.
    pub fn update(&mut self, is_buffering: bool, is_settling: bool, now_ms: i64) -> Option<bool> {
        if is_buffering {
            if self.reported_buffering || is_settling {
                return None;
            }
            let since = *self.pending_since_ms.get_or_insert(now_ms);
            if now_ms - since >= BUFFERING_DEBOUNCE_MS {
                self.reported_buffering = true;
                return Some(true);
            }
            None
        } else {
            self.pending_since_ms = None;
            if self.reported_buffering {
                self.reported_buffering = false;
                Some(false)
            } else {
                None
            }
        }
    }

    pub fn reset(&mut self) {
        self.pending_since_ms = None;
        self.reported_buffering = false;
    }
}

/// Exponential backoff schedule (`0.5s -> 1s -> 2s -> 4s -> 8s -> 10s`, max 10 tries).
#[derive(Debug, Clone, Default)]
pub struct ReconnectBackoff {
    attempt: u32,
}

impl ReconnectBackoff {
    pub fn next_delay(&mut self) -> Option<Duration> {
        if self.attempt >= MAX_RECONNECT_ATTEMPTS {
            return None;
        }
        let idx = (self.attempt as usize).min(RECONNECT_BACKOFF_MS.len() - 1);
        self.attempt += 1;
        Some(Duration::from_millis(RECONNECT_BACKOFF_MS[idx]))
    }

    #[must_use]
    pub fn attempts(&self) -> u32 {
        self.attempt
    }

    pub fn reset(&mut self) {
        self.attempt = 0;
    }
}

/// Returns `true` when two `LocalFile` descriptors represent the same movie/episode.
#[must_use]
pub fn local_files_match(a: &WatchTogetherMedia, b: &WatchTogetherMedia) -> bool {
    let (
        WatchTogetherMedia::LocalFile {
            file_name: name_a,
            duration_sec: dur_a,
            ..
        },
        WatchTogetherMedia::LocalFile {
            file_name: name_b,
            duration_sec: dur_b,
            ..
        },
    ) = (a, b)
    else {
        return false;
    };

    if name_a.trim().eq_ignore_ascii_case(name_b.trim()) {
        return true;
    }
    if let (Some(da), Some(db)) = (dur_a, dur_b) {
        if da.is_finite()
            && db.is_finite()
            && *da > 1.0
            && *db > 1.0
            && (da - db).abs() <= LOCAL_FILE_DURATION_MATCH_TOLERANCE_SEC
        {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Host Integration Adapter Trait
// ---------------------------------------------------------------------------

/// Result of attempting to open or match a room's shared media locally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaOpenOutcome {
    /// Local player already has the matching media active (no reload needed).
    AlreadyActive,
    /// Local player started opening the compatible canonical stream/media.
    Opened,
    /// Local player could not auto-open (e.g. local file or missing Stremio addon).
    Mismatch {
        message: String,
        suggested_file_name: Option<String>,
    },
}

/// Bridge implemented by `apps/desktop/src-tauri` in Phase 2b (and mocks in unit tests).
#[async_trait]
pub trait WatchTogetherHostAdapter: Send + Sync {
    async fn snapshot_playback(&self) -> PlaybackState;
    async fn current_media_identity(&self) -> Option<WatchTogetherMedia>;
    async fn apply_remote_paused(&self, paused: bool) -> Result<(), String>;
    async fn apply_remote_seek(&self, target_sec: f64) -> Result<(), String>;
    /// Applies a transient drift-nudge speed WITHOUT overwriting saved `modifiers.speed` or prefs.
    async fn apply_remote_effective_speed(&self, effective_speed: f64) -> Result<(), String>;
    /// Applies a room-wide base speed change (suppressing echo).
    async fn apply_remote_base_speed(&self, speed: f64) -> Result<(), String>;
    /// Restores normal local effective speed when leaving a room.
    async fn restore_local_effective_speed(&self) -> Result<(), String>;
    async fn open_remote_media(
        &self,
        media: &WatchTogetherMedia,
        start_time_sec: f64,
    ) -> Result<MediaOpenOutcome, String>;
    fn emit_state(&self, state: WatchTogetherStateDto);
    fn persist_settings(&self, display_name: Option<String>, custom_relay_url: Option<String>);
}

// ---------------------------------------------------------------------------
// Stateful Controller
// ---------------------------------------------------------------------------

struct ActiveSession {
    relay_url: String,
    share_relay_url: String,
    room_code: Option<String>,
    join_token: Option<String>,
    host_secret: Option<String>,
    peer_id: Option<String>,
    is_host: bool,
    using_builtin_relay: bool,
    lan_exposed: bool,
    control_mode: RoomControlMode,
    require_token: bool,
    last_snapshot: Option<RoomPlaybackSnapshot>,
    participants: Vec<RoomParticipant>,
    media_matched: bool,
    media_mismatch: Option<WatchTogetherMediaMismatchDto>,
    last_toast: Option<WatchTogetherToastDto>,
    client: Option<WatchTogetherClient>,
    relay_handle: Option<WatchTogetherRelayHandle>,
    drift: DriftController,
    clock: ClockOffsetEstimator,
    echo: EchoGuard,
    local_pause_dedup: Option<(bool, i64)>,
    buffering: BufferingDebounce,
    backoff: ReconnectBackoff,
    last_emit_ms: i64,
    last_emitted_drift_ms: i64,
    last_probe_nonce: u64,
    pending_probes: VecDeque<(u64, i64)>,
    status: WatchTogetherStatus,
    error: Option<String>,
    reconnect_attempt: u32,
}

impl ActiveSession {
    fn new(
        relay_url: String,
        share_relay_url: String,
        using_builtin_relay: bool,
        lan_exposed: bool,
        control_mode: RoomControlMode,
        require_token: bool,
    ) -> Self {
        Self {
            relay_url,
            share_relay_url,
            room_code: None,
            join_token: None,
            host_secret: None,
            peer_id: None,
            is_host: false,
            using_builtin_relay,
            lan_exposed,
            control_mode,
            require_token,
            last_snapshot: None,
            participants: Vec::new(),
            media_matched: true,
            media_mismatch: None,
            last_toast: None,
            client: None,
            relay_handle: None,
            drift: DriftController::default(),
            clock: ClockOffsetEstimator::default(),
            echo: EchoGuard::default(),
            local_pause_dedup: None,
            buffering: BufferingDebounce::default(),
            backoff: ReconnectBackoff::default(),
            last_emit_ms: 0,
            last_emitted_drift_ms: 0,
            last_probe_nonce: 0,
            pending_probes: VecDeque::new(),
            status: WatchTogetherStatus::Connecting,
            error: None,
            reconnect_attempt: 0,
        }
    }

    fn to_dto(&self, display_name: &str, custom_relay_url: Option<&str>) -> WatchTogetherStateDto {
        let invite_uri = self.room_code.as_deref().and_then(|code| {
            build_room_invite_uri(
                code,
                Some(&self.share_relay_url),
                self.join_token.as_deref(),
            )
            .ok()
        });
        let (buffering_peers, room_paused, user_paused, room_speed, room_pos, media) =
            match &self.last_snapshot {
                Some(snap) => (
                    snap.buffering_peers.clone(),
                    snap.paused,
                    snap.user_paused,
                    snap.speed,
                    self.clock.project_position_sec(snap, now_epoch_ms()),
                    snap.media.clone(),
                ),
                None => (Vec::new(), false, false, 1.0, 0.0, None),
            };
        WatchTogetherStateDto {
            status: self.status,
            display_room_code: self.room_code.as_deref().map(format_room_code_display),
            room_code: self.room_code.clone(),
            invite_uri,
            relay_url: Some(self.share_relay_url.clone()),
            peer_id: self.peer_id.clone(),
            is_host: self.is_host,
            using_builtin_relay: self.using_builtin_relay,
            lan_exposed: self.lan_exposed,
            detected_lan_ip: detect_lan_ipv4().map(|ip| ip.to_string()),
            display_name: display_name.to_string(),
            custom_relay_url: custom_relay_url.map(ToOwned::to_owned),
            control_mode: self.control_mode,
            require_token: self.require_token,
            join_token: self.join_token.clone(),
            participants: self.participants.clone(),
            buffering_peers,
            room_paused,
            user_paused,
            room_speed,
            room_position_sec: room_pos,
            drift_ms: self.last_emitted_drift_ms,
            sync_correction: self.drift.active_correction(),
            media,
            media_mismatch: self.media_mismatch.clone(),
            last_toast: self.last_toast.clone(),
            reconnect_attempt: self.reconnect_attempt,
            rtt_ms: self.clock.best_rtt_ms(),
            error: self.error.clone(),
        }
    }
}

struct ControllerSettings {
    display_name: String,
    custom_relay_url: Option<String>,
}

/// Thread-safe desktop Watch-Together controller owned by `AppState`.
pub struct WatchTogetherController {
    adapter: Arc<dyn WatchTogetherHostAdapter>,
    settings: Mutex<ControllerSettings>,
    session: Mutex<Option<ActiveSession>>,
    session_gen: AtomicU64,
    last_engine_buffering: AtomicBool,
    last_closed_error: std::sync::RwLock<Option<String>>,
    active_cache: std::sync::RwLock<(bool, bool, RoomControlMode)>, // (active, is_host, control_mode)
}

impl WatchTogetherController {
    #[must_use]
    pub fn new(
        adapter: Arc<dyn WatchTogetherHostAdapter>,
        initial_display_name: Option<String>,
        initial_custom_relay_url: Option<String>,
    ) -> Self {
        let display_name = initial_display_name
            .as_deref()
            .map(sanitize_display_name)
            .unwrap_or_else(|| "Guest".to_string());
        let custom_relay_url = initial_custom_relay_url
            .as_deref()
            .and_then(|u| validate_relay_url(u).ok());
        Self {
            adapter,
            settings: Mutex::new(ControllerSettings {
                display_name,
                custom_relay_url,
            }),
            session: Mutex::new(None),
            session_gen: AtomicU64::new(0),
            last_engine_buffering: AtomicBool::new(false),
            last_closed_error: std::sync::RwLock::new(None),
            active_cache: std::sync::RwLock::new((false, false, RoomControlMode::Anyone)),
        }
    }

    fn set_active_cache(&self, active: bool, is_host: bool, mode: RoomControlMode) {
        if let Ok(mut g) = self.active_cache.write() {
            *g = (active, is_host, mode);
        }
    }

    /// Lock-free check used by `SilenceSkipper` / `Hold-to-Boost` to avoid fighting drift nudges.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active_cache.read().map(|g| g.0).unwrap_or(false)
    }

    /// Lock-free check for `queue-profiles`: suppresses local queue auto-advance for non-host
    /// guests when `host_only` controls are enabled.
    #[must_use]
    pub fn suppress_active_room_auto_advance(&self) -> bool {
        self.active_cache
            .read()
            .map(|guard| {
                let (active, is_host, mode) = *guard;
                active && !is_host && mode == RoomControlMode::HostOnly
            })
            .unwrap_or(false)
    }

    /// Lock-free check returning `true` when the local user is a non-host guest in a `HostOnly` room.
    #[must_use]
    pub fn is_host_only_guest(&self) -> bool {
        self.suppress_active_room_auto_advance()
    }

    /// Emits a transient toast notifying the guest that host-only controls are active.
    pub async fn notify_host_only_blocked(&self) {
        let now = now_epoch_ms();
        let updated = {
            let mut sess = self.session.lock().await;
            if let Some(active) = sess.as_mut() {
                active.last_toast = Some(WatchTogetherToastDto {
                    id: format!("local_ho_{now}"),
                    kind: RoomNoticeKind::ControlModeChanged,
                    actor_name: "Room".to_string(),
                    message: "Host-only controls are active".to_string(),
                    position_sec: None,
                    timestamp_ms: now,
                });
                true
            } else {
                false
            }
        };
        if updated {
            self.emit_current_state().await;
        }
    }

    /// Returns `true` when the engine buffering flag flipped since the last observation.
    pub fn observe_buffering_edge(&self, buffering: bool) -> bool {
        self.last_engine_buffering.swap(buffering, Ordering::SeqCst) != buffering
    }

    /// Returns the latest frontend DTO snapshot.
    pub async fn state(&self) -> WatchTogetherStateDto {
        let (display_name, custom_relay_url) = {
            let s = self.settings.lock().await;
            (s.display_name.clone(), s.custom_relay_url.clone())
        };
        let sess = self.session.lock().await;
        match sess.as_ref() {
            Some(active) => active.to_dto(&display_name, custom_relay_url.as_deref()),
            None => WatchTogetherStateDto {
                display_name,
                custom_relay_url,
                error: self.last_closed_error.read().ok().and_then(|g| g.clone()),
                ..WatchTogetherStateDto::default()
            },
        }
    }

    async fn emit_current_state(&self) {
        let dto = self.state().await;
        self.adapter.emit_state(dto);
    }

    /// Updates persisted display name and optional external relay WebSocket URL.
    pub async fn update_settings(
        &self,
        display_name: Option<String>,
        custom_relay_url: Option<String>,
    ) -> Result<WatchTogetherStateDto, String> {
        let validated_relay = match custom_relay_url {
            Some(raw) if !raw.trim().is_empty() => Some(
                validate_relay_url(&raw).map_err(|e| format!("Invalid custom relay URL: {e}"))?,
            ),
            _ => None,
        };
        let (final_name, final_relay) = {
            let mut s = self.settings.lock().await;
            if let Some(name) = display_name {
                s.display_name = sanitize_display_name(&name);
            }
            s.custom_relay_url = validated_relay;
            (s.display_name.clone(), s.custom_relay_url.clone())
        };
        self.adapter.persist_settings(Some(final_name), final_relay);
        let dto = self.state().await;
        self.adapter.emit_state(dto.clone());
        Ok(dto)
    }

    /// Creates a new Watch-Together room (using the built-in relay unless a custom URL is set).
    pub async fn create_room(
        self: &Arc<Self>,
        options: CreateWatchTogetherRoomOptions,
    ) -> Result<WatchTogetherStateDto, String> {
        self.leave_room().await;
        let gen = self.session_gen.fetch_add(1, Ordering::SeqCst) + 1;

        let display_name = {
            let mut s = self.settings.lock().await;
            if let Some(name) = options.display_name.as_deref() {
                s.display_name = sanitize_display_name(name);
            }
            s.display_name.clone()
        };

        let explicit_relay = options
            .custom_relay_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(ToOwned::to_owned);
        let saved_relay = self.settings.lock().await.custom_relay_url.clone();
        let external_relay = explicit_relay.or(saved_relay);

        let (connect_url, share_url, using_builtin, lan_exposed, relay_handle) =
            if let Some(ext) = external_relay {
                let valid = validate_relay_url(&ext).map_err(|e| e.to_string())?;
                (valid.clone(), valid, false, false, None)
            } else {
                let bind_mode = if options.expose_lan {
                    RelayBindMode::Lan
                } else {
                    RelayBindMode::Loopback
                };
                let cfg = WatchTogetherRelayConfig {
                    port: options.relay_port.unwrap_or(WATCH_TOGETHER_DEFAULT_PORT),
                    bind_mode,
                    fallback_to_ephemeral: true,
                    ..WatchTogetherRelayConfig::default()
                };
                let handle = spawn_watch_together_relay(cfg)
                    .await
                    .map_err(|e| format!("Failed to start Watch-Together relay: {e}"))?;
                let local_url = handle.local_ws_url();
                let share = handle.shareable_ws_url(options.advertise_host.as_deref());
                (local_url, share, true, options.expose_lan, Some(handle))
            };

        let playback = self.adapter.snapshot_playback().await;
        let initial_media = self
            .adapter
            .current_media_identity()
            .await
            .filter(|m| validate_watch_together_media(m).is_ok());

        let handshake = WtClientMessage::CreateRoom {
            protocol_version: WATCH_TOGETHER_PROTOCOL_VERSION,
            display_name: display_name.clone(),
            control_mode: options.control_mode,
            require_token: options.require_token,
            initial_media,
            initial_position_sec: sanitize_room_position(playback.time_pos_sec),
            initial_paused: playback.paused,
            initial_speed: sanitize_room_speed(playback.modifiers.speed),
        };

        let (client, events_rx) = match WatchTogetherClient::connect(&connect_url, handshake).await
        {
            Ok(pair) => pair,
            Err(err) => {
                if let Some(handle) = relay_handle {
                    handle.stop().await;
                }
                return Err(format!("Failed to connect to relay: {err}"));
            }
        };

        {
            let mut active = ActiveSession::new(
                connect_url,
                share_url,
                using_builtin,
                lan_exposed,
                options.control_mode,
                options.require_token,
            );
            active.is_host = true;
            active.client = Some(client);
            active.relay_handle = relay_handle;
            *self.session.lock().await = Some(active);
        }
        self.set_active_cache(true, true, options.control_mode);
        self.emit_current_state().await;
        self.spawn_session_tasks(gen, events_rx);
        self.send_clock_probe(gen).await;

        Ok(self.state().await)
    }

    /// Joins an existing room from a `floatplay://room?...` invite URI or room code.
    pub async fn join_room(
        self: &Arc<Self>,
        options: JoinWatchTogetherRoomOptions,
    ) -> Result<WatchTogetherStateDto, String> {
        self.leave_room().await;
        let gen = self.session_gen.fetch_add(1, Ordering::SeqCst) + 1;

        let display_name = {
            let mut s = self.settings.lock().await;
            if let Some(name) = options.display_name.as_deref() {
                s.display_name = sanitize_display_name(name);
            }
            s.display_name.clone()
        };
        let saved_relay = self.settings.lock().await.custom_relay_url.clone();

        let (room_code, relay_url, token) = if options
            .invite_or_code
            .trim()
            .to_ascii_lowercase()
            .starts_with("floatplay://")
        {
            let invite = parse_room_invite_uri(&options.invite_or_code)
                .map_err(|e| format!("Invalid room invite link: {e}"))?;
            let relay = options
                .relay_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or(invite.relay_url)
                .or(saved_relay)
                .ok_or_else(|| {
                    "Invite link is missing a relay URL; configure a relay URL first.".to_string()
                })?;
            let tok = options
                .token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or(invite.token);
            (invite.room_code, relay, tok)
        } else {
            if !is_valid_room_code(&options.invite_or_code) {
                return Err("Enter a valid room code or floatplay://room invite link.".to_string());
            }
            let code = normalize_room_code(&options.invite_or_code);
            let relay = options
                .relay_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or(saved_relay)
                .ok_or_else(|| {
                    "Enter a relay WebSocket URL (or paste the full floatplay://room invite link)."
                        .to_string()
                })?;
            let tok = options
                .token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            (code, relay, tok)
        };

        let valid_relay = validate_relay_url(&relay_url).map_err(|e| e.to_string())?;
        let handshake = WtClientMessage::JoinRoom {
            protocol_version: WATCH_TOGETHER_PROTOCOL_VERSION,
            room_code: room_code.clone(),
            token: token.clone(),
            host_secret: None,
            display_name,
            resume_peer_id: None,
        };

        let (client, events_rx) = WatchTogetherClient::connect(&valid_relay, handshake)
            .await
            .map_err(|e| format!("Failed to join room relay: {e}"))?;

        {
            let mut active = ActiveSession::new(
                valid_relay.clone(),
                valid_relay,
                false,
                false,
                RoomControlMode::Anyone,
                token.is_some(),
            );
            active.room_code = Some(room_code);
            active.join_token = token;
            active.client = Some(client);
            *self.session.lock().await = Some(active);
        }
        self.set_active_cache(true, false, RoomControlMode::Anyone);
        self.emit_current_state().await;
        self.spawn_session_tasks(gen, events_rx);
        self.send_clock_probe(gen).await;

        Ok(self.state().await)
    }

    /// Cleanly leaves the active room, stops any built-in relay, and restores local speed.
    pub async fn leave_room(&self) -> WatchTogetherStateDto {
        self.leave_room_with_error(None).await
    }

    async fn leave_room_with_error(&self, closed_error: Option<String>) -> WatchTogetherStateDto {
        self.session_gen.fetch_add(1, Ordering::SeqCst);
        let removed = self.session.lock().await.take();
        self.set_active_cache(false, false, RoomControlMode::Anyone);
        self.last_engine_buffering.store(false, Ordering::SeqCst);
        if let Ok(mut err_guard) = self.last_closed_error.write() {
            *err_guard = closed_error;
        }

        if let Some(mut sess) = removed {
            if let Some(client) = sess.client.take() {
                client.close().await;
            }
            if let Some(relay) = sess.relay_handle.take() {
                relay.stop().await;
            }
            let _ = self.adapter.restore_local_effective_speed().await;
        }

        let dto = self.state().await;
        self.adapter.emit_state(dto.clone());
        dto
    }

    /// Synchronously tears down session state and stops any built-in relay without requiring
    /// the caller to execute on a Tokio worker thread (e.g. Tauri UI shutdown hooks).
    pub fn shutdown_sync(&self) {
        self.session_gen.fetch_add(1, Ordering::SeqCst);
        self.set_active_cache(false, false, RoomControlMode::Anyone);
        self.last_engine_buffering.store(false, Ordering::SeqCst);
        if let Ok(mut err_guard) = self.last_closed_error.write() {
            *err_guard = None;
        }
        let removed = self.session.try_lock().ok().and_then(|mut g| g.take());
        if let Some(mut sess) = removed {
            if let Some(relay) = sess.relay_handle.take() {
                // Dropping `WatchTogetherRelayHandle` invokes `relay.shutdown()` synchronously.
                drop(relay);
            }
            if let Some(client) = sess.client.take() {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        client.close().await;
                    });
                } else {
                    tauri::async_runtime::spawn(async move {
                        client.close().await;
                    });
                }
            }
        }
    }

    /// Changes room control permissions (`anyone` vs `host_only`); relay enforces host role.
    pub async fn set_control_mode(
        &self,
        mode: RoomControlMode,
    ) -> Result<WatchTogetherStateDto, String> {
        let client = {
            let sess = self.session.lock().await;
            let active = sess
                .as_ref()
                .ok_or_else(|| "Not connected to a Watch-Together room.".to_string())?;
            if !active.is_host {
                return Err("Only the host can change control permissions.".to_string());
            }
            active
                .client
                .clone()
                .ok_or_else(|| "Watch-Together socket is reconnecting.".to_string())?
        };
        client
            .send(WtClientMessage::SetControlMode { control_mode: mode })
            .await
            .map_err(|e| e.to_string())?;
        Ok(self.state().await)
    }

    /// Forces an immediate resynchronization against the latest authoritative room snapshot.
    pub async fn force_resync(&self) -> Result<(), String> {
        let (snap, server_pos) = {
            let mut sess = self.session.lock().await;
            let active = sess
                .as_mut()
                .ok_or_else(|| "Not connected to a Watch-Together room.".to_string())?;
            let snap = active
                .last_snapshot
                .clone()
                .ok_or_else(|| "No room snapshot received yet.".to_string())?;
            active.drift.reset();
            let target = active.clock.project_position_sec(&snap, now_epoch_ms());
            (snap, target)
        };
        self.apply_snapshot_to_local(snap, server_pos, StateSyncReason::Snapshot)
            .await;
        self.emit_current_state().await;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Local-Intent Hooks (Wired from player.rs / commands.rs in Phase 2b)
    // -----------------------------------------------------------------------

    /// Call only when the local user explicitly paused or resumed (`PlaybackCommandSource::Local`).
    pub async fn on_local_pause_changed(&self, paused: bool, position_sec: f64) {
        let now = now_epoch_ms();
        let client = {
            let mut sess = self.session.lock().await;
            let Some(active) = sess.as_mut() else {
                return;
            };
            if active.status != WatchTogetherStatus::Connected {
                return;
            }
            if active.echo.should_suppress_pause(paused, now) {
                return;
            }
            if active.control_mode == RoomControlMode::HostOnly && !active.is_host {
                active.last_toast = Some(WatchTogetherToastDto {
                    id: format!("local_ho_{now}"),
                    kind: RoomNoticeKind::ControlModeChanged,
                    actor_name: "Room".to_string(),
                    message: "Host-only controls are active".to_string(),
                    position_sec: None,
                    timestamp_ms: now,
                });
                None
            } else {
                active.local_pause_dedup = Some((paused, now + ECHO_PAUSE_WINDOW_MS));
                active.client.clone()
            }
        };
        if let Some(c) = client {
            let action = if paused {
                RoomControlAction::Pause {
                    position_sec: sanitize_room_position(position_sec),
                }
            } else {
                RoomControlAction::Play {
                    position_sec: sanitize_room_position(position_sec),
                }
            };
            let _ = c.send(WtClientMessage::Control { action }).await;
        } else {
            self.emit_current_state().await;
        }
    }

    /// Call from `EngineEvent::Paused`: ignores echoes from remote room updates and
    /// duplicates of explicit local commands already forwarded via [`Self::on_local_pause_changed`].
    pub async fn on_engine_pause_changed(&self, paused: bool, position_sec: f64) {
        let now = now_epoch_ms();
        let should_forward = {
            let mut sess = self.session.lock().await;
            let Some(active) = sess.as_mut() else {
                return;
            };
            if active.status != WatchTogetherStatus::Connected {
                return;
            }
            if active.echo.should_suppress_pause(paused, now) {
                return;
            }
            if let Some((expected, until)) = active.local_pause_dedup {
                if now <= until && expected == paused {
                    active.local_pause_dedup = None;
                    return;
                }
                if now > until || expected != paused {
                    active.local_pause_dedup = None;
                }
            }
            true
        };
        if should_forward {
            self.on_local_pause_changed(paused, position_sec).await;
        }
    }

    /// Call only when the local user explicitly seeked (`PlaybackCommandSource::Local`).
    pub async fn on_local_seek(&self, target_sec: f64, paused: bool) {
        let now = now_epoch_ms();
        let client = {
            let mut sess = self.session.lock().await;
            let Some(active) = sess.as_mut() else {
                return;
            };
            if active.status != WatchTogetherStatus::Connected {
                return;
            }
            if active.echo.should_suppress_seek(target_sec, now) {
                return;
            }
            if active.control_mode == RoomControlMode::HostOnly && !active.is_host {
                active.last_toast = Some(WatchTogetherToastDto {
                    id: format!("local_ho_{now}"),
                    kind: RoomNoticeKind::ControlModeChanged,
                    actor_name: "Room".to_string(),
                    message: "Host-only controls are active".to_string(),
                    position_sec: None,
                    timestamp_ms: now,
                });
                None
            } else {
                active.drift.mark_seek_settle(now);
                active.client.clone()
            }
        };
        if let Some(c) = client {
            let _ = c
                .send(WtClientMessage::Control {
                    action: RoomControlAction::Seek {
                        position_sec: sanitize_room_position(target_sec),
                        paused: Some(paused),
                    },
                })
                .await;
        } else {
            self.emit_current_state().await;
        }
    }

    /// Call only when the local user explicitly changed base speed (`PlaybackCommandSource::Local`).
    pub async fn on_local_speed_changed(&self, speed: f64, position_sec: f64) {
        let now = now_epoch_ms();
        let client = {
            let mut sess = self.session.lock().await;
            let Some(active) = sess.as_mut() else {
                return;
            };
            if active.status != WatchTogetherStatus::Connected {
                return;
            }
            if active.echo.should_suppress_speed(speed, now) {
                return;
            }
            if active.control_mode == RoomControlMode::HostOnly && !active.is_host {
                return;
            }
            active.client.clone()
        };
        if let Some(c) = client {
            let _ = c
                .send(WtClientMessage::Control {
                    action: RoomControlAction::SetSpeed {
                        speed: sanitize_room_speed(speed),
                        position_sec: sanitize_room_position(position_sec),
                    },
                })
                .await;
        }
    }

    /// Call when local playback loads new media (`PlaybackCommandSource::Local`).
    /// Auto-matches local files when the room is waiting for the same basename/duration.
    pub async fn on_local_media_opened(
        &self,
        media: WatchTogetherMedia,
        position_sec: f64,
        paused: bool,
    ) {
        if validate_watch_together_media(&media).is_err() {
            return;
        }
        let now = now_epoch_ms();
        #[allow(clippy::large_enum_variant)]
        enum Action {
            None,
            NotifyMatched {
                client: WatchTogetherClient,
                snap: RoomPlaybackSnapshot,
                target_sec: f64,
            },
            BroadcastChange {
                client: WatchTogetherClient,
            },
        }
        let action = {
            let mut sess = self.session.lock().await;
            let Some(active) = sess.as_mut() else {
                return;
            };
            if active.status != WatchTogetherStatus::Connected {
                return;
            }
            let key = media.identity_key();
            if active.echo.should_suppress_media(&key, now) {
                return;
            }
            let mut matched_action: Option<Action> = None;
            // If the room is expecting a matching local file and this opens it, sync instead of replacing!
            if let Some(ref snap) = active.last_snapshot {
                if let Some(ref room_media) = snap.media {
                    if !active.media_matched && local_files_match(room_media, &media) {
                        active.media_matched = true;
                        active.media_mismatch = None;
                        let target_sec = active.clock.project_position_sec(snap, now);
                        if let Some(c) = active.client.clone() {
                            matched_action = Some(Action::NotifyMatched {
                                client: c,
                                snap: snap.clone(),
                                target_sec,
                            });
                        }
                    }
                }
            }
            if let Some(act) = matched_action {
                act
            } else if active.control_mode == RoomControlMode::HostOnly && !active.is_host {
                Action::None
            } else if let Some(c) = active.client.clone() {
                active.media_matched = true;
                active.media_mismatch = None;
                Action::BroadcastChange { client: c }
            } else {
                Action::None
            }
        };

        match action {
            Action::None => {}
            Action::NotifyMatched {
                client,
                snap,
                target_sec,
            } => {
                self.finish_local_file_match(client, media, snap, target_sec)
                    .await;
            }
            Action::BroadcastChange { client } => {
                let _ = client
                    .send(WtClientMessage::Control {
                        action: RoomControlAction::ChangeMedia {
                            media,
                            position_sec: sanitize_room_position(position_sec),
                            paused,
                        },
                    })
                    .await;
            }
        }
    }

    async fn finish_local_file_match(
        &self,
        client: WatchTogetherClient,
        media: WatchTogetherMedia,
        snap: RoomPlaybackSnapshot,
        target_sec: f64,
    ) {
        let _ = client
            .send(WtClientMessage::MediaReady {
                ready: true,
                matched_media: Some(media),
            })
            .await;
        self.apply_snapshot_to_local(snap, target_sec, StateSyncReason::Seek)
            .await;
        self.emit_current_state().await;
    }

    /// Call on local buffering flag changes; debounced by `400ms` and ignored during seek settles.
    pub async fn on_local_buffering_changed(&self, buffering: bool, position_sec: f64) {
        let now = now_epoch_ms();
        let edge = {
            let mut sess = self.session.lock().await;
            let Some(active) = sess.as_mut() else {
                return;
            };
            if active.status != WatchTogetherStatus::Connected {
                return;
            }
            let settling = active.drift.is_settling(now);
            active
                .buffering
                .update(buffering, settling, now)
                .and_then(|flag| active.client.clone().map(|c| (c, flag)))
        };
        if let Some((client, flag)) = edge {
            let _ = client
                .send(WtClientMessage::Buffering {
                    buffering: flag,
                    position_sec: sanitize_room_position(position_sec),
                })
                .await;
        }
    }

    /// Stops any active session cleanly during application shutdown.
    pub async fn shutdown(&self) {
        let _ = self.leave_room().await;
    }

    // -----------------------------------------------------------------------
    // Background Event, Drift Tick, Heartbeat & Reconnect Loops
    // -----------------------------------------------------------------------

    fn spawn_session_tasks(
        self: &Arc<Self>,
        gen: u64,
        mut events_rx: mpsc::Receiver<WatchTogetherClientEvent>,
    ) {
        // 1. Inbound WebSocket reader + reconnect loop.
        let this = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                while let Some(ev) = events_rx.recv().await {
                    if this.session_gen.load(Ordering::SeqCst) != gen {
                        return;
                    }
                    match ev {
                        WatchTogetherClientEvent::Message(msg) => {
                            this.handle_server_message(gen, msg).await;
                        }
                        WatchTogetherClientEvent::Disconnected(reason) => {
                            debug!(reason, "Watch-Together socket disconnected");
                            break;
                        }
                    }
                }
                if this.session_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                match this.try_reconnect(gen).await {
                    Some(new_rx) => {
                        events_rx = new_rx;
                    }
                    None => return,
                }
            }
        });

        // 2. Periodic drift evaluation + heartbeat + NTP clock probe loop.
        let ticker = Arc::clone(self);
        tokio::spawn(async move {
            let mut tick_iv = tokio::time::interval(SYNC_TICK_INTERVAL);
            tick_iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut last_heartbeat = Instant::now();
            let mut last_probe = Instant::now();
            loop {
                tick_iv.tick().await;
                if ticker.session_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                ticker.run_sync_tick(gen).await;
                if last_heartbeat.elapsed() >= HEARTBEAT_INTERVAL {
                    last_heartbeat = Instant::now();
                    ticker.send_heartbeat(gen).await;
                }
                if last_probe.elapsed() >= CLOCK_PROBE_INTERVAL {
                    last_probe = Instant::now();
                    ticker.send_clock_probe(gen).await;
                }
            }
        });
    }

    async fn try_reconnect(&self, gen: u64) -> Option<mpsc::Receiver<WatchTogetherClientEvent>> {
        loop {
            if self.session_gen.load(Ordering::SeqCst) != gen {
                return None;
            }
            let (delay, relay_url, room_code, token, host_secret, resume_peer_id, display_name) = {
                let (display_name, custom_relay_url) = {
                    let s = self.settings.lock().await;
                    (s.display_name.clone(), s.custom_relay_url.clone())
                };
                let mut sess = self.session.lock().await;
                let active = sess.as_mut()?;
                let Some(delay) = active.backoff.next_delay() else {
                    active.status = WatchTogetherStatus::Error;
                    active.error = Some("Lost connection to Watch-Together relay.".to_string());
                    active.client = None;
                    let dto = active.to_dto(&display_name, custom_relay_url.as_deref());
                    drop(sess);
                    self.adapter.emit_state(dto);
                    return None;
                };
                let code = active.room_code.clone()?;
                active.status = WatchTogetherStatus::Reconnecting;
                active.reconnect_attempt = active.backoff.attempts();
                active.client = None;
                (
                    delay,
                    active.relay_url.clone(),
                    code,
                    active.join_token.clone(),
                    active.host_secret.clone(),
                    active.peer_id.clone(),
                    display_name,
                )
            };
            self.emit_current_state().await;

            tokio::time::sleep(delay).await;
            if self.session_gen.load(Ordering::SeqCst) != gen {
                return None;
            }

            let handshake = WtClientMessage::JoinRoom {
                protocol_version: WATCH_TOGETHER_PROTOCOL_VERSION,
                room_code,
                token,
                host_secret,
                display_name,
                resume_peer_id,
            };
            match WatchTogetherClient::connect(&relay_url, handshake).await {
                Ok((new_client, new_rx)) => {
                    let mut sess = self.session.lock().await;
                    if self.session_gen.load(Ordering::SeqCst) != gen {
                        drop(sess);
                        new_client.close().await;
                        return None;
                    }
                    if let Some(active) = sess.as_mut() {
                        active.client = Some(new_client);
                        active.backoff.reset();
                        active.reconnect_attempt = 0;
                        active.error = None;
                        drop(sess);
                        self.send_clock_probe(gen).await;
                        return Some(new_rx);
                    }
                    return None;
                }
                Err(err) => {
                    warn!(error = %err, "Watch-Together reconnect attempt failed");
                }
            }
        }
    }

    async fn send_clock_probe(&self, gen: u64) {
        let now = now_epoch_ms();
        let send = {
            let mut sess = self.session.lock().await;
            if self.session_gen.load(Ordering::SeqCst) != gen {
                return;
            }
            let Some(active) = sess.as_mut() else {
                return;
            };
            let Some(client) = active.client.clone() else {
                return;
            };
            active.last_probe_nonce = active.last_probe_nonce.wrapping_add(1);
            let nonce = active.last_probe_nonce;
            while active.pending_probes.len() >= 16 {
                active.pending_probes.pop_front();
            }
            active.pending_probes.push_back((nonce, now));
            (client, nonce)
        };
        let _ = send
            .0
            .send(WtClientMessage::Ping {
                nonce: send.1,
                client_time_ms: now,
            })
            .await;
    }

    async fn send_heartbeat(&self, gen: u64) {
        let pb = self.adapter.snapshot_playback().await;
        let send = {
            let sess = self.session.lock().await;
            if self.session_gen.load(Ordering::SeqCst) != gen {
                return;
            }
            let Some(active) = sess.as_ref() else {
                return;
            };
            if active.status != WatchTogetherStatus::Connected {
                return;
            }
            active
                .client
                .clone()
                .map(|c| (c, active.clock.best_rtt_ms()))
        };
        if let Some((client, rtt_ms)) = send {
            let _ = client
                .send(WtClientMessage::Heartbeat {
                    client_time_ms: now_epoch_ms(),
                    position_sec: sanitize_room_position(pb.time_pos_sec),
                    paused: pb.paused,
                    speed: sanitize_room_speed(pb.modifiers.speed),
                    buffering: pb.buffering,
                    rtt_ms,
                })
                .await;
        }
    }

    async fn run_sync_tick(&self, gen: u64) {
        let pb = self.adapter.snapshot_playback().await;
        self.on_local_buffering_changed(pb.buffering, pb.time_pos_sec)
            .await;
        let now = now_epoch_ms();
        let (decision, should_emit) = {
            let mut sess = self.session.lock().await;
            if self.session_gen.load(Ordering::SeqCst) != gen {
                return;
            }
            let Some(active) = sess.as_mut() else {
                return;
            };
            if active.status != WatchTogetherStatus::Connected {
                return;
            }
            let Some(ref snap) = active.last_snapshot else {
                return;
            };
            let is_live =
                pb.is_live || snap.media.as_ref().is_some_and(WatchTogetherMedia::is_live);
            let target = active.clock.project_position_sec(snap, now);
            let decision = active.drift.evaluate(DriftInput {
                local_pos_sec: pb.time_pos_sec,
                target_pos_sec: target,
                room_speed: snap.speed,
                room_paused: snap.paused,
                local_buffering: pb.buffering,
                local_idle: pb.idle,
                is_live,
                media_matched: active.media_matched,
                force_hard_seek: false,
                now_ms: now,
            });
            let drift_ms = match decision {
                DriftDecision::Ignore { drift_sec }
                | DriftDecision::SetNudge { drift_sec, .. }
                | DriftDecision::ClearNudge { drift_sec, .. }
                | DriftDecision::HardSeek { drift_sec, .. } => (drift_sec * 1000.0).round() as i64,
            };
            let changed = !matches!(decision, DriftDecision::Ignore { .. });
            let periodic_drift = (drift_ms - active.last_emitted_drift_ms).abs() >= 25
                && now - active.last_emit_ms >= 1_000;
            if changed || periodic_drift {
                active.last_emitted_drift_ms = drift_ms;
                active.last_emit_ms = now;
            }
            if matches!(decision, DriftDecision::HardSeek { .. }) {
                if let DriftDecision::HardSeek { target_sec, .. } = decision {
                    active.echo.suppress_seek(target_sec, now);
                }
            }
            (decision, changed || periodic_drift)
        };

        match decision {
            DriftDecision::Ignore { .. } => {}
            DriftDecision::SetNudge {
                effective_speed, ..
            }
            | DriftDecision::ClearNudge {
                effective_speed, ..
            } => {
                let _ = self
                    .adapter
                    .apply_remote_effective_speed(effective_speed)
                    .await;
            }
            DriftDecision::HardSeek {
                target_sec,
                reset_speed,
                ..
            } => {
                let _ = self.adapter.apply_remote_seek(target_sec).await;
                let _ = self.adapter.apply_remote_effective_speed(reset_speed).await;
            }
        }

        if should_emit {
            self.emit_current_state().await;
        }
    }

    async fn handle_server_message(&self, gen: u64, msg: WtServerMessage) {
        let now = now_epoch_ms();
        match msg {
            WtServerMessage::RoomCreated {
                room_code,
                join_token,
                host_secret,
                peer_id,
                control_mode,
                server_time_ms,
                state,
                participants,
                ..
            } => {
                {
                    let mut sess = self.session.lock().await;
                    if self.session_gen.load(Ordering::SeqCst) != gen {
                        return;
                    }
                    let Some(active) = sess.as_mut() else {
                        return;
                    };
                    active.room_code = Some(room_code.clone());
                    active.join_token = join_token;
                    active.host_secret = Some(host_secret);
                    active.peer_id = Some(peer_id);
                    active.is_host = true;
                    active.control_mode = control_mode;
                    active.status = WatchTogetherStatus::Connected;
                    active.error = None;
                    active.participants = participants;
                    active.last_snapshot = Some(state);
                    active.clock.seed_if_empty(server_time_ms, now);
                }
                self.set_active_cache(true, true, control_mode);
                info!(room_code, "Watch-Together room created");
                self.emit_current_state().await;
            }
            WtServerMessage::RoomJoined {
                room_code,
                peer_id,
                is_host,
                control_mode,
                server_time_ms,
                state,
                participants,
                ..
            } => {
                let target_sec = {
                    let mut sess = self.session.lock().await;
                    if self.session_gen.load(Ordering::SeqCst) != gen {
                        return;
                    }
                    let Some(active) = sess.as_mut() else {
                        return;
                    };
                    active.room_code = Some(room_code.clone());
                    active.peer_id = Some(peer_id);
                    active.is_host = is_host;
                    active.control_mode = control_mode;
                    active.status = WatchTogetherStatus::Connected;
                    active.reconnect_attempt = 0;
                    active.error = None;
                    active.participants = participants;
                    active.clock.seed_if_empty(server_time_ms, now);
                    active.last_snapshot = Some(state.clone());
                    active.clock.project_position_sec(&state, now)
                };
                self.set_active_cache(true, is_host, control_mode);
                info!(room_code, is_host, "Joined Watch-Together room");
                self.apply_snapshot_to_local(state, target_sec, StateSyncReason::Snapshot)
                    .await;
                self.emit_current_state().await;
            }
            WtServerMessage::StateSync {
                server_time_ms,
                control_mode,
                state,
                reason,
            } => {
                let (should_apply, target_sec, is_host) = {
                    let mut sess = self.session.lock().await;
                    if self.session_gen.load(Ordering::SeqCst) != gen {
                        return;
                    }
                    let Some(active) = sess.as_mut() else {
                        return;
                    };
                    active.control_mode = control_mode;
                    active.clock.seed_if_empty(server_time_ms, now);
                    let is_self_update = active
                        .peer_id
                        .as_deref()
                        .is_some_and(|id| state.updated_by_peer_id.as_deref() == Some(id));
                    active.last_snapshot = Some(state.clone());
                    let target = active.clock.project_position_sec(&state, now);
                    let apply = !matches!(reason, StateSyncReason::ControlModeChanged)
                        && (!is_self_update
                            || matches!(
                                reason,
                                StateSyncReason::BufferPause | StateSyncReason::BufferResume
                            ));
                    (apply, target, active.is_host)
                };
                self.set_active_cache(true, is_host, control_mode);
                if should_apply {
                    self.apply_snapshot_to_local(state, target_sec, reason)
                        .await;
                }
                self.emit_current_state().await;
            }
            WtServerMessage::ParticipantsChanged { participants } => {
                let (is_host, control_mode) = {
                    let mut sess = self.session.lock().await;
                    if self.session_gen.load(Ordering::SeqCst) != gen {
                        return;
                    }
                    let Some(active) = sess.as_mut() else {
                        return;
                    };
                    if let Some(ref my_id) = active.peer_id {
                        if let Some(me) = participants.iter().find(|p| &p.peer_id == my_id) {
                            active.is_host = me.is_host;
                        }
                    }
                    active.participants = participants;
                    (active.is_host, active.control_mode)
                };
                self.set_active_cache(true, is_host, control_mode);
                self.emit_current_state().await;
            }
            WtServerMessage::ActionNotice { notice } => {
                {
                    let mut sess = self.session.lock().await;
                    if self.session_gen.load(Ordering::SeqCst) != gen {
                        return;
                    }
                    if let Some(active) = sess.as_mut() {
                        active.last_toast = Some(notice.into());
                    }
                }
                self.emit_current_state().await;
            }
            WtServerMessage::Pong {
                nonce,
                client_time_ms: _,
                server_time_ms,
            } => {
                let mut sess = self.session.lock().await;
                if self.session_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                if let Some(active) = sess.as_mut() {
                    if let Some(idx) = active.pending_probes.iter().position(|(n, _)| *n == nonce) {
                        if let Some((_, t0)) = active.pending_probes.remove(idx) {
                            active.clock.record_probe(t0, server_time_ms, now);
                        }
                    }
                }
            }
            WtServerMessage::Error { code, message } => {
                let is_fatal_handshake = matches!(
                    code.as_str(),
                    "INVALID_ROOM_OR_TOKEN" | "PROTOCOL_MISMATCH" | "ROOM_FULL" | "RATE_LIMITED"
                );
                {
                    let mut sess = self.session.lock().await;
                    if self.session_gen.load(Ordering::SeqCst) != gen {
                        return;
                    }
                    if let Some(active) = sess.as_mut() {
                        active.error = Some(message.clone());
                        if is_fatal_handshake {
                            active.status = WatchTogetherStatus::Error;
                        } else {
                            active.last_toast = Some(WatchTogetherToastDto {
                                id: format!("err_{now}"),
                                kind: RoomNoticeKind::ControlModeChanged,
                                actor_name: "Room".to_string(),
                                message,
                                position_sec: None,
                                timestamp_ms: now,
                            });
                        }
                    }
                }
                if is_fatal_handshake {
                    self.session_gen.fetch_add(1, Ordering::SeqCst);
                    self.set_active_cache(false, false, RoomControlMode::Anyone);
                }
                self.emit_current_state().await;
            }
            WtServerMessage::RoomClosed { reason } => {
                if self.session_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                let _ = self.leave_room_with_error(Some(reason)).await;
            }
        }
    }

    async fn apply_snapshot_to_local(
        &self,
        snap: RoomPlaybackSnapshot,
        target_sec: f64,
        reason: StateSyncReason,
    ) {
        let now = now_epoch_ms();
        let is_live = snap.media.as_ref().is_some_and(WatchTogetherMedia::is_live);

        // 1. Handle media sync when joining or when someone changes media.
        if matches!(
            reason,
            StateSyncReason::Snapshot | StateSyncReason::MediaChange
        ) {
            if let Some(ref media) = snap.media {
                let current_local = self.adapter.current_media_identity().await;
                let already_same = current_local
                    .as_ref()
                    .map(|cur| match (cur, media) {
                        (
                            WatchTogetherMedia::LocalFile { .. },
                            WatchTogetherMedia::LocalFile { .. },
                        ) => local_files_match(cur, media),
                        _ => cur.identity_key() == media.identity_key(),
                    })
                    .unwrap_or(false);

                let (outcome, client_opt) = if already_same {
                    (
                        MediaOpenOutcome::AlreadyActive,
                        self.session
                            .lock()
                            .await
                            .as_ref()
                            .and_then(|s| s.client.clone()),
                    )
                } else {
                    {
                        let mut sess = self.session.lock().await;
                        if let Some(active) = sess.as_mut() {
                            active.echo.suppress_media(media.identity_key(), now);
                        }
                    }
                    let outcome = match self.adapter.open_remote_media(media, target_sec).await {
                        Ok(o) => o,
                        Err(err) => MediaOpenOutcome::Mismatch {
                            message: format!("Could not open {}: {err}", media.display_label()),
                            suggested_file_name: match media {
                                WatchTogetherMedia::LocalFile { file_name, .. } => {
                                    Some(file_name.clone())
                                }
                                _ => None,
                            },
                        },
                    };
                    if matches!(outcome, MediaOpenOutcome::Opened) {
                        // Refresh suppression window AFTER slow extractions (e.g. yt-dlp > 3s) complete.
                        let mut sess = self.session.lock().await;
                        if let Some(active) = sess.as_mut() {
                            active
                                .echo
                                .suppress_media(media.identity_key(), now_epoch_ms());
                        }
                    }
                    let c = self
                        .session
                        .lock()
                        .await
                        .as_ref()
                        .and_then(|s| s.client.clone());
                    (outcome, c)
                };

                let (matched, mismatch) = match outcome {
                    MediaOpenOutcome::AlreadyActive | MediaOpenOutcome::Opened => (true, None),
                    MediaOpenOutcome::Mismatch {
                        message,
                        suggested_file_name,
                    } => (
                        false,
                        Some(WatchTogetherMediaMismatchDto {
                            expected_label: media.display_label(),
                            message,
                            suggested_file_name,
                            media: media.clone(),
                        }),
                    ),
                };

                {
                    let mut sess = self.session.lock().await;
                    if let Some(active) = sess.as_mut() {
                        active.media_matched = matched;
                        active.media_mismatch = mismatch;
                    }
                }
                if let Some(client) = client_opt {
                    let _ = client
                        .send(WtClientMessage::MediaReady {
                            ready: matched,
                            matched_media: matched.then(|| media.clone()),
                        })
                        .await;
                }
                if !matched {
                    return;
                }
            }
        }

        // 2. Apply pause/play state with echo suppression.
        {
            let mut sess = self.session.lock().await;
            if let Some(active) = sess.as_mut() {
                active.echo.suppress_pause(snap.paused, now);
                if matches!(reason, StateSyncReason::Speed | StateSyncReason::Snapshot) {
                    active.echo.suppress_speed(snap.speed, now);
                }
                if !is_live
                    && matches!(
                        reason,
                        StateSyncReason::Seek
                            | StateSyncReason::Snapshot
                            | StateSyncReason::Play
                            | StateSyncReason::Pause
                            | StateSyncReason::BufferPause
                            | StateSyncReason::BufferResume
                            | StateSyncReason::MediaChange
                    )
                {
                    active.echo.suppress_seek(target_sec, now);
                    active.drift.reset();
                    active.drift.mark_seek_settle(now);
                }
            }
        }

        let _ = self.adapter.apply_remote_paused(snap.paused).await;
        if matches!(reason, StateSyncReason::Speed | StateSyncReason::Snapshot) {
            let _ = self.adapter.apply_remote_base_speed(snap.speed).await;
            let _ = self.adapter.apply_remote_effective_speed(snap.speed).await;
        }
        if !is_live
            && matches!(
                reason,
                StateSyncReason::Seek | StateSyncReason::Snapshot | StateSyncReason::MediaChange
            )
        {
            let _ = self.adapter.apply_remote_seek(target_sec).await;
        } else if !is_live
            && matches!(
                reason,
                StateSyncReason::Pause
                    | StateSyncReason::Play
                    | StateSyncReason::BufferPause
                    | StateSyncReason::BufferResume
            )
        {
            let pb = self.adapter.snapshot_playback().await;
            if (pb.time_pos_sec - target_sec).abs() > DRIFT_IGNORE_SEC {
                let _ = self.adapter.apply_remote_seek(target_sec).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn drift_controller_ignores_small_nudges_medium_and_hard_seeks_large() {
        let mut dc = DriftController::default();

        // < 0.35s ignored.
        let d0 = dc.evaluate(DriftInput {
            local_pos_sec: 10.0,
            target_pos_sec: 10.25,
            room_speed: 1.0,
            room_paused: false,
            local_buffering: false,
            local_idle: false,
            is_live: false,
            media_matched: true,
            force_hard_seek: false,
            now_ms: 1_000,
        });
        assert!(matches!(d0, DriftDecision::Ignore { .. }));

        // +0.8s behind -> gentle +5% catch-up nudge.
        let d1 = dc.evaluate(DriftInput {
            local_pos_sec: 10.0,
            target_pos_sec: 10.8,
            room_speed: 1.0,
            room_paused: false,
            local_buffering: false,
            local_idle: false,
            is_live: false,
            media_matched: true,
            force_hard_seek: false,
            now_ms: 1_500,
        });
        match d1 {
            DriftDecision::SetNudge {
                effective_speed,
                kind,
                ..
            } => {
                assert_eq!(kind, SyncCorrectionKind::NudgeUp);
                assert!((effective_speed - 1.05).abs() < 1e-6);
            }
            other => panic!("expected NudgeUp, got {other:?}"),
        }

        // Hysteresis keeps nudge active at +0.2s (above 0.12s release deadband).
        let d2 = dc.evaluate(DriftInput {
            local_pos_sec: 10.0,
            target_pos_sec: 10.2,
            room_speed: 1.0,
            room_paused: false,
            local_buffering: false,
            local_idle: false,
            is_live: false,
            media_matched: true,
            force_hard_seek: false,
            now_ms: 2_000,
        });
        assert!(matches!(d2, DriftDecision::Ignore { .. }));
        assert_eq!(dc.active_correction(), SyncCorrectionKind::NudgeUp);

        // Drops <= 0.12s -> clears nudge smoothly back to 1.0x.
        let d3 = dc.evaluate(DriftInput {
            local_pos_sec: 10.0,
            target_pos_sec: 10.08,
            room_speed: 1.0,
            room_paused: false,
            local_buffering: false,
            local_idle: false,
            is_live: false,
            media_matched: true,
            force_hard_seek: false,
            now_ms: 2_500,
        });
        match d3 {
            DriftDecision::ClearNudge {
                effective_speed, ..
            } => assert!((effective_speed - 1.0).abs() < 1e-6),
            other => panic!("expected ClearNudge, got {other:?}"),
        }

        // -0.7s ahead -> gentle -5% slow-down nudge.
        let d4 = dc.evaluate(DriftInput {
            local_pos_sec: 10.7,
            target_pos_sec: 10.0,
            room_speed: 1.0,
            room_paused: false,
            local_buffering: false,
            local_idle: false,
            is_live: false,
            media_matched: true,
            force_hard_seek: false,
            now_ms: 3_000,
        });
        match d4 {
            DriftDecision::SetNudge {
                effective_speed,
                kind,
                ..
            } => {
                assert_eq!(kind, SyncCorrectionKind::NudgeDown);
                assert!((effective_speed - 0.95).abs() < 1e-6);
            }
            other => panic!("expected NudgeDown, got {other:?}"),
        }

        // > 1.5s drift -> immediate hard seek + post-seek settle guard.
        let d5 = dc.evaluate(DriftInput {
            local_pos_sec: 10.0,
            target_pos_sec: 14.0,
            room_speed: 1.0,
            room_paused: false,
            local_buffering: false,
            local_idle: false,
            is_live: false,
            media_matched: true,
            force_hard_seek: false,
            now_ms: 3_100,
        });
        assert!(
            matches!(d5, DriftDecision::HardSeek { target_sec, .. } if (target_sec - 14.0).abs() < 1e-6)
        );
        assert!(dc.is_settling(3_500));
        assert!(!dc.is_settling(4_000));
    }

    #[test]
    fn clock_offset_picks_min_rtt_sample_and_echo_guard_suppresses_once() {
        let mut clock = ClockOffsetEstimator::default();
        clock.record_probe(1000, 2100, 1200); // rtt 200, offset +1000
        clock.record_probe(2000, 3040, 2040); // rtt 40, offset +1020
        assert_eq!(clock.best_rtt_ms(), Some(40));
        assert_eq!(clock.offset_ms(), 1020);

        let snap = RoomPlaybackSnapshot {
            seq: 1,
            media: None,
            paused: false,
            user_paused: false,
            buffering_peers: Vec::new(),
            position_sec: 50.0,
            speed: 1.5,
            anchor_server_ms: 5000,
            updated_by_peer_id: None,
            updated_by_name: None,
        };
        // Local 5980 -> server 7000 -> 2s elapsed * 1.5x = 53.0s
        assert!((clock.project_position_sec(&snap, 5980) - 53.0).abs() < 1e-6);

        let mut guard = EchoGuard::default();
        guard.suppress_pause(true, 1_000);
        assert!(guard.should_suppress_pause(true, 1_200));
        assert!(!guard.should_suppress_pause(true, 1_250)); // consumed once
        guard.suppress_seek(42.0, 1_000);
        assert!(guard.should_suppress_seek(42.5, 1_500));
        guard.suppress_media("youtube:abc".to_string(), 1_000);
        assert!(guard.should_suppress_media("youtube:abc", 2_000));
    }

    #[test]
    fn buffering_debounce_and_local_file_matching_behave_correctly() {
        let mut bd = BufferingDebounce::default();
        assert_eq!(bd.update(true, true, 1_000), None); // ignored while settling
        assert_eq!(bd.update(true, false, 1_100), None); // < 400ms
        assert_eq!(bd.update(true, false, 1_550), Some(true));
        assert_eq!(bd.update(true, false, 1_800), None); // already reported
        assert_eq!(bd.update(false, false, 1_900), Some(false));

        let a = WatchTogetherMedia::LocalFile {
            file_name: "Dune.Part.Two.2024.mkv".to_string(),
            duration_sec: Some(9960.0),
            file_size_bytes: Some(100),
        };
        let b = WatchTogetherMedia::LocalFile {
            file_name: "dune-part-2.mp4".to_string(),
            duration_sec: Some(9961.5),
            file_size_bytes: Some(200),
        };
        let c = WatchTogetherMedia::LocalFile {
            file_name: "Different.Movie.mkv".to_string(),
            duration_sec: Some(5000.0),
            file_size_bytes: Some(300),
        };
        assert!(local_files_match(&a, &b));
        assert!(!local_files_match(&a, &c));
    }

    struct MockHostAdapter {
        paused_calls: AtomicUsize,
        seek_calls: AtomicUsize,
        pb: Mutex<PlaybackState>,
    }

    impl MockHostAdapter {
        fn new() -> Self {
            Self {
                paused_calls: AtomicUsize::new(0),
                seek_calls: AtomicUsize::new(0),
                pb: Mutex::new(PlaybackState {
                    idle: false,
                    time_pos_sec: 10.0,
                    ..PlaybackState::default()
                }),
            }
        }
    }

    #[async_trait]
    impl WatchTogetherHostAdapter for MockHostAdapter {
        async fn snapshot_playback(&self) -> PlaybackState {
            self.pb.lock().await.clone()
        }
        async fn current_media_identity(&self) -> Option<WatchTogetherMedia> {
            Some(WatchTogetherMedia::Youtube {
                video_id: "dQw4w9WgXcQ".to_string(),
                url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
                title: Some("Sample".to_string()),
                is_live: false,
            })
        }
        async fn apply_remote_paused(&self, paused: bool) -> Result<(), String> {
            self.paused_calls.fetch_add(1, Ordering::SeqCst);
            self.pb.lock().await.paused = paused;
            Ok(())
        }
        async fn apply_remote_seek(&self, target_sec: f64) -> Result<(), String> {
            self.seek_calls.fetch_add(1, Ordering::SeqCst);
            self.pb.lock().await.time_pos_sec = target_sec;
            Ok(())
        }
        async fn apply_remote_effective_speed(&self, effective_speed: f64) -> Result<(), String> {
            self.pb.lock().await.effective_speed = effective_speed;
            Ok(())
        }
        async fn apply_remote_base_speed(&self, speed: f64) -> Result<(), String> {
            self.pb.lock().await.modifiers.speed = speed;
            Ok(())
        }
        async fn restore_local_effective_speed(&self) -> Result<(), String> {
            let mut pb = self.pb.lock().await;
            pb.effective_speed = pb.modifiers.speed;
            Ok(())
        }
        async fn open_remote_media(
            &self,
            _media: &WatchTogetherMedia,
            _start_time_sec: f64,
        ) -> Result<MediaOpenOutcome, String> {
            Ok(MediaOpenOutcome::Opened)
        }
        fn emit_state(&self, _state: WatchTogetherStateDto) {}
        fn persist_settings(
            &self,
            _display_name: Option<String>,
            _custom_relay_url: Option<String>,
        ) {
        }
    }

    #[tokio::test]
    async fn controller_creates_joins_syncs_and_cleans_up_builtin_relay() {
        let host_adapter = Arc::new(MockHostAdapter::new());
        let guest_adapter = Arc::new(MockHostAdapter::new());
        let host = Arc::new(WatchTogetherController::new(
            host_adapter.clone(),
            Some("Alex".to_string()),
            None,
        ));
        let guest = Arc::new(WatchTogetherController::new(
            guest_adapter.clone(),
            Some("Sam".to_string()),
            None,
        ));

        let created = host
            .create_room(CreateWatchTogetherRoomOptions {
                expose_lan: false,
                relay_port: Some(0),
                require_token: true,
                control_mode: RoomControlMode::Anyone,
                ..Default::default()
            })
            .await
            .unwrap();
        let invite_uri = {
            tokio::time::sleep(Duration::from_millis(80)).await;
            host.state().await.invite_uri.unwrap()
        };
        assert!(created.using_builtin_relay);

        guest
            .join_room(JoinWatchTogetherRoomOptions {
                invite_or_code: invite_uri,
                ..Default::default()
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(guest.state().await.status, WatchTogetherStatus::Connected);

        host.on_local_pause_changed(true, 22.0).await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(guest_adapter.snapshot_playback().await.paused);
        assert!(guest_adapter.paused_calls.load(Ordering::SeqCst) >= 1);

        guest.leave_room().await;
        host.leave_room().await;
        assert_eq!(host.state().await.status, WatchTogetherStatus::Disconnected);
        assert!(!host.is_active());
    }

    #[tokio::test]
    async fn room_closed_preserves_error_reason_and_shutdown_sync_cleans_up() {
        let adapter = Arc::new(MockHostAdapter::new());
        let ctrl = Arc::new(WatchTogetherController::new(
            adapter,
            Some("Alex".to_string()),
            None,
        ));
        ctrl.create_room(CreateWatchTogetherRoomOptions {
            expose_lan: false,
            relay_port: Some(0),
            require_token: true,
            control_mode: RoomControlMode::HostOnly,
            ..Default::default()
        })
        .await
        .unwrap();
        let gen = ctrl.session_gen.load(Ordering::SeqCst);
        assert!(ctrl.is_active());
        assert!(!ctrl.is_host_only_guest());

        // Simulate receiving RoomClosed -> error reason must survive leave_room.
        ctrl.handle_server_message(
            gen,
            WtServerMessage::RoomClosed {
                reason: "Host ended the room".to_string(),
            },
        )
        .await;
        let after = ctrl.state().await;
        assert_eq!(after.status, WatchTogetherStatus::Disconnected);
        assert_eq!(after.error.as_deref(), Some("Host ended the room"));
        assert!(!ctrl.is_active());

        // Re-create room and verify synchronous shutdown tears it down cleanly.
        ctrl.create_room(CreateWatchTogetherRoomOptions {
            expose_lan: false,
            relay_port: Some(0),
            require_token: true,
            control_mode: RoomControlMode::Anyone,
            ..Default::default()
        })
        .await
        .unwrap();
        assert!(ctrl.is_active());
        ctrl.shutdown_sync();
        assert!(!ctrl.is_active());
        assert_eq!(ctrl.state().await.status, WatchTogetherStatus::Disconnected);
    }

    #[test]
    fn observe_buffering_edge_reports_only_transitions() {
        let adapter = Arc::new(MockHostAdapter::new());
        let ctrl = WatchTogetherController::new(adapter, Some("Alex".to_string()), None);
        assert!(!ctrl.observe_buffering_edge(false));
        assert!(ctrl.observe_buffering_edge(true));
        assert!(!ctrl.observe_buffering_edge(true));
        assert!(ctrl.observe_buffering_edge(false));
    }
}
