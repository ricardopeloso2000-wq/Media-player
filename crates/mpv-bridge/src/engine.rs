//! Async media engine abstraction, live `libmpv` driver, and deterministic mock.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, Mutex, Notify};
use tracing::{debug, info, warn};

use crate::ffi::{
    MpvContext, MpvLibrary, MpvPropertyValue, RawMpvEvent, MPV_END_FILE_REASON_EOF,
    MPV_END_FILE_REASON_ERROR, MPV_EVENT_COMMAND_REPLY, MPV_FORMAT_DOUBLE, MPV_FORMAT_FLAG,
    MPV_FORMAT_INT64, MPV_FORMAT_NONE,
};
use crate::filters::{
    build_buffer_options, build_crop_filter_command, build_cropdetect_attach_command,
    build_cropdetect_remove_command, build_init_options, build_modifier_ops,
    build_stream_lavf_options, parse_cropdetect_metadata_json, translate_payload_headers, MpvOp,
};
use crate::types::{
    BufferPreset, ChapterInfo, CropRect, CropSetting, EngineError, EngineEvent, FrameStepDirection,
    OpenMediaPayload, PartialVideoModifiers, PlaybackState, SubtitleInput, TrackInfo, TrackType,
    VideoModifiers, SPEED_MAX, SPEED_MIN,
};

const EVENT_CHANNEL_CAPACITY: usize = 256;
const AUDIO_UNDERRUN_MIN_CACHE_SEC: f64 = 0.25;
const VIDEO_UNDERRUN_MIN_CACHE_SEC: f64 = 0.25;
const DEMUXER_CACHE_POLL_INTERVAL: Duration = Duration::from_millis(200);
const BUFFER_HOLD_STALL_TIMEOUT: Duration = Duration::from_secs(6);
const BUFFER_HOLD_MAX_DURATION: Duration = Duration::from_secs(15);
const EXTERNAL_AUDIO_WAIT_TIMEOUT: Duration = Duration::from_secs(8);
const PAUSE_UNHOLD_GUARD_TIMEOUT: Duration = Duration::from_millis(1500);
const SEEK_COMMAND_REPLY_TAG: u64 = 1_u64 << 63;
/// `libmpv` error code `MPV_ERROR_OPTION_NOT_FOUND` (`mpv/client.h`).
const MPV_ERROR_OPTION_NOT_FOUND: i32 = -5;
/// `libmpv` error code `MPV_ERROR_OPTION_FORMAT` (`mpv/client.h`).
const MPV_ERROR_OPTION_FORMAT: i32 = -6;
/// `libmpv` error code `MPV_ERROR_OPTION_ERROR` (`mpv/client.h`).
const MPV_ERROR_OPTION_ERROR: i32 = -7;
/// `libmpv` error code `MPV_ERROR_PROPERTY_NOT_FOUND` (`mpv/client.h`).
const MPV_ERROR_PROPERTY_NOT_FOUND: i32 = -8;

/// Tracks monotonic pause-intent generations so stale `PropertyChange("pause", true)`
/// echoes queued while `buffer_hold_active` was set never overwrite `user_paused = false`.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct PauseGuard {
    intent_gen: u64,
    pending_unhold: Option<(u64, Instant)>,
}

impl PauseGuard {
    pub(crate) fn on_user_set_pause(
        &mut self,
        paused: bool,
        releasing_hold: bool,
        now: Instant,
    ) -> u64 {
        self.intent_gen = self.intent_gen.wrapping_add(1);
        if paused {
            self.pending_unhold = None;
        } else if releasing_hold {
            self.pending_unhold = Some((self.intent_gen, now));
        }
        self.intent_gen
    }

    pub(crate) fn mark_unhold_sent(&mut self, now: Instant) -> u64 {
        self.intent_gen = self.intent_gen.wrapping_add(1);
        self.pending_unhold = Some((self.intent_gen, now));
        self.intent_gen
    }

    pub(crate) fn on_mpv_pause_false(&mut self) {
        self.pending_unhold = None;
    }

    pub(crate) fn should_ignore_mpv_pause_true(&mut self, now: Instant) -> bool {
        if let Some((_, started)) = self.pending_unhold {
            if now.saturating_duration_since(started) < PAUSE_UNHOLD_GUARD_TIMEOUT {
                return true;
            }
            self.pending_unhold = None;
        }
        false
    }
}

/// Bounded watchdogs preventing `buffer_hold_active`, `optimistic_seeking`, or a dead
/// external `--audio-files` stream from pinning playback paused indefinitely.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct HoldWatchdog {
    hold_started_at: Option<Instant>,
    last_progress_at: Option<Instant>,
    best_cache_sec: f64,
    released_at_cache_sec: f64,
    external_audio_started_at: Option<Instant>,
    forced_release: bool,
}

impl HoldWatchdog {
    pub(crate) fn reset_for_load(&mut self, has_external_audio: bool, now: Instant) {
        self.hold_started_at = None;
        self.last_progress_at = None;
        self.best_cache_sec = 0.0;
        self.released_at_cache_sec = 0.0;
        self.external_audio_started_at = has_external_audio.then_some(now);
        self.forced_release = false;
    }

    pub(crate) fn reset_for_seek(&mut self) {
        self.hold_started_at = None;
        self.last_progress_at = None;
        self.best_cache_sec = 0.0;
        self.released_at_cache_sec = 0.0;
        self.forced_release = false;
    }

    pub(crate) fn restore_from_seek(&mut self, prev: &Self) {
        self.hold_started_at = prev.hold_started_at;
        self.last_progress_at = prev.last_progress_at;
        self.best_cache_sec = prev.best_cache_sec;
        self.released_at_cache_sec = prev.released_at_cache_sec;
        self.forced_release = prev.forced_release;
    }

    pub(crate) fn clear_hold(&mut self) {
        self.hold_started_at = None;
        self.last_progress_at = None;
        self.best_cache_sec = 0.0;
    }

    pub(crate) fn clear_forced_release(&mut self) {
        self.forced_release = false;
        self.released_at_cache_sec = 0.0;
    }

    pub(crate) fn is_forced_release(&self) -> bool {
        self.forced_release
    }

    pub(crate) fn observe_external_audio(
        &mut self,
        expecting_ext: bool,
        has_audio: bool,
        now: Instant,
    ) -> bool {
        if !expecting_ext || has_audio {
            self.external_audio_started_at = None;
            return false;
        }
        let started = *self.external_audio_started_at.get_or_insert(now);
        if now.saturating_duration_since(started) >= EXTERNAL_AUDIO_WAIT_TIMEOUT {
            self.external_audio_started_at = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn observe_hold(
        &mut self,
        active: bool,
        min_cached_sec: Option<f64>,
        now: Instant,
    ) -> bool {
        if !active {
            self.clear_hold();
            if self.forced_release {
                if let Some(sec) = min_cached_sec.filter(|s| s.is_finite()) {
                    if sec > self.released_at_cache_sec + 0.25 {
                        self.forced_release = false;
                        self.released_at_cache_sec = 0.0;
                    }
                }
            }
            return false;
        }
        let started = *self.hold_started_at.get_or_insert(now);
        let cache_val = min_cached_sec
            .filter(|s| s.is_finite())
            .unwrap_or(0.0)
            .max(0.0);
        if self.last_progress_at.is_none() {
            self.last_progress_at = Some(now);
            self.best_cache_sec = cache_val;
        } else if cache_val >= self.best_cache_sec + 0.1 {
            self.best_cache_sec = cache_val;
            self.last_progress_at = Some(now);
            self.forced_release = false;
            self.released_at_cache_sec = 0.0;
        }
        let stalled = self
            .last_progress_at
            .is_some_and(|t| now.saturating_duration_since(t) >= BUFFER_HOLD_STALL_TIMEOUT);
        let expired = now.saturating_duration_since(started) >= BUFFER_HOLD_MAX_DURATION;
        if stalled || expired {
            self.released_at_cache_sec = self.best_cache_sec;
            self.clear_hold();
            self.forced_release = true;
            true
        } else {
            false
        }
    }

    pub(crate) fn is_expired_at(&self, now: Instant) -> bool {
        let stalled = self
            .last_progress_at
            .is_some_and(|t| now.saturating_duration_since(t) >= BUFFER_HOLD_STALL_TIMEOUT);
        let expired = self
            .hold_started_at
            .is_some_and(|t| now.saturating_duration_since(t) >= BUFFER_HOLD_MAX_DURATION);
        stalled || expired
    }
}

/// Consolidated buffering signals evaluated uniformly by [`BufferingTracker::compute`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct BufferingTracker {
    pub(crate) loading_file: bool,
    pub(crate) expecting_external_audio: bool,
    pub(crate) external_audio_ready: bool,
    pub(crate) mpv_seeking: bool,
    pub(crate) audio_underrun: bool,
    pub(crate) video_underrun: bool,
    pub(crate) audio_ready: bool,
    pub(crate) video_ready: bool,
    pub(crate) paused_for_cache: bool,
    pub(crate) core_idle: bool,
    pub(crate) buffer_hold: bool,
}

impl BufferingTracker {
    #[inline]
    pub(crate) fn external_audio_ready_or_not_expected(&self) -> bool {
        !self.expecting_external_audio || self.external_audio_ready
    }

    /// Updates `self.buffer_hold` with hysteresis so playback pauses when either stream stalls
    /// and only resumes once BOTH audio and video meet their target buffer depth.
    pub(crate) fn update_buffer_hold(
        &mut self,
        idle: bool,
        user_paused: bool,
        eof_reached: bool,
        optimistic_seeking: bool,
    ) -> bool {
        if idle || eof_reached || user_paused {
            self.buffer_hold = false;
            return false;
        }
        if self.loading_file {
            self.buffer_hold = false;
            return false;
        }
        let ext_missing = self.expecting_external_audio && !self.external_audio_ready;
        if self.mpv_seeking {
            self.buffer_hold = ext_missing;
            return self.buffer_hold;
        }
        if optimistic_seeking {
            self.buffer_hold = ext_missing || !self.audio_ready || !self.video_ready;
            return self.buffer_hold;
        }
        if ext_missing || self.audio_underrun || self.video_underrun {
            self.buffer_hold = true;
        } else if self.buffer_hold
            && self.external_audio_ready_or_not_expected()
            && self.audio_ready
            && self.video_ready
            && !self.paused_for_cache
        {
            self.buffer_hold = false;
        }
        self.buffer_hold
    }

    /// Returns `true` when an optimistic out-of-buffer seek has finished loading at the target.
    pub(crate) fn should_clear_optimistic_seek(
        &self,
        idle: bool,
        paused: bool,
        eof_reached: bool,
        has_cache: bool,
    ) -> bool {
        if idle || eof_reached {
            return true;
        }
        if self.mpv_seeking || self.paused_for_cache || !self.external_audio_ready_or_not_expected()
        {
            return false;
        }
        if !paused && self.core_idle {
            return false;
        }
        !has_cache
            || (self.audio_ready
                && self.video_ready
                && !self.audio_underrun
                && !self.video_underrun)
    }

