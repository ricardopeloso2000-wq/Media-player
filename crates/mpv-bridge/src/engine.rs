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
    MPV_END_FILE_REASON_ERROR, MPV_FORMAT_DOUBLE, MPV_FORMAT_FLAG, MPV_FORMAT_INT64,
    MPV_FORMAT_NONE,
};
use crate::filters::{
    build_buffer_options, build_crop_filter_command, build_cropdetect_attach_command,
    build_cropdetect_remove_command, build_init_options, build_modifier_ops,
    parse_cropdetect_metadata_json, translate_payload_headers, MpvOp,
};
use crate::types::{
    BufferPreset, ChapterInfo, CropRect, CropSetting, EngineError, EngineEvent, FrameStepDirection,
    OpenMediaPayload, PartialVideoModifiers, PlaybackState, SubtitleInput, TrackInfo, TrackType,
    VideoModifiers, SPEED_MAX, SPEED_MIN,
};

const EVENT_CHANNEL_CAPACITY: usize = 256;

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

    /// Dynamically attaches an external subtitle track to the active media.
    async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), EngineError>;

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

/// Live [`MediaEngine`] backed by dynamically loaded `libmpv` and a dedicated event thread.
pub struct LibMpvEngine {
    ctx: Arc<MpvContext>,
    config: LibMpvConfig,
    state: Arc<RwLock<PlaybackState>>,
    buffer_preset: RwLock<BufferPreset>,
    pending_subtitles: Arc<std::sync::Mutex<Vec<SubtitleInput>>>,
    pending_audio: Arc<std::sync::Mutex<Option<String>>>,
    events_tx: broadcast::Sender<EngineEvent>,
    op_lock: Mutex<()>,
    had_custom_headers: AtomicBool,
    had_external_audio: AtomicBool,
    had_start_time: AtomicBool,
    had_force_title: AtomicBool,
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
            } else {
                ctx.set_option_string(opt_name, &opt_val)?;
            }
        }

        // Apply configured buffer preset and reconnect tuning prior to `mpv_initialize`.
        let mut startup_opts = build_buffer_options(config.buffer_preset, false);
        startup_opts.push(("icy", "no".to_string()));
        startup_opts.push((
            "stream-lavf-o",
            "reconnect=1,reconnect_streamed=1,reconnect_on_network_error=1,reconnect_delay_max=5,http_persistent=1"
                .to_string(),
        ));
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
        let buffer_preset = RwLock::new(config.buffer_preset);
        let pending_subtitles = Arc::new(std::sync::Mutex::new(Vec::new()));
        let pending_audio = Arc::new(std::sync::Mutex::new(None));
        let shutdown = Arc::new(AtomicBool::new(false));

        let thread_ctx = Arc::clone(&ctx);
        let thread_state = Arc::clone(&state);
        let thread_subs = Arc::clone(&pending_subtitles);
        let thread_audio = Arc::clone(&pending_audio);
        let thread_tx = events_tx.clone();
        let thread_shutdown = Arc::clone(&shutdown);

        let handle = thread::Builder::new()
            .name("floatplay-mpv-events".to_string())
            .spawn(move || {
                run_mpv_event_loop(
                    &thread_ctx,
                    &thread_state,
                    &thread_subs,
                    &thread_audio,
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
            events_tx,
            op_lock: Mutex::new(()),
            had_custom_headers: AtomicBool::new(false),
            had_external_audio: AtomicBool::new(false),
            had_start_time: AtomicBool::new(false),
            had_force_title: AtomicBool::new(false),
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
                    *pending = Some(audio_url.clone());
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

        {
            let mut pending = self
                .pending_subtitles
                .lock()
                .map_err(|_| EngineError::Other("subtitle queue lock poisoned".to_string()))?;
            *pending = payload.subtitles.clone().unwrap_or_default();
        }

        self.ctx.command(&["loadfile", &payload.url, "replace"])?;

        let updated_state = {
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            state.idle = false;
            state.media = Some(payload.clone());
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
            state.buffering = true;
            state.is_live = payload.is_live;
            state.buffered_sec = 0.0;
            state.buffering_percent = None;
            state.eof_reached = false;
            state.tracks.clear();
            state.chapters.clear();
            state.error = None;
            state.clone()
        };

        self.emit_event(EngineEvent::StateChanged {
            state: updated_state,
        });
        Ok(())
    }

    async fn set_paused(&self, paused: bool) -> Result<(), EngineError> {
        let _guard = self.op_lock.lock().await;
        self.ctx.set_property_flag("pause", paused)?;

        let updated_state = {
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            state.paused = paused;
            state.clone()
        };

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

        let mode = if relative { "relative" } else { "absolute" };
        self.ctx
            .command(&["seek", &format!("{time_sec:.6}"), mode])?;

        let (pos, dur, buffered) = {
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            let next = if relative {
                (state.time_pos_sec + time_sec).max(0.0)
            } else {
                time_sec.max(0.0)
            };
            state.time_pos_sec = if state.duration_sec > 0.0 {
                next.min(state.duration_sec)
            } else {
                next
            };
            state.eof_reached = false;
            (state.time_pos_sec, state.duration_sec, state.buffered_sec)
        };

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

        let updated_state = {
            let mut state = self
                .state
                .write()
                .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
            state.paused = true;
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
        match track_id {
            Some(id) => {
                let id_i64 = i64::try_from(id).map_err(|_| {
                    EngineError::InvalidArgument(format!("track id {id} overflows i64"))
                })?;
                self.ctx.set_property_i64(prop, id_i64)?;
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

    async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), EngineError> {
        if subtitle.url.trim().is_empty() {
            return Err(EngineError::InvalidArgument(
                "subtitle URL cannot be empty".to_string(),
            ));
        }

        let _guard = self.op_lock.lock().await;
        add_subtitle_to_ctx(&self.ctx, &subtitle)?;

        if let Ok(Some(json_tracks)) = self.ctx.get_property_string("track-list") {
            if let Ok(tracks) = parse_mpv_track_list(&json_tracks) {
                let updated_state = {
                    let mut state = self
                        .state
                        .write()
                        .map_err(|_| EngineError::Other("state lock poisoned".to_string()))?;
                    state.tracks = tracks.clone();
                    state.clone()
                };
                self.emit_event(EngineEvent::TracksChanged { tracks });
                self.emit_event(EngineEvent::StateChanged {
                    state: updated_state,
                });
            }
        }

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
        }
        if let Ok(mut pending_audio) = self.pending_audio.lock() {
            *pending_audio = None;
        }
        if self.had_external_audio.swap(false, Ordering::AcqRel) {
            let _ = self.ctx.set_property_string("audio-files", "");
        }
        self.ctx.command(&["stop"])?;

        let (last_pos, last_url, updated_state) = {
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
            state.loading = false;
            state.is_live = false;
            state.buffered_sec = 0.0;
            state.buffering_percent = None;
            state.eof_reached = false;
            state.tracks.clear();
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

fn execute_mpv_op(ctx: &MpvContext, op: &MpvOp) -> Result<(), EngineError> {
    match op {
        MpvOp::SetPropertyString { name, value } => ctx.set_property_string(name, value),
        MpvOp::SetPropertyF64 { name, value } => ctx.set_property_f64(name, *value),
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

fn run_mpv_event_loop(
    ctx: &MpvContext,
    state: &Arc<RwLock<PlaybackState>>,
    pending_subtitles: &Arc<std::sync::Mutex<Vec<SubtitleInput>>>,
    pending_audio: &Arc<std::sync::Mutex<Option<String>>>,
    events_tx: &broadcast::Sender<EngineEvent>,
    shutdown: &Arc<AtomicBool>,
) {
    let mut last_emitted_buffering_pct: Option<u8> = None;

    while !shutdown.load(Ordering::Relaxed) {
        let ev = ctx.wait_event(0.25);
        match ev {
            RawMpvEvent::None => {}
            RawMpvEvent::Shutdown => break,
            RawMpvEvent::FileLoaded => {
                let audio_to_load = pending_audio.lock().ok().and_then(|mut q| q.take());
                if let Some(audio_url) = audio_to_load {
                    if let Err(err) = ctx.command(&["audio-add", &audio_url, "select"]) {
                        warn!(url = %audio_url, error = %err, "failed to attach queued external audio track");
                    }
                }
                let subs_to_load = pending_subtitles
                    .lock()
                    .map(|mut q| std::mem::take(&mut *q))
                    .unwrap_or_default();
                for sub in subs_to_load {
                    if let Err(err) = add_subtitle_to_ctx(ctx, &sub) {
                        warn!(url = %sub.url, error = %err, "failed to attach queued subtitle");
                    }
                }

                let tracks = ctx
                    .get_property_string("track-list")
                    .ok()
                    .flatten()
                    .and_then(|json| parse_mpv_track_list(&json).ok())
                    .unwrap_or_default();
                let duration = ctx.get_property_f64("duration").ok().filter(|d| *d >= 0.0);
                let chapters = ctx
                    .get_property_string("chapter-list")
                    .ok()
                    .flatten()
                    .and_then(|json| parse_mpv_chapter_list(&json, duration).ok())
                    .unwrap_or_default();

                if let Ok(mut guard) = state.write() {
                    guard.idle = false;
                    guard.buffering = false;
                    guard.buffering_percent = None;
                    last_emitted_buffering_pct = None;
                    guard.eof_reached = false;
                    if let Some(d) = duration {
                        guard.duration_sec = d;
                    }
                    guard.tracks = tracks.clone();
                    guard.chapters = chapters.clone();
                    let snapshot = guard.clone();
                    drop(guard);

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
                if let Ok(mut guard) = state.write() {
                    guard.buffering = false;
                    guard.buffering_percent = None;
                    last_emitted_buffering_pct = None;
                    if reason == MPV_END_FILE_REASON_EOF {
                        guard.eof_reached = true;
                    }
                    if let Some(ref err_msg) = reason_error {
                        guard.error = Some(err_msg.clone());
                    }
                    let snapshot = guard.clone();
                    drop(guard);

                    if reason == MPV_END_FILE_REASON_EOF || reason_error.is_some() {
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
                    events_tx,
                    &mut last_emitted_buffering_pct,
                    &name,
                    value,
                );
            }
            RawMpvEvent::StartFile => {
                handle_buffering_lifecycle_event(
                    state,
                    events_tx,
                    &mut last_emitted_buffering_pct,
                    true,
                );
            }
            RawMpvEvent::PlaybackRestart => {
                handle_buffering_lifecycle_event(
                    state,
                    events_tx,
                    &mut last_emitted_buffering_pct,
                    false,
                );
            }
            RawMpvEvent::Seek
            | RawMpvEvent::VideoReconfig
            | RawMpvEvent::AudioReconfig
            | RawMpvEvent::Other { .. } => {}
        }
    }
}

fn handle_buffering_lifecycle_event(
    state: &Arc<RwLock<PlaybackState>>,
    events_tx: &broadcast::Sender<EngineEvent>,
    last_emitted_buffering_pct: &mut Option<u8>,
    is_start_file: bool,
) {
    let snapshot = if let Ok(mut guard) = state.write() {
        guard.buffering = is_start_file;
        if is_start_file {
            guard.eof_reached = false;
        }
        guard.buffering_percent = None;
        *last_emitted_buffering_pct = None;
        Some(guard.clone())
    } else {
        None
    };
    if let Some(snapshot) = snapshot {
        let _ = events_tx.send(EngineEvent::StateChanged { state: snapshot });
    }
}

fn handle_property_change(
    ctx: &MpvContext,
    state: &Arc<RwLock<PlaybackState>>,
    events_tx: &broadcast::Sender<EngineEvent>,
    last_emitted_buffering_pct: &mut Option<u8>,
    name: &str,
    value: MpvPropertyValue,
) {
    if handle_scalar_property_change(state, events_tx, last_emitted_buffering_pct, name, value) {
        return;
    }

    match name {
        "track-list" => {
            if let Ok(Some(json)) = ctx.get_property_string("track-list") {
                if let Ok(tracks) = parse_mpv_track_list(&json) {
                    if let Ok(mut guard) = state.write() {
                        guard.tracks = tracks.clone();
                    }
                    let _ = events_tx.send(EngineEvent::TracksChanged { tracks });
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
        _ => {}
    }
}

fn handle_scalar_property_change(
    state: &Arc<RwLock<PlaybackState>>,
    events_tx: &broadcast::Sender<EngineEvent>,
    last_emitted_buffering_pct: &mut Option<u8>,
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
            true
        }
        ("paused-for-cache", MpvPropertyValue::Flag(buffering)) => {
            let snapshot = if let Ok(mut guard) = state.write() {
                let had_percent = guard.buffering_percent.is_some();
                let changed = guard.buffering != buffering || (!buffering && had_percent);
                guard.buffering = buffering;
                if !buffering {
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
            true
        }
        ("demuxer-cache-duration", MpvPropertyValue::Double(cache_dur))
            if cache_dur.is_finite() =>
        {
            if let Ok(mut guard) = state.write() {
                guard.buffered_sec =
                    compute_buffered_sec(guard.time_pos_sec, cache_dur, guard.duration_sec);
            }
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
            if let Ok(mut guard) = state.write() {
                guard.eof_reached = eof;
            }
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

/// Parses `libmpv`'s `track-list` JSON string into strongly typed [`TrackInfo`] entries.
pub fn parse_mpv_track_list(json_str: &str) -> Result<Vec<TrackInfo>, EngineError> {
    let raw: Vec<MpvRawTrack> = serde_json::from_str(json_str)
        .map_err(|err| EngineError::Other(format!("invalid mpv track-list JSON: {err}")))?;

    let tracks = raw
        .into_iter()
        .filter_map(|item| {
            let track_type = match item.track_type.as_str() {
                "video" => TrackType::Video,
                "audio" => TrackType::Audio,
                "sub" => TrackType::Sub,
                _ => return None,
            };
            Some(TrackInfo {
                id: item.id,
                track_type,
                title: item.title,
                lang: item.lang,
                codec: item.codec,
                selected: item.selected,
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

    Ok(tracks)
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
            inner.state.is_live = payload.is_live;
            inner.state.buffered_sec = 0.0;
            inner.state.buffering_percent = None;
            inner.state.eof_reached = false;
            inner.state.tracks = tracks.clone();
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
            let last_pos = inner.state.time_pos_sec;
            let last_url = inner.state.media.as_ref().map(|m| m.url.clone());
            inner.state.idle = true;
            inner.state.media = None;
            inner.state.time_pos_sec = 0.0;
            inner.state.duration_sec = 0.0;
            inner.state.paused = false;
            inner.state.buffering = false;
            inner.state.loading = false;
            inner.state.is_live = false;
            inner.state.buffered_sec = 0.0;
            inner.state.buffering_percent = None;
            inner.state.eof_reached = false;
            inner.state.tracks.clear();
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

    async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), EngineError> {
        self.ensure_ready().await.add_subtitle(subtitle).await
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
}