    /// Computes `(buffering, buffering_reason)` from active demuxer, seek, and idle signals.
    pub(crate) fn compute(
        &self,
        idle: bool,
        paused: bool,
        eof_reached: bool,
        optimistic_seeking: bool,
    ) -> (bool, Option<&'static str>) {
        if eof_reached {
            return (false, None);
        }
        if self.loading_file {
            return (
                true,
                Some(if self.expecting_external_audio {
                    "Loading video & audio…"
                } else {
                    "Loading…"
                }),
            );
        }
        if self.expecting_external_audio && !self.external_audio_ready {
            return (true, Some("Buffering audio…"));
        }
        if self.mpv_seeking || optimistic_seeking {
            return (true, Some("Seeking…"));
        }
        if self.audio_underrun || (self.buffer_hold && !self.audio_ready) {
            return (true, Some("Buffering audio…"));
        }
        if self.paused_for_cache
            || self.video_underrun
            || self.buffer_hold
            || (self.core_idle && !paused && !idle)
        {
            return (true, Some("Buffering…"));
        }
        (false, None)
    }
}

/// Target seconds of buffered media required before resuming from startup/underrun pauses,
/// bounded smoothly near EOF so short clips and video endings never stall.
pub(crate) fn target_resume_buffer_sec(
    preset: BufferPreset,
    is_live: bool,
    duration_sec: f64,
    time_pos_sec: f64,
) -> f64 {
    let base: f64 = if is_live {
        match preset {
            BufferPreset::LowInternet => 2.0,
            BufferPreset::FastStart | BufferPreset::Balanced => 1.0,
        }
    } else {
        match preset {
            BufferPreset::FastStart => 2.0,
            BufferPreset::Balanced => 3.0,
            BufferPreset::LowInternet => 5.0,
        }
    };
    if duration_sec.is_finite() && duration_sec > 0.0 {
        let pos = if time_pos_sec.is_finite() {
            time_pos_sec.max(0.0)
        } else {
            0.0
        };
        let remaining = (duration_sec - pos).max(0.0);
        if remaining <= 0.5 {
            return 0.1;
        }
        return base.min((remaining * 0.75).max(0.25));
    }
    base
}

#[derive(Debug, Deserialize)]
struct RawDemuxerCacheStream {
    #[serde(rename = "type")]
    stream_type: Option<String>,
    #[serde(rename = "cache-duration")]
    cache_duration: Option<f64>,
    #[serde(rename = "cache-end")]
    cache_end: Option<f64>,
    #[serde(rename = "reader-pts")]
    reader_pts: Option<f64>,
    #[serde(default)]
    eof: Option<bool>,
}

impl RawDemuxerCacheStream {
    fn cached_seconds(&self) -> Option<f64> {
        if let Some(dur) = self.cache_duration {
            if dur.is_finite() {
                return Some(dur.max(0.0));
            }
        }
        match (self.cache_end, self.reader_pts) {
            (Some(end), Some(pts)) if end.is_finite() && pts.is_finite() => {
                Some((end - pts).max(0.0))
            }
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawDemuxerCacheState {
    #[serde(default)]
    eof: Option<bool>,
    #[serde(default, rename = "ts-per-stream")]
    ts_per_stream: Option<Vec<RawDemuxerCacheStream>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DemuxerCacheReadiness {
    pub(crate) audio_underrun: bool,
    pub(crate) audio_ready: bool,
    pub(crate) video_underrun: bool,
    pub(crate) video_ready: bool,
}

impl Default for DemuxerCacheReadiness {
    fn default() -> Self {
        Self {
            audio_underrun: false,
            audio_ready: true,
            video_underrun: false,
            video_ready: true,
        }
    }
}

fn evaluate_stream_group_cache(
    entries: &[&RawDemuxerCacheStream],
    underrun_threshold: f64,
    ready_threshold: f64,
) -> (bool, bool, Option<f64>) {
    let active: Vec<&&RawDemuxerCacheStream> =
        entries.iter().filter(|s| s.eof != Some(true)).collect();
    if active.is_empty() {
        return (false, true, None);
    }
    let mut saw_duration = false;
    let mut max_cache = 0.0_f64;
    for stream in &active {
        if let Some(sec) = stream.cached_seconds() {
            saw_duration = true;
            max_cache = max_cache.max(sec);
        }
    }
    if saw_duration {
        (
            max_cache < underrun_threshold,
            max_cache >= ready_threshold,
            Some(max_cache),
        )
    } else {
        // Treat omitted per-stream duration metadata as neutral instead of a false underrun.
        (false, true, None)
    }
}

/// Evaluates primary demuxer per-stream buffer readiness and minimum active stream cache
/// depth from `libmpv`'s `demuxer-cache-state`.
pub(crate) fn parse_demuxer_cache_state(
    json: &str,
    expecting_external_audio: bool,
    external_audio_ready: bool,
    min_ready_sec: f64,
) -> (DemuxerCacheReadiness, Option<f64>) {
    let Ok(parsed) = serde_json::from_str::<RawDemuxerCacheState>(json) else {
        return (DemuxerCacheReadiness::default(), None);
    };
    if parsed.eof == Some(true) {
        return (DemuxerCacheReadiness::default(), None);
    }
    let Some(streams) = parsed.ts_per_stream else {
        return (DemuxerCacheReadiness::default(), None);
    };

    let mut video_entries: Vec<&RawDemuxerCacheStream> = Vec::new();
    let mut audio_entries: Vec<&RawDemuxerCacheStream> = Vec::new();

    for stream in &streams {
        match stream.stream_type.as_deref() {
            Some("video") => video_entries.push(stream),
            Some("audio") => audio_entries.push(stream),
            _ => {}
        }
    }

    let safe_ready = if min_ready_sec.is_finite() && min_ready_sec > 0.0 {
        min_ready_sec
    } else {
        AUDIO_UNDERRUN_MIN_CACHE_SEC
    };

    let (audio_underrun, audio_ready, audio_cache) = if audio_entries.is_empty() {
        if expecting_external_audio && !external_audio_ready {
            (!video_entries.is_empty(), false, Some(0.0))
        } else {
            (false, true, None)
        }
    } else {
        evaluate_stream_group_cache(&audio_entries, AUDIO_UNDERRUN_MIN_CACHE_SEC, safe_ready)
    };

    let (video_underrun, video_ready, video_cache) = if video_entries.is_empty() {
        (false, true, None)
    } else {
        evaluate_stream_group_cache(&video_entries, VIDEO_UNDERRUN_MIN_CACHE_SEC, safe_ready)
    };

    let min_cached_sec = match (audio_cache, video_cache) {
        (Some(a), Some(v)) => Some(a.min(v)),
        (Some(a), None) => Some(a),
        (None, Some(v)) => Some(v),
        (None, None) => None,
    };

    (
        DemuxerCacheReadiness {
            audio_underrun,
            audio_ready,
            video_underrun,
            video_ready,
        },
        min_cached_sec,
    )
}

/// Evaluates primary demuxer per-stream buffer readiness from `libmpv`'s `demuxer-cache-state`.
///
/// External `--audio-files` tracks (e.g. YouTube split DASH audio) run in a separate demuxer
/// omitted from primary `ts-per-stream`, so missing `"audio"` entries are only treated as an
/// underrun while `expecting_external_audio && !external_audio_ready` (before track attachment).
#[cfg(test)]
pub(crate) fn parse_demuxer_cache_readiness(
    json: &str,
    expecting_external_audio: bool,
    external_audio_ready: bool,
    min_ready_sec: f64,
) -> DemuxerCacheReadiness {
    parse_demuxer_cache_state(
        json,
        expecting_external_audio,
        external_audio_ready,
        min_ready_sec,
    )
    .0
}

#[inline]
fn is_file_url(url: &str) -> bool {
    url.trim_start().to_ascii_lowercase().starts_with("file://")
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[inline]
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn strip_windows_extended_prefix(path: &str) -> String {
    if let Some(rest) = path
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| path.strip_prefix(r"\\?\unc\"))
        .or_else(|| path.strip_prefix("//?/UNC/"))
        .or_else(|| path.strip_prefix("//?/unc/"))
    {
        return format!(r"\\{}", rest.replace('/', r"\"));
    }
    if let Some(rest) = path
        .strip_prefix(r"\\?\")
        .or_else(|| path.strip_prefix("//?/"))
    {
        return rest.replace('/', r"\");
    }
    path.to_string()
}

pub(crate) fn resolve_loadfile_target_for_os(url: &str, windows: bool) -> String {
    let trimmed = url.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("file://") {
        let rest = &trimmed[7..];
        if windows {
            // Handle extended-length `\\?\` prefixes (`file:////?/`, `file:///?/`, `file://?/`)
            // BEFORE stripping URL `?query` / `#fragment`.
            for prefix in ["//?/", "/?/", "?/"] {
                if let Some(after) = rest.strip_prefix(prefix) {
                    if let Some(unc) = after
                        .strip_prefix("UNC/")
                        .or_else(|| after.strip_prefix("unc/"))
                    {
                        let decoded =
                            percent_decode_utf8(unc.split(['?', '#']).next().unwrap_or(unc));
                        return match decoded {
                            Some(s) => format!(r"\\{}", s.replace('/', r"\")),
                            None => url.to_string(),
                        };
                    }
                    let without_qf = after.split(['?', '#']).next().unwrap_or(after);
                    return match percent_decode_utf8(without_qf) {
                        Some(s) => {
                            let mut p = s;
                            let bytes = p.as_bytes();
                            if bytes.len() >= 2
                                && bytes[0].is_ascii_alphabetic()
                                && bytes[1] == b'|'
                            {
                                p.replace_range(1..2, ":");
                            }
                            p.replace('/', r"\")
                        }
                        None => url.to_string(),
                    };
                }
            }
        }
        let without_qf = rest.split(['?', '#']).next().unwrap_or(rest);
        let (authority, raw_path) = match without_qf.find('/') {
            Some(idx) => (&without_qf[..idx], &without_qf[idx..]),
            None => (without_qf, ""),
        };
        let auth_decoded = percent_decode_utf8(authority).unwrap_or_else(|| authority.to_string());
        let Some(path_decoded) = percent_decode_utf8(raw_path) else {
            return url.to_string();
        };
        let is_local_auth = auth_decoded.is_empty()
            || auth_decoded.eq_ignore_ascii_case("localhost")
            || (windows && auth_decoded == "?");
        if windows {
            let mut path = if !is_local_auth {
                format!("//{auth_decoded}{path_decoded}")
            } else {
                path_decoded
            };
            if is_local_auth {
                let bytes = path.as_bytes();
                if bytes.len() >= 3
                    && bytes[0] == b'/'
                    && bytes[1].is_ascii_alphabetic()
                    && (bytes[2] == b':' || bytes[2] == b'|')
                {
                    let mut chars: Vec<char> = path[1..].chars().collect();
                    if chars.get(1) == Some(&'|') {
                        chars[1] = ':';
                    }
                    path = chars.into_iter().collect();
                } else if path.starts_with("//") {
                    path = strip_windows_extended_prefix(&path);
                }
            }
            let normalized = path.replace('/', r"\");
            strip_windows_extended_prefix(&normalized)
        } else if is_local_auth && !path_decoded.is_empty() {
            path_decoded
        } else {
            url.to_string()
        }
    } else if windows && (trimmed.starts_with(r"\\?\") || trimmed.starts_with("//?/")) {
        strip_windows_extended_prefix(trimmed)
    } else {
        url.to_string()
    }
}

/// Decodes local `file://` URIs (and strips Windows `\\?\` extended prefixes) into native OS
/// paths before passing to `libmpv`'s `loadfile`, while leaving remote URLs untouched.
pub(crate) fn resolve_loadfile_target(url: &str) -> String {
    resolve_loadfile_target_for_os(url, cfg!(target_os = "windows"))
}

#[inline]
fn compute_seek_target_pos(prev_pos: f64, duration_sec: f64, time_sec: f64, relative: bool) -> f64 {
    let next = if relative {
        (prev_pos + time_sec).max(0.0)
    } else {
        time_sec.max(0.0)
    };
    if duration_sec > 0.0 {
        next.min(duration_sec)
    } else {
        next
    }
}

pub(crate) fn should_trigger_optimistic_seek(
    media_url: Option<&str>,
    prev_pos: f64,
    prev_buffered: f64,
    next_pos: f64,
) -> bool {
    let Some(url) = media_url else {
        return false;
    };
    if is_file_url(url) {
        return false;
    }
    next_pos > prev_buffered + 0.25
        || next_pos + 5.0 < prev_pos
        || (prev_buffered <= 0.01 && next_pos > 0.5)
}

/// Unified asynchronous playback interface implemented by [`LibMpvEngine`] and [`MockMpvEngine`].
#[async_trait]
pub trait MediaEngine: Send + Sync {
    /// Loads a local file, Stremio stream, or HTTP stream with optional headers and subtitles.
    async fn load_media(&self, payload: OpenMediaPayload) -> Result<(), EngineError>;

    /// Pauses or resumes playback.
    async fn set_paused(&self, paused: bool) -> Result<(), EngineError>;

    /// Toggles pause state and returns the resulting paused flag.
    async fn toggle_pause(&self) -> Result<bool, EngineError> {
        let next = !self.state().await.paused;
        self.set_paused(next).await?;
        Ok(next)
    }

    /// Seeks to an absolute timestamp (`relative == false`) or by a delta (`relative == true`).
    async fn seek(&self, time_sec: f64, relative: bool) -> Result<(), EngineError>;

    /// Steps one frame forward or backward (pausing playback as in `mpv`).
    async fn frame_step(&self, direction: FrameStepDirection) -> Result<(), EngineError>;

    /// Merges a partial modifier patch onto the current state, clamps bounds, applies
    /// only changed properties/filters, and returns the resulting [`VideoModifiers`].
    async fn apply_modifiers(
        &self,
        patch: PartialVideoModifiers,
    ) -> Result<VideoModifiers, EngineError>;

    /// Resets all modifiers back to [`VideoModifiers::default()`].
    async fn reset_modifiers(&self) -> Result<VideoModifiers, EngineError>;

    /// Sets the user's base playback speed (`0.1..=8.0`) and updates `effective_speed`.
    async fn set_speed(&self, speed: f64) -> Result<(), EngineError>;

    /// Updates effective playback speed (e.g. during Silence Skipper or Hold-to-Boost)
    /// without overwriting the user's configured base `modifiers.speed`.
    async fn set_effective_speed(
        &self,
        effective_speed: f64,
        silence_active: bool,
        hold_boost_active: bool,
    ) -> Result<(), EngineError>;

    /// Updates `video-zoom`, `video-pan-x`, and `video-pan-y` atomically.
    async fn set_zoom_pan(&self, zoom: f64, pan_x: f64, pan_y: f64) -> Result<(), EngineError>;

    /// Selects a track ID (`Some(id)`) or disables that track type (`None`).
    async fn select_track(
        &self,
        track_type: TrackType,
        track_id: Option<u64>,
    ) -> Result<(), EngineError>;

    /// Selects a secondary subtitle track ID (`secondary-sid`) or disables it (`None`).
    async fn select_secondary_subtitle(&self, _track_id: Option<u64>) -> Result<(), EngineError> {
        Err(EngineError::Other(
            "select_secondary_subtitle is not supported by this engine".to_string(),
        ))
    }

    /// Updates runtime `sub-scale` (e.g. for PiP auto-scaling) without mutating saved
    /// `modifiers.subtitle.scale`.
    async fn set_effective_sub_scale(&self, _scale: f64) -> Result<(), EngineError> {
        Ok(())
    }

    /// Dynamically attaches an external subtitle track to the active media.
    async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), EngineError>;

    /// Dynamically attaches and selects an external audio track on the active media.
    async fn add_audio_track(
        &self,
        _url: String,
        _title: Option<String>,
        _lang: Option<String>,
    ) -> Result<(), EngineError> {
        Err(EngineError::Other(
            "add_audio_track is not supported by this engine".to_string(),
        ))
    }

    /// Runs temporary `@cropdetect` black-bar detection, applies `@crop`, and returns the rectangle.
    async fn detect_crop(&self) -> Result<CropRect, EngineError>;

    /// Removes any active `@crop` filter and clears `modifiers.crop`.
    async fn clear_crop(&self) -> Result<VideoModifiers, EngineError>;

    /// Returns a snapshot of the current [`PlaybackState`].
    async fn state(&self) -> PlaybackState;

    /// Stops playback, returns to idle, and emits [`EngineEvent::Closed`].
    async fn close_media(&self) -> Result<(), EngineError>;

    /// Updates the active network buffering/readahead preset for current and future streams.
    async fn set_buffer_preset(&self, preset: BufferPreset) -> Result<(), EngineError>;

    /// Subscribes to real-time [`EngineEvent`] notifications.
    fn subscribe_events(&self) -> broadcast::Receiver<EngineEvent>;
}

/// Configuration options for constructing a [`LibMpvEngine`].
#[derive(Debug, Clone)]
pub struct LibMpvConfig {
    /// Optional parent/child native window handle (`HWND` on Windows) for `wid`.
    pub wid: Option<i64>,
    /// Directory containing bundled GLSL shaders (`Anime4K`, `FSR`, `FSRCNNX`).
    pub shader_dir: PathBuf,
    /// Additional directories searched before `<exe_dir>`, `<app_data>/bin`, and `PATH`.
    pub search_dirs: Vec<PathBuf>,
    /// Minimum `libmpv` log level requested via `mpv_request_log_messages`.
    pub log_level: String,
    /// Initial audio/video modifiers applied before playback starts.
    pub initial_modifiers: VideoModifiers,
    /// Initial network buffering and demuxer readahead preset.
    pub buffer_preset: BufferPreset,
}

impl Default for LibMpvConfig {
    fn default() -> Self {
        Self {
            wid: None,
            shader_dir: PathBuf::from("shaders"),
            search_dirs: Vec::new(),
            log_level: "error".to_string(),
            initial_modifiers: VideoModifiers::default(),
            buffer_preset: BufferPreset::default(),
        }
    }
}

#[derive(Debug, Clone)]
struct PendingAudioTrack {
    url: String,
    title: String,
    lang: String,
}

/// Live [`MediaEngine`] backed by dynamically loaded `libmpv` and a dedicated event thread.
pub struct LibMpvEngine {
    ctx: Arc<MpvContext>,
    config: LibMpvConfig,
    state: Arc<RwLock<PlaybackState>>,
    buffer_preset: Arc<RwLock<BufferPreset>>,
    pending_subtitles: Arc<std::sync::Mutex<Vec<SubtitleInput>>>,
    pending_audio: Arc<std::sync::Mutex<Option<PendingAudioTrack>>>,
    buffering_tracker: Arc<std::sync::Mutex<BufferingTracker>>,
    events_tx: broadcast::Sender<EngineEvent>,
    op_lock: Mutex<()>,
    had_custom_headers: AtomicBool,
    had_external_audio: AtomicBool,
    had_start_time: AtomicBool,
    had_force_title: AtomicBool,
    file_loaded: Arc<AtomicBool>,
    expecting_external_audio: Arc<AtomicBool>,
    optimistic_seeking: Arc<AtomicBool>,
    user_paused: Arc<AtomicBool>,
    buffer_hold_active: Arc<AtomicBool>,
    hold_watchdog: Arc<std::sync::Mutex<HoldWatchdog>>,
    pause_guard: Arc<std::sync::Mutex<PauseGuard>>,
    seek_seq: Arc<AtomicU64>,
    silence_log_enabled: AtomicBool,
    shutdown: Arc<AtomicBool>,
    event_thread: std::sync::Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for LibMpvEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LibMpvEngine")
            .field("wid", &self.config.wid)
            .field("shader_dir", &self.config.shader_dir)
            .finish_non_exhaustive()
    }
}

impl Drop for LibMpvEngine {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.ctx.wakeup();
        if let Ok(mut guard) = self.event_thread.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }
}

impl LibMpvEngine {
    /// Discovers `libmpv`, initializes an `mpv_handle`, applies baseline options,
    /// and starts the dedicated `mpv_wait_event` background thread.
    pub fn new(config: LibMpvConfig) -> Result<Self, EngineError> {
        let lib = MpvLibrary::discover_and_load(&config.search_dirs)?;
        Self::from_library(lib, config)
    }

    /// Creates an engine using an already-loaded [`MpvLibrary`].
    pub fn from_library(lib: Arc<MpvLibrary>, config: LibMpvConfig) -> Result<Self, EngineError> {
        let ctx = Arc::new(lib.create_context()?);

        for (opt_name, opt_val) in build_init_options(config.wid) {
            if opt_name == "wid" {
                if let Some(wid) = config.wid {
                    ctx.set_option_i64("wid", wid)?;
                }
            } else if let Err(err) = ctx.set_option_string(opt_name, &opt_val) {
                if matches!(
                    err,
                    EngineError::Mpv {
                        code: MPV_ERROR_OPTION_NOT_FOUND | MPV_ERROR_PROPERTY_NOT_FOUND,
                        ..
                    }
                ) && opt_name == "secondary-sub-ass-override"
                {
                    debug!(
                        option = opt_name,
                        "ignoring unsupported secondary-sub option on init"
                    );
                } else {
                    return Err(err);
                }
            }
        }

        // Apply configured buffer preset and reconnect tuning prior to `mpv_initialize`.
        let mut startup_opts = build_buffer_options(config.buffer_preset, false);
        startup_opts.push(("icy", "no".to_string()));
        startup_opts.push(("stream-lavf-o", build_stream_lavf_options(None)));
        for (opt_name, opt_val) in startup_opts {
            if let Err(err) = ctx.set_option_string(opt_name, &opt_val) {
                debug!(option = opt_name, error = %err, "ignoring unsupported buffer/stream mpv option");
            }
        }

        ctx.initialize()?;
        ctx.request_log_messages(&config.log_level)?;

        ctx.observe_property(1, "time-pos", MPV_FORMAT_DOUBLE)?;
        ctx.observe_property(2, "duration", MPV_FORMAT_DOUBLE)?;
        ctx.observe_property(3, "pause", MPV_FORMAT_FLAG)?;
        ctx.observe_property(4, "speed", MPV_FORMAT_DOUBLE)?;
        ctx.observe_property(5, "paused-for-cache", MPV_FORMAT_FLAG)?;
        ctx.observe_property(6, "eof-reached", MPV_FORMAT_FLAG)?;
        ctx.observe_property(7, "track-list", MPV_FORMAT_NONE)?;
        ctx.observe_property(8, "chapter-list", MPV_FORMAT_NONE)?;
        ctx.observe_property(9, "demuxer-cache-duration", MPV_FORMAT_DOUBLE)?;
        ctx.observe_property(10, "cache-buffering-state", MPV_FORMAT_INT64)?;
        ctx.observe_property(11, "seeking", MPV_FORMAT_FLAG)?;
        ctx.observe_property(12, "core-idle", MPV_FORMAT_FLAG)?;

        let initial_modifiers = config.initial_modifiers.clone().clamp();
        let initial_silence_enabled = initial_modifiers.silence_skip.enabled;
        let initial_state = PlaybackState {
            effective_speed: initial_modifiers.speed,
            modifiers: initial_modifiers,
            ..PlaybackState::default()
        };
        let initial_ops =
            build_modifier_ops(None, &initial_state.modifiers, Some(&config.shader_dir));
        for op in &initial_ops {
            execute_mpv_op(&ctx, op)?;
        }

        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let state = Arc::new(RwLock::new(initial_state));
        let buffer_preset = Arc::new(RwLock::new(config.buffer_preset));
        let pending_subtitles = Arc::new(std::sync::Mutex::new(Vec::new()));
        let pending_audio = Arc::new(std::sync::Mutex::new(None));
        let buffering_tracker = Arc::new(std::sync::Mutex::new(BufferingTracker::default()));
        let file_loaded = Arc::new(AtomicBool::new(false));
        let expecting_external_audio = Arc::new(AtomicBool::new(false));
        let optimistic_seeking = Arc::new(AtomicBool::new(false));
        let user_paused = Arc::new(AtomicBool::new(false));
        let buffer_hold_active = Arc::new(AtomicBool::new(false));
        let hold_watchdog = Arc::new(std::sync::Mutex::new(HoldWatchdog::default()));
        let pause_guard = Arc::new(std::sync::Mutex::new(PauseGuard::default()));
        let seek_seq = Arc::new(AtomicU64::new(0));
        let shutdown = Arc::new(AtomicBool::new(false));

        let thread_ctx = Arc::clone(&ctx);
        let thread_state = Arc::clone(&state);
        let thread_subs = Arc::clone(&pending_subtitles);
        let thread_audio = Arc::clone(&pending_audio);
        let thread_tracker = Arc::clone(&buffering_tracker);
        let thread_file_loaded = Arc::clone(&file_loaded);
        let thread_expecting_ext_audio = Arc::clone(&expecting_external_audio);
        let thread_optimistic_seeking = Arc::clone(&optimistic_seeking);
        let thread_user_paused = Arc::clone(&user_paused);
        let thread_buffer_hold_active = Arc::clone(&buffer_hold_active);
        let thread_watchdog = Arc::clone(&hold_watchdog);
        let thread_pause_guard = Arc::clone(&pause_guard);
        let thread_tx = events_tx.clone();
        let thread_shutdown = Arc::clone(&shutdown);
        let thread_preset_clone = Arc::clone(&buffer_preset);

        let handle = thread::Builder::new()
            .name("floatplay-mpv-events".to_string())
            .spawn(move || {
                run_mpv_event_loop(
                    &thread_ctx,
                    &thread_state,
                    &thread_preset_clone,
                    &thread_subs,
                    &thread_audio,
                    &thread_tracker,
                    &thread_file_loaded,
                    &thread_expecting_ext_audio,
                    &thread_optimistic_seeking,
                    &thread_user_paused,
                    &thread_buffer_hold_active,
                    &thread_watchdog,
                    &thread_pause_guard,
                    &thread_tx,
                    &thread_shutdown,
                );
            })
            .map_err(|err| {
                EngineError::Other(format!("failed to spawn mpv event loop thread: {err}"))
            })?;

        let engine = Self {
            ctx,
            config,
            state,
            buffer_preset,
            pending_subtitles,
            pending_audio,
            buffering_tracker,
            events_tx,
            op_lock: Mutex::new(()),
            had_custom_headers: AtomicBool::new(false),
            had_external_audio: AtomicBool::new(false),
            had_start_time: AtomicBool::new(false),
            had_force_title: AtomicBool::new(false),
            file_loaded,
            expecting_external_audio,
            optimistic_seeking,
            user_paused,
            buffer_hold_active,
            hold_watchdog,
            pause_guard,
            seek_seq,
            silence_log_enabled: AtomicBool::new(false),
            shutdown,
            event_thread: std::sync::Mutex::new(Some(handle)),
        };
        engine.sync_silence_log_level(initial_silence_enabled)?;
        Ok(engine)
    }

    fn sync_silence_log_level(&self, silence_enabled: bool) -> Result<(), EngineError> {
        let prev = self.silence_log_enabled.load(Ordering::Acquire);
        if prev != silence_enabled {
            let level = if silence_enabled {
                if matches!(self.config.log_level.as_str(), "v" | "debug" | "trace") {
                    self.config.log_level.as_str()
                } else {
                    "info"
                }
            } else {
                self.config.log_level.as_str()
            };
            self.ctx.request_log_messages(level)?;
            self.silence_log_enabled
                .store(silence_enabled, Ordering::Release);
        }
        Ok(())
    }

    fn emit_event(&self, event: EngineEvent) {
        let _ = self.events_tx.send(event);
    }

    fn snapshot_state(&self) -> PlaybackState {
        match self.state.read() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    fn apply_ops(&self, ops: &[MpvOp]) -> Result<(), EngineError> {
        for op in ops {
            execute_mpv_op(&self.ctx, op)?;
        }
        Ok(())
    }

    async fn detect_crop_inner(&self) -> Result<CropRect, EngineError> {
        {
            let guard = self
                .state
                .read()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            if guard.idle {
                return Err(EngineError::NoActiveMedia);
            }
        }

        let attach_cmd = build_cropdetect_attach_command();
        let attach_refs: Vec<&str> = attach_cmd.iter().map(String::as_str).collect();
        self.ctx.command(&attach_refs)?;

        let mut detected: Option<CropRect> = None;
        for _ in 0..15 {
            tokio::time::sleep(Duration::from_millis(40)).await;
            if let Ok(Some(json_meta)) = self.ctx.get_property_string("vf-metadata/cropdetect") {
                if let Ok(rect) = parse_cropdetect_metadata_json(&json_meta) {
                    detected = Some(rect);
                    break;
                }
            }
        }

        let remove_cmd = build_cropdetect_remove_command();
        let remove_refs: Vec<&str> = remove_cmd.iter().map(String::as_str).collect();
        let _ = self.ctx.command(&remove_refs);

        let rect = detected.ok_or_else(|| {
            EngineError::CropDetectFailed(
                "timed out waiting for lavfi.cropdetect metadata".to_string(),
            )
        })?;

        let apply_cmd = build_crop_filter_command(Some(rect));
        let apply_refs: Vec<&str> = apply_cmd.iter().map(String::as_str).collect();
        self.ctx.command(&apply_refs)?;

        let updated_state = {
            let mut guard = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            guard.modifiers.crop = Some(CropSetting::Rect(rect));
            guard.clone()
        };

        self.emit_event(EngineEvent::CropDetected { crop: rect });
        self.emit_event(EngineEvent::StateChanged {
            state: updated_state,
        });
        Ok(rect)
    }
}

#[async_trait]
impl MediaEngine for LibMpvEngine {
    async fn load_media(&self, payload: OpenMediaPayload) -> Result<(), EngineError> {
        if payload.url.trim().is_empty() {
            return Err(EngineError::InvalidArgument(
                "media URL cannot be empty".to_string(),
            ));
        }

        let _guard = self.op_lock.lock().await;

        let translated = translate_payload_headers(&payload);
        let has_headers = !translated.is_empty();
        let had_headers = self.had_custom_headers.load(Ordering::Acquire);
        if has_headers || had_headers {
            let header_ops = translated.to_mpv_ops();
            self.apply_ops(&header_ops)?;
            self.had_custom_headers
                .store(has_headers, Ordering::Release);
        }

        let title_str = payload.title.as_deref().unwrap_or("").trim();
        if !title_str.is_empty() {
            self.ctx
                .set_property_string("force-media-title", title_str)?;
            self.had_force_title.store(true, Ordering::Release);
        } else if self.had_force_title.swap(false, Ordering::AcqRel) {
            self.ctx.set_property_string("force-media-title", "")?;
        }

        // Attach external audio via `audio-files` before `loadfile` so libmpv opens video and
        // audio streams concurrently instead of waiting for `FileLoaded` -> `audio-add`.
        // Note: `audio-files` is a path list (`;` separator on Windows) and must NOT use `%len%`
        // escaping (which breaks `%`-encoded YouTube URLs). Fall back to `pending_audio` (`audio-add`)
        // only if the URL contains a literal `;`.
        let ext_audio = payload
            .audio_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(ref audio_url) = ext_audio {
            if !audio_url.contains(';') {
                self.ctx.set_property_string("audio-files", audio_url)?;
                self.had_external_audio.store(true, Ordering::Release);
                if let Ok(mut pending) = self.pending_audio.lock() {
                    *pending = None;
                }
            } else {
                if self.had_external_audio.swap(false, Ordering::AcqRel) {
                    self.ctx.set_property_string("audio-files", "")?;
                }
                if let Ok(mut pending) = self.pending_audio.lock() {
                    *pending = Some(PendingAudioTrack {
                        url: audio_url.clone(),
                        title: String::new(),
                        lang: String::new(),
                    });
                }
            }
        } else {
            if self.had_external_audio.swap(false, Ordering::AcqRel) {
                self.ctx.set_property_string("audio-files", "")?;
            }
            if let Ok(mut pending) = self.pending_audio.lock() {
                *pending = None;
            }
        }

        let has_external_audio = ext_audio.is_some();

        if payload.is_live {
            self.ctx.set_property_string("start", "none")?;
            self.had_start_time.store(false, Ordering::Release);
        } else {
            match payload.start_time_sec {
                Some(sec) if sec.is_finite() && sec > 0.0 => {
                    self.ctx
                        .set_property_string("start", &format!("{sec:.3}"))?;
                    self.had_start_time.store(true, Ordering::Release);
                }
                _ => {
                    if self.had_start_time.swap(false, Ordering::AcqRel) {
                        self.ctx.set_property_string("start", "none")?;
                    }
                }
            }
        }

        let current_preset = self
            .buffer_preset
            .read()
            .map(|guard| *guard)
            .unwrap_or(self.config.buffer_preset);
        apply_buffer_options_runtime(&self.ctx, current_preset, payload.is_live);
        let stream_lavf_o = build_stream_lavf_options(Some(&payload.url));
        if let Err(err) = self
            .ctx
            .set_property_string("stream-lavf-o", &stream_lavf_o)
        {
            debug!(option = "stream-lavf-o", error = %err, "ignoring unsupported runtime stream-lavf-o option");
        }

        {
            let mut pending = self
                .pending_subtitles
                .lock()
                .map_err(|_| EngineError::Other("subtitle queue lock poisoned".to_string()))?;
            self.file_loaded.store(false, Ordering::Release);
            *pending = payload.subtitles.clone().unwrap_or_default();
        }
        self.expecting_external_audio
            .store(has_external_audio, Ordering::Release);
        self.optimistic_seeking.store(false, Ordering::Release);
        self.user_paused.store(false, Ordering::Release);
        self.buffer_hold_active.store(false, Ordering::Release);
        let load_now = Instant::now();
        if let Ok(mut watchdog) = self.hold_watchdog.lock() {
            watchdog.reset_for_load(has_external_audio, load_now);
        }
        if let Ok(mut pause_guard) = self.pause_guard.lock() {
            pause_guard.on_user_set_pause(false, false, load_now);
        }
        // Reset track selection properties to `auto` so explicit track IDs or `sid=no` from a
        // previous file never leak into the newly loaded stream.
        for track_prop in ["vid", "aid", "sid"] {
            if let Err(err) = self.ctx.set_property_string(track_prop, "auto") {
                debug!(property = track_prop, error = %err, "failed to reset track selection to auto on load");
            }
        }
        if let Err(err) = self.ctx.set_property_string("secondary-sid", "no") {
            debug!(error = %err, "failed to reset secondary-sid to no on load");
        }
        let _ = self.ctx.set_property_flag("pause", false);

        let loadfile_target = resolve_loadfile_target(&payload.url);
        self.ctx
            .command(&["loadfile", &loadfile_target, "replace"])?;

        let updated_state = {
            let mut tracker = self
                .buffering_tracker
                .lock()
                .map_err(|_| EngineError::Other("buffering tracker lock poisoned".to_string()))?;
            let already_loaded = self.file_loaded.load(Ordering::Acquire);
            if !already_loaded {
                *tracker = BufferingTracker {
                    loading_file: true,
                    expecting_external_audio: has_external_audio,
                    ..Default::default()
                };
            }
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            state.idle = false;
            state.media = Some(payload.clone());
            state.is_live = payload.is_live;
            state.secondary_sub_id = None;
            state.error = None;
            if !already_loaded {
                state.time_pos_sec = if payload.is_live {
                    0.0
                } else {
                    payload
                        .start_time_sec
                        .filter(|sec| sec.is_finite())
                        .unwrap_or(0.0)
                        .max(0.0)
                };
                state.duration_sec = 0.0;
                state.paused = false;
                let (buffering, reason) = tracker.compute(false, false, false, false);
                state.buffering = buffering;
                state.buffering_reason = reason.map(str::to_string);
                state.buffered_sec = 0.0;
                state.buffering_percent = None;
                state.eof_reached = false;
                state.tracks.clear();
                state.chapters.clear();
            }
            state.clone()
        };

        self.emit_event(EngineEvent::StateChanged {
            state: updated_state,
        });
        Ok(())
    }

    async fn set_paused(&self, paused: bool) -> Result<(), EngineError> {
        let _guard = self.op_lock.lock().await;
        let now = Instant::now();
        let was_hold_active = self.buffer_hold_active.load(Ordering::Acquire);
        let prev_user_paused = self.user_paused.load(Ordering::Acquire);

        // Force a fresh demuxer/flag poll before deciding whether Play stays in buffer hold,
        // keeping all libmpv FFI calls outside `buffering_tracker` and `state` locks.
        let fresh_poll = if !paused {
            let expecting_ext = self.expecting_external_audio.load(Ordering::Acquire);
            let ext_ready = self
                .buffering_tracker
                .lock()
                .ok()
                .is_some_and(|t| !expecting_ext || t.external_audio_ready);
            let min_ready_sec = current_min_ready_sec(&self.state, &self.buffer_preset);
            let (readiness, min_cached_sec) =
                poll_demuxer_cache_state(&self.ctx, expecting_ext, ext_ready, min_ready_sec);
            let core_idle = self.ctx.get_property_flag("core-idle").ok();
            let paused_for_cache = self.ctx.get_property_flag("paused-for-cache").ok();
            let mpv_seeking = self.ctx.get_property_flag("seeking").ok();
            let eof_reached = self.ctx.get_property_flag("eof-reached").ok();
            Some((
                readiness,
                min_cached_sec,
                core_idle,
                paused_for_cache,
                mpv_seeking,
                eof_reached,
            ))
        } else {
            None
        };

        let (need_mpv_pause, releasing_hold, prev_buffer_hold, prev_state_paused, updated_state) = {
            let mut tracker = self
                .buffering_tracker
                .lock()
                .map_err(|_| EngineError::Other("buffering tracker lock poisoned".to_string()))?;
            let prev_buffer_hold = tracker.buffer_hold;
            let mut watchdog = self
                .hold_watchdog
                .lock()
                .map_err(|_| EngineError::Other("hold watchdog lock poisoned".to_string()))?;
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            let prev_state_paused = state.paused;
            let mut opt_seeking = self.optimistic_seeking.load(Ordering::Acquire);
            self.user_paused.store(paused, Ordering::Release);

            let (need_mpv_pause, releasing_hold) = if paused {
                tracker.buffer_hold = false;
                watchdog.clear_hold();
                self.buffer_hold_active.store(false, Ordering::Release);
                (true, false)
            } else {
                let mut break_hold = false;
                if let Some((
                    readiness,
                    min_cached_sec,
                    core_idle,
                    paused_for_cache,
                    mpv_seeking,
                    eof_reached,
                )) = fresh_poll
                {
                    apply_readiness_to_tracker(&mut tracker, readiness);
                    if let Some(ci) = core_idle {
                        tracker.core_idle = ci;
                    }
                    if let Some(pfc) = paused_for_cache {
                        tracker.paused_for_cache = pfc;
                    }
                    if let Some(sk) = mpv_seeking {
                        tracker.mpv_seeking = sk;
                    }
                    if let Some(eof) = eof_reached {
                        state.eof_reached = eof;
                    }
                    let watchdog_expired = watchdog.is_expired_at(now)
                        || watchdog.observe_hold(was_hold_active, min_cached_sec, now);
                    if was_hold_active
                        && (state.eof_reached
                            || watchdog_expired
                            || (!readiness.audio_underrun
                                && !readiness.video_underrun
                                && !tracker.paused_for_cache
                                && !tracker.mpv_seeking))
                    {
                        break_hold = true;
                    }
                }
                if break_hold || watchdog.is_forced_release() {
                    tracker.buffer_hold = false;
                    tracker.audio_ready = true;
                    tracker.video_ready = true;
                    tracker.audio_underrun = false;
                    tracker.video_underrun = false;
                    if break_hold {
                        self.optimistic_seeking.store(false, Ordering::Release);
                        opt_seeking = false;
                        watchdog.clear_hold();
                    }
                    self.buffer_hold_active.store(false, Ordering::Release);
                    (false, was_hold_active)
                } else {
                    let hold = tracker.update_buffer_hold(
                        state.idle,
                        false,
                        state.eof_reached,
                        opt_seeking,
                    );
                    self.buffer_hold_active.store(hold, Ordering::Release);
                    if !hold {
                        watchdog.clear_hold();
                    }
                    (hold, was_hold_active && !hold)
                }
            };

            state.paused = paused;
            let (buffering, reason) =
                tracker.compute(state.idle, paused, state.eof_reached, opt_seeking);
            state.buffering = buffering;
            state.buffering_reason = reason.map(str::to_string);
            if !buffering {
                state.buffering_percent = None;
            }
            (
                need_mpv_pause,
                releasing_hold,
                prev_buffer_hold,
                prev_state_paused,
                state.clone(),
            )
        };

        let (prev_pause_guard, applied_intent_gen) =
            if let Ok(mut pause_guard) = self.pause_guard.lock() {
                let prev = *pause_guard;
                let applied_gen = pause_guard.on_user_set_pause(paused, releasing_hold, now);
                (Some(prev), applied_gen)
            } else {
                (None, 0)
            };
        if let Err(err) = self.ctx.set_property_flag("pause", need_mpv_pause) {
            self.user_paused.store(prev_user_paused, Ordering::Release);
            self.buffer_hold_active
                .store(was_hold_active, Ordering::Release);
            if let Ok(mut tracker) = self.buffering_tracker.lock() {
                tracker.buffer_hold = prev_buffer_hold;
            }
            if let Ok(mut state) = self.state.write() {
                state.paused = prev_state_paused;
            }
            if let Some(prev) = prev_pause_guard {
                if let Ok(mut pause_guard) = self.pause_guard.lock() {
                    if pause_guard.intent_gen == applied_intent_gen {
                        *pause_guard = prev;
                    }
                }
            }
            return Err(err);
        }

        self.emit_event(EngineEvent::Paused { paused });
        self.emit_event(EngineEvent::StateChanged {
            state: updated_state,
        });
        Ok(())
    }

    async fn seek(&self, time_sec: f64, relative: bool) -> Result<(), EngineError> {
        if !time_sec.is_finite() {
            return Err(EngineError::InvalidArgument(
                "seek timestamp must be finite".to_string(),
            ));
        }
        if !relative && time_sec < 0.0 {
            return Err(EngineError::InvalidArgument(
                "absolute seek timestamp must be >= 0".to_string(),
            ));
        }

        // Do not hold `op_lock` across seek dispatch, and use `command_async` so a busy
        // demuxer/VO can never starve `set_paused`, `close_media`, or modifier updates.
        let (outside_buffer, next_pos, prev_pos) = {
            let state = self
                .state
                .read()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            if state.idle {
                return Err(EngineError::NoActiveMedia);
            }
            let next_pos =
                compute_seek_target_pos(state.time_pos_sec, state.duration_sec, time_sec, relative);
            let outside = should_trigger_optimistic_seek(
                state.media.as_ref().map(|m| m.url.as_str()),
                state.time_pos_sec,
                state.buffered_sec,
                next_pos,
            );
            (outside, next_pos, state.time_pos_sec)
        };

        let mut prev_ready = None;
        let mut prev_watchdog = None;
        let seq = self.seek_seq.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        if outside_buffer {
            self.optimistic_seeking.store(true, Ordering::Release);
            if let Ok(mut tracker) = self.buffering_tracker.lock() {
                prev_ready = Some((tracker.audio_ready, tracker.video_ready));
                tracker.audio_ready = false;
                tracker.video_ready = false;
            }
            if let Ok(mut watchdog) = self.hold_watchdog.lock() {
                prev_watchdog = Some(*watchdog);
                watchdog.reset_for_seek();
            }
        } else if let Ok(mut watchdog) = self.hold_watchdog.lock() {
            watchdog.clear_forced_release();
        }

        let mode = if relative { "relative" } else { "absolute" };
        let userdata = SEEK_COMMAND_REPLY_TAG | (seq & !SEEK_COMMAND_REPLY_TAG);
        if let Err(err) = self
            .ctx
            .command_async(userdata, &["seek", &format!("{time_sec:.6}"), mode])
        {
            if outside_buffer && self.seek_seq.load(Ordering::Acquire) == seq {
                self.optimistic_seeking.store(false, Ordering::Release);
                if let Some((audio_ready, video_ready)) = prev_ready {
                    if let Ok(mut tracker) = self.buffering_tracker.lock() {
                        tracker.audio_ready = audio_ready;
                        tracker.video_ready = video_ready;
                    }
                }
                if let Some(watchdog_snapshot) = prev_watchdog {
                    if let Ok(mut watchdog) = self.hold_watchdog.lock() {
                        watchdog.restore_from_seek(&watchdog_snapshot);
                    }
                }
            }
            return Err(err);
        }

        let reset_buffer_cursor = outside_buffer || next_pos + 0.5 < prev_pos;
        let (pos, dur, buffered, opt_state) = {
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            state.time_pos_sec =
                compute_seek_target_pos(state.time_pos_sec, state.duration_sec, time_sec, relative);
            if reset_buffer_cursor {
                state.buffered_sec = state.time_pos_sec;
            }
            state.eof_reached = false;
            let opt_state = if outside_buffer && self.optimistic_seeking.load(Ordering::Acquire) {
                state.buffering = true;
                state.buffering_reason = Some("Seeking…".to_string());
                Some(state.clone())
            } else {
                None
            };
            (
                state.time_pos_sec,
                state.duration_sec,
                state.buffered_sec,
                opt_state,
            )
        };

        if let Some(updated_state) = opt_state {
            self.emit_event(EngineEvent::StateChanged {
                state: updated_state,
            });
        }
        self.emit_event(EngineEvent::TimePos {
            time_pos_sec: pos,
            duration_sec: if dur > 0.0 { Some(dur) } else { None },
            buffered_sec: Some(buffered),
        });
        Ok(())
    }

    async fn frame_step(&self, direction: FrameStepDirection) -> Result<(), EngineError> {
        let _guard = self.op_lock.lock().await;
        {
            let state = self
                .state
                .read()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            if state.idle {
                return Err(EngineError::NoActiveMedia);
            }
        }

        let cmd = match direction {
            FrameStepDirection::Forward => "frame-step",
            FrameStepDirection::Backward => "frame-back-step",
        };
        self.ctx.command(&[cmd])?;
        self.user_paused.store(true, Ordering::Release);
        self.buffer_hold_active.store(false, Ordering::Release);

        let updated_state = {
            let mut tracker = self
                .buffering_tracker
                .lock()
                .map_err(|_| EngineError::Other("buffering tracker lock poisoned".to_string()))?;
            tracker.buffer_hold = false;
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            state.paused = true;
            let (buffering, reason) = tracker.compute(
                state.idle,
                true,
                state.eof_reached,
                self.optimistic_seeking.load(Ordering::Acquire),
            );
            state.buffering = buffering;
            state.buffering_reason = reason.map(str::to_string);
            if !buffering {
                state.buffering_percent = None;
            }
            state.clone()
        };

        self.emit_event(EngineEvent::Paused { paused: true });
        self.emit_event(EngineEvent::StateChanged {
            state: updated_state,
        });
        Ok(())
    }

    async fn apply_modifiers(
        &self,
        patch: PartialVideoModifiers,
    ) -> Result<VideoModifiers, EngineError> {
        let _guard = self.op_lock.lock().await;
        let auto_crop_requested = matches!(patch.crop, Some(CropSetting::Auto));

        let (prev, next) = {
            let state = self
                .state
                .read()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            let prev = state.modifiers.clone();
            let next = prev.merge(&patch).clamp();
            (prev, next)
        };

        let ops = build_modifier_ops(Some(&prev), &next, Some(&self.config.shader_dir));
        self.apply_ops(&ops)?;
        self.sync_silence_log_level(next.silence_skip.enabled)?;

        let (speed_changed, updated_state) = {
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            let speed_changed = (state.modifiers.speed - next.speed).abs() > f64::EPSILON;
            state.modifiers = next.clone();
            if speed_changed && !state.silence_active && !state.hold_boost_active {
                state.effective_speed = next.speed;
            }
            (speed_changed, state.clone())
        };

        if speed_changed {
            self.emit_event(EngineEvent::Speed {
                speed: updated_state.modifiers.speed,
                effective_speed: updated_state.effective_speed,
            });
        }
        self.emit_event(EngineEvent::StateChanged {
            state: updated_state.clone(),
        });

        if auto_crop_requested && !updated_state.idle {
            let _ = self.detect_crop_inner().await?;
            return Ok(self.snapshot_state().modifiers);
        }

        Ok(next)
    }

    async fn reset_modifiers(&self) -> Result<VideoModifiers, EngineError> {
        let _guard = self.op_lock.lock().await;
        let prev = self.snapshot_state().modifiers;
        let next = VideoModifiers::default();

        let ops = build_modifier_ops(Some(&prev), &next, Some(&self.config.shader_dir));
        self.apply_ops(&ops)?;
        self.sync_silence_log_level(next.silence_skip.enabled)?;

        let updated_state = {
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            state.modifiers = next.clone();
            state.effective_speed = next.speed;
            state.silence_active = false;
            state.hold_boost_active = false;
            state.clone()
        };

        self.emit_event(EngineEvent::Speed {
            speed: next.speed,
            effective_speed: next.speed,
        });
        self.emit_event(EngineEvent::StateChanged {
            state: updated_state,
        });
        Ok(next)
    }

    async fn set_speed(&self, speed: f64) -> Result<(), EngineError> {
        let clamped = if speed.is_finite() {
            speed.clamp(SPEED_MIN, SPEED_MAX)
        } else {
            return Err(EngineError::InvalidArgument(
                "playback speed must be finite".to_string(),
            ));
        };

        let _guard = self.op_lock.lock().await;
        self.ctx.set_property_f64("speed", clamped)?;

        let updated_state = {
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            state.modifiers.speed = clamped;
            if !state.silence_active && !state.hold_boost_active {
                state.effective_speed = clamped;
            }
            state.clone()
        };

        self.emit_event(EngineEvent::Speed {
            speed: updated_state.modifiers.speed,
            effective_speed: updated_state.effective_speed,
        });
        self.emit_event(EngineEvent::StateChanged {
            state: updated_state,
        });
        Ok(())
    }

    async fn set_effective_speed(
        &self,
        effective_speed: f64,
        silence_active: bool,
        hold_boost_active: bool,
    ) -> Result<(), EngineError> {
        if !effective_speed.is_finite() {
            return Err(EngineError::InvalidArgument(
                "effective speed must be finite".to_string(),
            ));
        }
        let clamped = effective_speed.clamp(SPEED_MIN, 16.0);
        let _guard = self.op_lock.lock().await;
        self.ctx.set_property_f64("speed", clamped)?;

        let updated_state = {
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            state.effective_speed = clamped;
            state.silence_active = silence_active;
            state.hold_boost_active = hold_boost_active;
            state.clone()
        };

        self.emit_event(EngineEvent::Speed {
            speed: updated_state.modifiers.speed,
            effective_speed: updated_state.effective_speed,
        });
        self.emit_event(EngineEvent::StateChanged {
            state: updated_state,
        });
        Ok(())
    }

    async fn set_zoom_pan(&self, zoom: f64, pan_x: f64, pan_y: f64) -> Result<(), EngineError> {
        let patch = PartialVideoModifiers {
            zoom: Some(zoom),
            pan_x: Some(pan_x),
            pan_y: Some(pan_y),
            ..Default::default()
        };
        let _ = self.apply_modifiers(patch).await?;
        Ok(())
    }

    async fn select_track(
        &self,
        track_type: TrackType,
        track_id: Option<u64>,
    ) -> Result<(), EngineError> {
        let _guard = self.op_lock.lock().await;
        let prop = match track_type {
            TrackType::Video => "vid",
            TrackType::Audio => "aid",
            TrackType::Sub => "sid",
        };
        let id_i64 = match track_id {
            Some(id) => Some(i64::try_from(id).map_err(|_| {
                EngineError::InvalidArgument(format!("track id {id} overflows i64"))
            })?),
            None => None,
        };
        let clears_secondary = track_type == TrackType::Sub
            && track_id.is_some()
            && self
                .state
                .read()
                .map(|st| st.secondary_sub_id == track_id)
                .unwrap_or(false);
        let mut cleared_secondary_in_mpv = false;
        if clears_secondary {
            match self.ctx.set_property_string("secondary-sid", "no") {
                Ok(()) => cleared_secondary_in_mpv = true,
                Err(err) => {
                    debug!(error = %err, "failed to clear conflicting secondary-sid before setting primary sid");
                }
            }
        }
        match id_i64 {
            Some(id_val) => {
                if let Err(err) = self.ctx.set_property_i64(prop, id_val) {
                    if cleared_secondary_in_mpv {
                        if let Ok(mut state) = self.state.write() {
                            if state.secondary_sub_id == track_id {
                                state.secondary_sub_id = None;
                            }
                        }
                    }
                    return Err(err);
                }
            }
            None => {
                self.ctx.set_property_string(prop, "no")?;
            }
        }

        let (tracks, updated_state) = {
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            if clears_secondary {
                state.secondary_sub_id = None;
            }
            for track in &mut state.tracks {
                if track.track_type == track_type {
                    track.selected = track_id == Some(track.id);
                }
            }
            (state.tracks.clone(), state.clone())
        };

        self.emit_event(EngineEvent::TracksChanged { tracks });
        self.emit_event(EngineEvent::StateChanged {
            state: updated_state,
        });
        Ok(())
    }

    async fn select_secondary_subtitle(&self, track_id: Option<u64>) -> Result<(), EngineError> {
        let _guard = self.op_lock.lock().await;
        if let Some(id) = track_id {
            let conflicts_primary = self
                .state
                .read()
                .map(|st| {
                    st.tracks
                        .iter()
                        .any(|t| t.track_type == TrackType::Sub && t.selected && t.id == id)
                })
                .unwrap_or(false);
            if conflicts_primary {
                return Err(EngineError::InvalidArgument(
                    "secondary subtitle cannot match the active primary subtitle".to_string(),
                ));
            }
            let id_i64 = i64::try_from(id).map_err(|_| {
                EngineError::InvalidArgument(format!("secondary track id {id} overflows i64"))
            })?;
            self.ctx.set_property_i64("secondary-sid", id_i64)?;
        } else {
            self.ctx.set_property_string("secondary-sid", "no")?;
        }

        let updated_state = {
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            state.secondary_sub_id = track_id;
            state.clone()
        };
        self.emit_event(EngineEvent::StateChanged {
            state: updated_state,
        });
        Ok(())
    }

    async fn set_effective_sub_scale(&self, scale: f64) -> Result<(), EngineError> {
        if !scale.is_finite() {
            return Err(EngineError::InvalidArgument(
                "subtitle scale must be finite".to_string(),
            ));
        }
        let clamped = scale.clamp(crate::types::SUB_SCALE_MIN, crate::types::SUB_SCALE_MAX);
        let _guard = self.op_lock.lock().await;
        self.ctx.set_property_f64("sub-scale", clamped)?;
        if let Err(err) = self.ctx.set_property_f64("secondary-sub-scale", clamped) {
            if matches!(
                err,
                EngineError::Mpv {
                    code: MPV_ERROR_OPTION_NOT_FOUND | MPV_ERROR_PROPERTY_NOT_FOUND,
                    ..
                }
            ) {
                debug!("secondary-sub-scale unsupported by this libmpv version");
            } else {
                return Err(err);
            }
        }
        Ok(())
    }

    async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), EngineError> {
        if subtitle.url.trim().is_empty() {
            return Err(EngineError::InvalidArgument(
                "subtitle URL cannot be empty".to_string(),
            ));
        }

        let _guard = self.op_lock.lock().await;
        {
            let mut pending = self
                .pending_subtitles
                .lock()
                .map_err(|_| EngineError::Other("subtitle queue lock poisoned".to_string()))?;
            if !self.file_loaded.load(Ordering::Acquire) {
                pending.push(subtitle);
                return Ok(());
            }
        }
        add_subtitle_to_ctx(&self.ctx, &subtitle)?;
        self.refresh_tracks_after_external_add()?;

        Ok(())
    }

    async fn add_audio_track(
        &self,
        url: String,
        title: Option<String>,
        lang: Option<String>,
    ) -> Result<(), EngineError> {
        let trimmed_url = url.trim().to_string();
        if trimmed_url.is_empty() {
            return Err(EngineError::InvalidArgument(
                "audio URL cannot be empty".to_string(),
            ));
        }
        let clean_title = title.as_deref().unwrap_or("").trim().to_string();
        let clean_lang = lang.as_deref().unwrap_or("").trim().to_string();

        let _guard = self.op_lock.lock().await;
        {
            let mut pending = self
                .pending_audio
                .lock()
                .map_err(|_| EngineError::Other("audio queue lock poisoned".to_string()))?;
            if !self.file_loaded.load(Ordering::Acquire) {
                *pending = Some(PendingAudioTrack {
                    url: trimmed_url,
                    title: clean_title,
                    lang: clean_lang,
                });
                return Ok(());
            }
        }
        add_audio_to_ctx(&self.ctx, &trimmed_url, &clean_title, &clean_lang)?;
        self.refresh_tracks_after_external_add()?;

        Ok(())
    }

    async fn detect_crop(&self) -> Result<CropRect, EngineError> {
        let _guard = self.op_lock.lock().await;
        self.detect_crop_inner().await
    }

    async fn clear_crop(&self) -> Result<VideoModifiers, EngineError> {
        let _guard = self.op_lock.lock().await;
        let cmd = build_crop_filter_command(None);
        let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
        execute_mpv_op_ignore_absent_remove(&self.ctx, &refs)?;

        let updated_state = {
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            state.modifiers.crop = None;
            state.clone()
        };

        self.emit_event(EngineEvent::StateChanged {
            state: updated_state.clone(),
        });
        Ok(updated_state.modifiers)
    }

    async fn state(&self) -> PlaybackState {
        self.snapshot_state()
    }

    async fn close_media(&self) -> Result<(), EngineError> {
        let _guard = self.op_lock.lock().await;
        if let Ok(mut pending) = self.pending_subtitles.lock() {
            pending.clear();
            self.file_loaded.store(false, Ordering::Release);
        } else {
            self.file_loaded.store(false, Ordering::Release);
        }
        if let Ok(mut pending_audio) = self.pending_audio.lock() {
            *pending_audio = None;
        }
        self.expecting_external_audio
            .store(false, Ordering::Release);
        self.optimistic_seeking.store(false, Ordering::Release);
        self.user_paused.store(false, Ordering::Release);
        self.buffer_hold_active.store(false, Ordering::Release);
        if let Ok(mut watchdog) = self.hold_watchdog.lock() {
            watchdog.reset_for_load(false, Instant::now());
        }
        if let Ok(mut pause_guard) = self.pause_guard.lock() {
            pause_guard.on_user_set_pause(false, false, Instant::now());
        }
        if self.had_external_audio.swap(false, Ordering::AcqRel) {
            let _ = self.ctx.set_property_string("audio-files", "");
        }
        for track_prop in ["vid", "aid", "sid"] {
            let _ = self.ctx.set_property_string(track_prop, "auto");
        }
        let _ = self.ctx.set_property_string("secondary-sid", "no");
        self.ctx.command(&["stop"])?;

        let (last_pos, last_url, updated_state) = {
            if let Ok(mut tracker) = self.buffering_tracker.lock() {
                *tracker = BufferingTracker::default();
            }
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            let last_pos = state.time_pos_sec;
            let last_url = state.media.as_ref().map(|m| m.url.clone());
            state.idle = true;
            state.media = None;
            state.time_pos_sec = 0.0;
            state.duration_sec = 0.0;
            state.paused = false;
            state.buffering = false;
            state.buffering_reason = None;
            state.loading = false;
            state.is_live = false;
            state.buffered_sec = 0.0;
            state.buffering_percent = None;
            state.eof_reached = false;
            state.tracks.clear();
            state.secondary_sub_id = None;
            state.chapters.clear();
            state.skip_segments.clear();
            state.error = None;
            (last_pos, last_url, state.clone())
        };

        self.emit_event(EngineEvent::Closed {
            last_time_pos_sec: last_pos,
            url: last_url,
        });
        self.emit_event(EngineEvent::StateChanged {
            state: updated_state,
        });
        Ok(())
    }

    async fn set_buffer_preset(&self, preset: BufferPreset) -> Result<(), EngineError> {
        let _guard = self.op_lock.lock().await;
        if let Ok(mut guard) = self.buffer_preset.write() {
            *guard = preset;
        }
        let is_live = self
            .state
            .read()
            .map(|state| state.is_live)
            .unwrap_or(false);
        apply_buffer_options_runtime(&self.ctx, preset, is_live);
        Ok(())
    }

    fn subscribe_events(&self) -> broadcast::Receiver<EngineEvent> {
        self.events_tx.subscribe()
    }
}

fn apply_buffer_options_runtime(ctx: &MpvContext, preset: BufferPreset, is_live: bool) {
    for (opt_name, opt_val) in build_buffer_options(preset, is_live) {
        if let Err(prop_err) = ctx.set_property_string(opt_name, &opt_val) {
            if let Err(opt_err) = ctx.set_option_string(opt_name, &opt_val) {
                debug!(
                    option = opt_name,
                    value = %opt_val,
                    prop_error = %prop_err,
                    opt_error = %opt_err,
                    "ignoring unsupported runtime mpv buffer option"
                );
            }
        }
    }
}

#[inline]
fn compute_buffered_sec(time_pos_sec: f64, cache_duration_sec: f64, duration_sec: f64) -> f64 {
    let raw_end = time_pos_sec + cache_duration_sec.max(0.0);
    if duration_sec > 0.0 {
        raw_end.min(duration_sec)
    } else {
        raw_end
    }
}

fn add_subtitle_to_ctx(ctx: &MpvContext, subtitle: &SubtitleInput) -> Result<(), EngineError> {
    let flag = if subtitle.is_default == Some(true) {
        "select"
    } else {
        "auto"
    };
    ctx.command(&[
        "sub-add",
        &subtitle.url,
        flag,
        &subtitle.label,
        &subtitle.lang,
    ])
}

fn build_audio_add_args<'a>(url: &'a str, title: &'a str, lang: &'a str) -> Vec<&'a str> {
    let mut args = vec!["audio-add", url, "select"];
    if !title.is_empty() || !lang.is_empty() {
        args.push(title);
        if !lang.is_empty() {
            args.push(lang);
        }
    }
    args
}

fn add_audio_to_ctx(
    ctx: &MpvContext,
    url: &str,
    title: &str,
    lang: &str,
) -> Result<(), EngineError> {
    let args = build_audio_add_args(url, title, lang);
    ctx.command(&args)
}

impl LibMpvEngine {
    fn refresh_tracks_after_external_add(&self) -> Result<(), EngineError> {
        if let Ok(Some(json_tracks)) = self.ctx.get_property_string("track-list") {
            if let Ok((tracks, parsed_sec)) = parse_mpv_track_list_with_secondary(&json_tracks) {
                let current_sec = self.state.read().ok().and_then(|s| s.secondary_sub_id);
                let verified_sec = verify_secondary_sub_id_live(&self.ctx, current_sec, parsed_sec);
                let (clear_secondary, updated_state) = {
                    let mut state = self
                        .state
                        .write()
                        .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
                    let (next_sec, clear_secondary) =
                        reconcile_secondary_sub_id(state.secondary_sub_id, &tracks, verified_sec);
                    state.secondary_sub_id = next_sec;
                    state.tracks = tracks.clone();
                    (clear_secondary, state.clone())
                };
                if clear_secondary {
                    if let Err(err) = self.ctx.set_property_string("secondary-sid", "no") {
                        debug!(error = %err, "failed to clear stale secondary-sid after track refresh");
                    }
                }
                self.emit_event(EngineEvent::TracksChanged { tracks });
                self.emit_event(EngineEvent::StateChanged {
                    state: updated_state,
                });
            }
        }
        Ok(())
    }
}

fn verify_secondary_sub_id_live(
    ctx: &MpvContext,
    current: Option<u64>,
    parsed_secondary: Option<u64>,
) -> Option<u64> {
    let sec_id = parsed_secondary?;
    if current == Some(sec_id) {
        return Some(sec_id);
    }
    match ctx.get_property_string("secondary-sid").ok().flatten() {
        Some(raw) if raw.trim().parse::<u64>().ok() == Some(sec_id) => Some(sec_id),
        _ => None,
    }
}

fn reconcile_secondary_sub_id(
    current: Option<u64>,
    tracks: &[TrackInfo],
    parsed_secondary: Option<u64>,
) -> (Option<u64>, bool) {
    if let Some(sec_id) = parsed_secondary {
        if !secondary_sub_needs_clear(Some(sec_id), tracks) {
            return (Some(sec_id), false);
        }
    }
    if secondary_sub_needs_clear(current, tracks) {
        (None, true)
    } else {
        (current, false)
    }
}

fn secondary_sub_needs_clear(secondary_sub_id: Option<u64>, tracks: &[TrackInfo]) -> bool {
    let Some(sec_id) = secondary_sub_id else {
        return false;
    };
    let mut found = false;
    for track in tracks {
        if track.track_type == TrackType::Sub && track.id == sec_id {
            if track.selected {
                return true;
            }
            found = true;
        }
    }
    !found
}

fn execute_mpv_op(ctx: &MpvContext, op: &MpvOp) -> Result<(), EngineError> {
    match op {
        MpvOp::SetPropertyString { name, value } => match ctx.set_property_string(name, value) {
            Err(EngineError::Mpv {
                code: MPV_ERROR_OPTION_NOT_FOUND | MPV_ERROR_PROPERTY_NOT_FOUND,
                ..
            }) if matches!(
                name.as_str(),
                "sub-border-style" | "secondary-sub-ass-override"
            ) =>
            {
                debug!(property = %name, "subtitle option unsupported by this libmpv version");
                Ok(())
            }
            Err(EngineError::Mpv {
                code: MPV_ERROR_OPTION_ERROR | MPV_ERROR_OPTION_FORMAT,
                ..
            }) if name == "sub-border-style" && value == "background-box" => {
                debug!(
                    property = %name,
                    "sub-border-style=background-box rejected; falling back to opaque-box"
                );
                ctx.set_property_string(name, "opaque-box")
            }
            other => other,
        },
        MpvOp::SetPropertyF64 { name, value } => match ctx.set_property_f64(name, *value) {
            Err(EngineError::Mpv {
                code: MPV_ERROR_OPTION_NOT_FOUND | MPV_ERROR_PROPERTY_NOT_FOUND,
                ..
            }) if matches!(name.as_str(), "secondary-sub-pos" | "secondary-sub-scale") => {
                debug!(property = %name, "secondary subtitle property unsupported by this libmpv version");
                Ok(())
            }
            other => other,
        },
        MpvOp::SetPropertyI64 { name, value } => ctx.set_property_i64(name, *value),
        MpvOp::Command(args) => {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            if is_filter_remove_cmd(&refs) {
                execute_mpv_op_ignore_absent_remove(ctx, &refs)
            } else {
                ctx.command(&refs)
            }
        }
    }
}

fn is_filter_remove_cmd(args: &[&str]) -> bool {
    args.len() >= 2 && (args[0] == "af" || args[0] == "vf") && args[1] == "remove"
}

fn execute_mpv_op_ignore_absent_remove(ctx: &MpvContext, args: &[&str]) -> Result<(), EngineError> {
    match ctx.command(args) {
        Ok(()) => Ok(()),
        Err(EngineError::Mpv { code, message }) => {
            debug!(?args, code, %message, "ignoring mpv filter remove on absent label");
            Ok(())
        }
        Err(other) => Err(other),
    }
}

#[inline]
fn tracks_have_audio(tracks: &[TrackInfo]) -> bool {
    tracks.iter().any(|t| t.track_type == TrackType::Audio)
}

fn current_min_ready_sec(
    state: &Arc<RwLock<PlaybackState>>,
    buffer_preset: &RwLock<BufferPreset>,
) -> f64 {
    let preset = buffer_preset
        .read()
        .map(|g| *g)
        .unwrap_or(BufferPreset::Balanced);
    if let Ok(guard) = state.read() {
        target_resume_buffer_sec(
            preset,
            guard.is_live,
            guard.duration_sec,
            guard.time_pos_sec,
        )
    } else {
        target_resume_buffer_sec(preset, false, 0.0, 0.0)
    }
}

fn poll_demuxer_cache_state(
    ctx: &MpvContext,
    expecting_external_audio: bool,
    external_audio_ready: bool,
    min_ready_sec: f64,
) -> (DemuxerCacheReadiness, Option<f64>) {
    ctx.get_property_string("demuxer-cache-state")
        .ok()
        .flatten()
        .map_or_else(
            || (DemuxerCacheReadiness::default(), None),
            |json| {
                parse_demuxer_cache_state(
                    &json,
                    expecting_external_audio,
                    external_audio_ready,
                    min_ready_sec,
                )
            },
        )
}

fn apply_readiness_to_tracker(tracker: &mut BufferingTracker, readiness: DemuxerCacheReadiness) {
    tracker.audio_underrun = readiness.audio_underrun;
    tracker.video_underrun = readiness.video_underrun;
    tracker.audio_ready = readiness.audio_ready;
    tracker.video_ready = readiness.video_ready;
}

fn should_clear_optimistic_seek_with_hold(
    tracker: &BufferingTracker,
    idle: bool,
    user_paused: bool,
    buffer_hold_active: bool,
    eof_reached: bool,
    has_cache: bool,
) -> bool {
    tracker.should_clear_optimistic_seek(
        idle,
        user_paused || buffer_hold_active,
        eof_reached,
        has_cache,
    )
}

#[allow(clippy::too_many_arguments)]
fn compute_buffer_hold_transition(
    state: &Arc<RwLock<PlaybackState>>,
    tracker: &mut BufferingTracker,
    optimistic_seeking: &AtomicBool,
    user_paused: &AtomicBool,
    buffer_hold_active: &AtomicBool,
    hold_watchdog: &std::sync::Mutex<HoldWatchdog>,
    pause_guard: &std::sync::Mutex<PauseGuard>,
    min_cached_sec: Option<f64>,
    now: Instant,
) -> Option<bool> {
    let opt_seeking = optimistic_seeking.load(Ordering::Acquire);
    let user_is_paused = user_paused.load(Ordering::Acquire);
    let (idle, eof) = state
        .read()
        .map(|g| (g.idle, g.eof_reached))
        .unwrap_or((false, false));

    let prev_hold = buffer_hold_active.load(Ordering::Acquire);
    let mut forced_release = false;
    let mut watchdog_expired = false;
    if let Ok(mut watchdog) = hold_watchdog.lock() {
        watchdog_expired = watchdog.observe_hold(prev_hold || opt_seeking, min_cached_sec, now);
        forced_release = watchdog.is_forced_release();
    }

    let next_hold = if watchdog_expired || forced_release {
        if watchdog_expired {
            optimistic_seeking.store(false, Ordering::Release);
            tracker.audio_ready = true;
            tracker.video_ready = true;
            tracker.audio_underrun = false;
            tracker.video_underrun = false;
        }
        tracker.buffer_hold = false;
        false
    } else {
        tracker.update_buffer_hold(idle, user_is_paused, eof, opt_seeking)
    };

    let prev_swapped = buffer_hold_active.swap(next_hold, Ordering::AcqRel);
    if next_hold != prev_swapped {
        if next_hold {
            Some(true)
        } else if !user_is_paused {
            if let Ok(mut pg) = pause_guard.lock() {
                pg.mark_unhold_sent(now);
            }
            Some(false)
        } else {
            None
        }
    } else {
        None
    }
}

fn sync_buffering_state(
    state: &Arc<RwLock<PlaybackState>>,
    tracker: &BufferingTracker,
    optimistic_seeking: &AtomicBool,
    events_tx: &broadcast::Sender<EngineEvent>,
    last_emitted_buffering_pct: &mut Option<u8>,
) {
    let snapshot = if let Ok(mut guard) = state.write() {
        let opt_seeking = optimistic_seeking.load(Ordering::Acquire);
        let (next_buffering, next_reason_str) =
            tracker.compute(guard.idle, guard.paused, guard.eof_reached, opt_seeking);
        let next_reason = next_reason_str.map(str::to_string);
        let had_percent = guard.buffering_percent.is_some();
        let changed = guard.buffering != next_buffering
            || guard.buffering_reason != next_reason
            || (!next_buffering && had_percent);
        guard.buffering = next_buffering;
        guard.buffering_reason = next_reason;
        if !next_buffering {
            guard.buffering_percent = None;
            *last_emitted_buffering_pct = None;
        }
        if changed {
            Some(guard.clone())
        } else {
            None
        }
    } else {
        None
    };
    if let Some(snapshot) = snapshot {
        let _ = events_tx.send(EngineEvent::StateChanged { state: snapshot });
    }
}

#[allow(clippy::too_many_arguments)]
fn poll_and_reconcile_hold(
    ctx: &MpvContext,
    state: &Arc<RwLock<PlaybackState>>,
    buffer_preset: &Arc<RwLock<BufferPreset>>,
    buffering_tracker: &Arc<std::sync::Mutex<BufferingTracker>>,
    expecting_external_audio: &AtomicBool,
    optimistic_seeking: &AtomicBool,
    user_paused: &AtomicBool,
    buffer_hold_active: &AtomicBool,
    hold_watchdog: &std::sync::Mutex<HoldWatchdog>,
    pause_guard: &std::sync::Mutex<PauseGuard>,
    events_tx: &broadcast::Sender<EngineEvent>,
    last_emitted_buffering_pct: &mut Option<u8>,
    last_cache_state_poll: &mut Option<Instant>,
    now: Instant,
) {
    let expecting_ext = expecting_external_audio.load(Ordering::Acquire);
    let ext_ready = buffering_tracker
        .lock()
        .ok()
        .is_some_and(|t| !expecting_ext || t.external_audio_ready);
    let min_ready_sec = current_min_ready_sec(state, buffer_preset);
    let (readiness, min_cached_sec) =
        poll_demuxer_cache_state(ctx, expecting_ext, ext_ready, min_ready_sec);
    let core_idle = ctx.get_property_flag("core-idle").ok();
    let paused_for_cache = ctx.get_property_flag("paused-for-cache").ok();
    let mpv_seeking = ctx.get_property_flag("seeking").ok();
    let eof_flag = ctx.get_property_flag("eof-reached").ok();
    let cache_dur_opt = ctx
        .get_property_f64("demuxer-cache-duration")
        .ok()
        .filter(|d| d.is_finite());
    *last_cache_state_poll = Some(now);

    let (emit_eof, idle_val, eof_val, is_local) = {
        let mut emit_eof = false;
        let mut idle_val = false;
        let mut eof_val = false;
        let mut is_local = false;
        if let Ok(mut guard) = state.write() {
            if let Some(cache_dur) = cache_dur_opt {
                if !mpv_seeking.unwrap_or(false) {
                    guard.buffered_sec =
                        compute_buffered_sec(guard.time_pos_sec, cache_dur, guard.duration_sec);
                }
            }
            if let Some(eof) = eof_flag {
                if eof && !guard.eof_reached && !guard.idle {
                    emit_eof = true;
                }
                guard.eof_reached = eof;
                if eof {
                    optimistic_seeking.store(false, Ordering::Release);
                }
            }
            idle_val = guard.idle;
            eof_val = guard.eof_reached;
            is_local = guard.media.as_ref().is_some_and(|m| is_file_url(&m.url));
        }
        (emit_eof, idle_val, eof_val, is_local)
    };
    if emit_eof {
        let _ = events_tx.send(EngineEvent::Eof { reason_error: None });
    }

    let mpv_pause_cmd = if let Ok(mut tracker) = buffering_tracker.lock() {
        apply_readiness_to_tracker(&mut tracker, readiness);
        if let Some(ci) = core_idle {
            tracker.core_idle = ci;
        }
        if let Some(pfc) = paused_for_cache {
            tracker.paused_for_cache = pfc;
        }
        if let Some(sk) = mpv_seeking {
            tracker.mpv_seeking = sk;
        }
        let user_is_paused = user_paused.load(Ordering::Acquire);
        let hold_is_active = buffer_hold_active.load(Ordering::Acquire);
        if optimistic_seeking.load(Ordering::Acquire)
            && should_clear_optimistic_seek_with_hold(
                &tracker,
                idle_val,
                user_is_paused,
                hold_is_active,
                eof_val,
                !is_local && cache_dur_opt.is_some(),
            )
        {
            optimistic_seeking.store(false, Ordering::Release);
        }
        let cmd = compute_buffer_hold_transition(
            state,
            &mut tracker,
            optimistic_seeking,
            user_paused,
            buffer_hold_active,
            hold_watchdog,
            pause_guard,
            min_cached_sec,
            now,
        );
        sync_buffering_state(
            state,
            &tracker,
            optimistic_seeking,
            events_tx,
            last_emitted_buffering_pct,
        );
        cmd
    } else {
        None
    };

    if let Some(paused) = mpv_pause_cmd {
        let _ = ctx.set_property_flag("pause", paused);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_mpv_event_loop(
    ctx: &MpvContext,
    state: &Arc<RwLock<PlaybackState>>,
    buffer_preset: &Arc<RwLock<BufferPreset>>,
    pending_subtitles: &Arc<std::sync::Mutex<Vec<SubtitleInput>>>,
    pending_audio: &Arc<std::sync::Mutex<Option<PendingAudioTrack>>>,
    buffering_tracker: &Arc<std::sync::Mutex<BufferingTracker>>,
    file_loaded: &Arc<AtomicBool>,
    expecting_external_audio: &Arc<AtomicBool>,
    optimistic_seeking: &Arc<AtomicBool>,
    user_paused: &Arc<AtomicBool>,
    buffer_hold_active: &Arc<AtomicBool>,
    hold_watchdog: &Arc<std::sync::Mutex<HoldWatchdog>>,
    pause_guard: &Arc<std::sync::Mutex<PauseGuard>>,
    events_tx: &broadcast::Sender<EngineEvent>,
    shutdown: &Arc<AtomicBool>,
) {
    let mut last_emitted_buffering_pct: Option<u8> = None;
    let mut last_cache_state_poll: Option<Instant> = None;

    while !shutdown.load(Ordering::Relaxed) {
        let ev = ctx.wait_event(0.25);
        match ev {
            RawMpvEvent::None => {
                let now = Instant::now();
                let expecting_ext = expecting_external_audio.load(Ordering::Acquire);
                if expecting_ext {
                    let has_audio = state
                        .read()
                        .ok()
                        .is_some_and(|g| tracks_have_audio(&g.tracks));
                    let timed_out = hold_watchdog
                        .lock()
                        .ok()
                        .is_some_and(|mut w| w.observe_external_audio(true, has_audio, now));
                    if timed_out {
                        warn!(
                            timeout_sec = EXTERNAL_AUDIO_WAIT_TIMEOUT.as_secs(),
                            "external audio track timed out; falling back to video-only playback"
                        );
                        expecting_external_audio.store(false, Ordering::Release);
                        let mpv_pause_cmd = if let Ok(mut tracker) = buffering_tracker.lock() {
                            tracker.expecting_external_audio = false;
                            tracker.external_audio_ready = true;
                            let cmd = compute_buffer_hold_transition(
                                state,
                                &mut tracker,
                                optimistic_seeking,
                                user_paused,
                                buffer_hold_active,
                                hold_watchdog,
                                pause_guard,
                                None,
                                now,
                            );
                            sync_buffering_state(
                                state,
                                &tracker,
                                optimistic_seeking,
                                events_tx,
                                &mut last_emitted_buffering_pct,
                            );
                            cmd
                        } else {
                            None
                        };
                        if let Some(paused) = mpv_pause_cmd {
                            let _ = ctx.set_property_flag("pause", paused);
                        }
                    }
                }
                if (buffer_hold_active.load(Ordering::Acquire)
                    || optimistic_seeking.load(Ordering::Acquire))
                    && last_cache_state_poll
                        .is_none_or(|t| t.elapsed() >= DEMUXER_CACHE_POLL_INTERVAL)
                {
                    poll_and_reconcile_hold(
                        ctx,
                        state,
                        buffer_preset,
                        buffering_tracker,
                        expecting_external_audio,
                        optimistic_seeking,
                        user_paused,
                        buffer_hold_active,
                        hold_watchdog,
                        pause_guard,
                        events_tx,
                        &mut last_emitted_buffering_pct,
                        &mut last_cache_state_poll,
                        now,
                    );
                }
            }
            RawMpvEvent::Shutdown => break,
            RawMpvEvent::FileLoaded => {
                let now = Instant::now();
                let audio_to_load = pending_audio.lock().ok().and_then(|mut q| q.take());
                if let Some(audio) = audio_to_load {
                    if let Err(err) = add_audio_to_ctx(ctx, &audio.url, &audio.title, &audio.lang) {
                        warn!(url = %audio.url, error = %err, "failed to attach queued external audio track");
                        expecting_external_audio.store(false, Ordering::Release);
                    }
                }
                let subs_to_load = if let Ok(mut q) = pending_subtitles.lock() {
                    file_loaded.store(true, Ordering::Release);
                    std::mem::take(&mut *q)
                } else {
                    file_loaded.store(true, Ordering::Release);
                    Vec::new()
                };
                for sub in subs_to_load {
                    if let Err(err) = add_subtitle_to_ctx(ctx, &sub) {
                        warn!(url = %sub.url, error = %err, "failed to attach queued subtitle");
                    }
                }

                let (tracks, parsed_sec) = ctx
                    .get_property_string("track-list")
                    .ok()
                    .flatten()
                    .and_then(|json| parse_mpv_track_list_with_secondary(&json).ok())
                    .unwrap_or_default();
                let current_sec = state.read().ok().and_then(|g| g.secondary_sub_id);
                let verified_sec = verify_secondary_sub_id_live(ctx, current_sec, parsed_sec);
                let duration = ctx.get_property_f64("duration").ok().filter(|d| *d >= 0.0);
                let chapters = ctx
                    .get_property_string("chapter-list")
                    .ok()
                    .flatten()
                    .and_then(|json| parse_mpv_chapter_list(&json, duration).ok())
                    .unwrap_or_default();
                let paused_for_cache = ctx.get_property_flag("paused-for-cache").unwrap_or(false);
                let mpv_seeking = ctx.get_property_flag("seeking").unwrap_or(false);
                let core_idle = ctx.get_property_flag("core-idle").unwrap_or(false);
                let paused_flag = ctx.get_property_flag("pause").ok();
                let expecting_ext = expecting_external_audio.load(Ordering::Acquire);
                let ext_ready = !expecting_ext || tracks_have_audio(&tracks);
                if let Ok(mut watchdog) = hold_watchdog.lock() {
                    let _ = watchdog.observe_external_audio(expecting_ext, ext_ready, now);
                }
                let min_ready_sec = current_min_ready_sec(state, buffer_preset);
                let (readiness, min_cached_sec) =
                    poll_demuxer_cache_state(ctx, expecting_ext, ext_ready, min_ready_sec);
                last_cache_state_poll = Some(now);

                let mut clear_secondary = false;
                let mut mpv_pause_cmd: Option<bool> = None;
                let snapshot = {
                    let mut tracker = buffering_tracker.lock().ok();
                    let mut next_tracker = BufferingTracker {
                        loading_file: false,
                        expecting_external_audio: expecting_ext,
                        external_audio_ready: ext_ready,
                        mpv_seeking,
                        audio_underrun: readiness.audio_underrun,
                        video_underrun: readiness.video_underrun,
                        audio_ready: readiness.audio_ready,
                        video_ready: readiness.video_ready,
                        paused_for_cache,
                        core_idle,
                        buffer_hold: false,
                    };
                    let user_is_paused = user_paused.load(Ordering::Acquire);
                    let opt_seeking = optimistic_seeking.load(Ordering::Acquire);
                    let next_hold =
                        next_tracker.update_buffer_hold(false, user_is_paused, false, opt_seeking);
                    let prev_hold = buffer_hold_active.swap(next_hold, Ordering::AcqRel);
                    if next_hold != prev_hold {
                        if next_hold {
                            mpv_pause_cmd = Some(true);
                        } else if !user_is_paused {
                            if let Ok(mut pg) = pause_guard.lock() {
                                pg.mark_unhold_sent(now);
                            }
                            mpv_pause_cmd = Some(false);
                        }
                    }
                    if let Ok(mut watchdog) = hold_watchdog.lock() {
                        let _ =
                            watchdog.observe_hold(next_hold || opt_seeking, min_cached_sec, now);
                    }
                    if let Some(ref mut t) = tracker {
                        **t = next_tracker;
                    }
                    let ignore_pause_true = pause_guard
                        .lock()
                        .ok()
                        .is_some_and(|mut pg| pg.should_ignore_mpv_pause_true(now));
                    state.write().ok().map(|mut guard| {
                        guard.idle = false;
                        guard.eof_reached = false;
                        if !next_hold {
                            if let Some(paused) = paused_flag {
                                if !paused {
                                    if let Ok(mut pg) = pause_guard.lock() {
                                        pg.on_mpv_pause_false();
                                    }
                                    guard.paused = false;
                                    user_paused.store(false, Ordering::Release);
                                } else if !ignore_pause_true {
                                    guard.paused = true;
                                    user_paused.store(true, Ordering::Release);
                                }
                            }
                        } else {
                            guard.paused = user_is_paused;
                        }
                        if let Some(d) = duration {
                            guard.duration_sec = d;
                        }
                        let (next_sec, should_clear) = reconcile_secondary_sub_id(
                            guard.secondary_sub_id,
                            &tracks,
                            verified_sec,
                        );
                        guard.secondary_sub_id = next_sec;
                        clear_secondary = should_clear;
                        guard.tracks = tracks.clone();
                        guard.chapters = chapters.clone();
                        let (next_buffering, next_reason) = next_tracker.compute(
                            guard.idle,
                            guard.paused,
                            guard.eof_reached,
                            opt_seeking,
                        );
                        guard.buffering = next_buffering;
                        guard.buffering_reason = next_reason.map(str::to_string);
                        if !next_buffering {
                            guard.buffering_percent = None;
                            last_emitted_buffering_pct = None;
                        }
                        guard.clone()
                    })
                };
                if let Some(paused) = mpv_pause_cmd {
                    let _ = ctx.set_property_flag("pause", paused);
                }
                if clear_secondary {
                    if let Err(err) = ctx.set_property_string("secondary-sid", "no") {
                        debug!(error = %err, "failed to clear stale secondary-sid on file loaded");
                    }
                }

                if let Some(snapshot) = snapshot {
                    let _ = events_tx.send(EngineEvent::TracksChanged { tracks });
                    let _ = events_tx.send(EngineEvent::ChaptersChanged { chapters });
                    let _ = events_tx.send(EngineEvent::StateChanged { state: snapshot });
                }
            }
            RawMpvEvent::EndFile { reason, error } => {
                let reason_error = if reason == MPV_END_FILE_REASON_ERROR {
                    Some(ctx.error_string(error))
                } else {
                    None
                };
                optimistic_seeking.store(false, Ordering::Release);
                buffer_hold_active.store(false, Ordering::Release);
                if let Ok(mut watchdog) = hold_watchdog.lock() {
                    watchdog.clear_hold();
                }
                let mut should_emit_eof = false;
                let snapshot = {
                    let mut tracker = buffering_tracker.lock().ok();
                    if let Some(ref mut t) = tracker {
                        **t = BufferingTracker::default();
                    }
                    state.write().ok().map(|mut guard| {
                        let was_eof = guard.eof_reached;
                        guard.buffering = false;
                        guard.buffering_reason = None;
                        guard.buffering_percent = None;
                        last_emitted_buffering_pct = None;
                        if reason == MPV_END_FILE_REASON_EOF {
                            guard.eof_reached = true;
                        }
                        if let Some(ref err_msg) = reason_error {
                            guard.error = Some(err_msg.clone());
                        }
                        should_emit_eof = reason_error.is_some()
                            || (reason == MPV_END_FILE_REASON_EOF && !was_eof);
                        guard.clone()
                    })
                };
                if let Some(snapshot) = snapshot {
                    if should_emit_eof {
                        let _ = events_tx.send(EngineEvent::Eof { reason_error });
                    }
                    let _ = events_tx.send(EngineEvent::StateChanged { state: snapshot });
                }
            }
            RawMpvEvent::LogMessage {
                prefix,
                level,
                text,
                ..
            } => {
                let is_silence_log = text.contains("silence_start:")
                    || text.contains("silence_end:")
                    || prefix.contains("silencedetect")
                    || (prefix.contains("lavfi") && text.contains("silence"));
                if is_silence_log {
                    let _ = events_tx.send(EngineEvent::SilenceLog {
                        prefix,
                        level,
                        text,
                    });
                } else if matches!(level.as_str(), "fatal" | "error" | "warn") {
                    warn!(mpv_prefix = %prefix, mpv_level = %level, mpv_text = %text.trim(), "libmpv log");
                }
            }
            RawMpvEvent::PropertyChange { name, value, .. } => {
                handle_property_change(
                    ctx,
                    state,
                    buffer_preset,
                    pending_audio,
                    buffering_tracker,
                    expecting_external_audio,
                    optimistic_seeking,
                    user_paused,
                    buffer_hold_active,
                    hold_watchdog,
                    pause_guard,
                    events_tx,
                    &mut last_emitted_buffering_pct,
                    &mut last_cache_state_poll,
                    &name,
                    value,
                );
            }
            RawMpvEvent::StartFile => {
                file_loaded.store(false, Ordering::Release);
                buffer_hold_active.store(false, Ordering::Release);
                if let Ok(mut watchdog) = hold_watchdog.lock() {
                    watchdog.reset_for_load(
                        expecting_external_audio.load(Ordering::Acquire),
                        Instant::now(),
                    );
                }
                if let Ok(mut t) = buffering_tracker.lock() {
                    handle_buffering_lifecycle_event_with_tracker(
                        state,
                        events_tx,
                        &mut last_emitted_buffering_pct,
                        &mut t,
                        expecting_external_audio,
                        optimistic_seeking,
                        true,
                    );
                }
            }
            RawMpvEvent::PlaybackRestart => {
                let now = Instant::now();
                let paused_for_cache = ctx.get_property_flag("paused-for-cache").unwrap_or(false);
                let mpv_seeking = ctx.get_property_flag("seeking").unwrap_or(false);
                let core_idle = ctx.get_property_flag("core-idle").unwrap_or(false);
                let paused_flag = ctx.get_property_flag("pause").ok();
                let eof_flag = ctx.get_property_flag("eof-reached").ok();
                let cache_dur_opt = ctx
                    .get_property_f64("demuxer-cache-duration")
                    .ok()
                    .filter(|d| d.is_finite());
                let parsed_tracks_and_sec = ctx
                    .get_property_string("track-list")
                    .ok()
                    .flatten()
                    .and_then(|json| parse_mpv_track_list_with_secondary(&json).ok());
                let current_sec = state.read().ok().and_then(|g| g.secondary_sub_id);
                let verified_sec = parsed_tracks_and_sec
                    .as_ref()
                    .and_then(|(_, sec)| verify_secondary_sub_id_live(ctx, current_sec, *sec));
                let parsed_tracks = parsed_tracks_and_sec.map(|(tracks, _)| tracks);
                let mut expecting_ext = expecting_external_audio.load(Ordering::Acquire);
                let pending_audio_empty = pending_audio.lock().ok().is_none_or(|g| g.is_none());
                let has_audio = parsed_tracks
                    .as_ref()
                    .map(|t| tracks_have_audio(t))
                    .unwrap_or_else(|| {
                        buffering_tracker
                            .lock()
                            .ok()
                            .is_some_and(|t| t.external_audio_ready)
                    });
                if expecting_ext
                    && !has_audio
                    && pending_audio_empty
                    && !paused_for_cache
                    && !mpv_seeking
                    && !core_idle
                {
                    expecting_external_audio.store(false, Ordering::Release);
                    expecting_ext = false;
                }
                let ext_ready = !expecting_ext || has_audio;
                let min_ready_sec = current_min_ready_sec(state, buffer_preset);
                let (readiness, min_cached_sec) =
                    poll_demuxer_cache_state(ctx, expecting_ext, ext_ready, min_ready_sec);
                last_cache_state_poll = Some(now);

                let mut changed_tracks = None;
                let mut clear_secondary = false;
                let mut emit_eof = false;
                let mpv_pause_cmd = if let Ok(mut t) = buffering_tracker.lock() {
                    t.loading_file = false;
                    t.expecting_external_audio = expecting_ext;
                    t.mpv_seeking = mpv_seeking;
                    t.paused_for_cache = paused_for_cache;
                    t.core_idle = core_idle;
                    t.external_audio_ready = ext_ready;
                    apply_readiness_to_tracker(&mut t, readiness);

                    let user_is_paused = user_paused.load(Ordering::Acquire);
                    let hold_is_active = buffer_hold_active.load(Ordering::Acquire);
                    let ignore_pause_true = pause_guard
                        .lock()
                        .ok()
                        .is_some_and(|mut pg| pg.should_ignore_mpv_pause_true(now));
                    let mut is_local_file = false;
                    let mut eof_val = eof_flag.unwrap_or(false);
                    let mut idle_val = false;
                    if let Ok(mut guard) = state.write() {
                        if !hold_is_active {
                            if let Some(paused) = paused_flag {
                                if !paused {
                                    if let Ok(mut pg) = pause_guard.lock() {
                                        pg.on_mpv_pause_false();
                                    }
                                    guard.paused = false;
                                    user_paused.store(false, Ordering::Release);
                                } else if !ignore_pause_true {
                                    guard.paused = true;
                                    user_paused.store(true, Ordering::Release);
                                }
                            }
                        }
                        if let Some(eof) = eof_flag {
                            if eof && !guard.eof_reached && !guard.idle {
                                emit_eof = true;
                            }
                            guard.eof_reached = eof;
                        }
                        eof_val = guard.eof_reached;
                        idle_val = guard.idle;
                        is_local_file = guard.media.as_ref().is_some_and(|m| is_file_url(&m.url));
                        if let Some(cache_dur) = cache_dur_opt {
                            guard.buffered_sec = compute_buffered_sec(
                                guard.time_pos_sec,
                                cache_dur,
                                guard.duration_sec,
                            );
                        }
                        if let Some(tracks) = parsed_tracks {
                            let (next_sec, should_clear) = reconcile_secondary_sub_id(
                                guard.secondary_sub_id,
                                &tracks,
                                verified_sec,
                            );
                            guard.secondary_sub_id = next_sec;
                            clear_secondary = should_clear;
                            if guard.tracks != tracks {
                                guard.tracks = tracks.clone();
                                changed_tracks = Some(tracks);
                            }
                        }
                    }

                    let has_cache = !is_local_file && cache_dur_opt.is_some();
                    if should_clear_optimistic_seek_with_hold(
                        &t,
                        idle_val,
                        user_is_paused,
                        hold_is_active,
                        eof_val,
                        has_cache,
                    ) {
                        optimistic_seeking.store(false, Ordering::Release);
                    }

                    let cmd = compute_buffer_hold_transition(
                        state,
                        &mut t,
                        optimistic_seeking,
                        user_paused,
                        buffer_hold_active,
                        hold_watchdog,
                        pause_guard,
                        min_cached_sec,
                        now,
                    );
                    sync_buffering_state(
                        state,
                        &t,
                        optimistic_seeking,
                        events_tx,
                        &mut last_emitted_buffering_pct,
                    );
                    cmd
                } else {
                    None
                };
                if let Some(paused) = mpv_pause_cmd {
                    let _ = ctx.set_property_flag("pause", paused);
                }
                if clear_secondary {
                    if let Err(err) = ctx.set_property_string("secondary-sid", "no") {
                        debug!(error = %err, "failed to clear stale secondary-sid on playback restart");
                    }
                }
                if emit_eof {
                    let _ = events_tx.send(EngineEvent::Eof { reason_error: None });
                }
                if let Some(tracks) = changed_tracks {
                    let _ = events_tx.send(EngineEvent::TracksChanged { tracks });
                }
            }
            RawMpvEvent::Seek => {
                let now = Instant::now();
                let mpv_seeking = ctx.get_property_flag("seeking").unwrap_or(true);
                let paused_for_cache = ctx.get_property_flag("paused-for-cache").unwrap_or(false);
                let core_idle = ctx.get_property_flag("core-idle").unwrap_or(false);
                let expecting_ext = expecting_external_audio.load(Ordering::Acquire);
                let ext_ready = buffering_tracker
                    .lock()
                    .ok()
                    .is_some_and(|t| !expecting_ext || t.external_audio_ready);
                let min_ready_sec = current_min_ready_sec(state, buffer_preset);
                let (readiness, min_cached_sec) =
                    poll_demuxer_cache_state(ctx, expecting_ext, ext_ready, min_ready_sec);
                last_cache_state_poll = Some(now);

                let mpv_pause_cmd = if let Ok(mut t) = buffering_tracker.lock() {
                    t.mpv_seeking = mpv_seeking;
                    t.paused_for_cache = paused_for_cache;
                    t.core_idle = core_idle;
                    apply_readiness_to_tracker(&mut t, readiness);
                    if let Ok(mut guard) = state.write() {
                        guard.eof_reached = false;
                    }
                    let cmd = compute_buffer_hold_transition(
                        state,
                        &mut t,
                        optimistic_seeking,
                        user_paused,
                        buffer_hold_active,
                        hold_watchdog,
                        pause_guard,
                        min_cached_sec,
                        now,
                    );
                    sync_buffering_state(
                        state,
                        &t,
                        optimistic_seeking,
                        events_tx,
                        &mut last_emitted_buffering_pct,
                    );
                    cmd
                } else {
                    None
                };
                if let Some(paused) = mpv_pause_cmd {
                    let _ = ctx.set_property_flag("pause", paused);
                }
            }
            RawMpvEvent::Other { event_id, error }
                if event_id == MPV_EVENT_COMMAND_REPLY && error < 0 =>
            {
                debug!(
                    error,
                    reason = %ctx.error_string(error),
                    "async mpv command completed with error"
                );
            }
            RawMpvEvent::VideoReconfig | RawMpvEvent::AudioReconfig | RawMpvEvent::Other { .. } => {
            }
        }
    }
}

fn handle_buffering_lifecycle_event_with_tracker(
    state: &Arc<RwLock<PlaybackState>>,
    events_tx: &broadcast::Sender<EngineEvent>,
    last_emitted_buffering_pct: &mut Option<u8>,
    tracker: &mut BufferingTracker,
    expecting_external_audio: &AtomicBool,
    optimistic_seeking: &AtomicBool,
    is_start_file: bool,
) {
    optimistic_seeking.store(false, Ordering::Release);
    if is_start_file {
        *tracker = BufferingTracker {
            loading_file: true,
            expecting_external_audio: expecting_external_audio.load(Ordering::Acquire),
            ..Default::default()
        };
    } else {
        tracker.loading_file = false;
    }

    let snapshot = if let Ok(mut guard) = state.write() {
        if is_start_file {
            guard.eof_reached = false;
        }
        guard.buffering_percent = None;
        *last_emitted_buffering_pct = None;
        let (buffering, reason) =
            tracker.compute(guard.idle, guard.paused, guard.eof_reached, false);
        guard.buffering = buffering;
        guard.buffering_reason = reason.map(str::to_string);
        Some(guard.clone())
    } else {
        None
    };
    if let Some(snapshot) = snapshot {
        let _ = events_tx.send(EngineEvent::StateChanged { state: snapshot });
    }
}

#[cfg(test)]
fn handle_buffering_lifecycle_event(
    state: &Arc<RwLock<PlaybackState>>,
    events_tx: &broadcast::Sender<EngineEvent>,
    last_emitted_buffering_pct: &mut Option<u8>,
    is_start_file: bool,
) {
    let mut tracker = BufferingTracker::default();
    let expecting_external_audio = AtomicBool::new(false);
    let optimistic_seeking = AtomicBool::new(false);
    handle_buffering_lifecycle_event_with_tracker(
        state,
        events_tx,
        last_emitted_buffering_pct,
        &mut tracker,
        &expecting_external_audio,
        &optimistic_seeking,
        is_start_file,
    );
}

#[allow(clippy::too_many_arguments)]
fn handle_property_change(
    ctx: &MpvContext,
    state: &Arc<RwLock<PlaybackState>>,
    buffer_preset: &Arc<RwLock<BufferPreset>>,
    _pending_audio: &Arc<std::sync::Mutex<Option<PendingAudioTrack>>>,
    buffering_tracker: &Arc<std::sync::Mutex<BufferingTracker>>,
    expecting_external_audio: &AtomicBool,
    optimistic_seeking: &AtomicBool,
    user_paused: &AtomicBool,
    buffer_hold_active: &AtomicBool,
    hold_watchdog: &std::sync::Mutex<HoldWatchdog>,
    pause_guard: &std::sync::Mutex<PauseGuard>,
    events_tx: &broadcast::Sender<EngineEvent>,
    last_emitted_buffering_pct: &mut Option<u8>,
    last_cache_state_poll: &mut Option<Instant>,
    name: &str,
    value: MpvPropertyValue,
) {
    let now = Instant::now();
    match name {
        "paused-for-cache"
        | "seeking"
        | "core-idle"
        | "pause"
        | "eof-reached"
        | "demuxer-cache-duration" => {
            if name == "pause" {
                if let MpvPropertyValue::Flag(paused_val) = value {
                    if !should_accept_mpv_pause_change(
                        paused_val,
                        user_paused,
                        buffer_hold_active,
                        pause_guard,
                        now,
                    ) {
                        return;
                    }
                    user_paused.store(paused_val, Ordering::Release);
                }
            }
            let expecting_ext = expecting_external_audio.load(Ordering::Acquire);
            let ext_ready = buffering_tracker
                .lock()
                .ok()
                .is_some_and(|t| !expecting_ext || t.external_audio_ready);
            let min_ready_sec = current_min_ready_sec(state, buffer_preset);
            let should_poll_cache = matches!(name, "paused-for-cache" | "core-idle")
                || (name == "seeking" && matches!(value, MpvPropertyValue::Flag(false)))
                || (name == "demuxer-cache-duration"
                    && last_cache_state_poll
                        .is_none_or(|t| t.elapsed() >= DEMUXER_CACHE_POLL_INTERVAL));
            let polled = if should_poll_cache {
                *last_cache_state_poll = Some(now);
                Some(poll_demuxer_cache_state(
                    ctx,
                    expecting_ext,
                    ext_ready,
                    min_ready_sec,
                ))
            } else {
                None
            };
            let polled_core_idle = if name == "pause" {
                ctx.get_property_flag("core-idle").ok()
            } else {
                None
            };

            let mpv_pause_cmd = if let Ok(mut tracker) = buffering_tracker.lock() {
                let mut min_cached_sec = None;
                if let Some((readiness, cached)) = polled {
                    apply_readiness_to_tracker(&mut tracker, readiness);
                    min_cached_sec = cached;
                }
                if let Some(core_idle) = polled_core_idle {
                    tracker.core_idle = core_idle;
                }
                let _ = handle_scalar_property_change_with_tracker(
                    state,
                    events_tx,
                    last_emitted_buffering_pct,
                    &mut tracker,
                    optimistic_seeking,
                    name,
                    value,
                );
                if optimistic_seeking.load(Ordering::Acquire) && polled.is_some() {
                    let (idle_val, eof_val, is_local) = state
                        .read()
                        .map(|g| {
                            (
                                g.idle,
                                g.eof_reached,
                                g.media.as_ref().is_some_and(|m| is_file_url(&m.url)),
                            )
                        })
                        .unwrap_or((false, false, false));
                    if should_clear_optimistic_seek_with_hold(
                        &tracker,
                        idle_val,
                        user_paused.load(Ordering::Acquire),
                        buffer_hold_active.load(Ordering::Acquire),
                        eof_val,
                        !is_local,
                    ) {
                        optimistic_seeking.store(false, Ordering::Release);
                    }
                }
                let cmd = compute_buffer_hold_transition(
                    state,
                    &mut tracker,
                    optimistic_seeking,
                    user_paused,
                    buffer_hold_active,
                    hold_watchdog,
                    pause_guard,
                    min_cached_sec,
                    now,
                );
                sync_buffering_state(
                    state,
                    &tracker,
                    optimistic_seeking,
                    events_tx,
                    last_emitted_buffering_pct,
                );
                cmd
            } else {
                None
            };
            if let Some(paused) = mpv_pause_cmd {
                let _ = ctx.set_property_flag("pause", paused);
            }
        }
        "track-list" => {
            if let Ok(Some(json)) = ctx.get_property_string("track-list") {
                if let Ok((tracks, parsed_sec)) = parse_mpv_track_list_with_secondary(&json) {
                    let current_sec = state.read().ok().and_then(|g| g.secondary_sub_id);
                    let verified_sec = verify_secondary_sub_id_live(ctx, current_sec, parsed_sec);
                    let expecting_ext = expecting_external_audio.load(Ordering::Acquire);
                    let ext_ready = !expecting_ext || tracks_have_audio(&tracks);
                    let min_ready_sec = current_min_ready_sec(state, buffer_preset);
                    let (readiness, min_cached_sec) =
                        poll_demuxer_cache_state(ctx, expecting_ext, ext_ready, min_ready_sec);
                    *last_cache_state_poll = Some(now);

                    let mut should_sync_hold = false;
                    let mut clear_secondary = false;
                    let mut mpv_pause_cmd = None;
                    if let Ok(mut tracker) = buffering_tracker.lock() {
                        tracker.expecting_external_audio = expecting_ext;
                        tracker.external_audio_ready = ext_ready;
                        apply_readiness_to_tracker(&mut tracker, readiness);
                        if let Ok(mut guard) = state.write() {
                            let (next_sec, should_clear) = reconcile_secondary_sub_id(
                                guard.secondary_sub_id,
                                &tracks,
                                verified_sec,
                            );
                            guard.secondary_sub_id = next_sec;
                            clear_secondary = should_clear;
                            guard.tracks = tracks.clone();
                        }
                        let _ = events_tx.send(EngineEvent::TracksChanged {
                            tracks: tracks.clone(),
                        });
                        mpv_pause_cmd = compute_buffer_hold_transition(
                            state,
                            &mut tracker,
                            optimistic_seeking,
                            user_paused,
                            buffer_hold_active,
                            hold_watchdog,
                            pause_guard,
                            min_cached_sec,
                            now,
                        );
                        sync_buffering_state(
                            state,
                            &tracker,
                            optimistic_seeking,
                            events_tx,
                            last_emitted_buffering_pct,
                        );
                        should_sync_hold = true;
                    }
                    if let Some(paused) = mpv_pause_cmd {
                        let _ = ctx.set_property_flag("pause", paused);
                    }
                    if !should_sync_hold {
                        if let Ok(mut guard) = state.write() {
                            let (next_sec, should_clear) = reconcile_secondary_sub_id(
                                guard.secondary_sub_id,
                                &tracks,
                                verified_sec,
                            );
                            guard.secondary_sub_id = next_sec;
                            clear_secondary = should_clear;
                            guard.tracks = tracks.clone();
                        }
                        let _ = events_tx.send(EngineEvent::TracksChanged {
                            tracks: tracks.clone(),
                        });
                    }
                    if clear_secondary {
                        if let Err(err) = ctx.set_property_string("secondary-sid", "no") {
                            debug!(error = %err, "failed to clear stale secondary-sid on track-list update");
                        }
                    }
                }
            }
        }
        "chapter-list" => {
            let dur = state.read().ok().and_then(|g| {
                if g.duration_sec > 0.0 {
                    Some(g.duration_sec)
                } else {
                    None
                }
            });
            if let Ok(Some(json)) = ctx.get_property_string("chapter-list") {
                if let Ok(chapters) = parse_mpv_chapter_list(&json, dur) {
                    if let Ok(mut guard) = state.write() {
                        guard.chapters = chapters.clone();
                    }
                    let _ = events_tx.send(EngineEvent::ChaptersChanged { chapters });
                }
            }
        }
        _ => {
            let mut local_tracker = BufferingTracker::default();
            let _ = handle_scalar_property_change_with_tracker(
                state,
                events_tx,
                last_emitted_buffering_pct,
                &mut local_tracker,
                optimistic_seeking,
                name,
                value,
            );
        }
    }
}

fn should_accept_mpv_pause_change(
    paused_val: bool,
    user_paused: &AtomicBool,
    buffer_hold_active: &AtomicBool,
    pause_guard: &std::sync::Mutex<PauseGuard>,
    now: Instant,
) -> bool {
    if paused_val {
        if buffer_hold_active.load(Ordering::Acquire) && !user_paused.load(Ordering::Acquire) {
            return false;
        }
        if pause_guard
            .lock()
            .ok()
            .is_some_and(|mut pg| pg.should_ignore_mpv_pause_true(now))
        {
            return false;
        }
        true
    } else {
        if let Ok(mut pg) = pause_guard.lock() {
            pg.on_mpv_pause_false();
        }
        true
    }
}

fn handle_scalar_property_change_with_tracker(
    state: &Arc<RwLock<PlaybackState>>,
    events_tx: &broadcast::Sender<EngineEvent>,
    last_emitted_buffering_pct: &mut Option<u8>,
    tracker: &mut BufferingTracker,
    optimistic_seeking: &AtomicBool,
    name: &str,
    value: MpvPropertyValue,
) -> bool {
    match (name, value) {
        ("time-pos", MpvPropertyValue::Double(pos)) if pos.is_finite() => {
            let clamped_pos = pos.max(0.0);
            let (dur, buffered) = if let Ok(mut guard) = state.write() {
                guard.time_pos_sec = clamped_pos;
                let dur = if guard.duration_sec > 0.0 {
                    Some(guard.duration_sec)
                } else {
                    None
                };
                (dur, Some(guard.buffered_sec))
            } else {
                (None, None)
            };
            let _ = events_tx.send(EngineEvent::TimePos {
                time_pos_sec: clamped_pos,
                duration_sec: dur,
                buffered_sec: buffered,
            });
            true
        }
        ("duration", MpvPropertyValue::Double(dur)) if dur.is_finite() => {
            let next = dur.max(0.0);
            let snapshot = if let Ok(mut guard) = state.write() {
                let prev = guard.duration_sec;
                let significant = (prev <= 0.0 && next > 0.0) || (prev - next).abs() > 0.5;
                guard.duration_sec = next;
                if next > 0.0 && guard.buffered_sec > next {
                    guard.buffered_sec = next;
                }
                if significant {
                    Some(guard.clone())
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(snapshot) = snapshot {
                let _ = events_tx.send(EngineEvent::StateChanged { state: snapshot });
            }
            true
        }
        ("pause", MpvPropertyValue::Flag(paused)) => {
            let changed = if let Ok(mut guard) = state.write() {
                let diff = guard.paused != paused;
                guard.paused = paused;
                diff
            } else {
                true
            };
            if changed {
                let _ = events_tx.send(EngineEvent::Paused { paused });
            }
            sync_buffering_state(
                state,
                tracker,
                optimistic_seeking,
                events_tx,
                last_emitted_buffering_pct,
            );
            true
        }
        ("paused-for-cache", MpvPropertyValue::Flag(buffering)) => {
            tracker.paused_for_cache = buffering;
            sync_buffering_state(
                state,
                tracker,
                optimistic_seeking,
                events_tx,
                last_emitted_buffering_pct,
            );
            true
        }
        ("seeking", MpvPropertyValue::Flag(seeking)) => {
            tracker.mpv_seeking = seeking;
            sync_buffering_state(
                state,
                tracker,
                optimistic_seeking,
                events_tx,
                last_emitted_buffering_pct,
            );
            true
        }
        ("core-idle", MpvPropertyValue::Flag(core_idle)) => {
            tracker.core_idle = core_idle;
            sync_buffering_state(
                state,
                tracker,
                optimistic_seeking,
                events_tx,
                last_emitted_buffering_pct,
            );
            true
        }
        ("demuxer-cache-duration", MpvPropertyValue::Double(cache_dur))
            if cache_dur.is_finite() =>
        {
            if let Ok(mut guard) = state.write() {
                if !tracker.mpv_seeking {
                    guard.buffered_sec =
                        compute_buffered_sec(guard.time_pos_sec, cache_dur, guard.duration_sec);
                }
            }
            sync_buffering_state(
                state,
                tracker,
                optimistic_seeking,
                events_tx,
                last_emitted_buffering_pct,
            );
            true
        }
        ("cache-buffering-state", value) => {
            let parsed_pct = match value {
                MpvPropertyValue::Int64(v) => Some(v.clamp(0, 100) as u8),
                MpvPropertyValue::Double(v) if v.is_finite() => {
                    Some(v.round().clamp(0.0, 100.0) as u8)
                }
                _ => None,
            };
            if let Some(pct) = parsed_pct {
                let snapshot = if let Ok(mut guard) = state.write() {
                    let prev_in_state = guard.buffering_percent;
                    guard.buffering_percent = Some(pct);
                    let baseline = if prev_in_state.is_none() {
                        None
                    } else {
                        *last_emitted_buffering_pct
                    };
                    let should_emit =
                        guard.buffering && baseline.is_none_or(|prev| pct.abs_diff(prev) >= 5);
                    if should_emit {
                        *last_emitted_buffering_pct = Some(pct);
                        Some(guard.clone())
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(snapshot) = snapshot {
                    let _ = events_tx.send(EngineEvent::StateChanged { state: snapshot });
                }
            }
            true
        }
        ("eof-reached", MpvPropertyValue::Flag(eof)) => {
            if eof {
                optimistic_seeking.store(false, Ordering::Release);
            }
            let emit_eof = if let Ok(mut guard) = state.write() {
                let emit = eof && !guard.eof_reached && !guard.idle;
                guard.eof_reached = eof;
                emit
            } else {
                false
            };
            if emit_eof {
                let _ = events_tx.send(EngineEvent::Eof { reason_error: None });
            }
            sync_buffering_state(
                state,
                tracker,
                optimistic_seeking,
                events_tx,
                last_emitted_buffering_pct,
            );
            true
        }
        ("speed", MpvPropertyValue::Double(effective)) if effective.is_finite() => {
            let emitted = if let Ok(mut guard) = state.write() {
                let diff = (guard.effective_speed - effective).abs() > 1e-6;
                guard.effective_speed = effective;
                if diff {
                    Some(guard.modifiers.speed)
                } else {
                    None
                }
            } else {
                Some(effective)
            };
            if let Some(base_speed) = emitted {
                let _ = events_tx.send(EngineEvent::Speed {
                    speed: base_speed,
                    effective_speed: effective,
                });
            }
            true
        }
        ("track-list", _) | ("chapter-list", _) => false,
        _ => true,
    }
}

#[cfg(test)]
fn handle_scalar_property_change(
    state: &Arc<RwLock<PlaybackState>>,
    events_tx: &broadcast::Sender<EngineEvent>,
    last_emitted_buffering_pct: &mut Option<u8>,
    name: &str,
    value: MpvPropertyValue,
) -> bool {
    let mut tracker = BufferingTracker::default();
    let optimistic_seeking = AtomicBool::new(false);
    handle_scalar_property_change_with_tracker(
        state,
        events_tx,
        last_emitted_buffering_pct,
        &mut tracker,
        &optimistic_seeking,
        name,
        value,
    )
}

#[derive(Debug, Deserialize)]
struct MpvRawTrack {
    id: u64,
    #[serde(rename = "type")]
    track_type: String,
    title: Option<String>,
    lang: Option<String>,
    codec: Option<String>,
    #[serde(default)]
    selected: bool,
    #[serde(rename = "main-selection")]
    main_selection: Option<u32>,
    default: Option<bool>,
    forced: Option<bool>,
    external: Option<bool>,
    #[serde(rename = "audio-channels")]
    audio_channels: Option<u32>,
    #[serde(rename = "demux-channel-count")]
    demux_channel_count: Option<u32>,
    #[serde(rename = "demux-samplerate")]
    demux_samplerate: Option<u32>,
    #[serde(rename = "demux-w")]
    demux_w: Option<u32>,
    #[serde(rename = "demux-h")]
    demux_h: Option<u32>,
}

/// Parses `libmpv`'s `track-list` JSON string into strongly typed [`TrackInfo`] entries
/// plus the active secondary subtitle ID (`main-selection == Some(1)`), if any.
/// `TrackInfo.selected` is strictly `true` only for the primary track (`main-selection == 0`).
pub(crate) fn parse_mpv_track_list_with_secondary(
    json_str: &str,
) -> Result<(Vec<TrackInfo>, Option<u64>), EngineError> {
    let raw: Vec<MpvRawTrack> = serde_json::from_str(json_str)
        .map_err(|err| EngineError::Other(format!("invalid mpv track-list JSON: {err}")))?;

    let mut secondary_sub_id = None;
    let tracks = raw
        .into_iter()
        .filter_map(|item| {
            let track_type = match item.track_type.as_str() {
                "video" => TrackType::Video,
                "audio" => TrackType::Audio,
                "sub" => TrackType::Sub,
                _ => return None,
            };
            if track_type == TrackType::Sub
                && item.selected
                && item.main_selection == Some(1)
                && secondary_sub_id.is_none()
            {
                secondary_sub_id = Some(item.id);
            }
            let is_primary = item.selected && item.main_selection.unwrap_or(0) == 0;
            Some(TrackInfo {
                id: item.id,
                track_type,
                title: item.title,
                lang: item.lang,
                codec: item.codec,
                selected: is_primary,
                default: item.default,
                forced: item.forced,
                external: item.external,
                channels: item.audio_channels.or(item.demux_channel_count),
                sample_rate_hz: item.demux_samplerate,
                width: item.demux_w,
                height: item.demux_h,
            })
        })
        .collect();

    Ok((tracks, secondary_sub_id))
}

/// Parses `libmpv`'s `track-list` JSON string into strongly typed [`TrackInfo`] entries.
pub fn parse_mpv_track_list(json_str: &str) -> Result<Vec<TrackInfo>, EngineError> {
    parse_mpv_track_list_with_secondary(json_str).map(|(tracks, _)| tracks)
}

#[derive(Debug, Deserialize)]
struct MpvRawChapter {
    title: Option<String>,
    time: f64,
}

/// Parses `libmpv`'s `chapter-list` JSON string into [`ChapterInfo`] entries.
pub fn parse_mpv_chapter_list(
    json_str: &str,
    duration_sec: Option<f64>,
) -> Result<Vec<ChapterInfo>, EngineError> {
    let raw: Vec<MpvRawChapter> = serde_json::from_str(json_str)
        .map_err(|err| EngineError::Other(format!("invalid mpv chapter-list JSON: {err}")))?;

    let len = raw.len();
    let mut chapters = Vec::with_capacity(len);

    for (idx, entry) in raw.iter().enumerate() {
        let start_sec = if entry.time.is_finite() && entry.time >= 0.0 {
            entry.time
        } else {
            0.0
        };
        let end_sec = if idx + 1 < len {
            let next_start = raw[idx + 1].time;
            if next_start.is_finite() && next_start >= start_sec {
                Some(next_start)
            } else {
                None
            }
        } else {
            duration_sec.filter(|&d| d.is_finite() && d >= start_sec)
        };

        let title = entry
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("Chapter {}", idx + 1));

        chapters.push(ChapterInfo {
            index: u32::try_from(idx).unwrap_or(u32::MAX),
            title,
            start_sec,
            end_sec,
        });
    }

    Ok(chapters)
}

/// Recorded high-level action executed against [`MockMpvEngine`].
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum MockCommand {
    LoadMedia(OpenMediaPayload),
    SetPaused(bool),
    Seek {
        time_sec: f64,
        relative: bool,
    },
    FrameStep(FrameStepDirection),
    ApplyModifiers(PartialVideoModifiers),
    ResetModifiers,
    SetSpeed(f64),
    SetEffectiveSpeed {
        effective_speed: f64,
        silence_active: bool,
        hold_boost_active: bool,
    },
    SetZoomPan {
        zoom: f64,
        pan_x: f64,
        pan_y: f64,
    },
    SelectTrack {
        track_type: TrackType,
        track_id: Option<u64>,
    },
    AddSubtitle(SubtitleInput),
    AddAudioTrack {
        url: String,
        title: Option<String>,
        lang: Option<String>,
    },
    DetectCrop,
    ClearCrop,
    CloseMedia,
    SetBufferPreset(BufferPreset),
}

#[derive(Debug)]
struct MockInner {
    state: PlaybackState,
    buffer_preset: BufferPreset,
    commands: VecDeque<MockCommand>,
    mpv_ops: Vec<MpvOp>,
    shader_dir: PathBuf,
    crop_detect_result: Result<CropRect, String>,
    next_sub_id: u64,
    had_custom_headers: bool,
}

/// Deterministic headless [`MediaEngine`] implementation for unit and CI integration tests.
#[derive(Debug)]
pub struct MockMpvEngine {
    inner: std::sync::RwLock<MockInner>,
    events_tx: broadcast::Sender<EngineEvent>,
    op_lock: Mutex<()>,
}

impl Default for MockMpvEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl MockMpvEngine {
    /// Creates an idle [`MockMpvEngine`] with default [`PlaybackState`] and a
    /// synthetic `1920x800+0+140` auto-crop fixture.
    #[must_use]
    pub fn new() -> Self {
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            inner: std::sync::RwLock::new(MockInner {
                state: PlaybackState::default(),
                buffer_preset: BufferPreset::default(),
                commands: VecDeque::new(),
                mpv_ops: Vec::new(),
                shader_dir: PathBuf::from("shaders"),
                crop_detect_result: Ok(CropRect {
                    w: 1920,
                    h: 800,
                    x: 0,
                    y: 140,
                }),
                next_sub_id: 100,
                had_custom_headers: false,
            }),
            events_tx,
            op_lock: Mutex::new(()),
        }
    }

    /// Sets the shader directory used when recording planned [`MpvOp`] commands.
    pub fn with_shader_dir(self, shader_dir: impl Into<PathBuf>) -> Self {
        if let Ok(mut guard) = self.inner.write() {
            guard.shader_dir = shader_dir.into();
        }
        self
    }

    /// Initializes the mock engine with pre-restored [`VideoModifiers`].
    pub fn with_initial_modifiers(self, modifiers: VideoModifiers) -> Self {
        let clamped = modifiers.clamp();
        if let Ok(mut guard) = self.inner.write() {
            guard.state.effective_speed = clamped.speed;
            guard.state.modifiers = clamped;
        }
        self
    }

    /// Initializes the mock engine with a starting [`BufferPreset`].
    pub fn with_buffer_preset(self, preset: BufferPreset) -> Self {
        if let Ok(mut guard) = self.inner.write() {
            guard.buffer_preset = preset;
        }
        self
    }

    /// Returns the active [`BufferPreset`] configured on this mock engine.
    #[must_use]
    pub fn buffer_preset(&self) -> BufferPreset {
        self.inner
            .read()
            .map(|g| g.buffer_preset)
            .unwrap_or_default()
    }

    /// Returns all high-level commands recorded in chronological order.
    #[must_use]
    pub fn command_history(&self) -> Vec<MockCommand> {
        self.inner
            .read()
            .map(|g| g.commands.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Returns all low-level [`MpvOp`] entries generated by filter/header planners.
    #[must_use]
    pub fn mpv_ops_history(&self) -> Vec<MpvOp> {
        self.inner
            .read()
            .map(|g| g.mpv_ops.clone())
            .unwrap_or_default()
    }

    /// Clears recorded command and low-level op histories.
    pub fn clear_history(&self) {
        if let Ok(mut guard) = self.inner.write() {
            guard.commands.clear();
            guard.mpv_ops.clear();
        }
    }

    /// Configures the result returned by subsequent [`MediaEngine::detect_crop`] calls.
    pub fn set_mock_crop_result(&self, result: Result<CropRect, String>) {
        if let Ok(mut guard) = self.inner.write() {
            guard.crop_detect_result = result;
        }
    }

    /// Replaces the mock track list and emits [`EngineEvent::TracksChanged`].
    pub fn set_mock_tracks(&self, tracks: Vec<TrackInfo>) {
        let state_snapshot = if let Ok(mut guard) = self.inner.write() {
            guard.state.tracks = tracks.clone();
            guard.state.clone()
        } else {
            return;
        };
        let _ = self.events_tx.send(EngineEvent::TracksChanged { tracks });
        let _ = self.events_tx.send(EngineEvent::StateChanged {
            state: state_snapshot,
        });
    }

    /// Replaces the mock chapter list and emits [`EngineEvent::ChaptersChanged`].
    pub fn set_mock_chapters(&self, chapters: Vec<ChapterInfo>) {
        let state_snapshot = if let Ok(mut guard) = self.inner.write() {
            guard.state.chapters = chapters.clone();
            guard.state.clone()
        } else {
            return;
        };
        let _ = self
            .events_tx
            .send(EngineEvent::ChaptersChanged { chapters });
        let _ = self.events_tx.send(EngineEvent::StateChanged {
            state: state_snapshot,
        });
    }

    /// Simulates a playback position update and optional duration change.
    pub fn simulate_time_pos(&self, time_pos_sec: f64, duration_sec: Option<f64>) {
        let clamped_pos = if time_pos_sec.is_finite() {
            time_pos_sec.max(0.0)
        } else {
            0.0
        };
        let (emitted_dur, emitted_buffered) = if let Ok(mut guard) = self.inner.write() {
            guard.state.time_pos_sec = clamped_pos;
            if let Some(dur) = duration_sec {
                if dur.is_finite() && dur >= 0.0 {
                    guard.state.duration_sec = dur;
                }
            }
            let dur = if guard.state.duration_sec > 0.0 {
                Some(guard.state.duration_sec)
            } else {
                None
            };
            (dur, Some(guard.state.buffered_sec))
        } else {
            (duration_sec, None)
        };

        let _ = self.events_tx.send(EngineEvent::TimePos {
            time_pos_sec: clamped_pos,
            duration_sec: emitted_dur,
            buffered_sec: emitted_buffered,
        });
    }

    /// Simulates an `mpv` `demuxer-cache-duration` update relative to the current `time_pos_sec`.
    pub fn simulate_demuxer_cache_duration(&self, cache_duration_sec: f64) -> f64 {
        let safe_cache = if cache_duration_sec.is_finite() {
            cache_duration_sec
        } else {
            0.0
        };
        let (pos, dur, buffered) = if let Ok(mut guard) = self.inner.write() {
            let buffered = compute_buffered_sec(
                guard.state.time_pos_sec,
                safe_cache,
                guard.state.duration_sec,
            );
            guard.state.buffered_sec = buffered;
            let dur = if guard.state.duration_sec > 0.0 {
                Some(guard.state.duration_sec)
            } else {
                None
            };
            (guard.state.time_pos_sec, dur, buffered)
        } else {
            return 0.0;
        };

        let _ = self.events_tx.send(EngineEvent::TimePos {
            time_pos_sec: pos,
            duration_sec: dur,
            buffered_sec: Some(buffered),
        });
        buffered
    }

    /// Simulates an `mpv` `silencedetect` log line emitted to `media-intel`.
    pub fn simulate_silence_log(&self, line: impl Into<String>) {
        let _ = self.events_tx.send(EngineEvent::SilenceLog {
            prefix: "ffmpeg/silencedetect".to_string(),
            level: "info".to_string(),
            text: line.into(),
        });
    }

    /// Sets or clears the `error` field in [`PlaybackState`] (used when falling back from `libmpv`).
    pub fn set_error(&self, error: Option<String>) {
        let snapshot = if let Ok(mut guard) = self.inner.write() {
            guard.state.error = error;
            guard.state.clone()
        } else {
            return;
        };
        let _ = self
            .events_tx
            .send(EngineEvent::StateChanged { state: snapshot });
    }

    /// Simulates end-of-file (or playback error) and emits [`EngineEvent::Eof`].
    pub fn simulate_eof(&self, reason_error: Option<String>) {
        let snapshot = if let Ok(mut guard) = self.inner.write() {
            guard.state.eof_reached = reason_error.is_none();
            guard.state.buffering = false;
            guard.state.buffering_reason = None;
            guard.state.buffering_percent = None;
            guard.state.error = reason_error.clone();
            guard.state.clone()
        } else {
            return;
        };
        let _ = self.events_tx.send(EngineEvent::Eof { reason_error });
        let _ = self
            .events_tx
            .send(EngineEvent::StateChanged { state: snapshot });
    }
}

#[async_trait]
impl MediaEngine for MockMpvEngine {
    async fn load_media(&self, payload: OpenMediaPayload) -> Result<(), EngineError> {
        if payload.url.trim().is_empty() {
            return Err(EngineError::InvalidArgument(
                "media URL cannot be empty".to_string(),
            ));
        }

        let _guard = self.op_lock.lock().await;
        let (tracks, snapshot) = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;

            inner
                .commands
                .push_back(MockCommand::LoadMedia(payload.clone()));
            let translated = translate_payload_headers(&payload);
            let has_headers = !translated.is_empty();
            let mut ops = if has_headers || inner.had_custom_headers {
                inner.had_custom_headers = has_headers;
                translated.to_mpv_ops()
            } else {
                Vec::new()
            };
            if payload.is_live {
                ops.push(MpvOp::SetPropertyString {
                    name: "start".to_string(),
                    value: "none".to_string(),
                });
            }
            for (opt_name, opt_val) in build_buffer_options(inner.buffer_preset, payload.is_live) {
                ops.push(MpvOp::SetPropertyString {
                    name: opt_name.to_string(),
                    value: opt_val,
                });
            }
            let ext_audio = payload
                .audio_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            for track_prop in ["vid", "aid", "sid"] {
                ops.push(MpvOp::SetPropertyString {
                    name: track_prop.to_string(),
                    value: "auto".to_string(),
                });
            }
            ops.push(MpvOp::SetPropertyString {
                name: "secondary-sid".to_string(),
                value: "no".to_string(),
            });
            ops.push(MpvOp::Command(vec![
                "loadfile".to_string(),
                payload.url.clone(),
                "replace".to_string(),
            ]));
            if let Some(audio) = ext_audio {
                ops.push(MpvOp::Command(vec![
                    "audio-add".to_string(),
                    audio,
                    "select".to_string(),
                ]));
            }
            inner.mpv_ops.extend(ops);

            let mut tracks = vec![
                TrackInfo {
                    id: 1,
                    track_type: TrackType::Video,
                    title: Some("Primary Video".to_string()),
                    lang: None,
                    codec: Some("hevc".to_string()),
                    selected: true,
                    default: Some(true),
                    forced: None,
                    external: Some(false),
                    channels: None,
                    sample_rate_hz: None,
                    width: Some(1920),
                    height: Some(1080),
                },
                TrackInfo {
                    id: 1,
                    track_type: TrackType::Audio,
                    title: Some("Default Audio".to_string()),
                    lang: Some("eng".to_string()),
                    codec: Some("aac".to_string()),
                    selected: true,
                    default: Some(true),
                    forced: None,
                    external: Some(false),
                    channels: Some(2),
                    sample_rate_hz: Some(48000),
                    width: None,
                    height: None,
                },
            ];

            if let Some(subs) = &payload.subtitles {
                for sub in subs {
                    let sub_id = inner.next_sub_id;
                    inner.next_sub_id += 1;
                    let is_sel = sub.is_default.unwrap_or(false);
                    tracks.push(TrackInfo {
                        id: sub_id,
                        track_type: TrackType::Sub,
                        title: Some(sub.label.clone()),
                        lang: Some(sub.lang.clone()),
                        codec: None,
                        selected: is_sel,
                        default: sub.is_default,
                        forced: None,
                        external: Some(true),
                        channels: None,
                        sample_rate_hz: None,
                        width: None,
                        height: None,
                    });
                }
            }

            inner.state.idle = false;
            inner.state.media = Some(payload.clone());
            inner.state.time_pos_sec = if payload.is_live {
                0.0
            } else {
                payload
                    .start_time_sec
                    .filter(|s| s.is_finite())
                    .unwrap_or(0.0)
                    .max(0.0)
            };
            inner.state.duration_sec = 0.0;
            inner.state.paused = false;
            inner.state.buffering = false;
            inner.state.buffering_reason = None;
            inner.state.is_live = payload.is_live;
            inner.state.buffered_sec = 0.0;
            inner.state.buffering_percent = None;
            inner.state.eof_reached = false;
            inner.state.tracks = tracks.clone();
            inner.state.secondary_sub_id = None;
            inner.state.chapters.clear();
            inner.state.error = None;
            (tracks, inner.state.clone())
        };

        let _ = self.events_tx.send(EngineEvent::TracksChanged { tracks });
        let _ = self
            .events_tx
            .send(EngineEvent::StateChanged { state: snapshot });
        Ok(())
    }

    async fn set_paused(&self, paused: bool) -> Result<(), EngineError> {
        let _guard = self.op_lock.lock().await;
        let snapshot = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            inner.commands.push_back(MockCommand::SetPaused(paused));
            inner.state.paused = paused;
            inner.state.clone()
        };

        let _ = self.events_tx.send(EngineEvent::Paused { paused });
        let _ = self
            .events_tx
            .send(EngineEvent::StateChanged { state: snapshot });
        Ok(())
    }

    async fn seek(&self, time_sec: f64, relative: bool) -> Result<(), EngineError> {
        if !time_sec.is_finite() {
            return Err(EngineError::InvalidArgument(
                "seek timestamp must be finite".to_string(),
            ));
        }
        if !relative && time_sec < 0.0 {
            return Err(EngineError::InvalidArgument(
                "absolute seek timestamp must be >= 0".to_string(),
            ));
        }

        let _guard = self.op_lock.lock().await;
        let (pos, dur, buffered) = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            if inner.state.idle {
                return Err(EngineError::NoActiveMedia);
            }
            inner
                .commands
                .push_back(MockCommand::Seek { time_sec, relative });
            let next = if relative {
                (inner.state.time_pos_sec + time_sec).max(0.0)
            } else {
                time_sec.max(0.0)
            };
            inner.state.time_pos_sec = if inner.state.duration_sec > 0.0 {
                next.min(inner.state.duration_sec)
            } else {
                next
            };
            inner.state.eof_reached = false;
            (
                inner.state.time_pos_sec,
                if inner.state.duration_sec > 0.0 {
                    Some(inner.state.duration_sec)
                } else {
                    None
                },
                inner.state.buffered_sec,
            )
        };

        let _ = self.events_tx.send(EngineEvent::TimePos {
            time_pos_sec: pos,
            duration_sec: dur,
            buffered_sec: Some(buffered),
        });
        Ok(())
    }

    async fn frame_step(&self, direction: FrameStepDirection) -> Result<(), EngineError> {
        let _guard = self.op_lock.lock().await;
        let snapshot = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            if inner.state.idle {
                return Err(EngineError::NoActiveMedia);
            }
            inner.commands.push_back(MockCommand::FrameStep(direction));
            inner.state.paused = true;
            let step = match direction {
                FrameStepDirection::Forward => 1.0 / 24.0,
                FrameStepDirection::Backward => -(1.0 / 24.0),
            };
            inner.state.time_pos_sec = (inner.state.time_pos_sec + step).max(0.0);
            inner.state.clone()
        };

        let _ = self.events_tx.send(EngineEvent::Paused { paused: true });
        let _ = self
            .events_tx
            .send(EngineEvent::StateChanged { state: snapshot });
        Ok(())
    }

    async fn apply_modifiers(
        &self,
        patch: PartialVideoModifiers,
    ) -> Result<VideoModifiers, EngineError> {
        let _guard = self.op_lock.lock().await;
        let auto_crop_requested = matches!(patch.crop, Some(CropSetting::Auto));

        let (speed_changed, snapshot, is_idle) = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            let prev = inner.state.modifiers.clone();
            let next = prev.merge(&patch).clamp();
            let shader_dir = inner.shader_dir.clone();
            let ops = build_modifier_ops(Some(&prev), &next, Some(&shader_dir));
            inner.mpv_ops.extend(ops);
            inner.commands.push_back(MockCommand::ApplyModifiers(patch));

            let speed_changed = (prev.speed - next.speed).abs() > f64::EPSILON;
            inner.state.modifiers = next;
            if speed_changed && !inner.state.silence_active && !inner.state.hold_boost_active {
                inner.state.effective_speed = inner.state.modifiers.speed;
            }
            (speed_changed, inner.state.clone(), inner.state.idle)
        };

        if speed_changed {
            let _ = self.events_tx.send(EngineEvent::Speed {
                speed: snapshot.modifiers.speed,
                effective_speed: snapshot.effective_speed,
            });
        }
        let _ = self.events_tx.send(EngineEvent::StateChanged {
            state: snapshot.clone(),
        });

        if auto_crop_requested && !is_idle {
            let _ = self.detect_crop_locked().await?;
            return Ok(self.state().await.modifiers);
        }

        Ok(snapshot.modifiers)
    }

    async fn reset_modifiers(&self) -> Result<VideoModifiers, EngineError> {
        let _guard = self.op_lock.lock().await;
        let snapshot = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            let prev = inner.state.modifiers.clone();
            let next = VideoModifiers::default();
            let shader_dir = inner.shader_dir.clone();
            let ops = build_modifier_ops(Some(&prev), &next, Some(&shader_dir));
            inner.mpv_ops.extend(ops);
            inner.commands.push_back(MockCommand::ResetModifiers);
            inner.state.modifiers = next;
            inner.state.effective_speed = 1.0;
            inner.state.silence_active = false;
            inner.state.hold_boost_active = false;
            inner.state.clone()
        };

        let _ = self.events_tx.send(EngineEvent::Speed {
            speed: 1.0,
            effective_speed: 1.0,
        });
        let _ = self.events_tx.send(EngineEvent::StateChanged {
            state: snapshot.clone(),
        });
        Ok(snapshot.modifiers)
    }

    async fn set_speed(&self, speed: f64) -> Result<(), EngineError> {
        if !speed.is_finite() {
            return Err(EngineError::InvalidArgument(
                "playback speed must be finite".to_string(),
            ));
        }
        let clamped = speed.clamp(SPEED_MIN, SPEED_MAX);

        let _guard = self.op_lock.lock().await;
        let snapshot = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            inner.commands.push_back(MockCommand::SetSpeed(clamped));
            inner.mpv_ops.push(MpvOp::SetPropertyF64 {
                name: "speed".to_string(),
                value: clamped,
            });
            inner.state.modifiers.speed = clamped;
            if !inner.state.silence_active && !inner.state.hold_boost_active {
                inner.state.effective_speed = clamped;
            }
            inner.state.clone()
        };

        let _ = self.events_tx.send(EngineEvent::Speed {
            speed: snapshot.modifiers.speed,
            effective_speed: snapshot.effective_speed,
        });
        let _ = self
            .events_tx
            .send(EngineEvent::StateChanged { state: snapshot });
        Ok(())
    }

    async fn set_effective_speed(
        &self,
        effective_speed: f64,
        silence_active: bool,
        hold_boost_active: bool,
    ) -> Result<(), EngineError> {
        if !effective_speed.is_finite() {
            return Err(EngineError::InvalidArgument(
                "effective speed must be finite".to_string(),
            ));
        }
        let clamped = effective_speed.clamp(SPEED_MIN, 16.0);

        let _guard = self.op_lock.lock().await;
        let snapshot = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            inner.commands.push_back(MockCommand::SetEffectiveSpeed {
                effective_speed: clamped,
                silence_active,
                hold_boost_active,
            });
            inner.mpv_ops.push(MpvOp::SetPropertyF64 {
                name: "speed".to_string(),
                value: clamped,
            });
            inner.state.effective_speed = clamped;
            inner.state.silence_active = silence_active;
            inner.state.hold_boost_active = hold_boost_active;
            inner.state.clone()
        };

        let _ = self.events_tx.send(EngineEvent::Speed {
            speed: snapshot.modifiers.speed,
            effective_speed: snapshot.effective_speed,
        });
        let _ = self
            .events_tx
            .send(EngineEvent::StateChanged { state: snapshot });
        Ok(())
    }

    async fn set_zoom_pan(&self, zoom: f64, pan_x: f64, pan_y: f64) -> Result<(), EngineError> {
        let _guard = self.op_lock.lock().await;
        let snapshot = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            let patch = PartialVideoModifiers {
                zoom: Some(zoom),
                pan_x: Some(pan_x),
                pan_y: Some(pan_y),
                ..Default::default()
            };
            let prev = inner.state.modifiers.clone();
            let next = prev.merge(&patch).clamp();
            let shader_dir = inner.shader_dir.clone();
            let ops = build_modifier_ops(Some(&prev), &next, Some(&shader_dir));
            inner.mpv_ops.extend(ops);
            inner.commands.push_back(MockCommand::SetZoomPan {
                zoom: next.zoom,
                pan_x: next.pan_x,
                pan_y: next.pan_y,
            });
            inner.state.modifiers = next;
            inner.state.clone()
        };

        let _ = self
            .events_tx
            .send(EngineEvent::StateChanged { state: snapshot });
        Ok(())
    }

    async fn select_track(
        &self,
        track_type: TrackType,
        track_id: Option<u64>,
    ) -> Result<(), EngineError> {
        let _guard = self.op_lock.lock().await;
        let (tracks, snapshot) = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            inner.commands.push_back(MockCommand::SelectTrack {
                track_type,
                track_id,
            });
            let prop = match track_type {
                TrackType::Video => "vid",
                TrackType::Audio => "aid",
                TrackType::Sub => "sid",
            };
            match track_id {
                Some(id) => {
                    if let Ok(id_i64) = i64::try_from(id) {
                        inner.mpv_ops.push(MpvOp::SetPropertyI64 {
                            name: prop.to_string(),
                            value: id_i64,
                        });
                    }
                }
                None => {
                    inner.mpv_ops.push(MpvOp::SetPropertyString {
                        name: prop.to_string(),
                        value: "no".to_string(),
                    });
                }
            }
            if track_type == TrackType::Sub
                && track_id.is_some()
                && inner.state.secondary_sub_id == track_id
            {
                inner.mpv_ops.push(MpvOp::SetPropertyString {
                    name: "secondary-sid".to_string(),
                    value: "no".to_string(),
                });
                inner.state.secondary_sub_id = None;
            }
            for track in &mut inner.state.tracks {
                if track.track_type == track_type {
                    track.selected = track_id == Some(track.id);
                }
            }
            (inner.state.tracks.clone(), inner.state.clone())
        };

        let _ = self.events_tx.send(EngineEvent::TracksChanged { tracks });
        let _ = self
            .events_tx
            .send(EngineEvent::StateChanged { state: snapshot });
        Ok(())
    }

    async fn select_secondary_subtitle(&self, track_id: Option<u64>) -> Result<(), EngineError> {
        let _guard = self.op_lock.lock().await;
        let snapshot = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            if let Some(id) = track_id {
                let conflicts_primary = inner
                    .state
                    .tracks
                    .iter()
                    .any(|t| t.track_type == TrackType::Sub && t.selected && t.id == id);
                if conflicts_primary {
                    return Err(EngineError::InvalidArgument(
                        "secondary subtitle cannot match the active primary subtitle".to_string(),
                    ));
                }
                let id_i64 = i64::try_from(id).map_err(|_| {
                    EngineError::InvalidArgument(format!("secondary track id {id} overflows i64"))
                })?;
                inner.mpv_ops.push(MpvOp::SetPropertyI64 {
                    name: "secondary-sid".to_string(),
                    value: id_i64,
                });
            } else {
                inner.mpv_ops.push(MpvOp::SetPropertyString {
                    name: "secondary-sid".to_string(),
                    value: "no".to_string(),
                });
            }
            inner.state.secondary_sub_id = track_id;
            inner.state.clone()
        };

        let _ = self
            .events_tx
            .send(EngineEvent::StateChanged { state: snapshot });
        Ok(())
    }

    async fn set_effective_sub_scale(&self, scale: f64) -> Result<(), EngineError> {
        if !scale.is_finite() {
            return Err(EngineError::InvalidArgument(
                "subtitle scale must be finite".to_string(),
            ));
        }
        let clamped = scale.clamp(crate::types::SUB_SCALE_MIN, crate::types::SUB_SCALE_MAX);
        let _guard = self.op_lock.lock().await;
        let mut inner = self
            .inner
            .write()
            .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
        inner.mpv_ops.push(MpvOp::SetPropertyF64 {
            name: "sub-scale".to_string(),
            value: clamped,
        });
        inner.mpv_ops.push(MpvOp::SetPropertyF64 {
            name: "secondary-sub-scale".to_string(),
            value: clamped,
        });
        Ok(())
    }

    async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), EngineError> {
        if subtitle.url.trim().is_empty() {
            return Err(EngineError::InvalidArgument(
                "subtitle URL cannot be empty".to_string(),
            ));
        }

        let _guard = self.op_lock.lock().await;
        let (tracks, snapshot) = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            inner
                .commands
                .push_back(MockCommand::AddSubtitle(subtitle.clone()));
            let sub_id = inner.next_sub_id;
            inner.next_sub_id += 1;
            let select = subtitle.is_default.unwrap_or(false);
            if select {
                for t in &mut inner.state.tracks {
                    if t.track_type == TrackType::Sub {
                        t.selected = false;
                    }
                }
            }
            inner.state.tracks.push(TrackInfo {
                id: sub_id,
                track_type: TrackType::Sub,
                title: Some(subtitle.label),
                lang: Some(subtitle.lang),
                codec: None,
                selected: select,
                default: subtitle.is_default,
                forced: None,
                external: Some(true),
                channels: None,
                sample_rate_hz: None,
                width: None,
                height: None,
            });
            (inner.state.tracks.clone(), inner.state.clone())
        };

        let _ = self.events_tx.send(EngineEvent::TracksChanged { tracks });
        let _ = self
            .events_tx
            .send(EngineEvent::StateChanged { state: snapshot });
        Ok(())
    }

    async fn add_audio_track(
        &self,
        url: String,
        title: Option<String>,
        lang: Option<String>,
    ) -> Result<(), EngineError> {
        let trimmed_url = url.trim().to_string();
        if trimmed_url.is_empty() {
            return Err(EngineError::InvalidArgument(
                "audio URL cannot be empty".to_string(),
            ));
        }

        let _guard = self.op_lock.lock().await;
        let (tracks, snapshot) = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            inner.commands.push_back(MockCommand::AddAudioTrack {
                url: trimmed_url.clone(),
                title: title.clone(),
                lang: lang.clone(),
            });
            let audio_id = inner.next_sub_id;
            inner.next_sub_id += 1;
            for t in &mut inner.state.tracks {
                if t.track_type == TrackType::Audio {
                    t.selected = false;
                }
            }
            inner.state.tracks.push(TrackInfo {
                id: audio_id,
                track_type: TrackType::Audio,
                title: title.filter(|s| !s.trim().is_empty()),
                lang: lang.filter(|s| !s.trim().is_empty()),
                codec: None,
                selected: true,
                default: Some(false),
                forced: None,
                external: Some(true),
                channels: None,
                sample_rate_hz: None,
                width: None,
                height: None,
            });
            (inner.state.tracks.clone(), inner.state.clone())
        };

        let _ = self.events_tx.send(EngineEvent::TracksChanged { tracks });
        let _ = self
            .events_tx
            .send(EngineEvent::StateChanged { state: snapshot });
        Ok(())
    }

    async fn detect_crop(&self) -> Result<CropRect, EngineError> {
        let _guard = self.op_lock.lock().await;
        self.detect_crop_locked().await
    }

    async fn clear_crop(&self) -> Result<VideoModifiers, EngineError> {
        let _guard = self.op_lock.lock().await;
        let snapshot = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            inner.commands.push_back(MockCommand::ClearCrop);
            inner
                .mpv_ops
                .push(MpvOp::Command(build_crop_filter_command(None)));
            inner.state.modifiers.crop = None;
            inner.state.clone()
        };

        let _ = self.events_tx.send(EngineEvent::StateChanged {
            state: snapshot.clone(),
        });
        Ok(snapshot.modifiers)
    }

    async fn state(&self) -> PlaybackState {
        self.inner
            .read()
            .map(|g| g.state.clone())
            .unwrap_or_default()
    }

    async fn close_media(&self) -> Result<(), EngineError> {
        let _guard = self.op_lock.lock().await;
        let (last_pos, last_url, snapshot) = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            inner.commands.push_back(MockCommand::CloseMedia);
            for track_prop in ["vid", "aid", "sid"] {
                inner.mpv_ops.push(MpvOp::SetPropertyString {
                    name: track_prop.to_string(),
                    value: "auto".to_string(),
                });
            }
            inner.mpv_ops.push(MpvOp::SetPropertyString {
                name: "secondary-sid".to_string(),
                value: "no".to_string(),
            });
            let last_pos = inner.state.time_pos_sec;
            let last_url = inner.state.media.as_ref().map(|m| m.url.clone());
            inner.state.idle = true;
            inner.state.media = None;
            inner.state.time_pos_sec = 0.0;
            inner.state.duration_sec = 0.0;
            inner.state.paused = false;
            inner.state.buffering = false;
            inner.state.buffering_reason = None;
            inner.state.loading = false;
            inner.state.is_live = false;
            inner.state.buffered_sec = 0.0;
            inner.state.buffering_percent = None;
            inner.state.eof_reached = false;
            inner.state.tracks.clear();
            inner.state.secondary_sub_id = None;
            inner.state.chapters.clear();
            inner.state.skip_segments.clear();
            inner.state.error = None;
            (last_pos, last_url, inner.state.clone())
        };

        let _ = self.events_tx.send(EngineEvent::Closed {
            last_time_pos_sec: last_pos,
            url: last_url,
        });
        let _ = self
            .events_tx
            .send(EngineEvent::StateChanged { state: snapshot });
        Ok(())
    }

    async fn set_buffer_preset(&self, preset: BufferPreset) -> Result<(), EngineError> {
        let _guard = self.op_lock.lock().await;
        let mut inner = self
            .inner
            .write()
            .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
        inner.buffer_preset = preset;
        inner
            .commands
            .push_back(MockCommand::SetBufferPreset(preset));
        let is_live = inner.state.is_live;
        for (opt_name, opt_val) in build_buffer_options(preset, is_live) {
            inner.mpv_ops.push(MpvOp::SetPropertyString {
                name: opt_name.to_string(),
                value: opt_val,
            });
        }
        Ok(())
    }

    fn subscribe_events(&self) -> broadcast::Receiver<EngineEvent> {
        self.events_tx.subscribe()
    }
}

impl MockMpvEngine {
    async fn detect_crop_locked(&self) -> Result<CropRect, EngineError> {
        let (rect, snapshot) = {
            let mut inner = self
                .inner
                .write()
                .map_err(|_| EngineError::Other("mock lock poisoned".to_string()))?;
            if inner.state.idle {
                return Err(EngineError::NoActiveMedia);
            }
            inner.commands.push_back(MockCommand::DetectCrop);
            inner
                .mpv_ops
                .push(MpvOp::Command(build_cropdetect_attach_command()));
            inner
                .mpv_ops
                .push(MpvOp::Command(build_cropdetect_remove_command()));
            let rect = inner
                .crop_detect_result
                .clone()
                .map_err(EngineError::CropDetectFailed)?;
            inner
                .mpv_ops
                .push(MpvOp::Command(build_crop_filter_command(Some(rect))));
            inner.state.modifiers.crop = Some(CropSetting::Rect(rect));
            (rect, inner.state.clone())
        };

        let _ = self
            .events_tx
            .send(EngineEvent::CropDetected { crop: rect });
        let _ = self
            .events_tx
            .send(EngineEvent::StateChanged { state: snapshot });
        Ok(rect)
    }
}

/// Non-blocking [`MediaEngine`] wrapper that discovers and initializes `libmpv`
/// on a background blocking thread while letting the desktop UI render immediately.
pub struct LazyMpvEngine {
    inner: Arc<RwLock<Option<Arc<dyn MediaEngine>>>>,
    ready_notify: Arc<Notify>,
    events_tx: broadcast::Sender<EngineEvent>,
    fallback_error: Arc<RwLock<Option<String>>>,
    initial_modifiers: VideoModifiers,
    buffer_preset: Arc<RwLock<BufferPreset>>,
    warmup_ms: Arc<AtomicU64>,
    warmup_done: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
}

impl std::fmt::Debug for LazyMpvEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazyMpvEngine")
            .field("ready", &self.is_ready())
            .field("warmup_duration_ms", &self.warmup_duration_ms())
            .finish_non_exhaustive()
    }
}

impl Drop for LazyMpvEngine {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.inner.write() {
            *guard = None;
        }
    }
}

impl LazyMpvEngine {
    /// Immediately returns a [`LazyMpvEngine`] handle while running `MpvLibrary::discover_and_load`
    /// and `LibMpvEngine::from_library` in the background (`spawn_blocking` or OS worker thread).
    ///
    /// Falls back to [`MockMpvEngine`] with `PlaybackState.error` populated if `libmpv` is missing
    /// or fails to initialize.
    #[must_use]
    pub fn spawn_warmup(cfg: LibMpvConfig, fallback_shader_dir: PathBuf) -> Arc<Self> {
        let initial_mods = cfg.initial_modifiers.clone().clamp();
        let buffer_preset = cfg.buffer_preset;
        Self::spawn_warmup_with_config(initial_mods.clone(), buffer_preset, move || {
            match MpvLibrary::discover_and_load(&cfg.search_dirs) {
                Ok(lib) => {
                    let wid = cfg.wid;
                    match LibMpvEngine::from_library(lib, cfg) {
                        Ok(engine) => {
                            info!("Initialized LibMpvEngine asynchronously (wid={wid:?})");
                            (Arc::new(engine) as Arc<dyn MediaEngine>, None)
                        }
                        Err(err) => {
                            let msg =
                                format!("libmpv init failed ({err}); running in fallback mode");
                            warn!("{msg}");
                            let mock = MockMpvEngine::new()
                                .with_shader_dir(&fallback_shader_dir)
                                .with_initial_modifiers(initial_mods)
                                .with_buffer_preset(buffer_preset);
                            mock.set_error(Some(msg.clone()));
                            (Arc::new(mock) as Arc<dyn MediaEngine>, Some(msg))
                        }
                    }
                }
                Err(err) => {
                    let msg = format!(
                    "libmpv not found ({err}); running in fallback mode — run scripts/setup-mpv-windows.ps1 or bundle libmpv-2.dll"
                );
                    warn!("{msg}");
                    let mock = MockMpvEngine::new()
                        .with_shader_dir(&fallback_shader_dir)
                        .with_initial_modifiers(initial_mods)
                        .with_buffer_preset(buffer_preset);
                    mock.set_error(Some(msg.clone()));
                    (Arc::new(mock) as Arc<dyn MediaEngine>, Some(msg))
                }
            }
        })
    }

    /// Spawns background engine initialization using a custom blocking `loader` closure.
    #[must_use]
    pub fn spawn_warmup_with<F>(loader: F) -> Arc<Self>
    where
        F: FnOnce() -> (Arc<dyn MediaEngine>, Option<String>) + Send + 'static,
    {
        Self::spawn_warmup_with_config(VideoModifiers::default(), BufferPreset::default(), loader)
    }

    /// Spawns background engine initialization using pre-restored modifiers/preset and a custom `loader`.
    #[must_use]
    pub fn spawn_warmup_with_config<F>(
        initial_modifiers: VideoModifiers,
        buffer_preset: BufferPreset,
        loader: F,
    ) -> Arc<Self>
    where
        F: FnOnce() -> (Arc<dyn MediaEngine>, Option<String>) + Send + 'static,
    {
        let clamped_mods = initial_modifiers.clamp();
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let engine = Arc::new(Self {
            inner: Arc::new(RwLock::new(None)),
            ready_notify: Arc::new(Notify::new()),
            events_tx,
            fallback_error: Arc::new(RwLock::new(None)),
            initial_modifiers: clamped_mods.clone(),
            buffer_preset: Arc::new(RwLock::new(buffer_preset)),
            warmup_ms: Arc::new(AtomicU64::new(0)),
            warmup_done: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(AtomicBool::new(false)),
        });

        let inner_ref = Arc::clone(&engine.inner);
        let notify_ref = Arc::clone(&engine.ready_notify);
        let events_ref = engine.events_tx.clone();
        let err_ref = Arc::clone(&engine.fallback_error);
        let ms_ref = Arc::clone(&engine.warmup_ms);
        let done_ref = Arc::clone(&engine.warmup_done);
        let shutdown_ref = Arc::clone(&engine.shutdown);

        let rt_handle = tokio::runtime::Handle::try_current().ok();
        let rt_for_forwarder = rt_handle.clone();

        let run_warmup = move || {
            let started = Instant::now();
            let (backend, fallback_err) = loader();
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

            if shutdown_ref.load(Ordering::SeqCst) {
                return;
            }

            let mut rx = backend.subscribe_events();
            if let Ok(mut err_guard) = err_ref.write() {
                *err_guard = fallback_err.clone();
            }
            if let Ok(mut guard) = inner_ref.write() {
                *guard = Some(Arc::clone(&backend));
            }
            ms_ref.store(elapsed_ms, Ordering::Release);
            done_ref.store(true, Ordering::Release);
            notify_ref.notify_waiters();

            if let Some(err_msg) = fallback_err {
                let fallback_state = PlaybackState {
                    effective_speed: clamped_mods.speed,
                    modifiers: clamped_mods,
                    error: Some(err_msg),
                    ..Default::default()
                };
                let _ = events_ref.send(EngineEvent::StateChanged {
                    state: fallback_state,
                });
            }

            if let Some(handle) = rt_for_forwarder {
                handle.spawn(async move {
                    loop {
                        if shutdown_ref.load(Ordering::Relaxed) {
                            break;
                        }
                        match rx.recv().await {
                            Ok(ev) => {
                                let _ = events_ref.send(ev);
                            }
                            Err(RecvError::Lagged(_)) => continue,
                            Err(RecvError::Closed) => break,
                        }
                    }
                });
            } else {
                let _ = thread::Builder::new()
                    .name("floatplay-lazy-events".to_string())
                    .spawn(move || loop {
                        if shutdown_ref.load(Ordering::Relaxed) {
                            break;
                        }
                        match rx.blocking_recv() {
                            Ok(ev) => {
                                let _ = events_ref.send(ev);
                            }
                            Err(RecvError::Lagged(_)) => continue,
                            Err(RecvError::Closed) => break,
                        }
                    });
            }
        };

        if let Some(handle) = rt_handle {
            handle.spawn_blocking(run_warmup);
        } else if let Err(err) = thread::Builder::new()
            .name("floatplay-mpv-warmup".to_string())
            .spawn(run_warmup)
        {
            warn!(error = %err, "failed to spawn warmup thread; running inline");
            let started = Instant::now();
            let mock = MockMpvEngine::new();
            let msg = format!("failed to spawn mpv warmup thread ({err}); using fallback mode");
            mock.set_error(Some(msg.clone()));
            let backend: Arc<dyn MediaEngine> = Arc::new(mock);
            if let Ok(mut err_guard) = engine.fallback_error.write() {
                *err_guard = Some(msg);
            }
            if let Ok(mut guard) = engine.inner.write() {
                *guard = Some(backend);
            }
            engine.warmup_ms.store(
                u64::try_from(started.elapsed().as_millis()).unwrap_or(0),
                Ordering::Release,
            );
            engine.warmup_done.store(true, Ordering::Release);
            engine.ready_notify.notify_waiters();
        }

        engine
    }

    /// Returns `true` once background warmup (or fallback initialization) has completed.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.warmup_done.load(Ordering::Acquire)
    }

    /// Returns background warmup wall-clock duration in milliseconds once complete.
    #[must_use]
    pub fn warmup_duration_ms(&self) -> Option<u64> {
        if self.is_ready() {
            Some(self.warmup_ms.load(Ordering::Acquire))
        } else {
            None
        }
    }

    /// Returns the fallback error message if `libmpv` could not be loaded/initialized.
    #[must_use]
    pub fn fallback_error(&self) -> Option<String> {
        self.fallback_error
            .read()
            .ok()
            .and_then(|guard| guard.clone())
    }

    fn current_engine(&self) -> Option<Arc<dyn MediaEngine>> {
        self.inner.read().ok().and_then(|guard| guard.clone())
    }

    /// Awaits background warmup completion and returns the initialized [`MediaEngine`].
    pub async fn ensure_ready(&self) -> Arc<dyn MediaEngine> {
        loop {
            let notified = self.ready_notify.notified();
            if let Some(engine) = self.current_engine() {
                return engine;
            }
            notified.await;
        }
    }
}

#[async_trait]
impl MediaEngine for LazyMpvEngine {
    async fn load_media(&self, payload: OpenMediaPayload) -> Result<(), EngineError> {
        self.ensure_ready().await.load_media(payload).await
    }

    async fn set_paused(&self, paused: bool) -> Result<(), EngineError> {
        self.ensure_ready().await.set_paused(paused).await
    }

    async fn toggle_pause(&self) -> Result<bool, EngineError> {
        self.ensure_ready().await.toggle_pause().await
    }

    async fn seek(&self, time_sec: f64, relative: bool) -> Result<(), EngineError> {
        self.ensure_ready().await.seek(time_sec, relative).await
    }

    async fn frame_step(&self, direction: FrameStepDirection) -> Result<(), EngineError> {
        self.ensure_ready().await.frame_step(direction).await
    }

    async fn apply_modifiers(
        &self,
        patch: PartialVideoModifiers,
    ) -> Result<VideoModifiers, EngineError> {
        self.ensure_ready().await.apply_modifiers(patch).await
    }

    async fn reset_modifiers(&self) -> Result<VideoModifiers, EngineError> {
        self.ensure_ready().await.reset_modifiers().await
    }

    async fn set_speed(&self, speed: f64) -> Result<(), EngineError> {
        self.ensure_ready().await.set_speed(speed).await
    }

    async fn set_effective_speed(
        &self,
        effective_speed: f64,
        silence_active: bool,
        hold_boost_active: bool,
    ) -> Result<(), EngineError> {
        self.ensure_ready()
            .await
            .set_effective_speed(effective_speed, silence_active, hold_boost_active)
            .await
    }

    async fn set_zoom_pan(&self, zoom: f64, pan_x: f64, pan_y: f64) -> Result<(), EngineError> {
        self.ensure_ready()
            .await
            .set_zoom_pan(zoom, pan_x, pan_y)
            .await
    }

    async fn select_track(
        &self,
        track_type: TrackType,
        track_id: Option<u64>,
    ) -> Result<(), EngineError> {
        self.ensure_ready()
            .await
            .select_track(track_type, track_id)
            .await
    }

    async fn select_secondary_subtitle(&self, track_id: Option<u64>) -> Result<(), EngineError> {
        self.ensure_ready()
            .await
            .select_secondary_subtitle(track_id)
            .await
    }

    async fn set_effective_sub_scale(&self, scale: f64) -> Result<(), EngineError> {
        self.ensure_ready()
            .await
            .set_effective_sub_scale(scale)
            .await
    }

    async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), EngineError> {
        self.ensure_ready().await.add_subtitle(subtitle).await
    }

    async fn add_audio_track(
        &self,
        url: String,
        title: Option<String>,
        lang: Option<String>,
    ) -> Result<(), EngineError> {
        self.ensure_ready()
            .await
            .add_audio_track(url, title, lang)
            .await
    }

    async fn detect_crop(&self) -> Result<CropRect, EngineError> {
        self.ensure_ready().await.detect_crop().await
    }

    async fn clear_crop(&self) -> Result<VideoModifiers, EngineError> {
        self.ensure_ready().await.clear_crop().await
    }

    async fn state(&self) -> PlaybackState {
        if let Some(engine) = self.current_engine() {
            engine.state().await
        } else {
            let mods = self.initial_modifiers.clone();
            PlaybackState {
                effective_speed: mods.speed,
                modifiers: mods,
                ..Default::default()
            }
        }
    }

    async fn close_media(&self) -> Result<(), EngineError> {
        self.ensure_ready().await.close_media().await
    }

    async fn set_buffer_preset(&self, preset: BufferPreset) -> Result<(), EngineError> {
        if let Ok(mut guard) = self.buffer_preset.write() {
            *guard = preset;
        }
        self.ensure_ready().await.set_buffer_preset(preset).await
    }

    fn subscribe_events(&self) -> broadcast::Receiver<EngineEvent> {
        self.events_tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_property_and_lifecycle_handlers_emit_buffering_duration_and_cache_events() {
        let state = Arc::new(RwLock::new(PlaybackState::default()));
        let (events_tx, mut rx) = broadcast::channel(64);
        let mut last_pct: Option<u8> = None;

        // StartFile sets buffering=true, eof_reached=false, clears buffering_percent, and emits StateChanged.
        state.write().unwrap().eof_reached = true;
        state.write().unwrap().buffering_percent = Some(80);
        handle_buffering_lifecycle_event(&state, &events_tx, &mut last_pct, true);
        match rx.try_recv().unwrap() {
            EngineEvent::StateChanged { state: s } => {
                assert!(s.buffering);
                assert!(!s.eof_reached);
                assert!(s.buffering_percent.is_none());
            }
            other => panic!("expected StateChanged on StartFile, got {other:?}"),
        }

        // cache-buffering-state clamps 0..=100, stores percent, and throttles emissions to >= 5%.
        handle_scalar_property_change(
            &state,
            &events_tx,
            &mut last_pct,
            "cache-buffering-state",
            MpvPropertyValue::Int64(12),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::StateChanged { state: s } if s.buffering_percent == Some(12)
        ));

        // 2% delta should update state.buffering_percent without emitting StateChanged.
        handle_scalar_property_change(
            &state,
            &events_tx,
            &mut last_pct,
            "cache-buffering-state",
            MpvPropertyValue::Int64(14),
        );
        assert_eq!(state.read().unwrap().buffering_percent, Some(14));
        assert!(rx.try_recv().is_err());

        // >= 5% delta from last emitted (12 -> 18) emits StateChanged, and Double > 100 clamps to 100.
        handle_scalar_property_change(
            &state,
            &events_tx,
            &mut last_pct,
            "cache-buffering-state",
            MpvPropertyValue::Double(125.4),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::StateChanged { state: s } if s.buffering_percent == Some(100)
        ));

        // PlaybackRestart clears buffering & buffering_percent and emits StateChanged.
        handle_buffering_lifecycle_event(&state, &events_tx, &mut last_pct, false);
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::StateChanged { state: s } if !s.buffering && s.buffering_percent.is_none()
        ));

        // paused-for-cache emits StateChanged only when buffering flips.
        handle_scalar_property_change(
            &state,
            &events_tx,
            &mut last_pct,
            "paused-for-cache",
            MpvPropertyValue::Flag(true),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::StateChanged { state: s } if s.buffering
        ));
        handle_scalar_property_change(
            &state,
            &events_tx,
            &mut last_pct,
            "paused-for-cache",
            MpvPropertyValue::Flag(true),
        );
        assert!(rx.try_recv().is_err());
        handle_scalar_property_change(
            &state,
            &events_tx,
            &mut last_pct,
            "cache-buffering-state",
            MpvPropertyValue::Int64(42),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::StateChanged { state: s } if s.buffering_percent == Some(42)
        ));
        handle_scalar_property_change(
            &state,
            &events_tx,
            &mut last_pct,
            "paused-for-cache",
            MpvPropertyValue::Flag(false),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::StateChanged { state: s } if !s.buffering && s.buffering_percent.is_none()
        ));

        // duration transition <= 0 -> > 0 emits StateChanged; minor 0.1s jitter does not.
        handle_scalar_property_change(
            &state,
            &events_tx,
            &mut last_pct,
            "duration",
            MpvPropertyValue::Double(120.0),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::StateChanged { state: s } if (s.duration_sec - 120.0).abs() < f64::EPSILON
        ));
        handle_scalar_property_change(
            &state,
            &events_tx,
            &mut last_pct,
            "duration",
            MpvPropertyValue::Double(120.1),
        );
        assert!(rx.try_recv().is_err());

        // demuxer-cache-duration computes clamped buffered_sec and time-pos forwards it.
        handle_scalar_property_change(
            &state,
            &events_tx,
            &mut last_pct,
            "time-pos",
            MpvPropertyValue::Double(50.0),
        );
        let _ = rx.try_recv().unwrap();
        handle_scalar_property_change(
            &state,
            &events_tx,
            &mut last_pct,
            "demuxer-cache-duration",
            MpvPropertyValue::Double(90.0),
        );
        assert!((state.read().unwrap().buffered_sec - 120.0).abs() < 0.2);

        handle_scalar_property_change(
            &state,
            &events_tx,
            &mut last_pct,
            "time-pos",
            MpvPropertyValue::Double(51.0),
        );
        match rx.try_recv().unwrap() {
            EngineEvent::TimePos {
                time_pos_sec,
                duration_sec,
                buffered_sec,
            } => {
                assert!((time_pos_sec - 51.0).abs() < f64::EPSILON);
                assert!(duration_sec.is_some());
                assert!(buffered_sec.is_some());
            }
            other => panic!("expected TimePos, got {other:?}"),
        }
    }

    #[test]
    fn buffering_tracker_computes_reasons_and_priorities() {
        let mut tracker = BufferingTracker {
            loading_file: true,
            expecting_external_audio: true,
            external_audio_ready: false,
            mpv_seeking: true,
            audio_underrun: true,
            video_underrun: false,
            audio_ready: false,
            video_ready: false,
            paused_for_cache: true,
            core_idle: true,
            buffer_hold: false,
        };
        assert_eq!(tracker.compute(false, false, true, true), (false, None));
        assert_eq!(
            tracker.compute(true, false, false, true),
            (true, Some("Loading video & audio…"))
        );

        tracker.expecting_external_audio = false;
        assert_eq!(
            tracker.compute(true, false, false, false),
            (true, Some("Loading…"))
        );

        tracker.loading_file = false;
        tracker.expecting_external_audio = true;
        assert_eq!(
            tracker.compute(false, false, false, true),
            (true, Some("Buffering audio…"))
        );

        tracker.external_audio_ready = true;
        assert_eq!(
            tracker.compute(false, true, false, false),
            (true, Some("Seeking…"))
        );

        tracker.mpv_seeking = false;
        assert_eq!(
            tracker.compute(false, true, false, true),
            (true, Some("Seeking…"))
        );

        assert_eq!(
            tracker.compute(false, false, false, false),
            (true, Some("Buffering audio…"))
        );

        tracker.audio_underrun = false;
        assert_eq!(
            tracker.compute(true, false, false, false),
            (true, Some("Buffering…"))
        );

        tracker.paused_for_cache = false;
        assert_eq!(
            tracker.compute(false, false, false, false),
            (true, Some("Buffering…"))
        );
        assert_eq!(tracker.compute(false, true, false, false), (false, None));
        assert_eq!(tracker.compute(true, false, false, false), (false, None));

        tracker.core_idle = false;
        assert_eq!(tracker.compute(false, false, false, false), (false, None));

        // Dual-stream buffer hold gates playback until BOTH audio and video reach ready.
        tracker.video_ready = true;
        tracker.audio_ready = false;
        tracker.audio_underrun = true;
        assert!(tracker.update_buffer_hold(false, false, false, false));
        assert_eq!(
            tracker.compute(false, false, false, false),
            (true, Some("Buffering audio…"))
        );
        // Even if underrun rises slightly above 0.25s (say 1.0s < 3.0s ready), hold remains until audio_ready=true.
        tracker.audio_underrun = false;
        assert!(tracker.update_buffer_hold(false, false, false, false));
        assert_eq!(
            tracker.compute(false, false, false, false),
            (true, Some("Buffering audio…"))
        );
        tracker.audio_ready = true;
        assert!(!tracker.update_buffer_hold(false, false, false, false));
        assert_eq!(tracker.compute(false, false, false, false), (false, None));
    }

    #[test]
    fn parse_demuxer_cache_readiness_handles_youtube_external_audio_and_muxed_streams() {
        assert_eq!(
            parse_demuxer_cache_readiness("not json", true, true, 3.0),
            DemuxerCacheReadiness::default()
        );
        assert_eq!(
            parse_demuxer_cache_readiness("{}", true, false, 3.0),
            DemuxerCacheReadiness::default()
        );

        let eof_json = r#"{"eof":true,"ts-per-stream":[{"type":"video","cache-duration":5.0},{"type":"audio","cache-duration":0.0}]}"#;
        assert_eq!(
            parse_demuxer_cache_readiness(eof_json, true, true, 3.0),
            DemuxerCacheReadiness::default()
        );

        // Split YouTube stream (`audio-files`): primary demuxer reports ONLY `video` in `ts-per-stream`.
        // Before audio attaches -> audio underrun; once `external_audio_ready=true` -> NOT stuck!
        let video_only = r#"{"eof":false,"ts-per-stream":[{"type":"video","cache-duration":8.0}]}"#;
        assert_eq!(
            parse_demuxer_cache_readiness(video_only, true, false, 3.0),
            DemuxerCacheReadiness {
                audio_underrun: true,
                audio_ready: false,
                video_underrun: false,
                video_ready: true,
            }
        );
        assert_eq!(
            parse_demuxer_cache_readiness(video_only, true, true, 3.0),
            DemuxerCacheReadiness {
                audio_underrun: false,
                audio_ready: true,
                video_underrun: false,
                video_ready: true,
            }
        );

        // Muxed stream where video is buffered (`8s`) while audio is starved (`0.1s` or `1.0s < 3.0s`).
        let starved_audio = r#"{"eof":false,"ts-per-stream":[{"type":"video","cache-duration":8.0},{"type":"audio","cache-duration":0.1}]}"#;
        let r = parse_demuxer_cache_readiness(starved_audio, false, true, 3.0);
        assert!(r.audio_underrun && !r.audio_ready && !r.video_underrun && r.video_ready);

        let below_target_audio = r#"{"eof":false,"ts-per-stream":[{"type":"video","cache-duration":8.0},{"type":"audio","cache-duration":1.5}]}"#;
        let r2 = parse_demuxer_cache_readiness(below_target_audio, false, true, 3.0);
        assert!(!r2.audio_underrun && !r2.audio_ready && !r2.video_underrun && r2.video_ready);

        let both_ready = r#"{"eof":false,"ts-per-stream":[{"type":"video","cache-duration":4.0},{"type":"audio","cache-duration":3.5}]}"#;
        let r3 = parse_demuxer_cache_readiness(both_ready, false, true, 3.0);
        assert!(!r3.audio_underrun && r3.audio_ready && !r3.video_underrun && r3.video_ready);

        let audio_eof = r#"{"eof":false,"ts-per-stream":[{"type":"video","cache-duration":8.0},{"type":"audio","cache-duration":0.0,"eof":true}]}"#;
        assert_eq!(
            parse_demuxer_cache_readiness(audio_eof, false, true, 3.0),
            DemuxerCacheReadiness::default()
        );

        assert!(
            (target_resume_buffer_sec(BufferPreset::FastStart, false, 100.0, 0.0) - 2.0).abs()
                < 1e-6
        );
        assert!(
            (target_resume_buffer_sec(BufferPreset::LowInternet, false, 100.0, 98.0) - 1.5).abs()
                < 1e-6
        );
        assert!(
            (target_resume_buffer_sec(BufferPreset::Balanced, false, 100.0, 99.8) - 0.1).abs()
                < 1e-6
        );
    }

    #[test]
    fn should_trigger_optimistic_seek_gates_by_scheme_and_buffer_range() {
        assert!(!should_trigger_optimistic_seek(None, 10.0, 20.0, 50.0));
        assert!(!should_trigger_optimistic_seek(
            Some("file:///C:/Movies/sample.mkv"),
            10.0,
            20.0,
            50.0
        ));
        assert!(!should_trigger_optimistic_seek(
            Some("FILE:///tmp/sample.mp4"),
            10.0,
            0.0,
            50.0
        ));

        let stream = Some("http://127.0.0.1:11470/hash/0");
        assert!(!should_trigger_optimistic_seek(stream, 10.0, 20.0, 15.0));
        assert!(!should_trigger_optimistic_seek(stream, 10.0, 20.0, 7.0));
        assert!(should_trigger_optimistic_seek(stream, 10.0, 20.0, 20.3));
        assert!(should_trigger_optimistic_seek(stream, 10.0, 20.0, 4.5));
        assert!(should_trigger_optimistic_seek(stream, 0.0, 0.0, 1.0));
        assert!(!should_trigger_optimistic_seek(stream, 0.0, 0.0, 0.2));
    }

    #[test]
    fn sync_buffering_state_and_tracker_handlers_gate_seeking_core_idle_and_pause() {
        let initial = PlaybackState {
            idle: false,
            ..PlaybackState::default()
        };
        let state = Arc::new(RwLock::new(initial));
        let (events_tx, mut rx) = broadcast::channel(64);
        let mut last_pct: Option<u8> = None;
        let mut tracker = BufferingTracker::default();
        let expecting_ext = AtomicBool::new(false);
        let opt_seeking = AtomicBool::new(true);

        sync_buffering_state(&state, &tracker, &opt_seeking, &events_tx, &mut last_pct);
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::StateChanged { state: s }
                if s.buffering && s.buffering_reason.as_deref() == Some("Seeking…")
        ));

        // mpv_seeking=false while optimistic_seeking=true keeps Seeking… active until PlaybackRestart.
        assert!(handle_scalar_property_change_with_tracker(
            &state,
            &events_tx,
            &mut last_pct,
            &mut tracker,
            &opt_seeking,
            "seeking",
            MpvPropertyValue::Flag(false),
        ));
        assert!(rx.try_recv().is_err());

        handle_buffering_lifecycle_event_with_tracker(
            &state,
            &events_tx,
            &mut last_pct,
            &mut tracker,
            &expecting_ext,
            &opt_seeking,
            false,
        );
        assert!(!opt_seeking.load(Ordering::Acquire));
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::StateChanged { state: s } if !s.buffering && s.buffering_reason.is_none()
        ));

        // core-idle while unpaused triggers Buffering…; pausing clears it immediately.
        handle_scalar_property_change_with_tracker(
            &state,
            &events_tx,
            &mut last_pct,
            &mut tracker,
            &opt_seeking,
            "core-idle",
            MpvPropertyValue::Flag(true),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::StateChanged { state: s }
                if s.buffering && s.buffering_reason.as_deref() == Some("Buffering…")
        ));

        handle_scalar_property_change_with_tracker(
            &state,
            &events_tx,
            &mut last_pct,
            &mut tracker,
            &opt_seeking,
            "pause",
            MpvPropertyValue::Flag(true),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::Paused { paused: true }
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::StateChanged { state: s } if !s.buffering && s.buffering_reason.is_none()
        ));

        // Unpausing while core_idle is still true resumes Buffering…, cleared by eof-reached=true.
        handle_scalar_property_change_with_tracker(
            &state,
            &events_tx,
            &mut last_pct,
            &mut tracker,
            &opt_seeking,
            "pause",
            MpvPropertyValue::Flag(false),
        );
        let _ = rx.try_recv().unwrap(); // Paused { paused: false }
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::StateChanged { state: s }
                if s.buffering && s.buffering_reason.as_deref() == Some("Buffering…")
        ));

        handle_scalar_property_change_with_tracker(
            &state,
            &events_tx,
            &mut last_pct,
            &mut tracker,
            &opt_seeking,
            "eof-reached",
            MpvPropertyValue::Flag(true),
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::Eof { reason_error: None }
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            EngineEvent::StateChanged { state: s }
                if s.eof_reached && !s.buffering && s.buffering_reason.is_none()
        ));
    }

    #[test]
    fn optimistic_seek_stays_active_until_target_buffer_is_ready_both_playing_and_paused() {
        let mut tracker = BufferingTracker {
            loading_file: false,
            expecting_external_audio: false,
            external_audio_ready: true,
            mpv_seeking: false,
            audio_underrun: false,
            video_underrun: false,
            audio_ready: false,
            video_ready: false,
            paused_for_cache: false,
            core_idle: false,
            buffer_hold: false,
        };
        // Even if PlaybackRestart fires with 0s buffered (`audio_ready=false, video_ready=false`),
        // optimistic_seeking MUST stay active (and buffer_hold pauses unpaused playback).
        assert!(!tracker.should_clear_optimistic_seek(false, false, false, true));
        assert!(!tracker.should_clear_optimistic_seek(false, true, false, true));
        assert!(tracker.update_buffer_hold(false, false, false, true));

        // Only video buffered while audio lags -> still holds and keeps Seeking… active.
        tracker.video_ready = true;
        assert!(!tracker.should_clear_optimistic_seek(false, false, false, true));
        assert!(tracker.update_buffer_hold(false, false, false, true));

        // Both audio and video buffered -> clears seek loading screen and releases hold.
        tracker.audio_ready = true;
        assert!(tracker.should_clear_optimistic_seek(false, false, false, true));
        assert!(tracker.should_clear_optimistic_seek(false, true, false, true));
        assert!(!tracker.update_buffer_hold(false, false, false, false));

        // Paused seek still blocks clearing while mpv_seeking or paused_for_cache is active.
        tracker.paused_for_cache = true;
        assert!(!tracker.should_clear_optimistic_seek(false, true, false, true));
        tracker.paused_for_cache = false;
        assert!(tracker.should_clear_optimistic_seek(false, true, false, true));
    }

    #[tokio::test]
    async fn mock_engine_add_audio_track_and_build_args() {
        assert_eq!(
            build_audio_add_args("https://audio.example/1", "", ""),
            vec!["audio-add", "https://audio.example/1", "select"]
        );
        assert_eq!(
            build_audio_add_args("https://audio.example/2", "Portuguese (Brazil)", "pt-BR"),
            vec![
                "audio-add",
                "https://audio.example/2",
                "select",
                "Portuguese (Brazil)",
                "pt-BR",
            ]
        );

        let engine = MockMpvEngine::new();
        engine
            .load_media(OpenMediaPayload {
                url: "https://video.example/v.mp4".to_string(),
                ..Default::default()
            })
            .await
            .unwrap();
        engine
            .add_audio_track(
                "https://audio.example/pt.webm".to_string(),
                Some("Portuguese (Brazil)".to_string()),
                Some("pt-BR".to_string()),
            )
            .await
            .unwrap();

        let state = engine.state().await;
        let audio_tracks: Vec<_> = state
            .tracks
            .iter()
            .filter(|t| t.track_type == TrackType::Audio)
            .collect();
        assert_eq!(audio_tracks.len(), 2);
        assert!(!audio_tracks[0].selected);
        assert!(audio_tracks[1].selected);
        assert_eq!(
            audio_tracks[1].title.as_deref(),
            Some("Portuguese (Brazil)")
        );
        assert_eq!(audio_tracks[1].lang.as_deref(), Some("pt-BR"));
    }

    #[tokio::test]
    async fn mock_engine_resets_track_selection_props_to_auto_on_load_and_close() {
        let engine = MockMpvEngine::new();
        engine
            .load_media(OpenMediaPayload {
                url: "https://video.example/ep1.mkv".to_string(),
                ..Default::default()
            })
            .await
            .unwrap();
        engine
            .select_track(TrackType::Audio, Some(2))
            .await
            .unwrap();
        engine.select_track(TrackType::Sub, None).await.unwrap();

        let sel_ops = engine.mpv_ops_history();
        assert!(sel_ops.iter().any(|op| matches!(
            op,
            MpvOp::SetPropertyI64 { name, value } if name == "aid" && *value == 2
        )));
        assert!(sel_ops.iter().any(|op| matches!(
            op,
            MpvOp::SetPropertyString { name, value } if name == "sid" && value == "no"
        )));

        engine.clear_history();
        engine
            .load_media(OpenMediaPayload {
                url: "https://video.example/ep2.mkv".to_string(),
                ..Default::default()
            })
            .await
            .unwrap();

        let reload_ops = engine.mpv_ops_history();
        let loadfile_idx = reload_ops
            .iter()
            .position(|op| matches!(op, MpvOp::Command(args) if args.first().map(String::as_str) == Some("loadfile")))
            .expect("expected loadfile op");
        for prop in ["vid", "aid", "sid"] {
            let reset_idx = reload_ops
                .iter()
                .position(|op| {
                    matches!(
                        op,
                        MpvOp::SetPropertyString { name, value } if name == prop && value == "auto"
                    )
                })
                .unwrap_or_else(|| panic!("expected `{prop}=auto` reset before loadfile"));
            assert!(
                reset_idx < loadfile_idx,
                "`{prop}=auto` must precede loadfile"
            );
        }

        engine.clear_history();
        engine.close_media().await.unwrap();
        let close_ops = engine.mpv_ops_history();
        for prop in ["vid", "aid", "sid"] {
            assert!(
                close_ops.iter().any(|op| matches!(
                    op,
                    MpvOp::SetPropertyString { name, value } if name == prop && value == "auto"
                )),
                "close_media must reset `{prop}=auto`"
            );
        }
        assert!(close_ops.iter().any(|op| matches!(
            op,
            MpvOp::SetPropertyString { name, value } if name == "secondary-sid" && value == "no"
        )));
    }

    #[tokio::test]
    async fn mock_engine_dual_subtitles_mutual_exclusion_and_sub_scale() {
        let engine = MockMpvEngine::new();
        engine
            .load_media(OpenMediaPayload {
                url: "https://video.example/dual.mkv".to_string(),
                ..Default::default()
            })
            .await
            .unwrap();
        engine.set_mock_tracks(vec![
            TrackInfo {
                id: 1,
                track_type: TrackType::Sub,
                title: Some("English".to_string()),
                lang: Some("en".to_string()),
                codec: Some("subrip".to_string()),
                selected: true,
                default: Some(true),
                forced: None,
                external: Some(false),
                channels: None,
                sample_rate_hz: None,
                width: None,
                height: None,
            },
            TrackInfo {
                id: 2,
                track_type: TrackType::Sub,
                title: Some("Japanese".to_string()),
                lang: Some("ja".to_string()),
                codec: Some("subrip".to_string()),
                selected: false,
                default: Some(false),
                forced: None,
                external: Some(false),
                channels: None,
                sample_rate_hz: None,
                width: None,
                height: None,
            },
        ]);

        // Reject overflowing secondary track IDs just like LibMpvEngine.
        assert!(matches!(
            engine.select_secondary_subtitle(Some(u64::MAX)).await,
            Err(EngineError::InvalidArgument(_))
        ));

        // Reject choosing active primary subtitle as secondary.
        assert!(engine.select_secondary_subtitle(Some(1)).await.is_err());

        // Select distinct secondary subtitle.
        engine.select_secondary_subtitle(Some(2)).await.unwrap();
        assert_eq!(engine.state().await.secondary_sub_id, Some(2));

        // Track-list reconciliation clears secondary_sub_id if missing or promoted to primary.
        assert!(secondary_sub_needs_clear(Some(2), &[]));
        assert!(secondary_sub_needs_clear(
            Some(2),
            &[TrackInfo {
                id: 2,
                track_type: TrackType::Sub,
                title: None,
                lang: None,
                codec: None,
                selected: true,
                default: None,
                forced: None,
                external: None,
                channels: None,
                sample_rate_hz: None,
                width: None,
                height: None,
            }]
        ));
        assert!(!secondary_sub_needs_clear(
            Some(2),
            &[TrackInfo {
                id: 2,
                track_type: TrackType::Sub,
                title: None,
                lang: None,
                codec: None,
                selected: false,
                default: None,
                forced: None,
                external: None,
                channels: None,
                sample_rate_hz: None,
                width: None,
                height: None,
            }]
        ));

        // Selecting track 2 as primary must automatically clear secondary-sid.
        engine.clear_history();
        engine.select_track(TrackType::Sub, Some(2)).await.unwrap();
        assert_eq!(engine.state().await.secondary_sub_id, None);
        assert!(engine.mpv_ops_history().iter().any(|op| matches!(
            op,
            MpvOp::SetPropertyString { name, value } if name == "secondary-sid" && value == "no"
        )));

        // Runtime effective sub-scale updates both primary and secondary mpv properties without mutating saved modifiers.
        engine.clear_history();
        engine.set_effective_sub_scale(1.45).await.unwrap();
        assert!((engine.state().await.modifiers.subtitle.scale - 1.0).abs() < f64::EPSILON);
        assert!(engine.mpv_ops_history().iter().any(|op| matches!(
            op,
            MpvOp::SetPropertyF64 { name, value } if name == "sub-scale" && (*value - 1.45).abs() < 1e-6
        )));
        assert!(engine.mpv_ops_history().iter().any(|op| matches!(
            op,
            MpvOp::SetPropertyF64 { name, value } if name == "secondary-sub-scale" && (*value - 1.45).abs() < 1e-6
        )));
    }

    #[test]
    fn parse_mpv_track_list_distinguishes_primary_and_secondary_via_main_selection() {
        let json = r#"[
            {"id":1,"type":"video","selected":true,"main-selection":0},
            {"id":1,"type":"sub","title":"SRT Primary","lang":"en","selected":true,"main-selection":0,"external":true},
            {"id":2,"type":"sub","title":"SRT Secondary","lang":"pt","selected":true,"main-selection":1,"external":true},
            {"id":3,"type":"sub","title":"ASS Third","lang":"ja","selected":false}
        ]"#;
        let (tracks, parsed_sec) = parse_mpv_track_list_with_secondary(json).unwrap();
        assert_eq!(parsed_sec, Some(2));
        let sub1 = tracks
            .iter()
            .find(|t| t.track_type == TrackType::Sub && t.id == 1)
            .unwrap();
        let sub2 = tracks
            .iter()
            .find(|t| t.track_type == TrackType::Sub && t.id == 2)
            .unwrap();
        let sub3 = tracks
            .iter()
            .find(|t| t.track_type == TrackType::Sub && t.id == 3)
            .unwrap();
        assert!(sub1.selected);
        assert!(!sub2.selected);
        assert!(!sub3.selected);
        assert!(!secondary_sub_needs_clear(Some(2), &tracks));
        assert_eq!(
            reconcile_secondary_sub_id(None, &tracks, parsed_sec),
            (Some(2), false)
        );
        assert_eq!(
            reconcile_secondary_sub_id(Some(2), &tracks, parsed_sec),
            (Some(2), false)
        );
        // If track 2 becomes main-selection 0 (primary), secondary must clear.
        let promoted = r#"[
            {"id":2,"type":"sub","selected":true,"main-selection":0}
        ]"#;
        let (p_tracks, p_sec) = parse_mpv_track_list_with_secondary(promoted).unwrap();
        assert_eq!(p_sec, None);
        assert!(p_tracks[0].selected);
        assert!(secondary_sub_needs_clear(Some(2), &p_tracks));
        assert_eq!(
            reconcile_secondary_sub_id(Some(2), &p_tracks, p_sec),
            (None, true)
        );
    }

    #[test]
    fn resolve_loadfile_target_decodes_file_uris_and_strips_extended_prefixes() {
        assert_eq!(
            resolve_loadfile_target_for_os(
                "file:///C:/My%20Videos/Ep%2001%20%5B1080p%5D.mkv",
                true
            ),
            r"C:\My Videos\Ep 01 [1080p].mkv"
        );
        assert_eq!(
            resolve_loadfile_target_for_os(
                "file://localhost/C:/Users/Rick/%E6%97%A5%E6%9C%AC%E8%AA%9E.mkv",
                true
            ),
            r"C:\Users\Rick\日本語.mkv"
        );
        assert_eq!(
            resolve_loadfile_target_for_os("file:///C|/Movies/a%20b.mp4", true),
            r"C:\Movies\a b.mp4"
        );
        assert_eq!(
            resolve_loadfile_target_for_os("file://%3F/C:/Movies/ep%201.mkv", true),
            r"C:\Movies\ep 1.mkv"
        );
        assert_eq!(
            resolve_loadfile_target_for_os("file:////?/C:/Movies/ep%201.mkv", true),
            r"C:\Movies\ep 1.mkv"
        );
        assert_eq!(
            resolve_loadfile_target_for_os("file:///?/C:/Movies/ep%201.mkv", true),
            r"C:\Movies\ep 1.mkv"
        );
        assert_eq!(
            resolve_loadfile_target_for_os("file:///C:/Movies/ep%201.mkv?foo=1#bar", true),
            r"C:\Movies\ep 1.mkv"
        );
        assert_eq!(
            resolve_loadfile_target_for_os("file:////?/UNC/server/share/ep%201.mkv", true),
            r"\\server\share\ep 1.mkv"
        );
        assert_eq!(
            resolve_loadfile_target_for_os(r"\\?\C:\Movies\raw file.mkv", true),
            r"C:\Movies\raw file.mkv"
        );
        assert_eq!(
            resolve_loadfile_target_for_os("file://nas/media/show%201.mkv", true),
            r"\\nas\media\show 1.mkv"
        );
        assert_eq!(
            resolve_loadfile_target_for_os("file:///home/user/My%20Video%20%5B4K%5D.mkv", false),
            "/home/user/My Video [4K].mkv"
        );
        assert_eq!(
            resolve_loadfile_target_for_os("https://example.com/video%201.mp4", true),
            "https://example.com/video%201.mp4"
        );
        assert_eq!(
            resolve_loadfile_target_for_os("file:///C:/bad%ZZ.mkv", true),
            "file:///C:/bad%ZZ.mkv"
        );
    }

    #[test]
    fn buffer_hold_watchdog_pause_guard_and_missing_stream_duration_regressions() {
        // 1. Missing per-stream duration metadata in ts-per-stream is neutral (no false underrun).
        let missing_audio_dur = r#"{"eof":false,"ts-per-stream":[{"type":"video","cache-duration":8.0},{"type":"audio"}]}"#;
        let (r_missing, min_c) = parse_demuxer_cache_state(missing_audio_dur, false, true, 3.0);
        assert_eq!(
            r_missing,
            DemuxerCacheReadiness {
                audio_underrun: false,
                audio_ready: true,
                video_underrun: false,
                video_ready: true,
            }
        );
        assert_eq!(min_c, Some(8.0));

        // 2. should_clear_optimistic_seek_with_hold counts buffer_hold_active as paused so core_idle=true doesn't deadlock.
        let ready_idle_tracker = BufferingTracker {
            loading_file: false,
            expecting_external_audio: false,
            external_audio_ready: true,
            mpv_seeking: false,
            audio_underrun: false,
            video_underrun: false,
            audio_ready: true,
            video_ready: true,
            paused_for_cache: false,
            core_idle: true,
            buffer_hold: true,
        };
        assert!(should_clear_optimistic_seek_with_hold(
            &ready_idle_tracker,
            false,
            false,
            true,
            false,
            true
        ));

        // 3. compute_buffer_hold_transition releases hold and returns Some(false) when cache becomes ready.
        let state = Arc::new(RwLock::new(PlaybackState {
            idle: false,
            ..PlaybackState::default()
        }));
        let mut tracker = ready_idle_tracker;
        let opt_seeking = AtomicBool::new(false);
        let user_paused = AtomicBool::new(false);
        let buffer_hold_active = AtomicBool::new(true);
        let watchdog = std::sync::Mutex::new(HoldWatchdog::default());
        let pause_guard = std::sync::Mutex::new(PauseGuard::default());
        let t0 = Instant::now();
        let cmd = compute_buffer_hold_transition(
            &state,
            &mut tracker,
            &opt_seeking,
            &user_paused,
            &buffer_hold_active,
            &watchdog,
            &pause_guard,
            Some(4.0),
            t0,
        );
        assert_eq!(cmd, Some(false));
        assert!(!buffer_hold_active.load(Ordering::Acquire));

        // 4. Stale PropertyChange("pause", true) right after unhold is ignored until pause=false or timeout.
        assert!(!should_accept_mpv_pause_change(
            true,
            &user_paused,
            &buffer_hold_active,
            &pause_guard,
            t0 + Duration::from_millis(100),
        ));
        assert!(should_accept_mpv_pause_change(
            false,
            &user_paused,
            &buffer_hold_active,
            &pause_guard,
            t0 + Duration::from_millis(150),
        ));
        assert!(should_accept_mpv_pause_change(
            true,
            &user_paused,
            &buffer_hold_active,
            &pause_guard,
            t0 + Duration::from_millis(200),
        ));

        // Also expires automatically if mpv coalesced pause=false away.
        pause_guard.lock().unwrap().mark_unhold_sent(t0);
        assert!(should_accept_mpv_pause_change(
            true,
            &user_paused,
            &buffer_hold_active,
            &pause_guard,
            t0 + PAUSE_UNHOLD_GUARD_TIMEOUT + Duration::from_millis(10),
        ));

        // 5. Near-EOF plateau at 2.5s (< 3.0s ready) trips stall watchdog at 6s and stays bypassed until cache advances > 0.25s.
        let mut wd = HoldWatchdog::default();
        assert!(!wd.observe_hold(true, Some(2.5), t0));
        assert!(!wd.observe_hold(true, Some(2.5), t0 + Duration::from_secs(5)));
        assert!(wd.observe_hold(true, Some(2.5), t0 + BUFFER_HOLD_STALL_TIMEOUT));
        assert!(wd.is_forced_release());
        assert!(!wd.observe_hold(false, Some(2.5), t0 + Duration::from_secs(7)));
        assert!(wd.is_forced_release());
        assert!(!wd.observe_hold(false, Some(2.9), t0 + Duration::from_secs(8)));
        assert!(!wd.is_forced_release());

        // 6. Slow trickle still hits BUFFER_HOLD_MAX_DURATION (15s).
        wd.reset_for_seek();
        for s in 0_u32..7 {
            assert!(!wd.observe_hold(
                true,
                Some(0.2 * f64::from(s)),
                t0 + Duration::from_secs(u64::from(s) * 2)
            ));
        }
        assert!(wd.observe_hold(true, Some(1.6), t0 + BUFFER_HOLD_MAX_DURATION));

        // 7. Dead external audio track times out after EXTERNAL_AUDIO_WAIT_TIMEOUT (8s).
        wd.reset_for_load(true, t0);
        assert!(!wd.observe_external_audio(true, false, t0 + Duration::from_secs(7)));
        assert!(wd.observe_external_audio(true, false, t0 + EXTERNAL_AUDIO_WAIT_TIMEOUT));
    }

    #[test]
    fn eof_reached_emits_eof_event_once_on_false_to_true_transition() {
        let state = Arc::new(RwLock::new(PlaybackState {
            idle: false,
            ..PlaybackState::default()
        }));
        let (events_tx, mut rx) = broadcast::channel(16);
        let mut last_pct = None;
        let mut tracker = BufferingTracker::default();
        let opt_seeking = AtomicBool::new(true);

        handle_scalar_property_change_with_tracker(
            &state,
            &events_tx,
            &mut last_pct,
            &mut tracker,
            &opt_seeking,
            "eof-reached",
            MpvPropertyValue::Flag(true),
        );
        let mut eof_count = 0;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, EngineEvent::Eof { reason_error: None }) {
                eof_count += 1;
            }
        }
        assert_eq!(eof_count, 1);

        // Repeated true does NOT emit a duplicate Eof event.
        handle_scalar_property_change_with_tracker(
            &state,
            &events_tx,
            &mut last_pct,
            &mut tracker,
            &opt_seeking,
            "eof-reached",
            MpvPropertyValue::Flag(true),
        );
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, EngineEvent::Eof { .. }) {
                eof_count += 1;
            }
        }
        assert_eq!(eof_count, 1);

        // False -> true after seek re-arms Eof emission.
        handle_scalar_property_change_with_tracker(
            &state,
            &events_tx,
            &mut last_pct,
            &mut tracker,
            &opt_seeking,
            "eof-reached",
            MpvPropertyValue::Flag(false),
        );
        handle_scalar_property_change_with_tracker(
            &state,
            &events_tx,
            &mut last_pct,
            &mut tracker,
            &opt_seeking,
            "eof-reached",
            MpvPropertyValue::Flag(true),
        );
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, EngineEvent::Eof { reason_error: None }) {
                eof_count += 1;
            }
        }
        assert_eq!(eof_count, 2);

        // Idle player never emits Eof.
        state.write().unwrap().idle = true;
        state.write().unwrap().eof_reached = false;
        handle_scalar_property_change_with_tracker(
            &state,
            &events_tx,
            &mut last_pct,
            &mut tracker,
            &opt_seeking,
            "eof-reached",
            MpvPropertyValue::Flag(true),
        );
        while let Ok(ev) = rx.try_recv() {
            assert!(!matches!(ev, EngineEvent::Eof { .. }));
        }
    }
}
