use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use chrono::Utc;
use local_rpc::{
    classify_cli_args, extract_youtube_id_from_url, is_direct_stream_url,
    is_youtube_chunked_proxy_candidate, parse_external_player_cli_options, path_to_file_url,
    validate_open_media_payload, CliTarget, LocalRpcError, ParsedFloatPlayUri, PlayerControlBridge,
    RpcEvent, YtDlpAudioTrack, YtDlpMediaInfo,
};
pub use media_intel::decode_subtitle_bytes_to_utf8;
use media_intel::profiles::{HOLD_BOOST_MAX, HOLD_BOOST_MIN};
use media_intel::{
    canonicalize_resume_url, chapters_to_skip_segments, compute_hash_for_url_fast,
    compute_media_key, compute_player_signature, compute_stream_key,
    compute_stremio_item_scope_key, compute_stremio_title_scope_key, extract_stream_url_hints,
    extract_stremio_title_id, extract_youtube_video_id, fetch_subtitles_from_addons,
    infer_effective_lang, load_stremio_addons_cache_async, match_audio_track,
    match_embedded_subtitle_track, match_stream_for_player_path, merge_and_sort_segments,
    normalize_stremio_title_id, normalize_sub_lang_code, parse_release_info,
    parse_stremio_local_url, parse_stremio_m3u_payloads, parse_stremio_video_id,
    parse_subtitle_cues, rank_subtitles, save_stremio_addons_cache_async,
    score_external_subtitle_for_pref, search_subtitle_cues, stremio_addons_cache_path,
    title_needs_enrichment, write_snapshot_bytes_async, AudioTrackPreference, CinemetaMediaType,
    CinemetaSeriesMeta, ContextProfileKeyType, EffectiveMediaTrackPreferences,
    ExternalSubtitleDescriptor, ExternalSubtitleRef, ResumeEntry, StremioAddonDescriptor,
    StremioAddonManifest, StremioAddonResource, StremioAddonStream, StremioAddonsDiskCache,
    StremioLibraryItem, StremioLibraryItemState, StremioPlayerPreference, StremioSession,
    StremioSubtitleQuery, StremioTorrentFile, SubtitleCandidate, SubtitlePreferenceMode,
    SubtitleSearchResult, SubtitleSourceKind, SubtitleTrackPreference,
    DEFAULT_RECENT_RESUMES_LIMIT, MAX_SUBTITLE_SEARCH_HITS, STREMIO_OPENSUBTITLES_V3_BASE_URL,
};
use mpv_bridge::{
    compute_pip_sub_scale, BufferPreset, ChapterInfo, EngineEvent, FrameStepDirection,
    LazyMpvEngine, LibMpvConfig, OpenMediaPayload, PartialAudioSettings, PartialVideoModifiers,
    PlaybackBackend, PlaybackState, SkipSegment, SubtitleInput, SubtitleSource, TrackInfo,
    TrackType, VideoModifiers, WindowMode, OPACITY_MAX, OPACITY_MIN,
};
use overlay_win32::{compute_inspector_bounds, MonitorWorkArea, Rect, SnapConfig};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Position, Size, WebviewUrl,
    WebviewWindowBuilder,
};
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use crate::state::{
    is_ephemeral_stream_url, to_overlay_window_mode, ActiveResumeSnapshot, ActiveTrackSession,
    AppState, AvailableAudioTrackDto, AvailableSubtitleDto, EpisodeStreamsCacheKey,
    InspectorChangedPayload, NextStremioEpisodeResultDto, PendingAddonPlayback,
    RpcAuthPromptPayload, SkipPreferences, SkipUndoToastPayload, StremioAddonSource,
    StremioAddonStreamDto, StremioAuthStateDto, StremioEpisodeItemDto,
    StremioEpisodeStreamsPartialDto, StremioEpisodeStreamsResponseDto, StremioPlayerFallbackDto,
    StremioPlayerFallbackReason, StremioSeriesContextDto, StremioUserAddonDto, TimePosEventPayload,
    STREMIO_ADDONS_DISK_CACHE_STALE_AGE, SUBTITLE_CACHE_MAX_FILES,
};

/// Resolves the GLSL shader directory across installed bundle resources, exe dir, app data, and dev paths.
pub fn resolve_shader_dir(resource_dir: Option<&Path>, app_data_dir: &Path) -> PathBuf {
    let mut candidates = Vec::new();
    if let Some(res) = resource_dir {
        candidates.push(res.join("shaders"));
        candidates.push(res.join("resources").join("shaders"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("shaders"));
            candidates.push(dir.join("resources").join("shaders"));
        }
    }
    candidates.push(app_data_dir.join("shaders"));
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("shaders"));
    candidates.push(PathBuf::from("shaders"));

    for dir in &candidates {
        if dir.is_dir() {
            return dir.clone();
        }
    }
    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("shaders"))
}

/// Spawns non-blocking background discovery and initialization of `LibMpvEngine` via [`LazyMpvEngine`],
/// returning immediately while warming up on a blocking worker thread (and falling back to
/// `MockMpvEngine` with `PlaybackState.error` + `EngineEvent::StateChanged` if `libmpv` is missing).
pub fn spawn_lazy_media_engine(
    wid: Option<i64>,
    resource_dir: Option<&Path>,
    app_data_dir: &Path,
    shader_dir: &Path,
    initial_modifiers: VideoModifiers,
    buffer_preset: BufferPreset,
) -> Arc<LazyMpvEngine> {
    let mut search_dirs = Vec::new();
    if let Some(res) = resource_dir {
        search_dirs.push(res.to_path_buf());
        search_dirs.push(res.join("resources"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            search_dirs.push(dir.to_path_buf());
            search_dirs.push(dir.join("resources"));
        }
    }
    search_dirs.push(app_data_dir.join("bin"));

    let cfg = LibMpvConfig {
        wid,
        shader_dir: shader_dir.to_path_buf(),
        search_dirs,
        initial_modifiers,
        buffer_preset,
        ..LibMpvConfig::default()
    };
    LazyMpvEngine::spawn_warmup(cfg, shader_dir.to_path_buf())
}

/// Emits the composed `PlaybackState` to all Tauri windows (`floatplay://state`)
/// and WebSocket RPC clients (`RpcEvent::State`, preserving canonical origin URLs for RPC).
pub async fn emit_state_and_rpc(app: Option<&AppHandle>, state: &Arc<AppState>) {
    let snapshot = state.compose_playback_state().await;
    if let Some(app_handle) = app {
        let _ = app_handle.emit("floatplay://state", &snapshot);
    }
    state.broadcast_rpc(RpcEvent::State {
        state: state.rpc_playback_state(snapshot),
    });
}

/// Emits the current [`UserPreferencesDto`] to all Tauri windows (`floatplay://prefs-changed`).
pub fn emit_prefs_changed(app: Option<&AppHandle>, state: &Arc<AppState>) {
    if let Some(app_handle) = app {
        let dto = state.user_preferences_dto();
        let _ = app_handle.emit("floatplay://prefs-changed", &dto);
    }
}

/// Emits the current available subtitle catalog (`floatplay://subtitles`) to all Tauri windows.
pub fn emit_available_subtitles(app: Option<&AppHandle>, subs: &[AvailableSubtitleDto]) {
    if let Some(app_handle) = app {
        let _ = app_handle.emit("floatplay://subtitles", subs);
    }
}

/// Emits multi-language extracted audio tracks (`floatplay://audio-tracks`) to all Tauri windows.
pub fn emit_available_audio_tracks(app: Option<&AppHandle>, tracks: &[AvailableAudioTrackDto]) {
    if let Some(app_handle) = app {
        let _ = app_handle.emit("floatplay://audio-tracks", tracks);
    }
}

/// Emits progressive Stremio episode stream discovery updates (`floatplay://stremio-episode-streams-partial`).
pub fn emit_stremio_episode_streams_partial(
    app: Option<&AppHandle>,
    partial: &StremioEpisodeStreamsPartialDto,
) {
    if let Some(app_handle) = app {
        let _ = app_handle.emit("floatplay://stremio-episode-streams-partial", partial);
    }
}

/// Emits active media bookmarks to all Tauri windows (`floatplay://bookmarks-changed`).
pub async fn emit_bookmarks_changed(app: Option<&AppHandle>, state: &Arc<AppState>) {
    if let Some(app_handle) = app {
        let bookmarks = state.active_bookmarks().await;
        let _ = app_handle.emit("floatplay://bookmarks-changed", &bookmarks);
    }
}

/// Emits the latest Continue Watching resume entries to all Tauri windows (`floatplay://resumes-changed`).
pub fn emit_resumes_changed(app: Option<&AppHandle>, resumes: &[ResumeEntry]) {
    if let Some(app_handle) = app {
        let _ = app_handle.emit("floatplay://resumes-changed", resumes);
    }
}

fn build_resume_entry(
    snap: &ActiveResumeSnapshot,
    mark_completed: Option<bool>,
) -> Option<(ResumeEntry, bool)> {
    let raw_origin = snap.origin_url.trim();
    if snap.is_live || raw_origin.is_empty() || is_ephemeral_stream_url(raw_origin) {
        return None;
    }
    let url = canonicalize_resume_url(raw_origin);
    if url.trim().is_empty() || is_ephemeral_stream_url(&url) {
        return None;
    }
    let media_key = compute_media_key(snap.imdb_id.as_deref(), snap.season, snap.episode, &url);
    let time_pos_sec = if snap.time_pos_sec.is_finite() && snap.time_pos_sec >= 0.0 {
        snap.time_pos_sec
    } else {
        0.0
    };
    let duration_sec = if snap.duration_sec.is_finite() && snap.duration_sec >= 0.0 {
        snap.duration_sec
    } else {
        0.0
    };
    let near_end = duration_sec > 0.0 && (time_pos_sec / duration_sec) >= 0.95;
    let completed = mark_completed.unwrap_or(snap.completed || near_end);

    Some((
        ResumeEntry {
            media_key,
            url,
            title: snap.title.clone(),
            imdb_id: snap.imdb_id.clone(),
            season: snap.season,
            episode: snap.episode,
            time_pos_sec,
            duration_sec,
            updated_at: String::new(),
            playback_backend: Some(snap.playback_backend.to_string()),
            source_origin: snap.source_origin.clone(),
            resolve_with_ytdlp: snap.resolve_with_ytdlp,
            completed,
        },
        completed,
    ))
}

/// Synchronously flushes `state.active_resume` to `floatplay_store.json`, deduplicating any old
/// key (`last_saved_key`) if enrichment upgraded the canonical `media_key`.
pub fn flush_active_resume_sync(
    state: &AppState,
    mark_completed: Option<bool>,
) -> Option<Vec<ResumeEntry>> {
    let snap = state.active_resume.lock().ok().and_then(|g| g.clone())?;
    let (entry, completed) = build_resume_entry(&snap, mark_completed)?;
    let new_key = entry.media_key.clone();

    let recent = {
        let _write_guard = state.try_or_lock_profile_store_write_sync();
        let mut store = state.lock_profile_store_sync();
        if let Some(ref old_key) = snap.last_saved_key {
            if old_key != &new_key {
                store.remove_resume(old_key);
            }
        }
        store.upsert_resume(entry);
        if let Err(err) = store.save() {
            warn!(error = %err, "failed to save active resume synchronously");
            return None;
        }
        store
            .recent_resumes(DEFAULT_RECENT_RESUMES_LIMIT)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>()
    };

    if let Ok(mut guard) = state.active_resume.lock() {
        if let Some(ref mut current) = *guard {
            if current.load_seq == snap.load_seq {
                current.last_saved_key = Some(new_key);
                current.completed = completed;
            }
        }
    }
    Some(recent)
}

async fn record_active_resume_in_memory(
    state: &Arc<AppState>,
    mark_completed: Option<bool>,
) -> Option<(bool, Vec<ResumeEntry>)> {
    let snap = state.active_resume.lock().ok().and_then(|g| g.clone())?;
    let (entry, completed) = build_resume_entry(&snap, mark_completed)?;
    let new_key = entry.media_key.clone();
    let key_changed = snap.last_saved_key.as_deref() != Some(new_key.as_str());

    let recent = {
        let mut store = state.profile_store.lock().await;
        if let Some(ref old_key) = snap.last_saved_key {
            if old_key != &new_key {
                store.remove_resume(old_key);
            }
        }
        store.upsert_resume(entry);
        store
            .recent_resumes(DEFAULT_RECENT_RESUMES_LIMIT)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>()
    };

    if let Ok(mut guard) = state.active_resume.lock() {
        if let Some(ref mut current) = *guard {
            if current.load_seq == snap.load_seq {
                current.last_saved_key = Some(new_key);
                current.completed = completed;
            }
        }
    }
    Some((key_changed, recent))
}

/// Asynchronously snapshots and atomically persists `state.active_resume` without holding
/// the `profile_store` mutex across disk I/O, optionally emitting `floatplay://resumes-changed`.
pub async fn flush_active_resume_async(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    mark_completed: Option<bool>,
    emit_event: bool,
) -> Option<Vec<ResumeEntry>> {
    let (key_changed, recent) = record_active_resume_in_memory(state, mark_completed).await?;
    if let Err(err) = state.persist_profile_store_async().await {
        warn!(error = %err, "failed to persist active resume asynchronously");
        return None;
    }
    if emit_event || key_changed {
        emit_resumes_changed(app, &recent);
    }
    Some(recent)
}

/// Records `state.active_resume` in memory, emits `floatplay://resumes-changed`, and queues
/// serialized background disk persistence so media open never waits on `sync_all`.
async fn queue_active_resume_flush_async(app: Option<&AppHandle>, state: &Arc<AppState>) {
    let Some((_, recent)) = record_active_resume_in_memory(state, None).await else {
        return;
    };
    emit_resumes_changed(app, &recent);
    let state_bg = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        if let Err(err) = state_bg.persist_profile_store_async().await {
            warn!(error = %err, "failed to persist active resume in background");
        }
    });
}

/// Broadcasts `RpcEvent::Closed` once for the active `mpv` media snapshot using its canonical
/// `origin_url`, skipping live streams, `webview` sessions, ephemeral stream URLs, and same-URL reloads.
pub fn emit_closed_for_active_resume_if_needed(
    state: &AppState,
    next_origin_url: Option<&str>,
) -> bool {
    let payload = {
        let Ok(mut guard) = state.active_resume.lock() else {
            return false;
        };
        let Some(ref mut snap) = *guard else {
            return false;
        };
        if snap.playback_backend != "mpv"
            || snap.is_live
            || snap.closed_emitted
            || snap.origin_url.trim().is_empty()
            || is_ephemeral_stream_url(&snap.origin_url)
        {
            return false;
        }
        let canonical_prev = canonicalize_resume_url(&snap.origin_url);
        if is_ephemeral_stream_url(&canonical_prev) {
            return false;
        }
        if let Some(next_raw) = next_origin_url.map(str::trim).filter(|s| !s.is_empty()) {
            if !is_ephemeral_stream_url(next_raw)
                && canonicalize_resume_url(next_raw) == canonical_prev
            {
                return false;
            }
        }
        snap.closed_emitted = true;
        Some((snap.time_pos_sec, canonical_prev))
    };

    if let Some((last_time_pos_sec, canonical_url)) = payload {
        state.broadcast_rpc(RpcEvent::Closed {
            last_time_pos_sec,
            url: Some(canonical_url),
        });
        true
    } else {
        false
    }
}

/// Unified `close_media` implementation used by both Tauri IPC (`commands::close_media`)
/// and WebSocket RPC (`HostRpcBridge::close_media`), flushing local resume progress cleanly.
pub async fn close_media_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
) -> Result<(), String> {
    state.media_open_seq.fetch_add(1, Ordering::SeqCst);
    let is_webview = state
        .overlay
        .read()
        .map(|ov| ov.playback_backend == PlaybackBackend::Webview)
        .unwrap_or(false);

    if is_webview {
        flush_active_resume_async(app, state, None, true).await;
        if let Ok(mut guard) = state.active_resume.lock() {
            *guard = None;
        }
        crate::web_player::close_web_player(app, state);
        if let Ok(mut host) = state.overlay_host.lock() {
            let _ = host.set_visible(true);
        }
    } else {
        let snap = state.engine.state().await;
        if snap.media.is_some() && !snap.idle {
            if let Ok(mut guard) = state.active_resume.lock() {
                if let Some(ref mut active) = *guard {
                    if active.playback_backend == "mpv" {
                        if snap.time_pos_sec.is_finite() && snap.time_pos_sec >= 0.0 {
                            active.time_pos_sec = snap.time_pos_sec;
                        }
                        if snap.duration_sec.is_finite() && snap.duration_sec > 0.0 {
                            active.duration_sec = snap.duration_sec;
                        }
                    }
                }
            }
            flush_active_resume_async(app, state, None, true).await;
            emit_closed_for_active_resume_if_needed(state, None);
            if !snap.is_live && snap.time_pos_sec > 5.0 {
                spawn_stremio_progress_sync(state, snap.time_pos_sec, snap.duration_sec).await;
            }
        }
        if let Ok(mut guard) = state.active_resume.lock() {
            if guard.as_ref().is_some_and(|r| r.playback_backend == "mpv") {
                *guard = None;
            }
        }
        state.close_mpv_engine_suppressing_closed_event().await?;
    }

    clear_stremio_playback_state(state, false);
    crate::queue::clear_active_item_on_close(state);
    crate::context_profiles::clear_active_profile_on_close(app, state).await;
    reset_track_session_and_restore_global_delays(state).await;
    if let Ok(mut tracker) = state.segment_tracker.lock() {
        tracker.reset(Vec::new());
    }
    emit_available_subtitles(app, &[]);
    emit_available_audio_tracks(app, &[]);
    emit_stremio_context(app, None);
    emit_stremio_player_fallback(app, None);
    emit_state_and_rpc(app, state).await;
    Ok(())
}

/// Opens media through the unified desktop + RPC pipeline:
/// validates URL policy, optionally resolves with `yt-dlp`, applies saved Smart Context Profiles
/// and local resume positions, loads into `MediaEngine`, and triggers async metadata/segment enrichment.
pub async fn open_media_unified(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    payload: OpenMediaPayload,
    resolve_with_ytdlp: bool,
    allow_file_url: bool,
    youtube_id_hint: Option<String>,
    preloaded_chapters: Vec<ChapterInfo>,
) -> Result<PlaybackState, String> {
    open_media_unified_with_options(
        app,
        state,
        payload,
        resolve_with_ytdlp,
        allow_file_url,
        youtube_id_hint,
        preloaded_chapters,
        None,
        false,
        true,
    )
    .await
}

#[derive(Debug, Clone, Default)]
pub struct OpenMediaUnifiedOptions {
    pub extract_with_ytdlp: bool,
    pub persist_resolve_with_ytdlp: bool,
    pub allow_file_url: bool,
    pub youtube_id_hint: Option<String>,
    pub preloaded_chapters: Vec<ChapterInfo>,
    pub preloaded_audio_tracks: Vec<YtDlpAudioTrack>,
    pub origin_url_hint: Option<String>,
    pub duration_hint_sec: Option<f64>,
    pub start_paused: bool,
    pub mark_explicit: bool,
}

/// Extended entry point for [`open_media_unified`] supporting canonical `origin_url_hint`,
/// paused startup auto-restore (`start_paused`), and explicit-launch tracking (`mark_explicit`).
#[allow(clippy::too_many_arguments)]
pub async fn open_media_unified_with_options(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    payload: OpenMediaPayload,
    resolve_with_ytdlp: bool,
    allow_file_url: bool,
    youtube_id_hint: Option<String>,
    preloaded_chapters: Vec<ChapterInfo>,
    origin_url_hint: Option<String>,
    start_paused: bool,
    mark_explicit: bool,
) -> Result<PlaybackState, String> {
    open_media_unified_impl(
        app,
        state,
        payload,
        OpenMediaUnifiedOptions {
            extract_with_ytdlp: resolve_with_ytdlp,
            persist_resolve_with_ytdlp: resolve_with_ytdlp,
            allow_file_url,
            youtube_id_hint,
            preloaded_chapters,
            preloaded_audio_tracks: Vec::new(),
            origin_url_hint,
            duration_hint_sec: None,
            start_paused,
            mark_explicit,
        },
    )
    .await
}

pub(crate) async fn open_media_unified_impl(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    mut payload: OpenMediaPayload,
    mut opts: OpenMediaUnifiedOptions,
) -> Result<PlaybackState, String> {
    let open_started = Instant::now();
    validate_open_media_payload(&payload, opts.allow_file_url).map_err(|e| e.to_string())?;
    if opts.mark_explicit {
        state.explicit_media_open.store(true, Ordering::SeqCst);
    }
    let open_seq = state.media_open_seq.fetch_add(1, Ordering::SeqCst) + 1;
    let is_superseded_auto_restore = || {
        !opts.mark_explicit
            && (state.explicit_media_open.load(Ordering::SeqCst)
                || state.media_open_seq.load(Ordering::SeqCst) != open_seq)
    };
    if is_superseded_auto_restore() {
        return Ok(state.compose_playback_state().await);
    }

    let mut origin_url = opts
        .origin_url_hint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !is_ephemeral_stream_url(s))
        .map(str::to_string)
        .unwrap_or_else(|| payload.url.trim().to_string());

    // Flush the previous active resume entry (when still unclosed) and notify local-rpc
    // listeners if switching away from another active mpv stream before extracting/replacing media.
    let prev_engine_state = state.engine.state().await;
    let should_flush_prev = if let Ok(mut guard) = state.active_resume.lock() {
        if let Some(ref mut prev) = *guard {
            if prev.closed_emitted {
                false
            } else {
                if prev.playback_backend == "mpv" && !prev_engine_state.idle {
                    if prev_engine_state.time_pos_sec.is_finite()
                        && prev_engine_state.time_pos_sec >= 0.0
                    {
                        prev.time_pos_sec = prev_engine_state.time_pos_sec;
                    }
                    if prev_engine_state.duration_sec.is_finite()
                        && prev_engine_state.duration_sec > 0.0
                    {
                        prev.duration_sec = prev_engine_state.duration_sec;
                    }
                }
                true
            }
        } else {
            false
        }
    } else {
        false
    };
    if should_flush_prev {
        queue_active_resume_flush_async(app, state).await;
        let next_origin_ref = (!origin_url.is_empty() && !is_ephemeral_stream_url(&origin_url))
            .then_some(origin_url.as_str());
        emit_closed_for_active_resume_if_needed(state, next_origin_ref);
    }

    if payload.playback_backend == PlaybackBackend::Webview
        || crate::web_player::is_drm_streaming_url(&payload.url)
    {
        let load_seq = state.bump_stremio_enrich_seq();
        payload.playback_backend = PlaybackBackend::Webview;
        let existing_web_duration_sec = if !payload.is_live
            && !origin_url.is_empty()
            && !is_ephemeral_stream_url(&origin_url)
        {
            let media_key = compute_media_key(
                payload.imdb_id.as_deref(),
                payload.season,
                payload.episode,
                &origin_url,
            );
            let store = state.profile_store.lock().await;
            store
                .get_resume(&media_key)
                .map(|r| r.duration_sec)
                .filter(|d| d.is_finite() && *d > 0.0)
                .unwrap_or(0.0)
        } else {
            0.0
        };
        let had_fallback = {
            if let Ok(mut ov) = state.overlay.write() {
                ov.playback_backend = PlaybackBackend::Webview;
                ov.web_player_url = Some(payload.url.clone());
                ov.web_player_payload = Some(payload.clone());
                ov.ab_loop = Default::default();
                ov.last_error = None;
                ov.loading_media_label = None;
                ov.canonical_media_url = None;
                ov.origin_media_url = (!origin_url.is_empty()
                    && !is_ephemeral_stream_url(&origin_url))
                .then(|| origin_url.clone());
                ov.active_media_is_live = payload.is_live;
                ov.active_youtube_id = None;
                ov.stremio_context = None;
                ov.active_player = None;
                ov.active_binge_group = None;
                ov.pending_addon_playback = None;
                ov.failed_stream_keys.clear();
                ov.failed_stream_target = None;
                ov.available_subtitles.clear();
                ov.available_audio_tracks.clear();
                ov.available_audio_headers.clear();
                ov.available_audio_track_headers.clear();
                ov.last_effective_sub_scale = None;
                ov.track_session = ActiveTrackSession::default();
                ov.stremio_player_fallback.take().is_some()
            } else {
                false
            }
        };
        if !payload.is_live && !origin_url.is_empty() && !is_ephemeral_stream_url(&origin_url) {
            let canonical_origin = canonicalize_resume_url(&origin_url);
            if let Ok(mut guard) = state.active_resume.lock() {
                *guard = Some(ActiveResumeSnapshot {
                    load_seq,
                    origin_url: canonical_origin,
                    title: payload.title.clone(),
                    imdb_id: payload.imdb_id.clone(),
                    season: payload.season,
                    episode: payload.episode,
                    time_pos_sec: payload
                        .start_time_sec
                        .filter(|s| s.is_finite() && *s >= 0.0)
                        .unwrap_or(0.0),
                    duration_sec: existing_web_duration_sec,
                    playback_backend: "webview",
                    source_origin: payload.source_origin.clone(),
                    resolve_with_ytdlp: false,
                    is_live: payload.is_live,
                    completed: false,
                    last_saved_key: None,
                    closed_emitted: false,
                });
            }
        } else if let Ok(mut guard) = state.active_resume.lock() {
            *guard = None;
        }
        // Switch `ov.playback_backend` and `active_resume` to Webview before stopping mpv so no
        // async EngineEvent::Closed can mistake the prior mpv stop for a webview close.
        let _ = state.close_mpv_engine_suppressing_closed_event().await;
        crate::queue::clear_active_item_on_close(state);
        crate::context_profiles::clear_active_profile_on_close(app, state).await;
        reset_track_session_and_restore_global_delays(state).await;
        if let Ok(mut host) = state.overlay_host.lock() {
            let _ = host.set_visible(false);
        }
        emit_available_subtitles(app, &[]);
        emit_available_audio_tracks(app, &[]);
        emit_stremio_context(app, None);
        if had_fallback {
            emit_stremio_player_fallback(app, None);
        }
        if let Ok(mut tracker) = state.segment_tracker.lock() {
            tracker.reset(Vec::new());
        }
        if let Some(app_handle) = app {
            if let Some(win) = app_handle.get_webview_window("main") {
                let _ = win.show();
                let _ = win.unminimize();
                let _ = win.set_focus();
            }
            if let Err(err) = crate::web_player::open_web_player(
                app_handle,
                state,
                &payload.url,
                payload.start_time_sec,
            ) {
                if let Ok(mut guard) = state.active_resume.lock() {
                    if guard.as_ref().is_some_and(|r| r.load_seq == load_seq) {
                        *guard = None;
                    }
                }
                crate::web_player::close_web_player(Some(app_handle), state);
                if let Ok(mut host) = state.overlay_host.lock() {
                    let _ = host.set_visible(true);
                }
                return Err(err);
            }
        }
        queue_active_resume_flush_async(app, state).await;
        let composed = state.compose_playback_state().await;
        if let Some(app_handle) = app {
            let _ = app_handle.emit("floatplay://state", &composed);
        }
        state.broadcast_rpc(RpcEvent::State {
            state: state.rpc_playback_state(composed.clone()),
        });
        return Ok(composed);
    }

    crate::web_player::close_web_player(app, state);
    if let Ok(mut host) = state.overlay_host.lock() {
        let _ = host.set_visible(true);
    }
    // Show and focus the overlay window immediately before extraction/loadfile so the
    // surface is ready and the user gets instant visual feedback.
    if let Some(app_handle) = app {
        if let Some(win) = app_handle.get_webview_window("main") {
            let _ = win.show();
            let _ = win.unminimize();
            let _ = win.set_focus();
        }
    }

    let loading_label = payload
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| payload.url.clone());
    if is_superseded_auto_restore() {
        return Ok(state.compose_playback_state().await);
    }
    if let Ok(mut ov) = state.overlay.write() {
        ov.loading_media_label = Some(loading_label.clone());
        ov.last_error = None;
    }
    emit_state_and_rpc(app, state).await;

    let mut yt_id = opts
        .youtube_id_hint
        .or_else(|| extract_youtube_id_from_url(&origin_url))
        .or_else(|| extract_youtube_id_from_url(&payload.url));
    let mut chapters = opts.preloaded_chapters;

    let orig_input_url = payload.url.clone();
    let ytdlp_started = Instant::now();
    if opts.extract_with_ytdlp && !is_direct_stream_url(&payload.url) {
        match state
            .ytdlp
            .extract(&payload.url, payload.headers.as_ref())
            .await
        {
            Ok(resolved) => {
                if yt_id.is_none() {
                    yt_id = resolved.youtube_id.clone();
                }
                if opts.duration_hint_sec.is_none() {
                    opts.duration_hint_sec = resolved.duration_sec;
                }
                if let Some(ref wp) = resolved.webpage_url {
                    let wp_trimmed = wp.trim();
                    if !wp_trimmed.is_empty() && !is_ephemeral_stream_url(wp_trimmed) {
                        origin_url = wp_trimmed.to_string();
                    }
                }
                if chapters.is_empty() && !resolved.chapters.is_empty() {
                    chapters = resolved.chapters.clone();
                }
                if opts.preloaded_audio_tracks.is_empty() && !resolved.audio_tracks.is_empty() {
                    opts.preloaded_audio_tracks = resolved.audio_tracks.clone();
                }
                maybe_enrich_active_queue_item_metadata(
                    app,
                    state,
                    &orig_input_url,
                    &origin_url,
                    resolved.title.as_deref(),
                    resolved.thumbnail.as_deref(),
                    resolved.duration_sec,
                )
                .await;
                let orig_title = payload.title.clone();
                let orig_subs = payload.subtitles.clone();
                let orig_imdb = payload.imdb_id.clone();
                let orig_season = payload.season;
                let orig_episode = payload.episode;
                let orig_is_live = payload.is_live;

                payload = resolved.to_open_media_payload(
                    payload.headers.as_ref(),
                    payload.start_time_sec,
                    payload.source_origin.clone(),
                );
                if payload.title.is_none() {
                    payload.title = orig_title;
                }
                if let Some(extra_subs) = orig_subs {
                    let mut subs = payload.subtitles.unwrap_or_default();
                    subs.extend(extra_subs);
                    payload.subtitles = Some(subs);
                }
                payload.imdb_id = orig_imdb;
                payload.season = orig_season;
                payload.episode = orig_episode;
                payload.is_live = resolved.is_live || orig_is_live;
                if payload.is_live {
                    payload.start_time_sec = None;
                }
            }
            Err(err) => {
                let msg = format!("yt-dlp extraction failed for {}: {err}", payload.url);
                warn!(url = %payload.url, error = %err, "yt-dlp extraction failed");
                if !is_superseded_auto_restore() {
                    if let Ok(mut ov) = state.overlay.write() {
                        if state.media_open_seq.load(Ordering::SeqCst) == open_seq
                            && ov.loading_media_label.as_deref() == Some(loading_label.as_str())
                        {
                            ov.loading_media_label = None;
                        }
                        ov.last_error = Some(msg.clone());
                    }
                    emit_state_and_rpc(app, state).await;
                }
                return Err(msg);
            }
        }
    }

    if is_superseded_auto_restore() {
        if let Ok(mut ov) = state.overlay.write() {
            if state.media_open_seq.load(Ordering::SeqCst) == open_seq
                && ov.loading_media_label.as_deref() == Some(loading_label.as_str())
            {
                ov.loading_media_label = None;
            }
        }
        return Ok(state.compose_playback_state().await);
    }

    if payload.is_live {
        payload.start_time_sec = None;
    }

    let ytdlp_ms = ytdlp_started.elapsed().as_millis();
    let explicit_start_time_provided = payload.start_time_sec.is_some();

    // Sync previous Stremio playback progress in the background without blocking media open.
    if let Some(ref prev_media) = prev_engine_state.media {
        if !prev_engine_state.is_live && prev_engine_state.time_pos_sec > 5.0 {
            let sync_state = Arc::clone(state);
            let imdb_id = prev_media.imdb_id.clone();
            let season = prev_media.season;
            let episode = prev_media.episode;
            let title = prev_media.title.clone();
            let pos = prev_engine_state.time_pos_sec;
            let dur = prev_engine_state.duration_sec;
            tauri::async_runtime::spawn(async move {
                spawn_stremio_progress_sync_for_media(
                    &sync_state,
                    imdb_id,
                    season,
                    episode,
                    title,
                    pos,
                    dur,
                )
                .await;
            });
        }
    }

    // Apply Smart Context Profile & local resume position if available (suppressed for live streams).
    let lookup_url = if !is_ephemeral_stream_url(&origin_url) {
        origin_url.as_str()
    } else {
        payload.url.as_str()
    };
    let media_key = compute_media_key(
        payload.imdb_id.as_deref(),
        payload.season,
        payload.episode,
        lookup_url,
    );

    let (stremio_signed_in, existing_resume_duration_sec) = {
        let store = state.profile_store.lock().await;
        let existing_resume = store.get_resume(&media_key);
        let existing_duration_sec = existing_resume
            .map(|r| r.duration_sec)
            .filter(|d| d.is_finite() && *d > 0.0)
            .unwrap_or(0.0);
        if !payload.is_live && payload.start_time_sec.is_none() {
            if let Some(resume) = existing_resume {
                let near_end =
                    resume.duration_sec > 0.0 && resume.time_pos_sec >= resume.duration_sec * 0.95;
                if !resume.completed && resume.time_pos_sec > 5.0 && !near_end {
                    payload.start_time_sec = Some(resume.time_pos_sec);
                }
            }
        }
        (store.stremio_session().is_some(), existing_duration_sec)
    };

    if is_superseded_auto_restore() {
        return Ok(state.compose_playback_state().await);
    }

    let profile_patch_for_delays = crate::context_profiles::resolve_and_apply_for_open(
        app,
        state,
        lookup_url,
        payload.imdb_id.as_deref(),
    )
    .await;

    // Invalidate any prior in-flight enrichment before resetting host per-playback state,
    // preserving same-series Stremio context in-place when signed in.
    let enrich_seq = state.bump_stremio_enrich_seq();
    let is_addon_origin = payload.source_origin.as_deref() == Some("stremio-addon");
    let source_is_stremio = payload
        .source_origin
        .as_deref()
        .is_some_and(|s| s.to_ascii_lowercase().starts_with("stremio"));
    let (is_stremio_local, local_hash, local_file_idx) = parse_stremio_local_url(&payload.url);
    let should_probe_stremio_ctx = stremio_signed_in
        && state.overlay.read().ok().is_some_and(|ov| {
            ov.stremio_context.as_ref().is_some_and(|ctx| {
                let has_explicit_id = payload
                    .imdb_id
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());
                let same_hash = is_stremio_local
                    && local_hash.is_some()
                    && ctx.active_info_hash.as_deref() == local_hash.as_deref();
                !has_explicit_id && !same_hash
            })
        });
    let (url_hints, incoming_title_rel) = if should_probe_stremio_ctx {
        (
            Some(extract_stream_url_hints(&payload.url)),
            payload
                .title
                .as_deref()
                .filter(|t| is_usable_media_hint(t))
                .map(parse_release_info),
        )
    } else {
        (None, None)
    };
    let (preserved_ctx, cleared_fallback) = {
        let mut preserved_ctx = None;
        let mut cleared_fallback = false;
        if let Ok(mut ov) = state.overlay.write() {
            ov.ab_loop = Default::default();
            ov.last_error = None;
            ov.canonical_media_url = Some(payload.url.clone());
            ov.origin_media_url = (!origin_url.is_empty() && !is_ephemeral_stream_url(&origin_url))
                .then(|| origin_url.clone());
            ov.active_media_is_live = payload.is_live;
            ov.active_youtube_id = yt_id.clone();
            cleared_fallback = ov.stremio_player_fallback.take().is_some();

            if !is_addon_origin {
                ov.active_player = None;
                ov.active_binge_group = None;
                ov.pending_addon_playback = None;
            }

            let explicit_media_type = normalize_explicit_media_type(payload.media_type.as_deref());
            let incoming_series_id = payload
                .imdb_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| url_hints.as_ref().and_then(|h| h.series_id.as_deref()));
            let is_same_series = stremio_signed_in
                && ov.stremio_context.as_ref().is_some_and(|ctx| {
                    explicit_media_type.is_none_or(|mt| mt == ctx.media_type)
                        && (incoming_series_id
                            .is_some_and(|new_id| ctx.imdb_id.eq_ignore_ascii_case(new_id))
                            || (is_stremio_local
                                && local_hash.is_some()
                                && ctx.active_info_hash.as_deref() == local_hash.as_deref())
                            || ((is_stremio_local || source_is_stremio)
                                && incoming_title_rel.as_ref().is_some_and(|rel| {
                                    (rel.season.is_some() || rel.episode.is_some())
                                        && is_meaningful_series_title(&rel.title)
                                        && !ctx.series_title.trim().is_empty()
                                        && normalize_series_title_cmp(&rel.title)
                                            == normalize_series_title_cmp(&ctx.series_title)
                                })))
                });

            if is_same_series {
                let next_active_player = ov.active_player.clone();
                let next_binge_group = ov.active_binge_group.clone();
                if let Some(ref mut ctx) = ov.stremio_context {
                    let next_hash = if is_stremio_local {
                        local_hash.clone()
                    } else {
                        None
                    };
                    let next_file_idx = if is_stremio_local {
                        local_file_idx
                    } else {
                        None
                    };
                    if ctx.media_type == "movie" {
                        ctx.active_season = None;
                        ctx.active_episode = None;
                        ctx.active_info_hash = next_hash;
                        ctx.active_file_index = next_file_idx;
                        ctx.active_player = next_active_player;
                        ctx.active_binge_group = next_binge_group;
                    } else {
                        let (mut next_season, mut next_episode) = (payload.season, payload.episode);
                        if next_season.is_none() && next_episode.is_none() {
                            if let Some(ref rel) = incoming_title_rel {
                                if rel.season.is_some() || rel.episode.is_some() {
                                    next_season = rel.season;
                                    next_episode = rel.episode;
                                }
                            }
                        }
                        if next_season.is_none() && next_episode.is_none() && is_stremio_local {
                            if let Some(f_idx) = next_file_idx {
                                if let Some(matched_ep) = ctx
                                    .episodes
                                    .iter()
                                    .find(|ep| ep.local_file_index == Some(f_idx))
                                {
                                    next_season = Some(matched_ep.season);
                                    next_episode = Some(matched_ep.episode);
                                }
                            }
                        }

                        ctx.active_season = next_season;
                        ctx.active_episode = next_episode;
                        ctx.active_info_hash = next_hash;
                        ctx.active_file_index = next_file_idx;
                        ctx.active_player = next_active_player;
                        ctx.active_binge_group = next_binge_group;
                        let has_explicit_se =
                            ctx.active_season.is_some() || ctx.active_episode.is_some();
                        for ep in &mut ctx.episodes {
                            ep.is_current = if has_explicit_se {
                                ctx.active_season == Some(ep.season)
                                    && ctx.active_episode == Some(ep.episode)
                            } else {
                                ctx.active_file_index.is_some()
                                    && ep.local_file_index == ctx.active_file_index
                            };
                        }
                    }
                    preserved_ctx = Some(ctx.clone());
                }
            } else {
                ov.stremio_context = None;
            }

            let is_same_movie = explicit_media_type == Some("movie")
                || (explicit_media_type.is_none()
                    && ov.stremio_context.as_ref().is_some_and(|ctx| {
                        ctx.media_type == "movie"
                            && incoming_series_id
                                .is_some_and(|id| ctx.imdb_id.eq_ignore_ascii_case(id))
                    }));
            let next_target = match (incoming_series_id, payload.season, payload.episode) {
                (Some(id), _, _) if explicit_media_type == Some("movie") => {
                    Some((id.to_ascii_lowercase(), 0, 0))
                }
                (Some(id), Some(s), Some(e)) => Some((id.to_ascii_lowercase(), s, e)),
                (Some(id), None, None) if is_same_movie => Some((id.to_ascii_lowercase(), 0, 0)),
                _ => None,
            };
            let current_failed_target = ov
                .failed_stream_target
                .as_ref()
                .map(|(id, s, e)| (id.to_ascii_lowercase(), *s, *e));
            if next_target != current_failed_target {
                ov.failed_stream_keys.clear();
                ov.failed_stream_target = next_target;
            }
        }
        if let Ok(mut saved) = state.last_resume_saved_sec.lock() {
            *saved = payload.start_time_sec.unwrap_or(0.0);
        }
        if let Ok(mut last_sync) = state.last_stremio_sync_at.lock() {
            *last_sync = None;
        }
        (preserved_ctx, cleared_fallback)
    };
    emit_stremio_context(app, preserved_ctx.as_ref());
    if cleared_fallback {
        emit_stremio_player_fallback(app, None);
    }

    let initial_track_session = build_initial_track_session(
        enrich_seq,
        &payload,
        preserved_ctx.as_ref(),
        is_stremio_local,
        local_hash.as_deref(),
        local_file_idx,
        url_hints.as_ref(),
    );
    if let Ok(mut ov) = state.overlay.write() {
        ov.track_session = initial_track_session.clone();
    }
    sync_item_delays_for_open(
        state,
        &initial_track_session,
        profile_patch_for_delays.as_ref(),
    )
    .await;

    let initial_segments = if !payload.is_live && !chapters.is_empty() {
        chapters_to_skip_segments(&chapters, None)
    } else {
        Vec::new()
    };
    if let Ok(mut tracker) = state.segment_tracker.lock() {
        tracker.reset(initial_segments.clone());
    }

    let mut engine_payload = payload.clone();
    let initial_subs = payload.subtitles.clone().unwrap_or_default();
    let (available_subs, explicit_default_sub_id) =
        build_available_subtitles_from_inputs(&initial_subs);
    let available_audio =
        build_available_audio_tracks(&opts.preloaded_audio_tracks, payload.audio_url.as_deref());
    let available_audio_headers: BTreeMap<String, String> =
        payload.headers.clone().unwrap_or_default();
    let available_audio_track_headers: HashMap<String, BTreeMap<String, String>> = opts
        .preloaded_audio_tracks
        .iter()
        .filter(|t| !t.http_headers.is_empty())
        .map(|t| {
            (
                t.id.clone(),
                merge_audio_track_headers(&available_audio_headers, &t.http_headers),
            )
        })
        .collect();
    engine_payload.subtitles = None;

    if let Ok(mut ov) = state.overlay.write() {
        ov.available_subtitles = available_subs.clone();
        ov.available_audio_tracks = available_audio.clone();
        ov.available_audio_headers = available_audio_headers;
        ov.available_audio_track_headers = available_audio_track_headers;
        ov.last_effective_sub_scale = None;
    }
    if let Ok(mut prefetched) = state.next_episode_prefetched_key.lock() {
        *prefetched = None;
    }
    emit_available_subtitles(app, &available_subs);
    emit_available_audio_tracks(app, &available_audio);

    if !payload.is_live {
        let rpc_proxy = {
            let guard = state.rpc_server.lock().await;
            guard.as_ref().map(|h| (h.http_url(), h.stream_proxy()))
        };
        if let Some((base_url, proxy)) = rpc_proxy {
            let upstream_headers = payload.headers.clone().unwrap_or_default();
            if is_youtube_chunked_proxy_candidate(&engine_payload.url) {
                let token = proxy.register(engine_payload.url.clone(), upstream_headers.clone());
                engine_payload.url = proxy.stream_url(&base_url, &token);
            }
            if let Some(ref audio_url) = engine_payload.audio_url {
                if is_youtube_chunked_proxy_candidate(audio_url) {
                    let audio_headers = opts
                        .preloaded_audio_tracks
                        .iter()
                        .find(|t| t.url.trim() == audio_url.trim())
                        .map(|t| merge_audio_track_headers(&upstream_headers, &t.http_headers))
                        .unwrap_or_else(|| upstream_headers.clone());
                    let token = proxy.register(audio_url.clone(), audio_headers);
                    engine_payload.audio_url = Some(proxy.stream_url(&base_url, &token));
                }
            }
        }
    }

    if is_superseded_auto_restore() {
        return Ok(state.compose_playback_state().await);
    }

    let load_started = Instant::now();
    if let Err(err) = state.engine.load_media(engine_payload).await {
        let msg = err.to_string();
        if !is_superseded_auto_restore() {
            if let Ok(mut ov) = state.overlay.write() {
                ov.loading_media_label = None;
                ov.canonical_media_url = None;
                ov.origin_media_url = None;
                ov.active_media_is_live = false;
                ov.available_subtitles.clear();
                ov.available_audio_tracks.clear();
                ov.available_audio_headers.clear();
                ov.available_audio_track_headers.clear();
                ov.last_effective_sub_scale = None;
                ov.track_session = ActiveTrackSession::default();
                ov.last_error = Some(msg.clone());
            }
            emit_available_subtitles(app, &[]);
            emit_available_audio_tracks(app, &[]);
            crate::context_profiles::clear_active_profile_on_close(app, state).await;
            emit_state_and_rpc(app, state).await;
        }
        return Err(msg);
    }
    sync_pip_subtitle_scale(state, None).await;
    if opts.start_paused {
        let _ = state.engine.set_paused(true).await;
    }
    if state.watch_together.is_active() {
        let wt_media = watch_together_media_from_open(
            &payload,
            &origin_url,
            yt_id.as_deref(),
            opts.duration_hint_sec,
        );
        if let Some(m) = wt_media {
            state
                .watch_together
                .on_local_media_opened(m, payload.start_time_sec.unwrap_or(0.0), opts.start_paused)
                .await;
        }
    }
    if let Ok(mut ov) = state.overlay.write() {
        if state.media_open_seq.load(Ordering::SeqCst) == open_seq
            || ov.loading_media_label.as_deref() == Some(loading_label.as_str())
        {
            ov.loading_media_label = None;
        }
    }
    let load_media_ms = load_started.elapsed().as_millis();

    let post_load_tracks = state.engine.state().await.tracks;
    if !post_load_tracks.is_empty() {
        restore_tracks_from_current_list(app, state, enrich_seq, &post_load_tracks).await;
    }

    if !payload.is_live && !origin_url.is_empty() && !is_ephemeral_stream_url(&origin_url) {
        let canonical_origin = canonicalize_resume_url(&origin_url);
        let entry_resolve_ytdlp = opts.persist_resolve_with_ytdlp
            || opts.extract_with_ytdlp
            || extract_youtube_video_id(&canonical_origin).is_some();
        let initial_duration_sec = if existing_resume_duration_sec > 0.0 {
            existing_resume_duration_sec
        } else {
            opts.duration_hint_sec
                .filter(|d| d.is_finite() && *d > 0.0)
                .unwrap_or(0.0)
        };
        if let Ok(mut guard) = state.active_resume.lock() {
            *guard = Some(ActiveResumeSnapshot {
                load_seq: enrich_seq,
                origin_url: canonical_origin,
                title: payload.title.clone(),
                imdb_id: payload.imdb_id.clone(),
                season: payload.season,
                episode: payload.episode,
                time_pos_sec: payload
                    .start_time_sec
                    .filter(|s| s.is_finite() && *s >= 0.0)
                    .unwrap_or(0.0),
                duration_sec: initial_duration_sec,
                playback_backend: "mpv",
                source_origin: payload.source_origin.clone(),
                resolve_with_ytdlp: entry_resolve_ytdlp,
                is_live: payload.is_live,
                completed: false,
                last_saved_key: None,
                closed_emitted: false,
            });
        }
        queue_active_resume_flush_async(app, state).await;
    } else if let Ok(mut guard) = state.active_resume.lock() {
        *guard = None;
    }

    // Sync SilenceSkipper base speed with current engine modifiers.
    let current_state = state.engine.state().await;
    if let Ok(mut skipper) = state.silence_skipper.lock() {
        skipper.set_base_speed(current_state.modifiers.speed);
        skipper.set_config(current_state.modifiers.silence_skip);
    }

    // Spawn background enrichment for SponsorBlock + Cinemeta/OpenSubtitles + Stremio sync/context.
    let state_bg = Arc::clone(state);
    let app_bg = app.cloned();
    let payload_bg = payload.clone();
    tauri::async_runtime::spawn(async move {
        emit_bookmarks_changed(app_bg.as_ref(), &state_bg).await;
        enrich_loaded_media_with_seq_inner(
            app_bg.as_ref(),
            &state_bg,
            &payload_bg,
            yt_id,
            explicit_start_time_provided,
            enrich_seq,
            explicit_default_sub_id,
        )
        .await;
    });

    let composed = state.compose_playback_state().await;
    if let Some(app_handle) = app {
        let _ = app_handle.emit("floatplay://state", &composed);
    }
    state.broadcast_rpc(RpcEvent::State {
        state: state.rpc_playback_state(composed.clone()),
    });
    info!(
        ytdlp_ms,
        load_media_ms,
        total_open_ms = open_started.elapsed().as_millis(),
        has_audio_url = payload.audio_url.is_some(),
        "open_media_unified dispatched"
    );
    Ok(composed)
}

pub async fn enrich_loaded_media(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    payload: &OpenMediaPayload,
    youtube_id: Option<String>,
    explicit_start_time_provided: bool,
) {
    let enrich_seq = state.bump_stremio_enrich_seq();
    enrich_loaded_media_with_seq(
        app,
        state,
        payload,
        youtube_id,
        explicit_start_time_provided,
        enrich_seq,
    )
    .await;
}

pub async fn enrich_loaded_media_with_seq(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    payload: &OpenMediaPayload,
    youtube_id: Option<String>,
    explicit_start_time_provided: bool,
    expected_enrich_seq: u64,
) {
    enrich_loaded_media_with_seq_inner(
        app,
        state,
        payload,
        youtube_id,
        explicit_start_time_provided,
        expected_enrich_seq,
        None,
    )
    .await;
}

pub(crate) async fn enrich_loaded_media_with_seq_inner(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    payload: &OpenMediaPayload,
    youtube_id: Option<String>,
    explicit_start_time_provided: bool,
    expected_enrich_seq: u64,
    explicit_default_sub_id: Option<String>,
) {
    if payload.is_live {
        return;
    }

    let stremio_session = {
        let store = state.profile_store.lock().await;
        store.stremio_session().cloned()
    };
    let source_is_stremio = payload
        .source_origin
        .as_deref()
        .is_some_and(|s| s.to_ascii_lowercase().starts_with("stremio"));
    let (is_stremio_local_early, _, _) = parse_stremio_local_url(&payload.url);
    let skip_series_lookup = youtube_id.is_some() && !source_is_stremio;
    let has_known_id_upfront = payload
        .imdb_id
        .as_deref()
        .and_then(normalize_stremio_title_id)
        .is_some()
        || extract_stremio_title_id(&payload.url).is_some();
    let defer_supplied_sub = stremio_session.is_some()
        && !skip_series_lookup
        && !has_known_id_upfront
        && (source_is_stremio || is_stremio_local_early);

    // Auto-attach the single best matching supplied subtitle (e.g., YouTube captions or CLI --sub-file)
    // without blocking playback startup or flooding libmpv with 100+ sub-add commands.
    // For signed-in Stremio streams whose ID is not yet known upfront (e.g. Stremio Desktop launch),
    // defer briefly until series/movie identity resolves so saved preferences win over `--sub-file`.
    let mut supplied_auto_loaded =
        if !defer_supplied_sub && state.current_stremio_enrich_seq() == expected_enrich_seq {
            auto_load_supplied_subtitle(
                app,
                state,
                expected_enrich_seq,
                explicit_default_sub_id.as_deref(),
            )
            .await
        } else {
            false
        };

    let (sponsor_enabled, ani_skip_enabled, intro_db_enabled) = state
        .skip_prefs
        .read()
        .map(|p| {
            (
                p.sponsor_block_enabled,
                p.ani_skip_enabled,
                p.intro_db_enabled,
            )
        })
        .unwrap_or((true, true, true));

    let sponsor_fut = async {
        if !sponsor_enabled || payload.is_live {
            return Vec::new();
        }
        let Some(vid) = youtube_id.as_deref() else {
            return Vec::new();
        };
        match state.sponsorblock.fetch_segments(vid, None).await {
            Ok(segs) => segs,
            Err(err) => {
                debug!(video_id = vid, error = %err, "SponsorBlock lookup failed");
                Vec::new()
            }
        }
    };

    let subs_and_stremio_fut = async {
        let has_supplied_subs = payload
            .subtitles
            .as_ref()
            .map(|s| !s.is_empty())
            .unwrap_or(false);

        let url_hints = extract_stream_url_hints(&payload.url);

        // Strict sign-in gate (and YouTube non-Stremio gate): skip all Stremio library/series
        // context lookups, clear any stale context, and only run auto-subtitles / AniSkip.
        if stremio_session.is_none() || skip_series_lookup {
            if state.current_stremio_enrich_seq() != expected_enrich_seq {
                return Vec::new();
            }
            if let Ok(mut ov) = state.overlay.write() {
                ov.stremio_context = None;
            }
            emit_stremio_context(app, None);

            let mut known_imdb = payload
                .imdb_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.to_ascii_lowercase().starts_with("tt"))
                .map(str::to_ascii_lowercase)
                .or_else(|| url_hints.imdb_id.clone());
            let mut sub_season = payload.season;
            let mut sub_episode = payload.episode;
            let mut filename_hint = payload
                .title
                .as_deref()
                .filter(|t| is_usable_media_hint(t))
                .map(str::to_string);

            if let Some(ref t) = payload.title {
                let rel = parse_release_info(t);
                sub_season = sub_season.or(rel.season);
                sub_episode = sub_episode.or(rel.episode);
                if known_imdb.is_none() {
                    known_imdb = rel.imdb_id;
                }
            }
            for cand in &url_hints.candidates {
                if filename_hint.is_none() && is_usable_media_hint(cand) {
                    filename_hint = Some(cand.clone());
                }
                let rel = parse_release_info(cand);
                sub_season = sub_season.or(rel.season);
                sub_episode = sub_episode.or(rel.episode);
                if known_imdb.is_none() {
                    known_imdb = rel.imdb_id;
                }
            }

            let resolved_title_id = known_imdb
                .clone()
                .or_else(|| {
                    payload
                        .imdb_id
                        .as_deref()
                        .and_then(normalize_stremio_title_id)
                })
                .or_else(|| {
                    url_hints
                        .series_id
                        .as_deref()
                        .and_then(normalize_stremio_title_id)
                })
                .or_else(|| extract_stremio_title_id(&payload.url));
            if resolved_title_id.is_some() || is_stremio_local_early || source_is_stremio {
                on_stremio_identity_resolved(
                    app,
                    state,
                    expected_enrich_seq,
                    resolved_title_id.as_deref(),
                    sub_season,
                    sub_episode,
                    sub_season.is_none() && sub_episode.is_none(),
                )
                .await;
            }

            if !has_supplied_subs || !supplied_auto_loaded {
                if let Some(ref imdb_id) = known_imdb {
                    auto_attach_best_subtitle(
                        app,
                        state,
                        payload,
                        imdb_id,
                        sub_season,
                        sub_episode,
                        filename_hint.clone(),
                        expected_enrich_seq,
                        None,
                        supplied_auto_loaded,
                    )
                    .await;
                } else {
                    finalize_subtitle_restoration_without_external(app, state, expected_enrich_seq)
                        .await;
                }
            }

            let ani_series_or_imdb = known_imdb
                .as_deref()
                .or(url_hints.series_id.as_deref())
                .or_else(|| {
                    payload
                        .imdb_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                });
            let (ani_segments, introdb_segments) = tokio::join!(
                resolve_aniskip_segments(
                    state,
                    ani_skip_enabled,
                    payload.is_live,
                    sub_season,
                    sub_episode,
                    ani_series_or_imdb,
                    filename_hint.as_deref().or(payload.title.as_deref()),
                    None,
                ),
                async {
                    let mut effective_imdb = known_imdb.clone();
                    let mut effective_s = sub_season;
                    if effective_imdb.is_none() && intro_db_enabled && !payload.is_live {
                        if let Some(kitsu_sid) = ani_series_or_imdb
                            .filter(|s| s.to_ascii_lowercase().starts_with("kitsu:"))
                        {
                            if let Some((imdb, kitsu_s)) =
                                state.aniskip.resolve_imdb_from_kitsu(kitsu_sid).await
                            {
                                effective_imdb = Some(imdb);
                                effective_s = effective_s.or(kitsu_s);
                            }
                        }
                    }
                    resolve_introdb_segments(
                        state,
                        intro_db_enabled,
                        payload.is_live,
                        effective_imdb.as_deref(),
                        effective_s,
                        sub_episode,
                    )
                    .await
                },
            );
            let mut combined = ani_segments;
            combined.extend(introdb_segments);
            return combined;
        }

        let session = stremio_session.expect("checked is_some above");
        let (is_stremio_local, info_hash, active_file_index) =
            parse_stremio_local_url(&payload.url);

        // Only inspect local Stremio torrent metadata for `127.0.0.1:11470/<hash>/<idx>` streams.
        let torrent_stats = match info_hash {
            Some(ref hash) if is_stremio_local => {
                match state.stremio_local.fetch_torrent_stats(hash).await {
                    Ok(stats) => stats,
                    Err(err) => {
                        debug!(info_hash = %hash, error = %err, "Stremio local stats.json lookup failed");
                        media_intel::StremioTorrentStats::default()
                    }
                }
            }
            _ => media_intel::StremioTorrentStats::default(),
        };
        let torrent_files = torrent_stats.files;

        let active_torrent_file = active_file_index
            .and_then(|idx| torrent_files.iter().find(|f| f.index == idx))
            .or_else(|| torrent_files.first());

        let is_multi_episode_torrent = torrent_files.len() > 1
            || torrent_files
                .iter()
                .any(|f| f.season.is_some() || f.episode.is_some());

        let explicit_media_type = normalize_explicit_media_type(payload.media_type.as_deref());
        let mut resolved_series_id = payload
            .imdb_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| url_hints.series_id.clone());
        let mut season = if explicit_media_type == Some("movie") {
            None
        } else {
            payload.season
        };
        let mut episode = if explicit_media_type == Some("movie") {
            None
        } else {
            payload.episode
        };

        if explicit_media_type != Some("movie") {
            if let Some(file) = active_torrent_file {
                season = season.or(file.season);
                episode = episode.or(file.episode);
            }
        }

        let explicit_title_hint = payload
            .title
            .as_deref()
            .filter(|t| is_usable_media_hint(t))
            .map(str::to_string);

        // Order hints from highest series-name authority to lowest so an episode filename
        // (e.g. `S01E01 - Pilot.mkv`) never shadows the parent torrent pack or folder name.
        let mut hint_candidates = Vec::new();
        let mut push_hint = |candidate: &str| {
            let trimmed = candidate.trim();
            if is_usable_media_hint(trimmed)
                && !hint_candidates.iter().any(|existing| existing == trimmed)
            {
                hint_candidates.push(trimmed.to_string());
            }
        };

        if let Some(ref h) = explicit_title_hint {
            push_hint(h);
        }
        for url_cand in &url_hints.candidates {
            push_hint(url_cand);
        }
        if let Some(ref h) = torrent_stats.name {
            push_hint(h);
        }
        if let Some(file) = active_torrent_file {
            for parent_hint in extract_parent_dir_hints(&file.name) {
                push_hint(&parent_hint);
            }
            push_hint(&file.name);
        }

        let release_hint = hint_candidates
            .iter()
            .find(|cand| {
                let rel = parse_release_info(cand);
                is_meaningful_series_title(&rel.title)
            })
            .cloned()
            .or_else(|| hint_candidates.first().cloned());

        let mut parsed_titles: Vec<(String, Option<u32>)> = Vec::new();
        for hint in &hint_candidates {
            let rel = parse_release_info(hint);
            if explicit_media_type != Some("movie") {
                season = season.or(rel.season);
                episode = episode.or(rel.episode);
            }
            if resolved_series_id.is_none() {
                resolved_series_id = rel.imdb_id.clone();
            }
            if is_meaningful_series_title(&rel.title)
                && !parsed_titles
                    .iter()
                    .any(|(t, y)| t.eq_ignore_ascii_case(&rel.title) && *y == rel.year)
            {
                parsed_titles.push((rel.title, rel.year));
            }
        }

        let has_explicit_episode_hint = explicit_media_type != Some("movie")
            && (season.is_some() || episode.is_some() || is_multi_episode_torrent);
        let has_episode_hint = explicit_media_type != Some("movie")
            && (has_explicit_episode_hint || is_stremio_local || source_is_stremio);

        // Resolve canonical series ID + matching Stremio library item:
        // (a) explicit / URL ID -> single library item fetch
        // (b) matching Stremio library item by series name
        // (c) Cinemeta series catalog resolution by name
        // (d) installed searchable catalog addons (e.g. Anime Kitsu) + Cinemeta English-vs-romaji
        //     ARM/Kitsu/Jikan alias cross-validation
        // (e) recent Stremio libraryItem (within 10m) for Stremio local/desktop/Debrid streams
        //     when all catalog/alias lookups fail (unless a newer movie was opened).
        let mut library_item: Option<StremioLibraryItem> = None;
        let mut resolved_media_type: Option<&'static str> = explicit_media_type;
        let mut pre_resolved_addons: Option<Result<Vec<ResolvedUserAddon>, String>> = None;
        if let Some(ref sid) = resolved_series_id {
            library_item = match state
                .stremio_api
                .get_library_item(&session.auth_key, sid)
                .await
            {
                Ok(item) => item,
                Err(err) => {
                    debug!(series_id = %sid, error = %err, "Stremio library item lookup failed");
                    None
                }
            };
            if resolved_media_type.is_none() {
                if let Some(ref item) = library_item {
                    if is_movie_library_item(item) {
                        resolved_media_type = Some("movie");
                    } else if is_series_library_item(item) {
                        resolved_media_type = Some("series");
                    }
                }
            }
        } else {
            let (library_res, addons_res) = tokio::join!(
                state.stremio_api.get_library_items(&session.auth_key),
                resolve_user_addons(app, state, false),
            );
            let library_items = match library_res {
                Ok(items) => items,
                Err(err) => {
                    debug!(error = %err, "Stremio library items listing failed");
                    Vec::new()
                }
            };
            pre_resolved_addons = Some(addons_res);

            let matched_series = if explicit_media_type != Some("movie") {
                match_library_item_by_titles_scored(
                    &library_items,
                    &parsed_titles,
                    has_episode_hint,
                    is_series_library_item,
                )
            } else {
                None
            };
            let matched_movie =
                if explicit_media_type != Some("series") && !has_explicit_episode_hint {
                    match_movie_library_item_by_titles(
                        &library_items,
                        &parsed_titles,
                        is_stremio_local || source_is_stremio,
                    )
                } else {
                    None
                };
            match (matched_series, matched_movie) {
                (Some((s_item, s_key)), Some((m_item, m_key))) => {
                    if m_key > s_key {
                        resolved_series_id = Some(m_item.id.clone());
                        library_item = Some(m_item);
                        resolved_media_type = resolved_media_type.or(Some("movie"));
                    } else {
                        resolved_series_id = Some(s_item.id.clone());
                        library_item = Some(s_item);
                        resolved_media_type = resolved_media_type.or(Some("series"));
                    }
                }
                (Some((s_item, _)), None) => {
                    resolved_series_id = Some(s_item.id.clone());
                    library_item = Some(s_item);
                    resolved_media_type = resolved_media_type.or(Some("series"));
                }
                (None, Some((m_item, _))) => {
                    resolved_series_id = Some(m_item.id.clone());
                    library_item = Some(m_item);
                    resolved_media_type = resolved_media_type.or(Some("movie"));
                }
                (None, None) => {}
            }

            let mut deferred_cinemeta: Vec<(String, media_intel::CinemetaMeta)> = Vec::new();
            if resolved_series_id.is_none() && explicit_media_type != Some("movie") {
                for (cand_title, cand_year) in &parsed_titles {
                    match state
                        .cinemeta
                        .resolve_series_by_name_with_candidates(
                            cand_title,
                            *cand_year,
                            has_episode_hint,
                        )
                        .await
                    {
                        Ok(lookup) => {
                            if let Some(meta) = lookup.matched {
                                resolved_series_id = Some(meta.id.clone());
                                library_item = library_items
                                    .iter()
                                    .find(|it| it.id.eq_ignore_ascii_case(&meta.id))
                                    .cloned();
                                resolved_media_type = resolved_media_type.or(Some("series"));
                                break;
                            }
                            if has_episode_hint {
                                for raw_meta in lookup.raw_candidates.into_iter().take(3) {
                                    if raw_meta.id.to_ascii_lowercase().starts_with("tt")
                                        && !deferred_cinemeta.iter().any(|(q, m)| {
                                            q == cand_title
                                                && m.id.eq_ignore_ascii_case(&raw_meta.id)
                                        })
                                    {
                                        deferred_cinemeta.push((cand_title.clone(), raw_meta));
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            debug!(title = %cand_title, error = %err, "Cinemeta resolve_series_by_name failed");
                        }
                    }
                }
            }

            if resolved_series_id.is_none()
                && explicit_media_type != Some("series")
                && !has_explicit_episode_hint
            {
                for (cand_title, cand_year) in &parsed_titles {
                    if !(is_stremio_local || source_is_stremio || cand_year.is_some()) {
                        continue;
                    }
                    match state
                        .cinemeta
                        .resolve_movie_by_name(cand_title, *cand_year)
                        .await
                    {
                        Ok(Some(meta)) => {
                            resolved_series_id = Some(meta.id.clone());
                            library_item = library_items
                                .iter()
                                .find(|it| it.id.eq_ignore_ascii_case(&meta.id))
                                .cloned();
                            resolved_media_type = resolved_media_type.or(Some("movie"));
                            break;
                        }
                        Ok(None) => {}
                        Err(err) => {
                            debug!(title = %cand_title, error = %err, "Cinemeta resolve_movie_by_name failed");
                        }
                    }
                }
            }

            if resolved_series_id.is_none() && has_episode_hint && !parsed_titles.is_empty() {
                let catalog_queries: Vec<String> =
                    parsed_titles.iter().map(|(t, _)| t.clone()).collect();
                if let Some(Ok(ref resolved_list)) = pre_resolved_addons {
                    let enabled_descriptors: Vec<StremioAddonDescriptor> = resolved_list
                        .iter()
                        .filter(|a| a.dto.enabled)
                        .map(|a| a.descriptor.clone())
                        .collect();
                    if let Some(hit) = state
                        .stremio_api
                        .search_catalog_addons(&enabled_descriptors, &catalog_queries)
                        .await
                    {
                        library_item = library_items
                            .iter()
                            .find(|it| {
                                it.id.eq_ignore_ascii_case(&hit.resolved_id)
                                    || hit
                                        .kitsu_id
                                        .as_deref()
                                        .is_some_and(|kid| it.id.eq_ignore_ascii_case(kid))
                            })
                            .cloned();
                        resolved_series_id = Some(hit.resolved_id);
                        resolved_media_type = Some("series");
                    }
                }
            }

            if resolved_series_id.is_none() && has_episode_hint && !deferred_cinemeta.is_empty() {
                for (cand_title, raw_meta) in deferred_cinemeta.into_iter().take(4) {
                    if state
                        .aniskip
                        .verify_imdb_candidate_matches_title(&raw_meta.id, &cand_title)
                        .await
                    {
                        resolved_series_id = Some(raw_meta.id.clone());
                        library_item = library_items
                            .iter()
                            .find(|it| it.id.eq_ignore_ascii_case(&raw_meta.id))
                            .cloned();
                        resolved_media_type = Some("series");
                        break;
                    }
                }
            }

            if resolved_series_id.is_none() && (is_stremio_local || source_is_stremio) {
                let now = Utc::now();
                let recent_series = if explicit_media_type != Some("movie") {
                    find_recent_stremio_series_library_item(&library_items, now, 600)
                } else {
                    None
                };
                let recent_movie =
                    if explicit_media_type != Some("series") && !has_explicit_episode_hint {
                        find_recent_stremio_movie_library_item(&library_items, now, 600)
                    } else {
                        None
                    };
                match (recent_series, recent_movie) {
                    (Some(s_item), Some(m_item)) => {
                        let s_ts = parse_library_item_timestamp(&s_item);
                        let m_ts = parse_library_item_timestamp(&m_item);
                        if m_ts.is_some_and(|mt| s_ts.is_none_or(|st| mt > st)) {
                            resolved_series_id = Some(m_item.id.clone());
                            library_item = Some(m_item);
                            resolved_media_type = resolved_media_type.or(Some("movie"));
                        } else {
                            resolved_series_id = Some(s_item.id.clone());
                            library_item = Some(s_item);
                            resolved_media_type = resolved_media_type.or(Some("series"));
                        }
                    }
                    (None, Some(m_item)) => {
                        resolved_series_id = Some(m_item.id.clone());
                        library_item = Some(m_item);
                        resolved_media_type = resolved_media_type.or(Some("movie"));
                    }
                    (Some(s_item), None) => {
                        resolved_series_id = Some(s_item.id.clone());
                        library_item = Some(s_item);
                        resolved_media_type = resolved_media_type.or(Some("series"));
                    }
                    (None, None) => {}
                }
            }
        }

        if resolved_media_type != Some("movie")
            && (season.is_none() || episode.is_none())
            && (is_stremio_local || source_is_stremio)
        {
            if let (Some(ref sid), Some(ref item)) = (&resolved_series_id, &library_item) {
                if let Some((vid_series, vid_season, vid_ep)) = item
                    .state
                    .video_id
                    .as_deref()
                    .and_then(parse_stremio_video_id)
                {
                    if vid_series.eq_ignore_ascii_case(sid)
                        && season.is_none_or(|s| s == vid_season)
                        && episode.is_none_or(|e| e == vid_ep)
                    {
                        season = season.or(Some(vid_season));
                        episode = episode.or(Some(vid_ep));
                    }
                }
            }
        }

        // Fetch Stremio DB series or movie metadata (Cinemeta first, fallback to user meta addons),
        // hydrate/check user addons, and auto-attach subtitles concurrently (deferring subs
        // only when `season` needs inference from `series_meta.videos`).
        let is_known_movie = resolved_media_type == Some("movie");
        let should_defer_subs = !is_known_movie && season.is_none() && episode.is_some();

        if resolved_series_id.is_some() || is_stremio_local || source_is_stremio {
            on_stremio_identity_resolved(
                app,
                state,
                expected_enrich_seq,
                resolved_series_id.as_deref(),
                if is_known_movie { None } else { season },
                if is_known_movie { None } else { episode },
                is_known_movie,
            )
            .await;
        }
        if defer_supplied_sub && state.current_stremio_enrich_seq() == expected_enrich_seq {
            supplied_auto_loaded = auto_load_supplied_subtitle(
                app,
                state,
                expected_enrich_seq,
                explicit_default_sub_id.as_deref(),
            )
            .await;
        }

        let addons_fut = async {
            if let Some(pre) = pre_resolved_addons {
                pre
            } else {
                resolve_user_addons(app, state, false).await
            }
        };
        let cinemeta_series_fut = async {
            if is_known_movie {
                return None;
            }
            let series_id = resolved_series_id.as_ref()?;
            if series_id.to_ascii_lowercase().starts_with("kitsu:") {
                return None;
            }
            match state.cinemeta.fetch_series_meta(series_id).await {
                Ok(meta) => meta,
                Err(err) => {
                    debug!(series_id = %series_id, error = %err, "Cinemeta series meta lookup failed");
                    None
                }
            }
        };
        let cinemeta_movie_fut = async {
            if !is_known_movie {
                return None;
            }
            let movie_id = resolved_series_id.as_ref()?;
            match state
                .cinemeta
                .get_meta(CinemetaMediaType::Movie, movie_id)
                .await
            {
                Ok(meta) => meta,
                Err(err) => {
                    debug!(movie_id = %movie_id, error = %err, "Cinemeta movie meta lookup failed");
                    None
                }
            }
        };
        let subs_fut = async {
            if should_defer_subs {
                return;
            }
            let Some(ref sid) = resolved_series_id else {
                finalize_subtitle_restoration_without_external(app, state, expected_enrich_seq)
                    .await;
                return;
            };
            let imdb_for_subs = if sid.to_ascii_lowercase().starts_with("tt") {
                Some(sid.clone())
            } else {
                url_hints.imdb_id.clone()
            };
            let Some(imdb_id) = imdb_for_subs else {
                finalize_subtitle_restoration_without_external(app, state, expected_enrich_seq)
                    .await;
                return;
            };
            auto_attach_best_subtitle(
                app,
                state,
                payload,
                &imdb_id,
                if is_known_movie { None } else { season },
                if is_known_movie { None } else { episode },
                release_hint.clone(),
                expected_enrich_seq,
                None,
                supplied_auto_loaded,
            )
            .await;
        };

        let (resolved_addons_res, cinemeta_meta, mut movie_meta, ()) = tokio::join!(
            addons_fut,
            cinemeta_series_fut,
            cinemeta_movie_fut,
            subs_fut
        );

        let mut series_meta = cinemeta_meta;
        if !is_known_movie && series_meta.as_ref().is_none_or(|m| m.videos.is_empty()) {
            if let (Some(ref series_id), Ok(ref resolved_addons)) =
                (&resolved_series_id, &resolved_addons_res)
            {
                let descriptors: Vec<StremioAddonDescriptor> = resolved_addons
                    .iter()
                    .map(|a| a.descriptor.clone())
                    .collect();
                if let Some(addon_meta) = state
                    .stremio_api
                    .fetch_addon_series_meta(&descriptors, series_id)
                    .await
                {
                    if !addon_meta.videos.is_empty() || series_meta.is_none() {
                        series_meta = Some(addon_meta);
                    }
                }
            }
        }

        let treat_as_movie = if is_known_movie {
            true
        } else if !has_explicit_episode_hint
            && resolved_media_type != Some("series")
            && series_meta.as_ref().is_none_or(|m| m.videos.is_empty())
        {
            if let Some(ref movie_id) = resolved_series_id {
                if let Ok(Some(fetched_movie)) = state
                    .cinemeta
                    .get_meta(CinemetaMediaType::Movie, movie_id)
                    .await
                {
                    movie_meta = Some(fetched_movie);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };

        if !treat_as_movie {
            if let Some(ref meta) = series_meta {
                let (inferred_season, inferred_episode) =
                    infer_season_episode_from_series_meta(meta, season, episode);
                season = inferred_season;
                episode = inferred_episode;
            }
        }

        if resolved_series_id.is_some() && (should_defer_subs || treat_as_movie != is_known_movie) {
            on_stremio_identity_resolved(
                app,
                state,
                expected_enrich_seq,
                resolved_series_id.as_deref(),
                if treat_as_movie { None } else { season },
                if treat_as_movie { None } else { episode },
                treat_as_movie,
            )
            .await;
        }

        if should_defer_subs && !treat_as_movie {
            let imdb_for_subs = resolved_series_id
                .as_deref()
                .filter(|s| s.to_ascii_lowercase().starts_with("tt"))
                .map(str::to_string)
                .or_else(|| {
                    series_meta
                        .as_ref()
                        .and_then(|m| m.imdb_id.as_deref())
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| s.starts_with("tt") && s.len() > 2)
                })
                .or_else(|| url_hints.imdb_id.clone());
            if let Some(imdb_id) = imdb_for_subs {
                auto_attach_best_subtitle(
                    app,
                    state,
                    payload,
                    &imdb_id,
                    season,
                    episode,
                    release_hint.clone(),
                    expected_enrich_seq,
                    None,
                    supplied_auto_loaded,
                )
                .await;
            } else {
                finalize_subtitle_restoration_without_external(app, state, expected_enrich_seq)
                    .await;
            }
        }

        if state.current_stremio_enrich_seq() != expected_enrich_seq {
            return Vec::new();
        }
        let still_signed_in = {
            let store = state.profile_store.lock().await;
            store.stremio_session().is_some()
        };
        if !still_signed_in || state.current_stremio_enrich_seq() != expected_enrich_seq {
            return Vec::new();
        }

        if let (Some(ref series_id), Some(ref item)) = (&resolved_series_id, &library_item) {
            if !payload.is_live {
                let current_pos_sec = state.engine.state().await.time_pos_sec;
                if state.current_stremio_enrich_seq() != expected_enrich_seq {
                    return Vec::new();
                }
                if let Some(seek_sec) = resolve_stremio_resume_sec(
                    if explicit_start_time_provided {
                        Some(payload.start_time_sec.unwrap_or(0.0))
                    } else {
                        None
                    },
                    Some(item),
                    series_id,
                    if treat_as_movie { None } else { season },
                    if treat_as_movie { None } else { episode },
                    current_pos_sec,
                ) {
                    if let Err(err) = state.engine.seek(seek_sec, false).await {
                        debug!(error = %err, seek_sec, "failed to auto-seek to Stremio timeOffset");
                    }
                }
            }
        }

        let watched_video_id = library_item
            .as_ref()
            .and_then(|item| item.state.video_id.as_deref());
        let addon_streams_available = match &resolved_addons_res {
            Ok(list) => list.iter().any(|a| {
                a.dto.enabled
                    && if treat_as_movie {
                        a.dto.supports_movie_streams
                    } else {
                        a.dto.supports_series_streams
                    }
            }),
            Err(_) => true,
        };

        let series_title = if treat_as_movie {
            movie_meta
                .as_ref()
                .map(|m| m.name.trim().to_string())
                .filter(|t| !t.is_empty())
                .or_else(|| {
                    library_item
                        .as_ref()
                        .and_then(|it| it.name.as_deref())
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(ToString::to_string)
                })
                .or_else(|| {
                    parsed_titles
                        .first()
                        .map(|(t, _)| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                })
        } else {
            series_meta
                .as_ref()
                .map(|m| m.name.trim().to_string())
                .filter(|t| !t.is_empty())
        };

        if let Some(ref series_id) = resolved_series_id {
            let (active_player, active_binge_group) = state
                .overlay
                .read()
                .map(|ov| (ov.active_player.clone(), ov.active_binge_group.clone()))
                .unwrap_or((None, None));

            let built_ctx = if treat_as_movie {
                Some(build_stremio_movie_context(
                    series_id,
                    series_title.as_deref().unwrap_or(series_id.as_str()),
                    info_hash.as_deref().filter(|_| is_stremio_local),
                    active_file_index.filter(|_| is_stremio_local),
                    addon_streams_available,
                    active_player,
                ))
            } else {
                build_stremio_series_context(
                    series_id,
                    series_meta.as_ref(),
                    &torrent_files,
                    info_hash.as_deref().filter(|_| is_stremio_local),
                    active_file_index.filter(|_| is_stremio_local),
                    season,
                    episode,
                    watched_video_id,
                    addon_streams_available,
                    active_player,
                )
            };

            if let Some(mut ctx) = built_ctx {
                if ctx.active_binge_group.is_none() {
                    ctx.active_binge_group = active_binge_group;
                }
                let still_signed_in = {
                    let store = state.profile_store.lock().await;
                    store.stremio_session().is_some()
                };
                if !still_signed_in || state.current_stremio_enrich_seq() != expected_enrich_seq {
                    return Vec::new();
                }
                let committed = if let Ok(mut ov) = state.overlay.write() {
                    if state.current_stremio_enrich_seq() != expected_enrich_seq {
                        false
                    } else {
                        ctx.active_player = ov.active_player.clone();
                        ctx.active_binge_group =
                            ov.active_binge_group.clone().or(ctx.active_binge_group);
                        ov.stremio_context = Some(ctx.clone());
                        true
                    }
                } else {
                    false
                };
                if committed {
                    emit_stremio_context(app, Some(&ctx));
                }
            }
        }

        if state.current_stremio_enrich_seq() == expected_enrich_seq {
            let enriched_resume = {
                let Ok(mut guard) = state.active_resume.lock() else {
                    return Vec::new();
                };
                if let Some(ref mut snap) = *guard {
                    if snap.load_seq == expected_enrich_seq {
                        let mut changed = false;
                        if let Some(ref sid) = resolved_series_id {
                            if snap.imdb_id.as_deref() != Some(sid.as_str()) {
                                snap.imdb_id = Some(sid.clone());
                                changed = true;
                            }
                        }
                        if season.is_some() && snap.season != season {
                            snap.season = season;
                            changed = true;
                        }
                        if episode.is_some() && snap.episode != episode {
                            snap.episode = episode;
                            changed = true;
                        }
                        if let Some(ref st) = series_title {
                            if snap.title.as_deref() != Some(st.as_str()) {
                                snap.title = Some(st.clone());
                                changed = true;
                            }
                        }
                        changed
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if enriched_resume {
                flush_active_resume_async(app, state, None, true).await;
            }
        }

        let imdb_for_series = resolved_series_id
            .as_deref()
            .filter(|s| s.to_ascii_lowercase().starts_with("tt"))
            .map(str::to_string)
            .or_else(|| {
                series_meta
                    .as_ref()
                    .and_then(|m| m.imdb_id.as_deref())
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| s.starts_with("tt") && s.len() > 2)
            })
            .or_else(|| url_hints.imdb_id.clone());
        let ani_series_or_imdb = resolved_series_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(imdb_for_series.as_deref());
        let (ani_segments, introdb_segments) = tokio::join!(
            resolve_aniskip_segments(
                state,
                ani_skip_enabled,
                payload.is_live,
                season,
                episode,
                ani_series_or_imdb,
                release_hint.as_deref(),
                series_title.as_deref(),
            ),
            async {
                let mut resolved_imdb = imdb_for_series.clone();
                let mut resolved_season = season;
                if resolved_imdb.is_none() && intro_db_enabled && !payload.is_live {
                    if let Some(kitsu_sid) = resolved_series_id
                        .as_deref()
                        .filter(|s| s.to_ascii_lowercase().starts_with("kitsu:"))
                    {
                        if let Some((imdb, kitsu_s)) =
                            state.aniskip.resolve_imdb_from_kitsu(kitsu_sid).await
                        {
                            resolved_imdb = Some(imdb);
                            resolved_season = resolved_season.or(kitsu_s);
                        }
                    }
                }
                resolve_introdb_segments(
                    state,
                    intro_db_enabled,
                    payload.is_live,
                    resolved_imdb.as_deref(),
                    resolved_season,
                    episode,
                )
                .await
            },
        );
        let mut combined = ani_segments;
        combined.extend(introdb_segments);
        combined
    };

    let (sponsor_segments, extra_segments) = tokio::join!(sponsor_fut, subs_and_stremio_fut);
    let mut discovered_segments: Vec<SkipSegment> =
        Vec::with_capacity(sponsor_segments.len() + extra_segments.len());
    discovered_segments.extend(sponsor_segments);
    discovered_segments.extend(extra_segments);

    if !discovered_segments.is_empty() && state.current_stremio_enrich_seq() == expected_enrich_seq
    {
        let merged = {
            if let Ok(mut tracker) = state.segment_tracker.lock() {
                let mut combined = tracker.segments().to_vec();
                combined.extend(discovered_segments);
                let sorted = merge_and_sort_segments(combined);
                tracker.update_segments(sorted.clone());
                Some(sorted)
            } else {
                None
            }
        };
        if let Some(segments) = merged {
            state.broadcast_rpc(RpcEvent::SkipSegments { segments });
            emit_state_and_rpc(app, state).await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn resolve_aniskip_segments(
    state: &Arc<AppState>,
    ani_skip_enabled: bool,
    is_live: bool,
    season: Option<u32>,
    episode: Option<u32>,
    series_or_imdb_id: Option<&str>,
    release_hint: Option<&str>,
    series_title: Option<&str>,
) -> Vec<SkipSegment> {
    if !ani_skip_enabled || is_live {
        return Vec::new();
    }
    let Some(ep) = episode else {
        return Vec::new();
    };
    let mut mal_id = state
        .aniskip
        .resolve_mal_id_for_season(series_or_imdb_id, season, None)
        .await;

    let clean_series_title = series_title
        .map(str::trim)
        .filter(|s| is_meaningful_series_title(s));
    let parsed_clean_title = release_hint
        .map(|hint| parse_release_info(hint).title)
        .map(|t| t.trim().to_string())
        .filter(|t| is_meaningful_series_title(t));

    if mal_id.is_none() {
        if let Some(st) = clean_series_title {
            if let Some(s) = season.filter(|&s| s > 1) {
                let seasonal_query = format!("{st} Season {s}");
                mal_id = state
                    .aniskip
                    .resolve_mal_id_for_season(None, None, Some(&seasonal_query))
                    .await;
            }
            if mal_id.is_none() {
                mal_id = state
                    .aniskip
                    .resolve_mal_id_for_season(None, None, Some(st))
                    .await;
            }
        }
    }
    if mal_id.is_none() {
        if let Some(ref clean_title) = parsed_clean_title {
            if clean_series_title.is_none_or(|st| !st.eq_ignore_ascii_case(clean_title)) {
                mal_id = state
                    .aniskip
                    .resolve_mal_id_for_season(None, None, Some(clean_title))
                    .await;
            }
        }
    }
    if mal_id.is_none() {
        if let Some(hint) = release_hint
            .map(str::trim)
            .filter(|h| is_meaningful_series_title(h))
        {
            if clean_series_title.is_none_or(|st| !st.eq_ignore_ascii_case(hint))
                && parsed_clean_title
                    .as_deref()
                    .is_none_or(|ct| !ct.eq_ignore_ascii_case(hint))
            {
                mal_id = state
                    .aniskip
                    .resolve_mal_id_for_season(None, None, Some(hint))
                    .await;
            }
        }
    }

    if let Some(mal_id) = mal_id {
        let eng_dur = state.engine.state().await.duration_sec;
        let duration = (eng_dur.is_finite() && eng_dur > 0.0).then_some(eng_dur);
        match state.aniskip.fetch_skip_times(mal_id, ep, duration).await {
            Ok(segs) => segs,
            Err(err) => {
                debug!(mal_id, episode = ep, error = %err, "AniSkip lookup failed");
                Vec::new()
            }
        }
    } else {
        Vec::new()
    }
}

async fn resolve_introdb_segments(
    state: &Arc<AppState>,
    intro_db_enabled: bool,
    is_live: bool,
    imdb_id: Option<&str>,
    season: Option<u32>,
    episode: Option<u32>,
) -> Vec<SkipSegment> {
    if !intro_db_enabled || is_live {
        return Vec::new();
    }
    let (Some(imdb), Some(s), Some(ep)) = (imdb_id, season, episode) else {
        return Vec::new();
    };
    match state.introdb.fetch_segments(imdb, s, ep).await {
        Ok(segs) => segs,
        Err(err) => {
            debug!(
                imdb_id = imdb,
                season = s,
                episode = ep,
                error = %err,
                "IntroDB lookup failed"
            );
            Vec::new()
        }
    }
}

fn fnv1a_128_hex(input: &str) -> String {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for (idx, b) in input.as_bytes().iter().enumerate() {
        h1 ^= u64::from(*b);
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 ^= u64::from(*b).wrapping_add((idx as u64) & 0xff);
        h2 = h2.wrapping_mul(0x100000001b3);
    }
    format!("{h1:016x}{h2:016x}")
}

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';') {
            if semi <= 16 {
                let entity = &after_amp[..semi];
                let decoded = match entity {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                        u32::from_str_radix(&entity[2..], 16)
                            .ok()
                            .and_then(char::from_u32)
                    }
                    _ if entity.starts_with('#') => {
                        entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                    }
                    _ => None,
                };
                if let Some(ch) = decoded {
                    out.push(ch);
                    rest = &after_amp[semi + 1..];
                    continue;
                }
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn extract_xml_attr(attrs: &str, name: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let name_bytes = name.as_bytes();
    let mut i = 0usize;
    while i + name_bytes.len() < bytes.len() {
        let prev_boundary = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if prev_boundary && bytes[i..].starts_with(name_bytes) {
            let mut j = i + name_bytes.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes.get(j) == Some(&b'=') {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if let Some(&quote @ (b'"' | b'\'')) = bytes.get(j) {
                    let start = j + 1;
                    if let Some(rel_end) = attrs[start..].find(quote as char) {
                        return Some(attrs[start..start + rel_end].to_string());
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn clean_xml_caption_inner(raw_inner: &str) -> String {
    let mut without_tags = String::with_capacity(raw_inner.len());
    let mut rest = raw_inner;
    while let Some(lt) = rest.find('<') {
        without_tags.push_str(&rest[..lt]);
        let after_lt = &rest[lt + 1..];
        let Some(gt) = after_lt.find('>') else {
            break;
        };
        let tag_body = after_lt[..gt].trim();
        let tag_lower = tag_body.to_ascii_lowercase();
        if tag_lower == "br" || tag_lower.starts_with("br/") || tag_lower.starts_with("br ") {
            without_tags.push('\n');
        }
        rest = &after_lt[gt + 1..];
    }
    if !rest.contains('<') {
        without_tags.push_str(rest);
    }
    let decoded = decode_xml_entities(&without_tags);
    decoded
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_vtt_timestamp(sec: f64) -> String {
    let total_ms = (sec.max(0.0) * 1000.0).round() as u64;
    let hours = total_ms / 3_600_000;
    let mins = (total_ms % 3_600_000) / 60_000;
    let secs = (total_ms % 60_000) / 1000;
    let ms = total_ms % 1000;
    format!("{hours:02}:{mins:02}:{secs:02}.{ms:03}")
}

fn collect_xml_tag_cues(
    xml: &str,
    tag_name: &str,
    close_tag: &str,
    time_in_ms: bool,
) -> Vec<(f64, Option<f64>, String)> {
    let mut cues = Vec::new();
    let open_prefix = format!("<{tag_name}");
    let mut cursor = 0usize;
    while let Some(rel_start) = xml[cursor..].find(&open_prefix) {
        let tag_start = cursor + rel_start;
        let after_name = tag_start + open_prefix.len();
        let Some(next_ch) = xml[after_name..].chars().next() else {
            break;
        };
        if !next_ch.is_ascii_whitespace() && next_ch != '>' && next_ch != '/' {
            cursor = after_name;
            continue;
        }
        let Some(rel_gt) = xml[after_name..].find('>') else {
            break;
        };
        let gt_pos = after_name + rel_gt;
        let attrs = &xml[after_name..gt_pos];
        if attrs.trim_end().ends_with('/') {
            cursor = gt_pos + 1;
            continue;
        }
        let body_start = gt_pos + 1;
        let Some(rel_close) = xml[body_start..].find(close_tag) else {
            break;
        };
        let body_end = body_start + rel_close;
        let body = &xml[body_start..body_end];
        cursor = body_end + close_tag.len();

        let start_val = if time_in_ms {
            extract_xml_attr(attrs, "t")
                .and_then(|v| v.trim().parse::<f64>().ok())
                .map(|ms| ms / 1000.0)
        } else {
            extract_xml_attr(attrs, "start").and_then(|v| v.trim().parse::<f64>().ok())
        };
        let Some(start_sec) = start_val.filter(|s| s.is_finite() && *s >= 0.0) else {
            continue;
        };
        let dur_sec = if time_in_ms {
            extract_xml_attr(attrs, "d")
                .and_then(|v| v.trim().parse::<f64>().ok())
                .map(|ms| ms / 1000.0)
        } else {
            extract_xml_attr(attrs, "dur").and_then(|v| v.trim().parse::<f64>().ok())
        }
        .filter(|d| d.is_finite() && *d > 0.0);

        let text = clean_xml_caption_inner(body);
        if !text.is_empty() {
            cues.push((start_sec, dur_sec, text));
        }
    }
    cues
}

/// Converts YouTube XML captions (`<transcript>`/`srv1` or `<timedtext>`/`srv3`) into WebVTT.
pub fn convert_youtube_xml_to_vtt(xml: &str) -> Option<String> {
    let trimmed = xml.trim_start_matches('\u{FEFF}').trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower_head: String = trimmed
        .chars()
        .take(512)
        .collect::<String>()
        .to_ascii_lowercase();
    let raw_cues = if lower_head.contains("<transcript") {
        collect_xml_tag_cues(trimmed, "text", "</text>", false)
    } else if lower_head.contains("<timedtext") {
        collect_xml_tag_cues(trimmed, "p", "</p>", true)
    } else {
        return None;
    };

    if raw_cues.is_empty() {
        return None;
    }

    let mut out = String::from("WEBVTT\n\n");
    for idx in 0..raw_cues.len() {
        let (start_sec, dur_opt, ref text) = raw_cues[idx];
        let fallback_dur = raw_cues
            .get(idx + 1)
            .map(|(next_s, _, _)| (next_s - start_sec).clamp(0.5, 5.0))
            .unwrap_or(3.0);
        let end_sec = start_sec + dur_opt.unwrap_or(fallback_dur).max(0.1);
        out.push_str(&format!(
            "{} --> {}\n{}\n\n",
            format_vtt_timestamp(start_sec),
            format_vtt_timestamp(end_sec),
            text
        ));
    }
    Some(out)
}

fn looks_like_html_error_page(text: &str) -> bool {
    let head: String = text
        .trim_start_matches('\u{FEFF}')
        .trim_start()
        .chars()
        .take(512)
        .collect::<String>()
        .to_ascii_lowercase();
    head.starts_with("<!doctype html")
        || head.starts_with("<html")
        || (head.contains("<head") && head.contains("<body"))
        || (head.contains("<title>") && (head.contains("403") || head.contains("cloudflare")))
}

fn detect_subtitle_extension(url: &str, text: &str) -> &'static str {
    let trimmed = text.trim_start_matches('\u{FEFF}').trim_start();
    if trimmed.starts_with("WEBVTT") {
        return "vtt";
    }
    if trimmed.contains("[Script Info]") || trimmed.contains("[V4+ Styles]") {
        return "ass";
    }
    if let Ok(parsed) = url::Url::parse(url) {
        let path_lower = parsed.path().to_ascii_lowercase();
        for (suffix, ext) in [
            (".vtt", "vtt"),
            (".srt", "srt"),
            (".ass", "ass"),
            (".ssa", "ssa"),
            (".lrc", "lrc"),
        ] {
            if path_lower.ends_with(suffix) {
                return ext;
            }
        }
    }
    "srt"
}

async fn prune_subtitle_cache_dir(cache_dir: &Path, max_files: usize) {
    let Ok(mut entries) = tokio::fs::read_dir(cache_dir).await else {
        return;
    };
    let mut files: Vec<(PathBuf, SystemTime)> = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if let Ok(meta) = entry.metadata().await {
            if meta.is_file() {
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                files.push((path, mtime));
            }
        }
    }
    if files.len() <= max_files {
        return;
    }
    files.sort_by_key(|(_, mtime)| *mtime);
    let to_remove = files.len() - max_files;
    for (path, _) in files.into_iter().take(to_remove) {
        let _ = tokio::fs::remove_file(path).await;
    }
}

async fn write_cached_subtitle_file(
    cache_dir: &Path,
    hash_key: &str,
    ext: &str,
    content: &str,
) -> Result<String, String> {
    tokio::fs::create_dir_all(cache_dir)
        .await
        .map_err(|e| format!("failed to create subtitle cache dir: {e}"))?;
    let dest = cache_dir.join(format!("{hash_key}.{ext}"));
    write_snapshot_bytes_async(dest.clone(), content.as_bytes().to_vec())
        .await
        .map_err(|e| format!("failed to write cached subtitle: {e}"))?;
    prune_subtitle_cache_dir(cache_dir, SUBTITLE_CACHE_MAX_FILES).await;
    Ok(dest.to_string_lossy().to_string())
}

/// Downloads/reads a subtitle URL or local path with clean headers + `Accept-Encoding: identity`,
/// validates non-empty non-HTML text, transcodes UTF-16/CP1252 to UTF-8 and YouTube XML to WebVTT,
/// and caches it under `<appData>/subtitle-cache/` (pruned to 100 files).
pub async fn download_and_prepare_subtitle(
    state: &AppState,
    url_or_path: &str,
) -> Result<String, String> {
    let trimmed = url_or_path.trim();
    if trimmed.is_empty() {
        return Err("subtitle URL must not be empty".to_string());
    }

    let hash_key = fnv1a_128_hex(trimmed);
    for ext in ["vtt", "srt", "ass", "ssa", "lrc"] {
        let candidate = state.subtitle_cache_dir.join(format!("{hash_key}.{ext}"));
        if let Ok(meta) = tokio::fs::metadata(&candidate).await {
            if meta.is_file() && meta.len() > 0 {
                return Ok(candidate.to_string_lossy().to_string());
            }
        }
    }

    let parsed_url = url::Url::parse(trimmed).ok();
    let is_http = parsed_url.as_ref().is_some_and(|u| {
        u.scheme().eq_ignore_ascii_case("http") || u.scheme().eq_ignore_ascii_case("https")
    });

    if !is_http {
        let local_path = parse_local_subtitle_path(trimmed)?;
        let bytes = read_local_subtitle_capped(&local_path).await?;
        if bytes.is_empty() {
            return Err("subtitle file is empty".to_string());
        }
        let decoded = decode_subtitle_bytes_to_utf8(&bytes);
        if decoded.trim().is_empty() || looks_like_html_error_page(&decoded) {
            return Err("invalid or HTML subtitle payload".to_string());
        }
        if let Some(vtt) = convert_youtube_xml_to_vtt(&decoded) {
            return write_cached_subtitle_file(&state.subtitle_cache_dir, &hash_key, "vtt", &vtt)
                .await;
        }
        let needs_transcode = std::str::from_utf8(&bytes).is_err()
            || bytes.starts_with(&[0xFF, 0xFE])
            || bytes.starts_with(&[0xFE, 0xFF]);
        if needs_transcode {
            let ext = detect_subtitle_extension(trimmed, &decoded);
            return write_cached_subtitle_file(&state.subtitle_cache_dir, &hash_key, ext, &decoded)
                .await;
        }
        return Ok(local_path.to_string_lossy().to_string());
    }

    let resp = state
        .http_client
        .get(trimmed)
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .header(
            reqwest::header::ACCEPT,
            "text/vtt, text/plain, application/x-subrip, text/xml, */*;q=0.8",
        )
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .map_err(|e| format!("subtitle download failed: {e}"))?;

    let status = resp.status();
    if !status.is_success() {
        return Err(format!("subtitle HTTP error {status}"));
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("failed reading subtitle body: {e}"))?;
    if bytes.is_empty() {
        return Err("downloaded subtitle is empty".to_string());
    }
    if bytes.len() > 20 * 1024 * 1024 {
        return Err("subtitle exceeds maximum allowed size".to_string());
    }

    let decoded = decode_subtitle_bytes_to_utf8(&bytes);
    if decoded.trim().is_empty() {
        return Err("downloaded subtitle decoded to empty text".to_string());
    }
    if looks_like_html_error_page(&decoded) {
        return Err("subtitle endpoint returned HTML error page instead of subtitles".to_string());
    }

    if let Some(vtt) = convert_youtube_xml_to_vtt(&decoded) {
        write_cached_subtitle_file(&state.subtitle_cache_dir, &hash_key, "vtt", &vtt).await
    } else {
        let ext = detect_subtitle_extension(trimmed, &decoded);
        write_cached_subtitle_file(&state.subtitle_cache_dir, &hash_key, ext, &decoded).await
    }
}

fn stable_available_subtitle_id(source: SubtitleSource, lang: &str, url: &str) -> String {
    let src_tag = match source {
        SubtitleSource::Embedded => "emb",
        SubtitleSource::Stremio => "stremio",
        SubtitleSource::Opensubtitles => "os",
        SubtitleSource::Ytdlp => "yt",
        SubtitleSource::Local => "local",
        SubtitleSource::External => "ext",
    };
    let digest = fnv1a_128_hex(url.trim());
    format!("{src_tag}:{lang}:{}", &digest[..12])
}

fn normalized_sub_lang_or_und(raw: &str) -> String {
    let norm = normalize_sub_lang_code(raw);
    if norm.is_empty() || norm == "off" || norm == "system" {
        "und".to_string()
    } else {
        norm
    }
}

fn build_available_subtitles_from_inputs(
    inputs: &[SubtitleInput],
) -> (Vec<AvailableSubtitleDto>, Option<String>) {
    let mut seen_urls = HashSet::new();
    let mut out = Vec::new();
    let mut explicit_default_id = None;

    for sub in inputs {
        let url = sub.url.trim();
        if url.is_empty() || !seen_urls.insert(url.to_string()) {
            continue;
        }
        let lang = normalized_sub_lang_or_und(&sub.lang);
        let source = sub.source.unwrap_or(SubtitleSource::External);
        let label_lower = sub.label.to_ascii_lowercase();
        let is_auto = label_lower.contains("(auto)")
            || label_lower.contains("auto-generated")
            || url.contains("kind=asr");
        let id = stable_available_subtitle_id(source, &lang, url);
        if explicit_default_id.is_none() && sub.is_default == Some(true) {
            explicit_default_id = Some(id.clone());
        }
        out.push(AvailableSubtitleDto {
            id,
            url: url.to_string(),
            lang,
            label: sub.label.clone(),
            source,
            is_auto,
            addon_name: None,
            encoding: None,
            loaded_track_id: None,
        });
    }

    (out, explicit_default_id)
}

fn candidate_to_available_dto(cand: &SubtitleCandidate) -> Option<AvailableSubtitleDto> {
    let url = cand.url.as_deref()?.trim();
    if url.is_empty() {
        return None;
    }
    let lang = normalized_sub_lang_or_und(&cand.lang);
    let source = match cand.source {
        SubtitleSourceKind::StremioOpenSubtitles => SubtitleSource::Stremio,
        SubtitleSourceKind::OpenSubtitlesRest => SubtitleSource::Opensubtitles,
        SubtitleSourceKind::External => SubtitleSource::External,
    };
    let label_lower = cand.label.to_ascii_lowercase();
    let is_auto = label_lower.contains("(auto)") || label_lower.contains("auto-generated");
    Some(AvailableSubtitleDto {
        id: stable_available_subtitle_id(source, &lang, url),
        url: url.to_string(),
        lang,
        label: cand.label.clone(),
        source,
        is_auto,
        addon_name: cand.addon_name.clone(),
        encoding: cand.encoding.clone(),
        loaded_track_id: None,
    })
}

fn sub_lang_match_score(cand_lang: &str, effective_lang: &str) -> Option<i32> {
    let eff = normalize_sub_lang_code(effective_lang);
    if eff.is_empty() || eff == "off" || eff == "system" {
        return None;
    }
    let cand = normalize_sub_lang_code(cand_lang);
    if cand.is_empty() || cand == "und" || cand == "off" || cand == "system" {
        return None;
    }
    if cand == eff {
        return Some(1000);
    }
    let c_base = cand.split('-').next().unwrap_or(&cand);
    let e_base = eff.split('-').next().unwrap_or(&eff);
    if !c_base.is_empty() && c_base == e_base {
        return Some(600);
    }
    None
}

fn select_best_available_subtitle<'a>(
    available: &'a [AvailableSubtitleDto],
    effective_lang: &str,
) -> Option<&'a AvailableSubtitleDto> {
    available
        .iter()
        .filter_map(|item| {
            let lang_score = sub_lang_match_score(&item.lang, effective_lang)?;
            let manual_bonus = if item.is_auto { 0 } else { 200 };
            let vtt_bonus = if item.url.contains("fmt=vtt") || item.url.ends_with(".vtt") {
                20
            } else {
                0
            };
            let hi_penalty = {
                let l = item.label.to_ascii_lowercase();
                if l.contains("[hi]") || l.contains("sdh") || l.contains("hearing impaired") {
                    -10
                } else {
                    0
                }
            };
            Some((lang_score + manual_bonus + vtt_bonus + hi_penalty, item))
        })
        .max_by_key(|(score, _)| *score)
        .map(|(_, item)| item)
}

fn merge_audio_track_headers(
    base_headers: &BTreeMap<String, String>,
    track_headers: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    if track_headers.is_empty() {
        return base_headers.clone();
    }
    let mut merged = base_headers.clone();
    for (k, v) in track_headers {
        merged.retain(|existing_k, _| !existing_k.eq_ignore_ascii_case(k));
        merged.insert(k.clone(), v.clone());
    }
    merged
}

async fn maybe_enrich_active_queue_item_metadata(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    orig_input_url: &str,
    resolved_origin_url: &str,
    resolved_title: Option<&str>,
    resolved_thumbnail: Option<&str>,
    resolved_duration_sec: Option<f64>,
) {
    let clean_title = resolved_title
        .map(str::trim)
        .filter(|t| !title_needs_enrichment(Some(t)))
        .map(str::to_string);
    let clean_thumb = resolved_thumbnail
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(crate::queue::normalize_youtube_thumbnail_url);
    let valid_duration = resolved_duration_sec.filter(|d| d.is_finite() && *d > 0.0);
    if clean_title.is_none() && clean_thumb.is_none() && valid_duration.is_none() {
        return;
    }
    let (active_id, auto_advance) = match state.overlay.read() {
        Ok(ov) => (ov.active_queue_item_id.clone(), ov.queue_auto_advance),
        Err(_) => return,
    };
    let Some(active_id) = active_id else {
        return;
    };
    let orig_canon = canonicalize_resume_url(orig_input_url);
    let resolved_canon = canonicalize_resume_url(resolved_origin_url);
    let updated_items = {
        let _write_guard = state.profile_store_write_lock.lock().await;
        let mut store = state.profile_store.lock().await;
        let Some(existing) = store.get_queue_item(&active_id) else {
            return;
        };
        let item_canon = canonicalize_resume_url(&existing.payload.url);
        let url_matches = existing.payload.url == orig_input_url
            || (!orig_canon.is_empty() && item_canon == orig_canon)
            || (!resolved_canon.is_empty() && item_canon == resolved_canon);
        if !url_matches {
            return;
        }
        let thumb_to_apply = if existing.thumbnail_url.is_none()
            || crate::queue::is_metahub_fallback_thumbnail(existing.thumbnail_url.as_deref())
        {
            clean_thumb
        } else {
            None
        };
        let duration_to_apply = if existing.duration_sec.is_none() {
            valid_duration
        } else {
            None
        };
        if store.update_queue_item_metadata(
            &active_id,
            clean_title,
            thumb_to_apply,
            duration_to_apply,
            false,
        ) {
            Some(store.queue().to_vec())
        } else {
            None
        }
    };
    if let Some(items) = updated_items {
        if let Err(err) = state.persist_profile_store_async().await {
            warn!(error = %err, "failed to persist enriched queue item metadata");
        }
        crate::queue::emit_queue_changed(
            app,
            state,
            &crate::queue::QueueStateDto {
                items,
                active_item_id: Some(active_id),
                auto_advance,
            },
        );
    }
}

fn find_matching_sub_track_id(
    tracks: &[TrackInfo],
    label: &str,
    url: &str,
    is_secondary: bool,
) -> Option<u64> {
    if is_secondary {
        return tracks
            .iter()
            .rev()
            .find(|t| {
                t.track_type == TrackType::Sub && !t.selected && t.title.as_deref() == Some(label)
            })
            .map(|t| t.id);
    }
    tracks
        .iter()
        .filter(|t| t.track_type == TrackType::Sub)
        .find(|t| t.selected && t.title.as_deref() == Some(label))
        .or_else(|| {
            tracks
                .iter()
                .rev()
                .find(|t| t.track_type == TrackType::Sub && t.title.as_deref() == Some(label))
        })
        .or_else(|| {
            tracks.iter().rev().find(|t| {
                t.track_type == TrackType::Sub
                    && t.selected
                    && (t.external == Some(true) || !url.is_empty())
            })
        })
        .map(|t| t.id)
}

fn sync_available_subtitles_with_tracks(
    state: &AppState,
    tracks: &[TrackInfo],
) -> Option<Vec<AvailableSubtitleDto>> {
    let sub_tracks: Vec<&TrackInfo> = tracks
        .iter()
        .filter(|t| t.track_type == TrackType::Sub)
        .collect();
    let Ok(mut ov) = state.overlay.write() else {
        return None;
    };
    let mut changed = false;
    for avail in &mut ov.available_subtitles {
        if let Some(tid) = avail.loaded_track_id {
            if !sub_tracks.iter().any(|t| t.id == tid) {
                avail.loaded_track_id = None;
                changed = true;
            }
        }
        if avail.loaded_track_id.is_none() {
            if let Some(matched) = sub_tracks.iter().find(|t| {
                t.external == Some(true) && t.title.as_deref() == Some(avail.label.as_str())
            }) {
                avail.loaded_track_id = Some(matched.id);
                changed = true;
            }
        }
    }
    changed.then(|| ov.available_subtitles.clone())
}

fn build_available_audio_tracks(
    raw: &[YtDlpAudioTrack],
    initial_audio_url: Option<&str>,
) -> Vec<AvailableAudioTrackDto> {
    if raw.len() < 2 {
        return Vec::new();
    }
    let initial_trimmed = initial_audio_url.map(str::trim).filter(|s| !s.is_empty());
    let matched_idx = initial_trimmed
        .and_then(|url| raw.iter().position(|t| t.url.trim() == url))
        .unwrap_or(0);
    raw.iter()
        .enumerate()
        .map(|(idx, track)| AvailableAudioTrackDto {
            id: track.id.clone(),
            url: track.url.clone(),
            lang: track.lang.clone(),
            label: track.label.clone(),
            is_default: track.is_default,
            is_original: track.is_original,
            is_auto_dubbed: track.is_auto_dubbed,
            codec: track.codec.clone(),
            bitrate_bps: track.bitrate_bps,
            selected: idx == matched_idx,
            loaded_track_id: None,
        })
        .collect()
}

fn sync_available_audio_tracks_with_tracks(
    state: &AppState,
    tracks: &[TrackInfo],
) -> Option<Vec<AvailableAudioTrackDto>> {
    let audio_tracks: Vec<&TrackInfo> = tracks
        .iter()
        .filter(|t| t.track_type == TrackType::Audio)
        .collect();
    let Ok(mut ov) = state.overlay.write() else {
        return None;
    };
    if ov.available_audio_tracks.is_empty() || audio_tracks.is_empty() {
        return None;
    }

    let mut changed = false;
    for avail in &mut ov.available_audio_tracks {
        if let Some(tid) = avail.loaded_track_id {
            if !audio_tracks.iter().any(|t| t.id == tid) {
                avail.loaded_track_id = None;
                changed = true;
            }
        }
    }

    let mut claimed_ids: HashSet<u64> = ov
        .available_audio_tracks
        .iter()
        .filter_map(|a| a.loaded_track_id)
        .collect();

    for avail in &mut ov.available_audio_tracks {
        if avail.loaded_track_id.is_none() {
            if let Some(matched) = audio_tracks.iter().find(|t| {
                !claimed_ids.contains(&t.id)
                    && t.external == Some(true)
                    && t.title.as_deref() == Some(avail.label.as_str())
            }) {
                avail.loaded_track_id = Some(matched.id);
                claimed_ids.insert(matched.id);
                changed = true;
            }
        }
    }

    let current_sel_tid = audio_tracks.iter().find(|t| t.selected).map(|t| t.id);
    if let Some(sel_tid) = current_sel_tid {
        if !claimed_ids.contains(&sel_tid) {
            if let Some(initial) = ov
                .available_audio_tracks
                .iter_mut()
                .find(|a| a.selected && a.loaded_track_id.is_none())
            {
                initial.loaded_track_id = Some(sel_tid);
                claimed_ids.insert(sel_tid);
                changed = true;
            }
        }
    }

    if current_sel_tid.is_some_and(|tid| claimed_ids.contains(&tid)) {
        for avail in &mut ov.available_audio_tracks {
            let next_sel = avail.loaded_track_id == current_sel_tid;
            if avail.selected != next_sel {
                avail.selected = next_sel;
                changed = true;
            }
        }
    }

    changed.then(|| ov.available_audio_tracks.clone())
}

fn normalize_explicit_media_type(raw: Option<&str>) -> Option<&'static str> {
    match raw.map(str::trim) {
        Some(mt) if mt.eq_ignore_ascii_case("movie") => Some("movie"),
        Some(mt) if mt.eq_ignore_ascii_case("series") => Some("series"),
        _ => None,
    }
}

pub(crate) fn build_initial_track_session(
    enrich_seq: u64,
    payload: &OpenMediaPayload,
    preserved_ctx: Option<&StremioSeriesContextDto>,
    is_stremio_local: bool,
    local_hash: Option<&str>,
    local_file_idx: Option<u32>,
    url_hints: Option<&media_intel::StreamUrlHints>,
) -> ActiveTrackSession {
    let source_is_stremio = payload
        .source_origin
        .as_deref()
        .is_some_and(|s| s.to_ascii_lowercase().starts_with("stremio"));

    let title_id = payload
        .imdb_id
        .as_deref()
        .and_then(normalize_stremio_title_id)
        .or_else(|| {
            preserved_ctx
                .map(|c| c.imdb_id.as_str())
                .and_then(normalize_stremio_title_id)
        })
        .or_else(|| {
            url_hints
                .and_then(|h| h.series_id.as_deref())
                .and_then(normalize_stremio_title_id)
        })
        .or_else(|| extract_stremio_title_id(&payload.url))
        .or_else(|| {
            if source_is_stremio || is_stremio_local {
                payload.title.as_deref().and_then(extract_stremio_title_id)
            } else {
                None
            }
        });

    let explicit_media_type = normalize_explicit_media_type(payload.media_type.as_deref());
    let media_type_hint =
        explicit_media_type.or_else(|| preserved_ctx.map(|c| c.media_type.as_str()));
    let mut season = if media_type_hint == Some("movie") {
        None
    } else {
        payload
            .season
            .or_else(|| preserved_ctx.and_then(|c| c.active_season))
    };
    let mut episode = if media_type_hint == Some("movie") {
        None
    } else {
        payload
            .episode
            .or_else(|| preserved_ctx.and_then(|c| c.active_episode))
    };
    if title_id.is_some()
        && season.is_none()
        && episode.is_none()
        && media_type_hint != Some("movie")
        && (source_is_stremio || is_stremio_local)
    {
        if let Some(ref title) = payload.title {
            if title.bytes().any(|b| b.is_ascii_digit()) {
                let rel = parse_release_info(title);
                season = rel.season;
                episode = rel.episode;
            }
        }
    }
    if media_type_hint == Some("movie") {
        season = None;
        episode = None;
    }

    let is_series_hint = media_type_hint == Some("series")
        || matches!((season, episode), (Some(s), Some(e)) if !(s == 0 && e == 0))
        || season.is_some()
        || episode.is_some();
    let is_stremio_tracked =
        source_is_stremio || is_stremio_local || title_id.is_some() || preserved_ctx.is_some();

    let title_scope_key = compute_stremio_title_scope_key(title_id.as_deref(), None);
    let fallback_title_scope_key = compute_stremio_title_scope_key(None, local_hash);
    let item_scope_key = compute_stremio_item_scope_key(
        title_id.as_deref(),
        season,
        episode,
        is_series_hint,
        None,
        None,
    );
    let fallback_item_scope_key =
        compute_stremio_item_scope_key(None, None, None, false, local_hash, local_file_idx);

    ActiveTrackSession {
        enrich_seq,
        is_stremio_tracked,
        title_scope_key,
        fallback_title_scope_key,
        item_scope_key,
        fallback_item_scope_key,
        ..ActiveTrackSession::default()
    }
}

fn raw_title_id_from_scope_key(scope_key: &str) -> &str {
    scope_key.strip_prefix("imdb:").unwrap_or(scope_key)
}

async fn resolve_effective_track_prefs_for_session(
    state: &Arc<AppState>,
    session: &ActiveTrackSession,
) -> EffectiveMediaTrackPreferences {
    if !session.is_stremio_tracked && !session.has_title_scope() {
        return EffectiveMediaTrackPreferences::default();
    }
    let store = state.profile_store.lock().await;
    let mut eff = store.resolve_media_track_prefs(
        session.title_scope_key.as_deref(),
        session.fallback_title_scope_key.as_deref(),
        session.item_scope_key.as_deref(),
        session.fallback_item_scope_key.as_deref(),
    );
    // Respect explicit ContextProfile preferred languages as a secondary fallback when no
    // per-title track preference has been saved yet.
    if eff.audio.is_none() || eff.subtitle.is_none() {
        if let Some(ref title_key) = session.title_scope_key {
            let raw_id = raw_title_id_from_scope_key(title_key);
            if let Some(prof) = store.get_profile(ContextProfileKeyType::Imdb, raw_id) {
                if eff.audio.is_none() {
                    eff.audio = prof
                        .preferred_audio_lang
                        .as_deref()
                        .and_then(AudioTrackPreference::from_lang);
                }
                if eff.subtitle.is_none() {
                    eff.subtitle = prof
                        .preferred_sub_lang
                        .as_deref()
                        .and_then(SubtitleTrackPreference::from_lang);
                }
            }
        }
    }
    eff
}

async fn apply_delays_to_engine(
    state: &Arc<AppState>,
    target_sub_delay: f64,
    target_audio_delay: f64,
) -> bool {
    let cur = state.engine.state().await.modifiers;
    let need_sub = (cur.sub_delay_ms - target_sub_delay).abs() > 1e-6;
    let need_audio = (cur.audio.delay_ms - target_audio_delay).abs() > 1e-6;
    if !need_sub && !need_audio {
        return false;
    }
    let patch = PartialVideoModifiers {
        sub_delay_ms: need_sub.then_some(target_sub_delay),
        audio: need_audio.then_some(PartialAudioSettings {
            delay_ms: Some(target_audio_delay),
            ..Default::default()
        }),
        ..Default::default()
    };
    match state.engine.apply_modifiers(patch).await {
        Ok(updated) => {
            if let Ok(mut ov) = state.overlay.write() {
                ov.modifiers = updated;
            }
            true
        }
        Err(err) => {
            debug!(error = %err, "failed to apply item/global delay sync");
            false
        }
    }
}

async fn sync_item_delays_for_open(
    state: &Arc<AppState>,
    session: &ActiveTrackSession,
    profile_patch: Option<&PartialVideoModifiers>,
) {
    let (global_sub, global_audio) = state
        .overlay
        .read()
        .map(|ov| (ov.global_sub_delay_ms, ov.global_audio_delay_ms))
        .unwrap_or((0.0, 0.0));

    let (target_sub, target_audio, mark_restored) = if session.is_stremio_tracked {
        let effective = resolve_effective_track_prefs_for_session(state, session).await;
        let sub = effective
            .sub_delay_ms
            .or_else(|| profile_patch.and_then(|p| p.sub_delay_ms))
            .unwrap_or(0.0);
        let audio = effective
            .audio_delay_ms
            .or_else(|| profile_patch.and_then(|p| p.audio.as_ref().and_then(|a| a.delay_ms)))
            .unwrap_or(0.0);
        (sub, audio, session.item_scope_key.is_some())
    } else {
        let sub = profile_patch
            .and_then(|p| p.sub_delay_ms)
            .unwrap_or(global_sub);
        let audio = profile_patch
            .and_then(|p| p.audio.as_ref().and_then(|a| a.delay_ms))
            .unwrap_or(global_audio);
        (sub, audio, true)
    };

    let _ = apply_delays_to_engine(state, target_sub, target_audio).await;
    if mark_restored {
        if let Ok(mut ov) = state.overlay.write() {
            if ov.track_session.enrich_seq == session.enrich_seq {
                ov.track_session.delays_restored = true;
            }
        }
    }
}

async fn reset_track_session_and_restore_global_delays(state: &Arc<AppState>) {
    let (was_stremio, global_sub, global_audio) = state
        .overlay
        .write()
        .map(|mut ov| {
            let was = ov.track_session.is_stremio_tracked;
            ov.track_session = ActiveTrackSession::default();
            (was, ov.global_sub_delay_ms, ov.global_audio_delay_ms)
        })
        .unwrap_or((false, 0.0, 0.0));
    if was_stremio {
        let _ = apply_delays_to_engine(state, global_sub, global_audio).await;
    }
}

fn select_best_available_subtitle_for_pref<'a>(
    available: &'a [AvailableSubtitleDto],
    pref: &SubtitleTrackPreference,
) -> Option<&'a AvailableSubtitleDto> {
    available
        .iter()
        .filter_map(|item| {
            let desc = ExternalSubtitleDescriptor {
                lang: item.lang.as_str(),
                label: item.label.as_str(),
                source: item.source,
                addon_name: item.addon_name.as_deref(),
                is_auto: item.is_auto,
                moviehash_match: false,
                hearing_impaired: media_intel::is_hearing_impaired_subtitle(Some(
                    item.label.as_str(),
                )),
            };
            let score = score_external_subtitle_for_pref(&desc, pref)?;
            let vtt_bonus = if item.url.contains("fmt=vtt") || item.url.ends_with(".vtt") {
                10
            } else {
                0
            };
            Some((score + vtt_bonus, item))
        })
        .max_by_key(|(score, _)| *score)
        .map(|(_, item)| item)
}

fn select_best_candidate_for_pref<'a>(
    candidates: &'a [SubtitleCandidate],
    pref: &SubtitleTrackPreference,
) -> Option<&'a SubtitleCandidate> {
    candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, cand)| {
            cand.url.as_deref().filter(|u| !u.trim().is_empty())?;
            let desc = ExternalSubtitleDescriptor::from_candidate(cand);
            let score = score_external_subtitle_for_pref(&desc, pref)?;
            // Preserve `rank_subtitles` order as tie-breaker (`Reverse(idx)`).
            Some((score, std::cmp::Reverse(idx), cand))
        })
        .max_by_key(|(score, rev_idx, _)| (*score, *rev_idx))
        .map(|(_, _, cand)| cand)
}

async fn try_restore_exact_external_subtitle(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    expected_enrich_seq: u64,
    ext_ref: &ExternalSubtitleRef,
) -> bool {
    if state.current_stremio_enrich_seq() != expected_enrich_seq {
        return false;
    }
    let existing_avail_id = state.overlay.read().ok().and_then(|ov| {
        ov.available_subtitles
            .iter()
            .find(|s| s.url.trim() == ext_ref.url.trim())
            .map(|s| s.id.clone())
    });
    let res = if let Some(avail_id) = existing_avail_id {
        load_available_subtitle_for_seq(app, state, &avail_id, Some(expected_enrich_seq), false)
            .await
            .map(|_| ())
    } else {
        add_subtitle_prepared_for_seq(
            app,
            state,
            ext_ref.to_subtitle_input(),
            Some(expected_enrich_seq),
            false,
        )
        .await
    };
    match res {
        Ok(()) => {
            if let Ok(mut ov) = state.overlay.write() {
                if ov.track_session.enrich_seq == expected_enrich_seq {
                    ov.track_session.sub_restored = true;
                }
            }
            true
        }
        Err(err) => {
            debug!(url = %ext_ref.url, error = %err, "failed to restore saved item external subtitle; falling back");
            false
        }
    }
}

async fn restore_tracks_from_current_list(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    expected_enrich_seq: u64,
    tracks: &[TrackInfo],
) {
    if state.current_stremio_enrich_seq() != expected_enrich_seq {
        return;
    }
    let session = match state.overlay.read() {
        Ok(ov) => ov.track_session.clone(),
        Err(_) => return,
    };
    if session.enrich_seq != expected_enrich_seq
        || !session.is_stremio_tracked
        || !session.has_title_scope()
    {
        return;
    }
    let need_audio = !session.user_overrode_audio && !session.audio_restored;
    let need_sub = !session.user_overrode_sub;
    let need_secondary_sub =
        !session.user_overrode_secondary_sub && !session.secondary_sub_restored;
    if !need_audio && !need_sub && !need_secondary_sub {
        return;
    }

    let effective = resolve_effective_track_prefs_for_session(state, &session).await;
    if state.current_stremio_enrich_seq() != expected_enrich_seq {
        return;
    }

    let mut changed = false;

    // 1. Audio track restoration (only marks `audio_restored` once a match succeeds so late
    //    `TracksChanged` delivering real container tracks after mock/initial tracks still matches).
    if need_audio {
        if let Some(ref audio_pref) = effective.audio {
            if let Some(matched_id) = match_audio_track(tracks, audio_pref) {
                let can_apply = state
                    .overlay
                    .write()
                    .map(|mut ov| {
                        if ov.track_session.enrich_seq == expected_enrich_seq
                            && !ov.track_session.user_overrode_audio
                            && !ov.track_session.audio_restored
                        {
                            ov.track_session.audio_restored = true;
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if can_apply {
                    let already_selected = tracks.iter().any(|t| {
                        t.track_type == TrackType::Audio && t.id == matched_id && t.selected
                    });
                    if !already_selected {
                        if let Err(err) = state
                            .engine
                            .select_track(TrackType::Audio, Some(matched_id))
                            .await
                        {
                            debug!(track_id = matched_id, error = %err, "failed to restore saved audio track");
                            if let Ok(mut ov) = state.overlay.write() {
                                if ov.track_session.enrich_seq == expected_enrich_seq
                                    && !ov.track_session.user_overrode_audio
                                {
                                    ov.track_session.audio_restored = false;
                                }
                            }
                        } else {
                            changed = true;
                        }
                    }
                }
            }
        }
    }

    // 2. Subtitle track restoration (Disabled or embedded/fallback).
    if need_sub {
        if let Some(ref sub_pref) = effective.subtitle {
            match sub_pref.mode {
                SubtitlePreferenceMode::Disabled => {
                    let has_selected_sub = tracks
                        .iter()
                        .any(|t| t.track_type == TrackType::Sub && t.selected);
                    let need_initial_disable = !session.sub_restored;
                    if need_initial_disable || has_selected_sub {
                        let can_apply = state
                            .overlay
                            .write()
                            .map(|mut ov| {
                                if ov.track_session.enrich_seq == expected_enrich_seq
                                    && !ov.track_session.user_overrode_sub
                                {
                                    ov.track_session.sub_restored = true;
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if can_apply {
                            if let Err(err) = state.engine.select_track(TrackType::Sub, None).await
                            {
                                debug!(error = %err, "failed to restore disabled subtitle preference");
                                if let Ok(mut ov) = state.overlay.write() {
                                    if ov.track_session.enrich_seq == expected_enrich_seq
                                        && !ov.track_session.user_overrode_sub
                                    {
                                        ov.track_session.sub_restored = false;
                                    }
                                }
                            } else {
                                changed = true;
                            }
                        }
                    }
                }
                SubtitlePreferenceMode::Track if !session.sub_restored => {
                    let allow_embedded_now =
                        sub_pref.is_external != Some(true) || session.external_subs_exhausted;
                    let mut matched_embedded = false;
                    if allow_embedded_now {
                        if let Some(matched_id) = match_embedded_subtitle_track(tracks, sub_pref) {
                            let can_apply = state
                                .overlay
                                .write()
                                .map(|mut ov| {
                                    if ov.track_session.enrich_seq == expected_enrich_seq
                                        && !ov.track_session.user_overrode_sub
                                        && !ov.track_session.sub_restored
                                    {
                                        ov.track_session.sub_restored = true;
                                        true
                                    } else {
                                        false
                                    }
                                })
                                .unwrap_or(false);
                            if can_apply {
                                matched_embedded = true;
                                let already_selected = tracks.iter().any(|t| {
                                    t.track_type == TrackType::Sub
                                        && t.id == matched_id
                                        && t.selected
                                });
                                if !already_selected {
                                    if let Err(err) = state
                                        .engine
                                        .select_track(TrackType::Sub, Some(matched_id))
                                        .await
                                    {
                                        debug!(track_id = matched_id, error = %err, "failed to restore embedded subtitle track");
                                        if let Ok(mut ov) = state.overlay.write() {
                                            if ov.track_session.enrich_seq == expected_enrich_seq
                                                && !ov.track_session.user_overrode_sub
                                            {
                                                ov.track_session.sub_restored = false;
                                            }
                                        }
                                    } else {
                                        changed = true;
                                    }
                                }
                            }
                        }
                    }

                    // If user preferred embedded, no embedded match exists in the loaded tracks,
                    // and external subtitles finished arriving before `TracksChanged`, fall back
                    // cleanly to the best matching external subtitle from `ov.available_subtitles`.
                    if !matched_embedded
                        && sub_pref.is_external == Some(false)
                        && session.external_subs_ready
                        && tracks
                            .iter()
                            .any(|t| matches!(t.track_type, TrackType::Video | TrackType::Audio))
                    {
                        let fallback_sub_id = state.overlay.read().ok().and_then(|ov| {
                            if ov.track_session.enrich_seq != expected_enrich_seq
                                || ov.track_session.user_overrode_sub
                                || ov.track_session.sub_restored
                            {
                                return None;
                            }
                            select_best_available_subtitle_for_pref(
                                &ov.available_subtitles,
                                sub_pref,
                            )
                            .map(|s| s.id.clone())
                        });
                        if let Some(sub_id) = fallback_sub_id {
                            if load_available_subtitle_for_seq(
                                app,
                                state,
                                &sub_id,
                                Some(expected_enrich_seq),
                                false,
                            )
                            .await
                            .is_ok()
                            {
                                if let Ok(mut ov) = state.overlay.write() {
                                    if ov.track_session.enrich_seq == expected_enrich_seq {
                                        ov.track_session.sub_restored = true;
                                    }
                                }
                                changed = true;
                            }
                        }
                    }
                }
                SubtitlePreferenceMode::Track => {}
            }
        }
    }

    // 3. Secondary subtitle track restoration (dual subtitles; never duplicates primary `sid`).
    let need_secondary_sub = state
        .overlay
        .read()
        .map(|ov| {
            ov.track_session.enrich_seq == expected_enrich_seq
                && !ov.track_session.user_overrode_secondary_sub
                && !ov.track_session.secondary_sub_restored
        })
        .unwrap_or(false);
    if need_secondary_sub {
        if let Some(ref sec_pref) = effective.secondary_subtitle {
            if sec_pref.mode == SubtitlePreferenceMode::Track {
                let allow_embedded_now =
                    sec_pref.is_external != Some(true) || session.external_subs_exhausted;
                if allow_embedded_now {
                    let current_tracks = state.engine.state().await.tracks;
                    let active_primary_id = current_tracks
                        .iter()
                        .find(|t| t.track_type == TrackType::Sub && t.selected)
                        .map(|t| t.id);
                    let candidates: Vec<TrackInfo> = current_tracks
                        .iter()
                        .filter(|t| {
                            t.track_type == TrackType::Sub && Some(t.id) != active_primary_id
                        })
                        .cloned()
                        .collect();
                    if let Some(matched_id) = match_embedded_subtitle_track(&candidates, sec_pref) {
                        let can_apply = state
                            .overlay
                            .write()
                            .map(|mut ov| {
                                if ov.track_session.enrich_seq == expected_enrich_seq
                                    && !ov.track_session.user_overrode_secondary_sub
                                    && !ov.track_session.secondary_sub_restored
                                {
                                    ov.track_session.secondary_sub_restored = true;
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if can_apply {
                            if let Err(err) = state
                                .engine
                                .select_secondary_subtitle(Some(matched_id))
                                .await
                            {
                                debug!(track_id = matched_id, error = %err, "failed to restore secondary subtitle track");
                                if let Ok(mut ov) = state.overlay.write() {
                                    if ov.track_session.enrich_seq == expected_enrich_seq
                                        && !ov.track_session.user_overrode_secondary_sub
                                    {
                                        ov.track_session.secondary_sub_restored = false;
                                    }
                                }
                            } else {
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
    }

    if changed {
        emit_state_and_rpc(app, state).await;
    }
}

async fn finalize_subtitle_restoration_without_external(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    expected_enrich_seq: u64,
) {
    if state.current_stremio_enrich_seq() != expected_enrich_seq {
        return;
    }
    if let Ok(mut ov) = state.overlay.write() {
        if ov.track_session.enrich_seq == expected_enrich_seq {
            ov.track_session.external_subs_ready = true;
            ov.track_session.external_subs_exhausted = true;
        }
    }
    let tracks = state.engine.state().await.tracks;
    if !tracks.is_empty() {
        restore_tracks_from_current_list(app, state, expected_enrich_seq, &tracks).await;
    }
}

async fn on_stremio_identity_resolved(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    expected_enrich_seq: u64,
    resolved_title_id: Option<&str>,
    season: Option<u32>,
    episode: Option<u32>,
    treat_as_movie: bool,
) {
    if state.current_stremio_enrich_seq() != expected_enrich_seq {
        return;
    }

    let is_series_hint = !treat_as_movie && (season.is_some() || episode.is_some());
    let new_title_key = compute_stremio_title_scope_key(resolved_title_id, None);
    let new_item_key = compute_stremio_item_scope_key(
        resolved_title_id,
        if treat_as_movie { None } else { season },
        if treat_as_movie { None } else { episode },
        is_series_hint,
        None,
        None,
    );

    let (
        session,
        pending_audio,
        pending_sub,
        pending_clear_sub,
        pending_sec_sub,
        pending_clear_sec_sub,
        pending_ext_sub,
        pending_clear_ext_sub,
        pending_sec_ext_sub,
        pending_clear_sec_ext_sub,
        pending_sub_delay,
        pending_audio_delay,
    ) = {
        let Ok(mut ov) = state.overlay.write() else {
            return;
        };
        if ov.track_session.enrich_seq != expected_enrich_seq {
            return;
        }

        let title_upgraded =
            new_title_key.is_some() && ov.track_session.title_scope_key != new_title_key;
        let item_upgraded =
            new_item_key.is_some() && ov.track_session.item_scope_key != new_item_key;

        if let Some(tk) = new_title_key {
            ov.track_session.title_scope_key = Some(tk);
            ov.track_session.is_stremio_tracked = true;
        }
        if let Some(ik) = new_item_key {
            ov.track_session.item_scope_key = Some(ik);
            ov.track_session.is_stremio_tracked = true;
        }
        if title_upgraded {
            if !ov.track_session.user_overrode_audio {
                ov.track_session.audio_restored = false;
            }
            if !ov.track_session.user_overrode_sub {
                ov.track_session.sub_restored = false;
            }
            if !ov.track_session.user_overrode_secondary_sub {
                ov.track_session.secondary_sub_restored = false;
            }
        }
        if item_upgraded
            && !ov.track_session.user_overrode_sub_delay
            && !ov.track_session.user_overrode_audio_delay
        {
            ov.track_session.delays_restored = false;
        }

        let has_canonical_title = ov.track_session.title_scope_key.is_some();
        let has_canonical_item = ov.track_session.item_scope_key.is_some();
        let pending_audio = if has_canonical_title {
            ov.track_session.pending_user_audio.take()
        } else {
            None
        };
        let pending_sub = if has_canonical_title {
            ov.track_session.pending_user_sub.take()
        } else {
            None
        };
        let pending_clear_sub = if has_canonical_title {
            std::mem::take(&mut ov.track_session.pending_clear_sub)
        } else {
            false
        };
        let pending_sec_sub = if has_canonical_title {
            ov.track_session.pending_user_secondary_sub.take()
        } else {
            None
        };
        let pending_clear_sec_sub = if has_canonical_title {
            std::mem::take(&mut ov.track_session.pending_clear_secondary_sub)
        } else {
            false
        };
        let pending_ext_sub = if has_canonical_item {
            ov.track_session.pending_user_external_sub.take()
        } else {
            None
        };
        let pending_clear_ext_sub = if has_canonical_item {
            std::mem::take(&mut ov.track_session.pending_clear_external_sub)
        } else {
            false
        };
        let pending_sec_ext_sub = if has_canonical_item {
            ov.track_session.pending_user_secondary_external_sub.take()
        } else {
            None
        };
        let pending_clear_sec_ext_sub = if has_canonical_item {
            std::mem::take(&mut ov.track_session.pending_clear_secondary_external_sub)
        } else {
            false
        };
        let pending_sub_delay = if has_canonical_item {
            ov.track_session.pending_user_sub_delay_ms.take()
        } else {
            None
        };
        let pending_audio_delay = if has_canonical_item {
            ov.track_session.pending_user_audio_delay_ms.take()
        } else {
            None
        };
        (
            ov.track_session.clone(),
            pending_audio,
            pending_sub,
            pending_clear_sub,
            pending_sec_sub,
            pending_clear_sec_sub,
            pending_ext_sub,
            pending_clear_ext_sub,
            pending_sec_ext_sub,
            pending_clear_sec_ext_sub,
            pending_sub_delay,
            pending_audio_delay,
        )
    };

    // Flush any manual choices made by the user while identity was still resolving.
    let has_pending_writes = pending_audio.is_some()
        || pending_sub.is_some()
        || pending_clear_sub
        || pending_sec_sub.is_some()
        || pending_clear_sec_sub
        || pending_ext_sub.is_some()
        || pending_clear_ext_sub
        || pending_sec_ext_sub.is_some()
        || pending_clear_sec_ext_sub
        || pending_sub_delay.is_some()
        || pending_audio_delay.is_some();
    if has_pending_writes {
        let mut store_changed = false;
        {
            let mut store = state.profile_store.lock().await;
            if let Some(ref title_key) = session.title_scope_key {
                if pending_audio.is_some()
                    || pending_sub.is_some()
                    || pending_clear_sub
                    || pending_sec_sub.is_some()
                    || pending_clear_sec_sub
                {
                    store_changed |= store.update_media_track_pref(title_key, |entry| {
                        if let Some(ref a) = pending_audio {
                            entry.audio = Some(a.clone());
                        }
                        if pending_clear_sub {
                            entry.subtitle = None;
                        } else if let Some(ref s) = pending_sub {
                            entry.subtitle = Some(s.clone());
                        }
                        if pending_clear_sec_sub {
                            entry.secondary_subtitle = None;
                        } else if let Some(ref s) = pending_sec_sub {
                            entry.secondary_subtitle = Some(s.clone());
                        }
                    });
                }
            }
            if let Some(ref item_key) = session.item_scope_key {
                if pending_ext_sub.is_some()
                    || pending_clear_ext_sub
                    || pending_sec_ext_sub.is_some()
                    || pending_clear_sec_ext_sub
                    || pending_sub_delay.is_some()
                    || pending_audio_delay.is_some()
                {
                    store_changed |= store.update_media_track_pref(item_key, |entry| {
                        if pending_clear_ext_sub {
                            entry.external_sub = None;
                        } else if let Some(ref ext) = pending_ext_sub {
                            entry.external_sub = Some(ext.clone());
                        }
                        if pending_clear_sec_ext_sub {
                            entry.secondary_external_sub = None;
                        } else if let Some(ref ext) = pending_sec_ext_sub {
                            entry.secondary_external_sub = Some(ext.clone());
                        }
                        if let Some(sub_d) = pending_sub_delay {
                            entry.sub_delay_ms = sub_d;
                        }
                        if let Some(aud_d) = pending_audio_delay {
                            entry.audio_delay_ms = aud_d;
                        }
                    });
                }
            }
        }
        if store_changed {
            if let Err(err) = state.persist_profile_store_async().await {
                warn!(error = %err, "failed to persist buffered Stremio track preferences");
            }
        }
    }

    if state.current_stremio_enrich_seq() != expected_enrich_seq || !session.has_title_scope() {
        return;
    }

    if let Some(imdb_id) = resolved_title_id.filter(|id| id.starts_with("tt")) {
        let _ = crate::context_profiles::re_resolve_after_imdb_enrichment(
            app,
            state,
            expected_enrich_seq,
            imdb_id,
        )
        .await;
    }

    let effective = resolve_effective_track_prefs_for_session(state, &session).await;
    if state.current_stremio_enrich_seq() != expected_enrich_seq {
        return;
    }

    // 1. Restore saved item delays if item scope just resolved and user hasn't edited delays.
    if !session.delays_restored && session.effective_item_scope_key().is_some() {
        let cur = state.engine.state().await.modifiers;
        let target_sub = if session.user_overrode_sub_delay {
            cur.sub_delay_ms
        } else {
            effective.sub_delay_ms.unwrap_or(0.0)
        };
        let target_audio = if session.user_overrode_audio_delay {
            cur.audio.delay_ms
        } else {
            effective.audio_delay_ms.unwrap_or(0.0)
        };
        let delay_changed = apply_delays_to_engine(state, target_sub, target_audio).await;
        if let Ok(mut ov) = state.overlay.write() {
            if ov.track_session.enrich_seq == expected_enrich_seq {
                ov.track_session.delays_restored = true;
            }
        }
        if delay_changed {
            emit_state_and_rpc(app, state).await;
        }
    }

    // 2. Restore audio & embedded/disabled subtitles against already-loaded tracks.
    let current_tracks = state.engine.state().await.tracks;
    if !current_tracks.is_empty() {
        restore_tracks_from_current_list(app, state, expected_enrich_seq, &current_tracks).await;
    }

    // 3. On same-movie / same-episode replay, restore exact saved external subtitle if compatible.
    let should_try_exact_ext = state
        .overlay
        .read()
        .map(|ov| {
            ov.track_session.enrich_seq == expected_enrich_seq
                && !ov.track_session.user_overrode_sub
                && !ov.track_session.sub_restored
        })
        .unwrap_or(false);
    if should_try_exact_ext {
        if let Some(ref ext_ref) = effective.external_sub {
            let _ =
                try_restore_exact_external_subtitle(app, state, expected_enrich_seq, ext_ref).await;
        }
    }

    // 4. On same-movie / same-episode replay, restore exact saved secondary external subtitle.
    let should_try_sec_ext = state
        .overlay
        .read()
        .map(|ov| {
            ov.track_session.enrich_seq == expected_enrich_seq
                && !ov.track_session.user_overrode_secondary_sub
                && !ov.track_session.secondary_sub_restored
        })
        .unwrap_or(false);
    if should_try_sec_ext {
        if let Some(ref ext_ref) = effective.secondary_external_sub {
            let _ = try_restore_exact_secondary_external_subtitle(
                app,
                state,
                expected_enrich_seq,
                ext_ref,
            )
            .await;
        }
    }
}

async fn record_user_audio_preference(state: &Arc<AppState>, pref: AudioTrackPreference) {
    let Some(clean_pref) = pref.sanitized() else {
        return;
    };
    let (is_stremio, title_key, fallback_title_key) = {
        let Ok(mut ov) = state.overlay.write() else {
            return;
        };
        ov.track_session.user_overrode_audio = true;
        ov.track_session.audio_restored = true;
        if ov.track_session.is_stremio_tracked && ov.track_session.title_scope_key.is_none() {
            ov.track_session.pending_user_audio = Some(clean_pref.clone());
        }
        (
            ov.track_session.is_stremio_tracked,
            ov.track_session.title_scope_key.clone(),
            ov.track_session.fallback_title_scope_key.clone(),
        )
    };
    if !is_stremio {
        return;
    }
    let Some(target_key) = title_key.or(fallback_title_key) else {
        return;
    };
    let changed = {
        let mut store = state.profile_store.lock().await;
        store.update_media_track_pref(&target_key, |entry| {
            entry.audio = Some(clean_pref);
        })
    };
    if changed {
        if let Err(err) = state.persist_profile_store_async().await {
            warn!(error = %err, "failed to persist Stremio audio track preference");
        }
    }
}

async fn record_user_subtitle_preference(
    state: &Arc<AppState>,
    pref: Option<SubtitleTrackPreference>,
    clear_pref: bool,
    external_sub: Option<ExternalSubtitleRef>,
    clear_external_sub: bool,
) {
    let clean_pref = pref.and_then(|p| p.sanitized());
    let clean_ext = external_sub.and_then(|e| e.sanitized());
    let (is_stremio, title_key, fallback_title_key, item_key, fallback_item_key) = {
        let Ok(mut ov) = state.overlay.write() else {
            return;
        };
        ov.track_session.user_overrode_sub = true;
        ov.track_session.sub_restored = true;
        if ov.track_session.is_stremio_tracked {
            if ov.track_session.title_scope_key.is_none() {
                if clear_pref {
                    ov.track_session.pending_clear_sub = true;
                    ov.track_session.pending_user_sub = None;
                } else if let Some(ref p) = clean_pref {
                    ov.track_session.pending_clear_sub = false;
                    ov.track_session.pending_user_sub = Some(p.clone());
                }
            }
            if ov.track_session.item_scope_key.is_none() {
                if clear_external_sub {
                    ov.track_session.pending_clear_external_sub = true;
                    ov.track_session.pending_user_external_sub = None;
                } else if let Some(ref ext) = clean_ext {
                    ov.track_session.pending_clear_external_sub = false;
                    ov.track_session.pending_user_external_sub = Some(ext.clone());
                }
            }
        }
        (
            ov.track_session.is_stremio_tracked,
            ov.track_session.title_scope_key.clone(),
            ov.track_session.fallback_title_scope_key.clone(),
            ov.track_session.item_scope_key.clone(),
            ov.track_session.fallback_item_scope_key.clone(),
        )
    };
    if !is_stremio {
        return;
    }
    let effective_title = title_key.or(fallback_title_key);
    let effective_item = item_key.or(fallback_item_key);
    if effective_title.is_none() && effective_item.is_none() {
        return;
    }

    let mut changed = false;
    {
        let mut store = state.profile_store.lock().await;
        if let Some(ref t_key) = effective_title {
            if clear_pref || clean_pref.is_some() {
                changed |= store.update_media_track_pref(t_key, |entry| {
                    if clear_pref {
                        entry.subtitle = None;
                    } else if let Some(ref p) = clean_pref {
                        entry.subtitle = Some(p.clone());
                    }
                });
            }
        }
        if let Some(ref i_key) = effective_item {
            if clear_external_sub || clean_ext.is_some() {
                changed |= store.update_media_track_pref(i_key, |entry| {
                    if clear_external_sub {
                        entry.external_sub = None;
                    } else if let Some(ref ext) = clean_ext {
                        entry.external_sub = Some(ext.clone());
                    }
                });
            }
        }
    }
    if changed {
        if let Err(err) = state.persist_profile_store_async().await {
            warn!(error = %err, "failed to persist Stremio subtitle track preference");
        }
    }
}

/// Updates runtime `sub-scale` for small PiP windows (diff-guarded so resize events don't churn mpv).
/// Never mutates the user's saved `modifiers.subtitle.scale`.
pub async fn sync_pip_subtitle_scale(state: &Arc<AppState>, window_height_px: Option<u32>) {
    let target = {
        let Ok(mut ov) = state.overlay.write() else {
            return;
        };
        if let Some(h) = window_height_px {
            ov.last_window_height_px = h;
        }
        let h = ov.last_window_height_px;
        let next = compute_pip_sub_scale(
            ov.modifiers.subtitle.scale,
            h,
            ov.modifiers.subtitle.auto_scale_pip,
        );
        if ov
            .last_effective_sub_scale
            .is_some_and(|prev| (prev - next).abs() < 0.005)
        {
            return;
        }
        ov.last_effective_sub_scale = Some(next);
        next
    };

    if let Err(err) = state.engine.set_effective_sub_scale(target).await {
        debug!(target, error = %err, "failed to update runtime PiP subtitle scale");
    }
}

async fn record_user_secondary_subtitle_preference(
    state: &Arc<AppState>,
    pref: Option<SubtitleTrackPreference>,
    clear_pref: bool,
    external_sub: Option<ExternalSubtitleRef>,
    clear_external_sub: bool,
) {
    let clean_pref = pref.and_then(|p| p.sanitized());
    let clean_ext = external_sub.and_then(|e| e.sanitized());
    let (is_stremio, title_key, fallback_title_key, item_key, fallback_item_key) = {
        let Ok(mut ov) = state.overlay.write() else {
            return;
        };
        ov.track_session.user_overrode_secondary_sub = true;
        ov.track_session.secondary_sub_restored = true;
        if ov.track_session.is_stremio_tracked {
            if ov.track_session.title_scope_key.is_none() {
                if clear_pref {
                    ov.track_session.pending_clear_secondary_sub = true;
                    ov.track_session.pending_user_secondary_sub = None;
                } else if let Some(ref p) = clean_pref {
                    ov.track_session.pending_clear_secondary_sub = false;
                    ov.track_session.pending_user_secondary_sub = Some(p.clone());
                }
            }
            if ov.track_session.item_scope_key.is_none() {
                if clear_external_sub {
                    ov.track_session.pending_clear_secondary_external_sub = true;
                    ov.track_session.pending_user_secondary_external_sub = None;
                } else if let Some(ref ext) = clean_ext {
                    ov.track_session.pending_clear_secondary_external_sub = false;
                    ov.track_session.pending_user_secondary_external_sub = Some(ext.clone());
                }
            }
        }
        (
            ov.track_session.is_stremio_tracked,
            ov.track_session.title_scope_key.clone(),
            ov.track_session.fallback_title_scope_key.clone(),
            ov.track_session.item_scope_key.clone(),
            ov.track_session.fallback_item_scope_key.clone(),
        )
    };
    if !is_stremio {
        return;
    }
    let effective_title = title_key.or(fallback_title_key);
    let effective_item = item_key.or(fallback_item_key);
    if effective_title.is_none() && effective_item.is_none() {
        return;
    }

    let mut changed = false;
    {
        let mut store = state.profile_store.lock().await;
        if let Some(ref t_key) = effective_title {
            if clear_pref || clean_pref.is_some() {
                changed |= store.update_media_track_pref(t_key, |entry| {
                    if clear_pref {
                        entry.secondary_subtitle = None;
                    } else if let Some(ref p) = clean_pref {
                        entry.secondary_subtitle = Some(p.clone());
                    }
                });
            }
        }
        if let Some(ref i_key) = effective_item {
            if clear_external_sub || clean_ext.is_some() {
                changed |= store.update_media_track_pref(i_key, |entry| {
                    if clear_external_sub {
                        entry.secondary_external_sub = None;
                    } else if let Some(ref ext) = clean_ext {
                        entry.secondary_external_sub = Some(ext.clone());
                    }
                });
            }
        }
    }
    if changed {
        if let Err(err) = state.persist_profile_store_async().await {
            warn!(error = %err, "failed to persist Stremio secondary subtitle preference");
        }
    }
}

async fn try_restore_exact_secondary_external_subtitle(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    expected_enrich_seq: u64,
    ext_ref: &ExternalSubtitleRef,
) -> bool {
    if state.current_stremio_enrich_seq() != expected_enrich_seq {
        return false;
    }
    let prepared_path = match download_and_prepare_subtitle(state, &ext_ref.url).await {
        Ok(path) => path,
        Err(err) => {
            debug!(url = %ext_ref.url, error = %err, "failed to download saved secondary external subtitle");
            return false;
        }
    };
    if state.current_stremio_enrich_seq() != expected_enrich_seq {
        return false;
    }
    let took_over = state
        .overlay
        .read()
        .map(|ov| {
            ov.track_session.enrich_seq != expected_enrich_seq
                || ov.track_session.user_overrode_secondary_sub
                || ov.track_session.secondary_sub_restored
        })
        .unwrap_or(true);
    if took_over {
        return false;
    }

    let label = ext_ref
        .label
        .clone()
        .unwrap_or_else(|| "Secondary Subtitle".to_string());
    let lang = ext_ref.lang.clone().unwrap_or_default();
    let sub_input = SubtitleInput {
        url: prepared_path.clone(),
        lang,
        label: label.clone(),
        is_default: Some(false),
        source: Some(ext_ref.source.unwrap_or(SubtitleSource::External)),
    };
    if let Err(err) = state.engine.add_subtitle(sub_input).await {
        debug!(error = %err, "failed to add saved secondary external subtitle");
        return false;
    }
    let tracks = state.engine.state().await.tracks;
    let Some(tid) = find_matching_sub_track_id(&tracks, &label, &prepared_path, true) else {
        return false;
    };
    if let Ok(mut ov) = state.overlay.write() {
        if ov.track_session.enrich_seq == expected_enrich_seq {
            ov.track_session
                .loaded_external_subs
                .insert(tid, ext_ref.clone());
            ov.track_session.secondary_sub_restored = true;
        }
    }
    if state
        .engine
        .select_secondary_subtitle(Some(tid))
        .await
        .is_err()
    {
        return false;
    }
    emit_state_and_rpc(app, state).await;
    true
}

/// Selects a secondary subtitle track (`secondary-sid`) or clears it (`None`), persisting
/// per-title/per-item choices on active Stremio media without touching global `preferred_sub_lang`.
pub async fn select_secondary_subtitle_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    track_id: Option<u64>,
) -> Result<(), String> {
    let tracks_before = state.engine.state().await.tracks;
    state
        .engine
        .select_secondary_subtitle(track_id)
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(mut ov) = state.overlay.write() {
        ov.track_session.user_overrode_secondary_sub = true;
        ov.track_session.secondary_sub_restored = true;
    }

    match track_id {
        None => {
            record_user_secondary_subtitle_preference(state, None, true, None, true).await;
        }
        Some(tid) => {
            let avail_match = state.overlay.read().ok().and_then(|ov| {
                ov.available_subtitles
                    .iter()
                    .find(|a| a.loaded_track_id == Some(tid))
                    .cloned()
            });
            let cached_ext_match = state
                .overlay
                .read()
                .ok()
                .and_then(|ov| ov.track_session.loaded_external_subs.get(&tid).cloned());

            if let Some(avail) = avail_match {
                let pref = SubtitleTrackPreference::from_external_metadata(
                    Some(&avail.lang),
                    Some(&avail.label),
                    avail.source,
                    avail.addon_name.as_deref(),
                );
                let ext_ref = ExternalSubtitleRef {
                    url: avail.url,
                    lang: Some(avail.lang),
                    label: Some(avail.label),
                    source: Some(avail.source),
                    addon_name: avail.addon_name,
                };
                record_user_secondary_subtitle_preference(
                    state,
                    Some(pref),
                    false,
                    Some(ext_ref),
                    false,
                )
                .await;
            } else if let Some(ext_ref) = cached_ext_match {
                let pref = SubtitleTrackPreference::from_external_metadata(
                    ext_ref.lang.as_deref(),
                    ext_ref.label.as_deref(),
                    ext_ref.source.unwrap_or(SubtitleSource::External),
                    ext_ref.addon_name.as_deref(),
                );
                record_user_secondary_subtitle_preference(
                    state,
                    Some(pref),
                    false,
                    Some(ext_ref),
                    false,
                )
                .await;
            } else if let Some(track) = tracks_before
                .iter()
                .find(|t| t.track_type == TrackType::Sub && t.id == tid)
            {
                let pref = SubtitleTrackPreference::from_track_info(track);
                let clear_ext = track.external != Some(true);
                record_user_secondary_subtitle_preference(
                    state,
                    Some(pref),
                    false,
                    None,
                    clear_ext,
                )
                .await;
            }
        }
    }

    emit_state_and_rpc(app, state).await;
    Ok(())
}

/// Attaches an available external subtitle directly into `secondary-sid` without clobbering
/// the active primary subtitle track.
pub async fn load_available_secondary_subtitle_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    sub_id: &str,
) -> Result<PlaybackState, String> {
    let entry = state
        .overlay
        .read()
        .map_err(|_| "overlay state lock poisoned".to_string())?
        .available_subtitles
        .iter()
        .find(|s| s.id == sub_id)
        .cloned()
        .ok_or_else(|| format!("Subtitle `{sub_id}` not found"))?;

    let ext_ref = ExternalSubtitleRef {
        url: entry.url.clone(),
        lang: Some(entry.lang.clone()),
        label: Some(entry.label.clone()),
        source: Some(entry.source),
        addon_name: entry.addon_name.clone(),
    };

    if let Some(tid) = entry.loaded_track_id {
        let current_tracks = state.engine.state().await.tracks;
        if current_tracks
            .iter()
            .any(|t| t.track_type == TrackType::Sub && t.id == tid)
        {
            state
                .engine
                .select_secondary_subtitle(Some(tid))
                .await
                .map_err(|e| e.to_string())?;
            if let Ok(mut ov) = state.overlay.write() {
                ov.track_session.user_overrode_secondary_sub = true;
                ov.track_session.secondary_sub_restored = true;
                ov.track_session
                    .loaded_external_subs
                    .insert(tid, ext_ref.clone());
            }
            let sub_pref = SubtitleTrackPreference::from_external_metadata(
                Some(&entry.lang),
                Some(&entry.label),
                entry.source,
                entry.addon_name.as_deref(),
            );
            record_user_secondary_subtitle_preference(
                state,
                Some(sub_pref),
                false,
                Some(ext_ref),
                false,
            )
            .await;
            emit_state_and_rpc(app, state).await;
            return Ok(state.compose_playback_state().await);
        }
    }

    let prepared_path = download_and_prepare_subtitle(state, &entry.url).await?;
    let prev_sec_flags = state.overlay.read().ok().map(|ov| {
        (
            ov.track_session.user_overrode_secondary_sub,
            ov.track_session.secondary_sub_restored,
        )
    });
    let sub_input = SubtitleInput {
        url: prepared_path.clone(),
        lang: entry.lang.clone(),
        label: entry.label.clone(),
        is_default: Some(false),
        source: Some(entry.source),
    };
    state
        .engine
        .add_subtitle(sub_input)
        .await
        .map_err(|e| e.to_string())?;

    let tracks = state.engine.state().await.tracks;
    if let Some(tid) = find_matching_sub_track_id(&tracks, &entry.label, &prepared_path, true) {
        if let Err(err) = state.engine.select_secondary_subtitle(Some(tid)).await {
            if let Some((prev_override, prev_restored)) = prev_sec_flags {
                if let Ok(mut ov) = state.overlay.write() {
                    ov.track_session.user_overrode_secondary_sub = prev_override;
                    ov.track_session.secondary_sub_restored = prev_restored;
                }
            }
            return Err(err.to_string());
        }
        let updated_subs = state.overlay.write().ok().map(|mut ov| {
            ov.track_session.user_overrode_secondary_sub = true;
            ov.track_session.secondary_sub_restored = true;
            if let Some(item) = ov.available_subtitles.iter_mut().find(|s| s.id == sub_id) {
                item.loaded_track_id = Some(tid);
            }
            ov.track_session
                .loaded_external_subs
                .insert(tid, ext_ref.clone());
            ov.available_subtitles.clone()
        });
        if let Some(subs) = updated_subs {
            emit_available_subtitles(app, &subs);
        }
    } else if let Ok(mut ov) = state.overlay.write() {
        ov.track_session.user_overrode_secondary_sub = true;
        ov.track_session.secondary_sub_restored = true;
    }

    let sub_pref = SubtitleTrackPreference::from_external_metadata(
        Some(&entry.lang),
        Some(&entry.label),
        entry.source,
        entry.addon_name.as_deref(),
    );
    record_user_secondary_subtitle_preference(state, Some(sub_pref), false, Some(ext_ref), false)
        .await;
    emit_state_and_rpc(app, state).await;
    Ok(state.compose_playback_state().await)
}

/// Maximum byte size allowed when reading local subtitle files into memory (20 MiB).
pub const MAX_LOCAL_SUBTITLE_BYTES: u64 = 20 * 1024 * 1024;

/// Parses a local subtitle path or `file://` URL while safely accepting Windows drive-letter
/// paths (e.g. `C:\...`) and rejecting UNC/SMB shares, non-local `file://` hosts, and remote URLs.
pub(crate) fn parse_local_subtitle_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Subtitle file path must not be empty.".to_string());
    }
    if trimmed.contains("://") {
        let url = url::Url::parse(trimmed)
            .map_err(|_| format!("Invalid subtitle file:// URL: {trimmed}"))?;
        if !url.scheme().eq_ignore_ascii_case("file") {
            return Err("Only local subtitle files can be dropped here.".to_string());
        }
        if let Some(host) = url.host_str() {
            if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                return Err("Remote or UNC file:// subtitle hosts are not allowed.".to_string());
            }
        }
        return url
            .to_file_path()
            .map_err(|_| format!("Invalid subtitle file:// URL: {trimmed}"));
    }
    if trimmed.starts_with(r"\\") || trimmed.starts_with("//") {
        return Err("UNC/network subtitle paths are not allowed.".to_string());
    }
    Ok(PathBuf::from(trimmed))
}

async fn validate_local_subtitle_file(path: &Path) -> Result<(), String> {
    let meta = tokio::fs::symlink_metadata(path)
        .await
        .map_err(|e| format!("Failed to read subtitle file {}: {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(
            "Subtitle path must be a regular local file (not a directory or symlink).".to_string(),
        );
    }
    if meta.len() > MAX_LOCAL_SUBTITLE_BYTES {
        return Err("Subtitle file exceeds the 20 MiB maximum allowed size.".to_string());
    }
    Ok(())
}

async fn read_local_subtitle_capped(path: &Path) -> Result<Vec<u8>, String> {
    use tokio::io::AsyncReadExt as _;
    validate_local_subtitle_file(path).await?;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("Failed to open subtitle file {}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(MAX_LOCAL_SUBTITLE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| format!("Failed to read subtitle file {}: {e}", path.display()))?;
    if bytes.len() as u64 > MAX_LOCAL_SUBTITLE_BYTES {
        return Err("Subtitle file exceeds the 20 MiB maximum allowed size.".to_string());
    }
    Ok(bytes)
}

/// Validates and attaches a local subtitle file dropped onto the player window (`.srt`, `.vtt`,
/// `.ass`, `.ssa`), persisting the choice on active Stremio media.
pub async fn attach_dropped_subtitle_file_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    raw_path: &str,
) -> Result<(), String> {
    let path = parse_local_subtitle_path(raw_path)?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "srt" | "vtt" | "ass" | "ssa") {
        return Err(format!(
            "Unsupported subtitle format `.{ext}`. Drop an .srt, .vtt, .ass, or .ssa file."
        ));
    }
    validate_local_subtitle_file(&path).await?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Dropped Subtitle")
        .to_string();
    let lang = infer_effective_lang(None, Some(&stem)).unwrap_or_default();

    let subtitle = SubtitleInput {
        url: path.to_string_lossy().to_string(),
        lang,
        label: stem,
        is_default: Some(true),
        source: Some(SubtitleSource::External),
    };
    add_subtitle_prepared_for_seq(app, state, subtitle, None, true).await
}

fn resolve_cached_subtitle_path(state: &AppState, url_or_path: &str) -> Option<PathBuf> {
    let trimmed = url_or_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let hash_key = fnv1a_128_hex(trimmed);
    for ext in ["vtt", "srt", "ass", "ssa", "lrc"] {
        let candidate = state.subtitle_cache_dir.join(format!("{hash_key}.{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let p = parse_local_subtitle_path(trimmed).ok()?;
    p.is_file().then_some(p)
}

/// Searches dialogue cues of the active primary (default) or secondary external subtitle file.
pub async fn search_subtitle_dialogue_internal(
    state: &Arc<AppState>,
    query: &str,
    target: Option<&str>,
) -> Result<SubtitleSearchResult, String> {
    let use_secondary = target
        .map(|s| s.trim().eq_ignore_ascii_case("secondary"))
        .unwrap_or(false);
    let snap = state.engine.state().await;
    let active_track_id = if use_secondary {
        snap.secondary_sub_id
    } else {
        snap.tracks
            .iter()
            .find(|t| t.track_type == TrackType::Sub && t.selected)
            .map(|t| t.id)
    };
    let Some(tid) = active_track_id else {
        return Ok(SubtitleSearchResult::unavailable(
            if use_secondary {
                "No secondary subtitle track is active."
            } else {
                "No subtitle track is currently active."
            },
            None,
        ));
    };
    let track_label = snap
        .tracks
        .iter()
        .find(|t| t.track_type == TrackType::Sub && t.id == tid)
        .and_then(|t| t.title.clone().or_else(|| t.lang.clone()));

    let source_url = state.overlay.read().ok().and_then(|ov| {
        ov.track_session
            .loaded_external_subs
            .get(&tid)
            .map(|r| r.url.clone())
            .or_else(|| {
                ov.available_subtitles
                    .iter()
                    .find(|s| s.loaded_track_id == Some(tid))
                    .map(|s| s.url.clone())
            })
    });
    let Some(src) = source_url else {
        return Ok(SubtitleSearchResult::unavailable(
            "Dialogue search requires an external subtitle file (.srt, .vtt, .ass). Embedded container subtitles aren't indexed yet.",
            track_label,
        ));
    };
    let Some(local_path) = resolve_cached_subtitle_path(state, &src) else {
        return Ok(SubtitleSearchResult::unavailable(
            "External subtitle file is not cached locally yet.",
            track_label,
        ));
    };
    let bytes = read_local_subtitle_capped(&local_path).await?;
    let decoded = decode_subtitle_bytes_to_utf8(&bytes);
    let hint = local_path.to_str().or(Some(src.as_str()));
    let cues = parse_subtitle_cues(&decoded, hint);
    Ok(search_subtitle_cues(
        &cues,
        query,
        Some(tid),
        track_label,
        MAX_SUBTITLE_SEARCH_HITS,
    ))
}

async fn record_user_delay_preferences(
    state: &Arc<AppState>,
    sub_delay_ms: Option<f64>,
    audio_delay_ms: Option<f64>,
) {
    if sub_delay_ms.is_none() && audio_delay_ms.is_none() {
        return;
    }
    let norm_sub = sub_delay_ms.map(|v| {
        if v.is_finite() && v.abs() >= 1e-6 {
            Some(v)
        } else {
            None
        }
    });
    let norm_audio = audio_delay_ms.map(|v| {
        if v.is_finite() && v.abs() >= 1e-6 {
            Some(v)
        } else {
            None
        }
    });

    let (is_stremio, item_key, fallback_item_key) = {
        let Ok(mut ov) = state.overlay.write() else {
            return;
        };
        if !ov.track_session.is_stremio_tracked {
            return;
        }
        if let Some(sub_opt) = norm_sub {
            ov.track_session.user_overrode_sub_delay = true;
            if ov.track_session.item_scope_key.is_none() {
                ov.track_session.pending_user_sub_delay_ms = Some(sub_opt);
            }
        }
        if let Some(aud_opt) = norm_audio {
            ov.track_session.user_overrode_audio_delay = true;
            if ov.track_session.item_scope_key.is_none() {
                ov.track_session.pending_user_audio_delay_ms = Some(aud_opt);
            }
        }
        (
            ov.track_session.is_stremio_tracked,
            ov.track_session.item_scope_key.clone(),
            ov.track_session.fallback_item_scope_key.clone(),
        )
    };
    if !is_stremio {
        return;
    }
    let Some(target_item) = item_key.or(fallback_item_key) else {
        return;
    };

    let changed = {
        let mut store = state.profile_store.lock().await;
        store.update_media_track_pref(&target_item, |entry| {
            if let Some(sub_opt) = norm_sub {
                entry.sub_delay_ms = sub_opt;
            }
            if let Some(aud_opt) = norm_audio {
                entry.audio_delay_ms = aud_opt;
            }
        })
    };
    if changed {
        if let Err(err) = state.persist_profile_store_async().await {
            warn!(error = %err, "failed to persist Stremio item delay preferences");
        }
    }
}

/// Unified track selection handler shared by Tauri IPC (`commands::select_track`) and WebSocket RPC.
/// Persists user audio/subtitle choices to per-title/per-item Stremio preferences without mutating
/// global `UserPreferences.preferred_sub_lang`.
pub async fn select_track_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    track_type: TrackType,
    track_id: Option<u64>,
) -> Result<(), String> {
    let eng_before = state.engine.state().await;
    let tracks_before = eng_before.tracks;
    let secondary_before = eng_before.secondary_sub_id;
    if let Ok(mut ov) = state.overlay.write() {
        match track_type {
            TrackType::Audio => {
                ov.track_session.user_overrode_audio = true;
                ov.track_session.audio_restored = true;
            }
            TrackType::Sub => {
                ov.track_session.user_overrode_sub = true;
                ov.track_session.sub_restored = true;
            }
            TrackType::Video => {}
        }
    }
    state
        .engine
        .select_track(track_type, track_id)
        .await
        .map_err(|e| e.to_string())?;

    match track_type {
        TrackType::Audio => {
            if let Some(tid) = track_id {
                if let Some(track) = tracks_before
                    .iter()
                    .find(|t| t.track_type == TrackType::Audio && t.id == tid)
                {
                    let pref = AudioTrackPreference::from_track_info(track);
                    record_user_audio_preference(state, pref).await;
                } else if let Ok(mut ov) = state.overlay.write() {
                    ov.track_session.user_overrode_audio = true;
                }
            } else if let Ok(mut ov) = state.overlay.write() {
                ov.track_session.user_overrode_audio = true;
            }
        }
        TrackType::Sub => match track_id {
            None => {
                record_user_subtitle_preference(
                    state,
                    Some(SubtitleTrackPreference::disabled()),
                    false,
                    None,
                    true,
                )
                .await;
            }
            Some(tid) => {
                if secondary_before == Some(tid) {
                    // Engine clears `secondary-sid` when promoting the secondary track to primary;
                    // clear the persisted secondary preference too so it doesn't linger stale.
                    record_user_secondary_subtitle_preference(state, None, true, None, true).await;
                }
                let avail_match = state.overlay.read().ok().and_then(|ov| {
                    ov.available_subtitles
                        .iter()
                        .find(|a| a.loaded_track_id == Some(tid))
                        .cloned()
                });
                let cached_ext_match = state
                    .overlay
                    .read()
                    .ok()
                    .and_then(|ov| ov.track_session.loaded_external_subs.get(&tid).cloned());

                if let Some(avail) = avail_match {
                    let pref = SubtitleTrackPreference::from_external_metadata(
                        Some(&avail.lang),
                        Some(&avail.label),
                        avail.source,
                        avail.addon_name.as_deref(),
                    );
                    let ext_ref = ExternalSubtitleRef {
                        url: avail.url,
                        lang: Some(avail.lang),
                        label: Some(avail.label),
                        source: Some(avail.source),
                        addon_name: avail.addon_name,
                    };
                    record_user_subtitle_preference(state, Some(pref), false, Some(ext_ref), false)
                        .await;
                } else if let Some(ext_ref) = cached_ext_match {
                    let pref = SubtitleTrackPreference::from_external_metadata(
                        ext_ref.lang.as_deref(),
                        ext_ref.label.as_deref(),
                        ext_ref.source.unwrap_or(SubtitleSource::External),
                        ext_ref.addon_name.as_deref(),
                    );
                    record_user_subtitle_preference(state, Some(pref), false, Some(ext_ref), false)
                        .await;
                } else if let Some(track) = tracks_before
                    .iter()
                    .find(|t| t.track_type == TrackType::Sub && t.id == tid)
                {
                    let pref = SubtitleTrackPreference::from_track_info(track);
                    let clear_ext = track.external != Some(true);
                    record_user_subtitle_preference(state, Some(pref), false, None, clear_ext)
                        .await;
                } else if let Ok(mut ov) = state.overlay.write() {
                    ov.track_session.user_overrode_sub = true;
                }
            }
        },
        TrackType::Video => {}
    }

    emit_state_and_rpc(app, state).await;
    Ok(())
}

/// Unified modifier patch handler shared by Tauri IPC (`commands::set_modifiers`) and WebSocket RPC.
/// Keeps Stremio per-item `sub_delay_ms` and `audio.delay_ms` isolated from global `UserPreferences`.
pub async fn apply_modifiers_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    modifiers: PartialVideoModifiers,
) -> Result<VideoModifiers, String> {
    let web_vol = modifiers.audio.as_ref().and_then(|a| a.volume);
    let web_speed = modifiers.speed;
    let sub_delay_patched = modifiers.sub_delay_ms.is_some();
    let audio_delay_patched = modifiers.audio.as_ref().and_then(|a| a.delay_ms).is_some();
    let subtitle_patched = modifiers.subtitle.is_some();

    if web_speed.is_some() && state.watch_together.is_host_only_guest() {
        let is_webview = state
            .overlay
            .read()
            .map(|ov| ov.playback_backend == PlaybackBackend::Webview)
            .unwrap_or(false);
        if !is_webview {
            state.watch_together.notify_host_only_blocked().await;
            return Err("Host-only controls are active".to_string());
        }
    }

    let updated = state
        .engine
        .apply_modifiers(modifiers)
        .await
        .map_err(|e| e.to_string())?;

    let is_webview = state
        .overlay
        .read()
        .map(|ov| ov.playback_backend == PlaybackBackend::Webview)
        .unwrap_or(false);
    if is_webview {
        if let Some(app_handle) = app {
            if let Some(vol) = web_vol {
                crate::web_player::dispatch_web_player_command(
                    app_handle,
                    crate::web_player::WebPlayerCommand::SetVolume(vol),
                );
            }
            if let Some(spd) = web_speed {
                crate::web_player::dispatch_web_player_command(
                    app_handle,
                    crate::web_player::WebPlayerCommand::SetSpeed(spd),
                );
            }
        }
    }

    let speed_transition = {
        let Ok(mut skipper) = state.silence_skipper.lock() else {
            return Err("silence skipper lock poisoned".to_string());
        };
        let tr1 = skipper.set_base_speed(updated.speed);
        let tr2 = skipper.set_config(updated.silence_skip);
        if tr1.speed_changed || tr2.speed_changed {
            Some(tr2)
        } else {
            None
        }
    };

    if let Some(tr) = speed_transition {
        let _ = state
            .engine
            .set_effective_speed(
                tr.new_effective_speed,
                tr.state.silence_active,
                tr.state.hold_boost_active,
            )
            .await;
    }

    let is_stremio_tracked = if let Ok(mut ov) = state.overlay.write() {
        ov.modifiers = updated.clone();
        if !ov.track_session.is_stremio_tracked {
            if sub_delay_patched {
                ov.global_sub_delay_ms = updated.sub_delay_ms;
            }
            if audio_delay_patched {
                ov.global_audio_delay_ms = updated.audio.delay_ms;
            }
        }
        if ov.active_profile_id.is_none() {
            let mut next_global = updated.clone();
            if ov.track_session.is_stremio_tracked {
                next_global.sub_delay_ms = ov.global_sub_delay_ms;
                next_global.audio.delay_ms = ov.global_audio_delay_ms;
            }
            ov.base_global_modifiers = next_global;
        } else {
            // Keep non-profile global preferences (volume and non-Stremio delays) persisted even while profiled.
            if web_vol.is_some() {
                ov.base_global_modifiers.audio.volume = updated.audio.volume;
            }
            if !ov.track_session.is_stremio_tracked {
                if sub_delay_patched {
                    ov.base_global_modifiers.sub_delay_ms = updated.sub_delay_ms;
                }
                if audio_delay_patched {
                    ov.base_global_modifiers.audio.delay_ms = updated.audio.delay_ms;
                }
            }
        }
        if subtitle_patched {
            ov.last_effective_sub_scale = None;
        }
        ov.track_session.is_stremio_tracked
    } else {
        false
    };

    if subtitle_patched {
        sync_pip_subtitle_scale(state, None).await;
    }

    if let Some(spd) = web_speed {
        if state.watch_together.is_active() {
            let pos = state.engine.state().await.time_pos_sec;
            state.watch_together.on_local_speed_changed(spd, pos).await;
        }
    }

    if is_stremio_tracked && (sub_delay_patched || audio_delay_patched) {
        record_user_delay_preferences(
            state,
            sub_delay_patched.then_some(updated.sub_delay_ms),
            audio_delay_patched.then_some(updated.audio.delay_ms),
        )
        .await;
    }

    emit_state_and_rpc(app, state).await;
    state.mark_preferences_dirty();
    emit_prefs_changed(app, state);
    Ok(updated)
}

/// Unified modifier reset handler shared by Tauri IPC (`commands::reset_modifiers`) and WebSocket RPC.
pub async fn reset_modifiers_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
) -> Result<VideoModifiers, String> {
    let updated = state
        .engine
        .reset_modifiers()
        .await
        .map_err(|e| e.to_string())?;

    if let Ok(mut skipper) = state.silence_skipper.lock() {
        skipper.set_base_speed(updated.speed);
        skipper.set_config(updated.silence_skip);
        skipper.set_hold_boost(false);
    }
    let is_stremio_tracked = if let Ok(mut ov) = state.overlay.write() {
        ov.modifiers = updated.clone();
        if !ov.track_session.is_stremio_tracked {
            ov.global_sub_delay_ms = updated.sub_delay_ms;
            ov.global_audio_delay_ms = updated.audio.delay_ms;
        }
        if ov.active_profile_id.is_none() {
            let mut next_global = updated.clone();
            if ov.track_session.is_stremio_tracked {
                next_global.sub_delay_ms = ov.global_sub_delay_ms;
                next_global.audio.delay_ms = ov.global_audio_delay_ms;
            }
            ov.base_global_modifiers = next_global;
        } else {
            ov.base_global_modifiers.audio.volume = updated.audio.volume;
            if !ov.track_session.is_stremio_tracked {
                ov.base_global_modifiers.sub_delay_ms = updated.sub_delay_ms;
                ov.base_global_modifiers.audio.delay_ms = updated.audio.delay_ms;
            }
        }
        ov.last_effective_sub_scale = None;
        ov.track_session.is_stremio_tracked
    } else {
        false
    };

    sync_pip_subtitle_scale(state, None).await;

    if is_stremio_tracked {
        record_user_delay_preferences(state, Some(0.0), Some(0.0)).await;
    }

    emit_state_and_rpc(app, state).await;
    state.mark_preferences_dirty();
    emit_prefs_changed(app, state);
    Ok(updated)
}

async fn auto_load_supplied_subtitle(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    expected_enrich_seq: u64,
    explicit_default_sub_id: Option<&str>,
) -> bool {
    let session = match state.overlay.read() {
        Ok(ov) => ov.track_session.clone(),
        Err(_) => return false,
    };
    if session.enrich_seq == expected_enrich_seq && session.user_overrode_sub {
        return false;
    }

    if session.enrich_seq == expected_enrich_seq
        && session.is_stremio_tracked
        && session.has_title_scope()
    {
        let effective_prefs = resolve_effective_track_prefs_for_session(state, &session).await;
        if state.current_stremio_enrich_seq() != expected_enrich_seq {
            return false;
        }
        if let Some(ref sub_pref) = effective_prefs.subtitle {
            match sub_pref.mode {
                SubtitlePreferenceMode::Disabled => {
                    let _ = state.engine.select_track(TrackType::Sub, None).await;
                    if let Ok(mut ov) = state.overlay.write() {
                        if ov.track_session.enrich_seq == expected_enrich_seq {
                            ov.track_session.sub_restored = true;
                        }
                    }
                    emit_state_and_rpc(app, state).await;
                    return true;
                }
                SubtitlePreferenceMode::Track => {
                    let already_restored = state
                        .overlay
                        .read()
                        .map(|ov| {
                            ov.track_session.enrich_seq == expected_enrich_seq
                                && ov.track_session.sub_restored
                        })
                        .unwrap_or(false);
                    if already_restored {
                        return true;
                    }
                    if sub_pref.is_external == Some(false) {
                        // User explicitly prefers embedded subtitles: do not pre-emptively load a
                        // supplied external subtitle before embedded tracks are checked.
                        let current_tracks = state.engine.state().await.tracks;
                        if current_tracks.is_empty()
                            || match_embedded_subtitle_track(&current_tracks, sub_pref).is_some()
                        {
                            return false;
                        }
                    }
                    let exact_avail_id = state.overlay.read().ok().and_then(|ov| {
                        effective_prefs.external_sub.as_ref().and_then(|ext| {
                            ov.available_subtitles
                                .iter()
                                .find(|s| s.url.trim() == ext.url.trim())
                                .map(|s| s.id.clone())
                        })
                    });
                    if exact_avail_id.is_none() {
                        if let Some(ref ext_ref) = effective_prefs.external_sub {
                            if try_restore_exact_external_subtitle(
                                app,
                                state,
                                expected_enrich_seq,
                                ext_ref,
                            )
                            .await
                            {
                                return true;
                            }
                        }
                    }
                    let chosen_id = exact_avail_id.or_else(|| {
                        state.overlay.read().ok().and_then(|ov| {
                            select_best_available_subtitle_for_pref(
                                &ov.available_subtitles,
                                sub_pref,
                            )
                            .map(|s| s.id.clone())
                        })
                    });
                    let Some(sub_id) = chosen_id else {
                        return false;
                    };
                    return match load_available_subtitle_for_seq(
                        app,
                        state,
                        &sub_id,
                        Some(expected_enrich_seq),
                        false,
                    )
                    .await
                    {
                        Ok(_) => {
                            if let Ok(mut ov) = state.overlay.write() {
                                if ov.track_session.enrich_seq == expected_enrich_seq {
                                    ov.track_session.sub_restored = true;
                                }
                            }
                            true
                        }
                        Err(err) => {
                            debug!(sub_id = %sub_id, error = %err, "failed to auto-load preferred supplied subtitle");
                            false
                        }
                    };
                }
            }
        }
    }

    let effective = state.effective_sub_lang();
    if effective == "off" {
        return false;
    }

    let chosen_id = {
        let Ok(ov) = state.overlay.read() else {
            return false;
        };
        if let Some(explicit_id) = explicit_default_sub_id {
            ov.available_subtitles
                .iter()
                .find(|s| s.id == explicit_id)
                .map(|s| s.id.clone())
        } else {
            select_best_available_subtitle(&ov.available_subtitles, &effective)
                .map(|s| s.id.clone())
        }
    };

    let Some(sub_id) = chosen_id else {
        return false;
    };

    match load_available_subtitle_for_seq(app, state, &sub_id, Some(expected_enrich_seq), false)
        .await
    {
        Ok(_) => true,
        Err(err) => {
            debug!(sub_id = %sub_id, error = %err, "failed to auto-load supplied subtitle");
            false
        }
    }
}

pub async fn collect_enabled_subtitle_addon_bases(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
) -> Vec<(String, String)> {
    let Ok(resolved) = resolve_user_addons(app, state, false).await else {
        return Vec::new();
    };
    let os_v3_norm = normalize_stremio_addon_id(STREMIO_OPENSUBTITLES_V3_BASE_URL);
    resolved
        .into_iter()
        .filter(|item| item.dto.enabled && item.descriptor.supports_subtitles())
        .filter_map(|item| {
            let base = item.descriptor.base_url();
            if base.is_empty() || normalize_stremio_addon_id(&base) == os_v3_norm {
                None
            } else {
                Some((base, item.descriptor.display_name()))
            }
        })
        .collect()
}

/// Queries OpenSubtitles v3 + enabled user Stremio subtitle addons using fast hash lookup,
/// updates `ov.available_subtitles` (`floatplay://subtitles`), and optionally auto-attaches
/// the single best subtitle matching the saved per-title preference or global `effective_sub_lang()`.
#[allow(clippy::too_many_arguments)]
async fn auto_attach_best_subtitle(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    payload: &OpenMediaPayload,
    imdb_id: &str,
    season: Option<u32>,
    episode: Option<u32>,
    filename: Option<String>,
    expected_enrich_seq: u64,
    _addon_bases_hint: Option<Vec<(String, String)>>,
    skip_auto_attach: bool,
) {
    let ((video_hash, video_size), addon_bases) = tokio::join!(
        compute_hash_for_url_fast(&state.http_client, &payload.url, payload.headers.as_ref()),
        collect_enabled_subtitle_addon_bases(app, state),
    );
    if state.current_stremio_enrich_seq() != expected_enrich_seq {
        return;
    }

    let query = StremioSubtitleQuery {
        imdb_id: imdb_id.to_string(),
        season,
        episode,
        video_hash,
        video_size,
        filename,
    };

    let (os_v3_res, user_addons_cands) = tokio::join!(
        tokio::time::timeout(
            Duration::from_secs(6),
            state.stremio_subs.fetch_subtitles(&query)
        ),
        fetch_subtitles_from_addons(&state.http_client, &addon_bases, &query),
    );

    if state.current_stremio_enrich_seq() != expected_enrich_seq {
        return;
    }

    let mut combined = Vec::new();
    if let Ok(Ok(list)) = os_v3_res {
        combined.extend(list);
    }
    combined.extend(user_addons_cands);

    let mut seen_urls = HashSet::new();
    let mut deduped = Vec::with_capacity(combined.len());
    for cand in combined {
        if let Some(ref url) = cand.url {
            let trimmed = url.trim().to_string();
            if trimmed.is_empty() || !seen_urls.insert(trimmed) {
                continue;
            }
        }
        deduped.push(cand);
    }

    let session_snap = state.overlay.read().ok().map(|ov| ov.track_session.clone());
    let saved_prefs = match session_snap.as_ref() {
        Some(sess)
            if sess.enrich_seq == expected_enrich_seq
                && sess.is_stremio_tracked
                && sess.has_title_scope() =>
        {
            Some(resolve_effective_track_prefs_for_session(state, sess).await)
        }
        _ => None,
    };
    if state.current_stremio_enrich_seq() != expected_enrich_seq {
        return;
    }

    let global_effective = state.effective_sub_lang();
    if !deduped.is_empty() {
        let rank_lang = saved_prefs
            .as_ref()
            .and_then(|p| p.subtitle.as_ref())
            .filter(|s| s.mode == SubtitlePreferenceMode::Track)
            .and_then(|s| s.lang.clone())
            .unwrap_or_else(|| {
                if global_effective != "off" {
                    global_effective.clone()
                } else {
                    state.system_sub_lang.clone()
                }
            });
        rank_subtitles(&mut deduped, &[rank_lang], query.filename.as_deref());
    }

    let merged_available = {
        let Ok(mut ov) = state.overlay.write() else {
            return;
        };
        if state.current_stremio_enrich_seq() != expected_enrich_seq {
            return;
        }
        let mut existing_urls: HashSet<String> = ov
            .available_subtitles
            .iter()
            .map(|s| s.url.trim().to_string())
            .collect();
        for cand in &deduped {
            if let Some(dto) = candidate_to_available_dto(cand) {
                if existing_urls.insert(dto.url.clone()) {
                    ov.available_subtitles.push(dto);
                }
            }
        }
        if ov.track_session.enrich_seq == expected_enrich_seq {
            ov.track_session.external_subs_ready = true;
        }
        ov.available_subtitles.clone()
    };
    emit_available_subtitles(app, &merged_available);

    let (user_overrode_sub, already_restored) = state
        .overlay
        .read()
        .map(|ov| {
            if ov.track_session.enrich_seq == expected_enrich_seq {
                (
                    ov.track_session.user_overrode_sub,
                    ov.track_session.sub_restored,
                )
            } else {
                (true, true)
            }
        })
        .unwrap_or((false, false));

    // Never clobber an in-flight manual user choice or an already-restored subtitle.
    if user_overrode_sub || already_restored {
        return;
    }

    // Per-title Stremio subtitle preference takes precedence over global `effective_sub_lang()`.
    if let Some(sub_pref) = saved_prefs.as_ref().and_then(|p| p.subtitle.as_ref()) {
        match sub_pref.mode {
            SubtitlePreferenceMode::Disabled => {
                let _ = state.engine.select_track(TrackType::Sub, None).await;
                if let Ok(mut ov) = state.overlay.write() {
                    if ov.track_session.enrich_seq == expected_enrich_seq {
                        ov.track_session.sub_restored = true;
                    }
                }
                emit_state_and_rpc(app, state).await;
                return;
            }
            SubtitlePreferenceMode::Track => {
                let current_tracks = state.engine.state().await.tracks;
                if sub_pref.is_external == Some(false) {
                    // User prefers embedded subtitles: wait for TracksChanged if tracks are not
                    // loaded yet, or select embedded immediately if present; only fall back to
                    // external when loaded tracks contain no matching embedded subtitle.
                    if current_tracks.is_empty() {
                        return;
                    }
                    if let Some(emb_id) = match_embedded_subtitle_track(&current_tracks, sub_pref) {
                        let _ = state
                            .engine
                            .select_track(TrackType::Sub, Some(emb_id))
                            .await;
                        if let Ok(mut ov) = state.overlay.write() {
                            if ov.track_session.enrich_seq == expected_enrich_seq {
                                ov.track_session.sub_restored = true;
                            }
                        }
                        emit_state_and_rpc(app, state).await;
                        return;
                    }
                }

                let best_id = select_best_candidate_for_pref(&deduped, sub_pref)
                    .and_then(candidate_to_available_dto)
                    .map(|dto| dto.id)
                    .or_else(|| {
                        state.overlay.read().ok().and_then(|ov| {
                            select_best_available_subtitle_for_pref(
                                &ov.available_subtitles,
                                sub_pref,
                            )
                            .map(|s| s.id.clone())
                        })
                    });

                if let Some(sub_id) = best_id {
                    match load_available_subtitle_for_seq(
                        app,
                        state,
                        &sub_id,
                        Some(expected_enrich_seq),
                        false,
                    )
                    .await
                    {
                        Ok(_) => {
                            if let Ok(mut ov) = state.overlay.write() {
                                if ov.track_session.enrich_seq == expected_enrich_seq {
                                    ov.track_session.sub_restored = true;
                                }
                            }
                            return;
                        }
                        Err(err) => {
                            debug!(sub_id = %sub_id, error = %err, "failed to attach preferred external subtitle; trying embedded fallback");
                        }
                    }
                }

                // External addon lookup returned no matching subtitle (or failed): fall back to a
                // matching embedded subtitle track if available (or mark exhausted for TracksChanged).
                finalize_subtitle_restoration_without_external(app, state, expected_enrich_seq)
                    .await;
                return;
            }
        }
    }

    if skip_auto_attach || global_effective == "off" {
        return;
    }

    let best_id = deduped
        .iter()
        .find(|cand| {
            cand.url.as_deref().is_some_and(|u| !u.trim().is_empty())
                && sub_lang_match_score(&cand.lang, &global_effective).is_some()
        })
        .and_then(candidate_to_available_dto)
        .map(|dto| dto.id);

    if let Some(sub_id) = best_id {
        if let Err(err) =
            load_available_subtitle_for_seq(app, state, &sub_id, Some(expected_enrich_seq), false)
                .await
        {
            debug!(sub_id = %sub_id, error = %err, "failed to attach auto-discovered subtitle");
        }
    }
}

/// Downloads/prepares an external subtitle (if needed) and attaches it to `MediaEngine`,
/// persisting the choice on active Stremio media.
pub async fn add_subtitle_prepared(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    subtitle: SubtitleInput,
) -> Result<(), String> {
    add_subtitle_prepared_for_seq(app, state, subtitle, None, true).await
}

async fn add_subtitle_prepared_for_seq(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    mut subtitle: SubtitleInput,
    expected_enrich_seq: Option<u64>,
    record_user_preference: bool,
) -> Result<(), String> {
    let original_url = subtitle.url.trim().to_string();
    let orig_lang = subtitle.lang.clone();
    let orig_label = subtitle.label.clone();
    let orig_source = subtitle.source.unwrap_or(SubtitleSource::External);

    let prepared_path = download_and_prepare_subtitle(state, &original_url).await?;
    if let Some(seq) = expected_enrich_seq {
        if state.current_stremio_enrich_seq() != seq {
            return Ok(());
        }
        if !record_user_preference {
            let user_took_over = state
                .overlay
                .read()
                .map(|ov| ov.track_session.enrich_seq == seq && ov.track_session.user_overrode_sub)
                .unwrap_or(false);
            if user_took_over {
                return Ok(());
            }
        }
    }
    if record_user_preference {
        if let Ok(mut ov) = state.overlay.write() {
            ov.track_session.user_overrode_sub = true;
            ov.track_session.sub_restored = true;
        }
    }
    subtitle.url = prepared_path.clone();
    state
        .engine
        .add_subtitle(subtitle)
        .await
        .map_err(|e| e.to_string())?;

    let ext_ref = ExternalSubtitleRef {
        url: original_url,
        lang: Some(orig_lang.clone()),
        label: Some(orig_label.clone()),
        source: Some(orig_source),
        addon_name: None,
    };
    let tracks = state.engine.state().await.tracks;
    if let Some(tid) = find_matching_sub_track_id(&tracks, &orig_label, &prepared_path, false) {
        if let Ok(mut ov) = state.overlay.write() {
            ov.track_session
                .loaded_external_subs
                .insert(tid, ext_ref.clone());
        }
    }

    if record_user_preference {
        let sub_pref = SubtitleTrackPreference::from_external_metadata(
            Some(&orig_lang),
            Some(&orig_label),
            orig_source,
            None,
        );
        record_user_subtitle_preference(state, Some(sub_pref), false, Some(ext_ref), false).await;
    }

    emit_state_and_rpc(app, state).await;
    Ok(())
}

/// Loads an on-demand subtitle entry from `ov.available_subtitles` (reusing its `loaded_track_id`
/// if already attached to `mpv`, otherwise downloading/preparing/caching locally first).
pub async fn load_available_subtitle_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    sub_id: &str,
) -> Result<PlaybackState, String> {
    load_available_subtitle_for_seq(app, state, sub_id, None, true).await
}

async fn load_available_subtitle_for_seq(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    sub_id: &str,
    expected_enrich_seq: Option<u64>,
    record_user_preference: bool,
) -> Result<PlaybackState, String> {
    let entry = state
        .overlay
        .read()
        .map_err(|_| "overlay state lock poisoned".to_string())?
        .available_subtitles
        .iter()
        .find(|s| s.id == sub_id)
        .cloned()
        .ok_or_else(|| format!("Subtitle `{sub_id}` not found"))?;

    let ext_ref = ExternalSubtitleRef {
        url: entry.url.clone(),
        lang: Some(entry.lang.clone()),
        label: Some(entry.label.clone()),
        source: Some(entry.source),
        addon_name: entry.addon_name.clone(),
    };

    if let Some(tid) = entry.loaded_track_id {
        let current_tracks = state.engine.state().await.tracks;
        if let Some(seq) = expected_enrich_seq {
            if state.current_stremio_enrich_seq() != seq {
                return Ok(state.compose_playback_state().await);
            }
            if !record_user_preference {
                let user_took_over = state
                    .overlay
                    .read()
                    .map(|ov| {
                        ov.track_session.enrich_seq == seq && ov.track_session.user_overrode_sub
                    })
                    .unwrap_or(false);
                if user_took_over {
                    return Ok(state.compose_playback_state().await);
                }
            }
        }
        if current_tracks
            .iter()
            .any(|t| t.track_type == TrackType::Sub && t.id == tid)
        {
            if record_user_preference {
                if let Ok(mut ov) = state.overlay.write() {
                    ov.track_session.user_overrode_sub = true;
                    ov.track_session.sub_restored = true;
                }
            }
            state
                .engine
                .select_track(TrackType::Sub, Some(tid))
                .await
                .map_err(|e| e.to_string())?;
            if let Ok(mut ov) = state.overlay.write() {
                ov.track_session
                    .loaded_external_subs
                    .insert(tid, ext_ref.clone());
            }
            if record_user_preference {
                let sub_pref = SubtitleTrackPreference::from_external_metadata(
                    Some(&entry.lang),
                    Some(&entry.label),
                    entry.source,
                    entry.addon_name.as_deref(),
                );
                record_user_subtitle_preference(state, Some(sub_pref), false, Some(ext_ref), false)
                    .await;
            }
            emit_state_and_rpc(app, state).await;
            return Ok(state.compose_playback_state().await);
        }
    }

    let prepared_path = download_and_prepare_subtitle(state, &entry.url).await?;
    if let Some(seq) = expected_enrich_seq {
        if state.current_stremio_enrich_seq() != seq {
            return Ok(state.compose_playback_state().await);
        }
        if !record_user_preference {
            let user_took_over = state
                .overlay
                .read()
                .map(|ov| ov.track_session.enrich_seq == seq && ov.track_session.user_overrode_sub)
                .unwrap_or(false);
            if user_took_over {
                return Ok(state.compose_playback_state().await);
            }
        }
    }
    if record_user_preference {
        if let Ok(mut ov) = state.overlay.write() {
            ov.track_session.user_overrode_sub = true;
            ov.track_session.sub_restored = true;
        }
    }

    let sub_input = SubtitleInput {
        url: prepared_path.clone(),
        lang: entry.lang.clone(),
        label: entry.label.clone(),
        is_default: Some(true),
        source: Some(entry.source),
    };
    state
        .engine
        .add_subtitle(sub_input)
        .await
        .map_err(|e| e.to_string())?;

    let tracks = state.engine.state().await.tracks;
    if let Some(tid) = find_matching_sub_track_id(&tracks, &entry.label, &prepared_path, false) {
        let updated_subs = state.overlay.write().ok().map(|mut ov| {
            if let Some(item) = ov.available_subtitles.iter_mut().find(|s| s.id == sub_id) {
                item.loaded_track_id = Some(tid);
            }
            ov.track_session
                .loaded_external_subs
                .insert(tid, ext_ref.clone());
            ov.available_subtitles.clone()
        });
        if let Some(subs) = updated_subs {
            emit_available_subtitles(app, &subs);
        }
    }

    if record_user_preference {
        let sub_pref = SubtitleTrackPreference::from_external_metadata(
            Some(&entry.lang),
            Some(&entry.label),
            entry.source,
            entry.addon_name.as_deref(),
        );
        record_user_subtitle_preference(state, Some(sub_pref), false, Some(ext_ref), false).await;
    }

    emit_state_and_rpc(app, state).await;
    Ok(state.compose_playback_state().await)
}

/// Switches to a multi-language audio track from `ov.available_audio_tracks` (reusing its
/// `loaded_track_id` when already attached to `mpv`, otherwise registering via local chunked proxy
/// if applicable and dynamically attaching via `audio-add`).
pub async fn load_available_audio_track_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    audio_id: &str,
) -> Result<PlaybackState, String> {
    let current_tracks = state.engine.state().await.tracks;
    let selected_mpv_tid = current_tracks
        .iter()
        .find(|t| t.track_type == TrackType::Audio && t.selected)
        .map(|t| t.id);

    let (entry, headers, bound_initial) = {
        let mut ov = state
            .overlay
            .write()
            .map_err(|_| "overlay state lock poisoned".to_string())?;
        let mut bound_initial = false;
        if let Some(sel_tid) = selected_mpv_tid {
            let already_claimed = ov
                .available_audio_tracks
                .iter()
                .any(|a| a.loaded_track_id == Some(sel_tid));
            if !already_claimed {
                if let Some(cur) = ov
                    .available_audio_tracks
                    .iter_mut()
                    .find(|a| a.selected && a.loaded_track_id.is_none())
                {
                    cur.loaded_track_id = Some(sel_tid);
                    bound_initial = true;
                }
            }
        }
        let entry = ov
            .available_audio_tracks
            .iter()
            .find(|a| a.id == audio_id)
            .cloned()
            .ok_or_else(|| format!("Audio track `{audio_id}` not found"))?;
        let headers = ov
            .available_audio_track_headers
            .get(audio_id)
            .cloned()
            .unwrap_or_else(|| ov.available_audio_headers.clone());
        (entry, headers, bound_initial)
    };

    let audio_pref = AudioTrackPreference {
        lang: media_intel::infer_effective_lang(entry.lang.as_deref(), Some(entry.label.as_str())),
        title: Some(entry.label.clone()),
        codec: entry.codec.clone().map(|c| c.to_ascii_lowercase()),
        channels: None,
        is_external: Some(true),
        is_commentary: Some(media_intel::is_commentary_audio(Some(entry.label.as_str()))),
    };

    if let Some(tid) = entry.loaded_track_id {
        if current_tracks
            .iter()
            .any(|t| t.track_type == TrackType::Audio && t.id == tid)
        {
            if let Ok(mut ov) = state.overlay.write() {
                ov.track_session.user_overrode_audio = true;
                ov.track_session.audio_restored = true;
            }
            state
                .engine
                .select_track(TrackType::Audio, Some(tid))
                .await
                .map_err(|e| e.to_string())?;
            let updated = state.overlay.write().ok().map(|mut ov| {
                for item in &mut ov.available_audio_tracks {
                    item.selected = item.id == audio_id;
                }
                ov.available_audio_tracks.clone()
            });
            if let Some(list) = updated {
                emit_available_audio_tracks(app, &list);
            }
            record_user_audio_preference(state, audio_pref).await;
            emit_state_and_rpc(app, state).await;
            return Ok(state.compose_playback_state().await);
        }
    }

    let attach_url = if is_youtube_chunked_proxy_candidate(&entry.url) {
        let rpc_proxy = {
            let guard = state.rpc_server.lock().await;
            guard.as_ref().map(|h| (h.http_url(), h.stream_proxy()))
        };
        if let Some((base_url, proxy)) = rpc_proxy {
            let token = proxy.register(entry.url.clone(), headers);
            proxy.stream_url(&base_url, &token)
        } else {
            entry.url.clone()
        }
    } else {
        entry.url.clone()
    };

    let existing_ids: HashSet<u64> = current_tracks
        .iter()
        .filter(|t| t.track_type == TrackType::Audio)
        .map(|t| t.id)
        .collect();

    if let Ok(mut ov) = state.overlay.write() {
        ov.track_session.user_overrode_audio = true;
        ov.track_session.audio_restored = true;
    }
    state
        .engine
        .add_audio_track(attach_url, Some(entry.label.clone()), entry.lang.clone())
        .await
        .map_err(|e| e.to_string())?;

    let updated_tracks = state.engine.state().await.tracks;
    let new_tid = updated_tracks
        .iter()
        .filter(|t| t.track_type == TrackType::Audio && !existing_ids.contains(&t.id))
        .find(|t| t.selected)
        .or_else(|| {
            updated_tracks
                .iter()
                .rev()
                .find(|t| t.track_type == TrackType::Audio && !existing_ids.contains(&t.id))
        })
        .or_else(|| {
            updated_tracks.iter().rev().find(|t| {
                t.track_type == TrackType::Audio && t.title.as_deref() == Some(entry.label.as_str())
            })
        })
        .map(|t| t.id);

    let updated = state.overlay.write().ok().map(|mut ov| {
        for item in &mut ov.available_audio_tracks {
            if item.id == audio_id {
                if let Some(tid) = new_tid {
                    item.loaded_track_id = Some(tid);
                }
                item.selected = true;
            } else {
                item.selected = false;
            }
        }
        ov.available_audio_tracks.clone()
    });
    if let Some(list) = updated {
        emit_available_audio_tracks(app, &list);
    } else if bound_initial {
        if let Ok(ov) = state.overlay.read() {
            emit_available_audio_tracks(app, &ov.available_audio_tracks);
        }
    }

    record_user_audio_preference(state, audio_pref).await;
    emit_state_and_rpc(app, state).await;
    Ok(state.compose_playback_state().await)
}

/// Persists preferred subtitle language (`"system"`, `"off"`, or canonical lang tag),
/// updates any active Stremio title's saved subtitle preference accordingly, and immediately
/// applies it to active playback when applicable.
pub async fn set_preferred_sub_lang_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    lang: &str,
) -> Result<crate::state::UserPreferencesDto, String> {
    let norm = normalize_sub_lang_code(lang);
    let stored = if norm.is_empty() || norm == "system" {
        None
    } else {
        Some(norm.clone())
    };

    if let Ok(mut ov) = state.overlay.write() {
        ov.preferred_sub_lang = stored.clone();
    }

    {
        let mut store = state.profile_store.lock().await;
        store.set_preferred_sub_lang(stored.as_deref());
    }
    state
        .persist_profile_store_async()
        .await
        .map_err(|e| e.to_string())?;

    // Sync active Stremio title subtitle preference:
    // - `"off"` -> `Disabled`
    // - `"system"` / empty -> clear saved per-title subtitle pref
    // - explicit lang -> language-level `SubtitleTrackPreference`
    let is_stremio_active = state
        .overlay
        .read()
        .map(|ov| ov.track_session.is_stremio_tracked)
        .unwrap_or(false);
    if is_stremio_active {
        if stored.is_none() {
            record_user_subtitle_preference(state, None, true, None, true).await;
        } else if let Some(ref lang_code) = stored {
            let title_sub_pref = SubtitleTrackPreference::from_lang(lang_code);
            record_user_subtitle_preference(state, title_sub_pref, false, None, true).await;
        }
    }

    emit_prefs_changed(app, state);

    let snap = state.engine.state().await;
    if !snap.idle && snap.media.is_some() {
        let effective = state.effective_sub_lang();
        if effective == "off" {
            let _ = state.engine.select_track(TrackType::Sub, None).await;
            emit_state_and_rpc(app, state).await;
        } else {
            let matching_avail = state.overlay.read().ok().and_then(|ov| {
                select_best_available_subtitle(&ov.available_subtitles, &effective)
                    .map(|s| s.id.clone())
            });
            if let Some(sub_id) = matching_avail {
                let _ = load_available_subtitle_for_seq(app, state, &sub_id, None, false).await;
            } else if let Some(track) = snap
                .tracks
                .iter()
                .filter(|t| t.track_type == TrackType::Sub)
                .filter_map(|t| {
                    let t_lang = t.lang.as_deref()?;
                    let score = sub_lang_match_score(t_lang, &effective)?;
                    Some((score, t))
                })
                .max_by_key(|(s, _)| *s)
                .map(|(_, t)| t)
            {
                let _ = state
                    .engine
                    .select_track(TrackType::Sub, Some(track.id))
                    .await;
                emit_state_and_rpc(app, state).await;
            }
        }
    }

    Ok(state.user_preferences_dto())
}

fn is_generic_torrent_folder(raw: &str) -> bool {
    let norm = normalize_series_title_cmp(raw);
    if norm.is_empty() || !norm.chars().any(|c| c.is_alphabetic()) {
        return true;
    }
    if !is_meaningful_series_title(raw) {
        return true;
    }
    if matches!(
        norm.as_str(),
        "specials"
            | "special"
            | "extras"
            | "extra"
            | "featurettes"
            | "bonus"
            | "sample"
            | "samples"
            | "subs"
            | "subtitles"
            | "audio"
            | "media"
            | "downloads"
            | "complete"
    ) {
        return true;
    }
    if let Some(rest) = norm.strip_prefix("season ") {
        if rest
            .split_whitespace()
            .all(|w| w.chars().all(|c| c.is_ascii_digit()))
        {
            return true;
        }
    }
    if let Some(rest) = norm.strip_prefix('s') {
        if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
            return true;
        }
    }
    false
}

fn extract_parent_dir_hints(file_path: &str) -> Vec<String> {
    let parts: Vec<&str> = file_path
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() <= 1 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for seg in parts[..parts.len() - 1].iter().rev() {
        if is_usable_media_hint(seg)
            && !is_generic_torrent_folder(seg)
            && !out.iter().any(|existing: &String| existing == seg)
        {
            out.push((*seg).to_string());
        }
    }
    out
}

fn is_usable_media_hint(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && !trimmed.starts_with("http://")
        && !trimmed.starts_with("https://")
        && trimmed.chars().any(|c| c.is_alphabetic())
}

fn is_meaningful_series_title(title: &str) -> bool {
    let normalized = normalize_series_title_cmp(title);
    if normalized.is_empty() || !normalized.chars().any(|c| c.is_alphabetic()) {
        return false;
    }
    let alpha_only: String = normalized
        .split_whitespace()
        .filter(|w| !w.chars().all(|c| c.is_ascii_digit()))
        .collect::<Vec<_>>()
        .join(" ");
    if alpha_only.is_empty() {
        return false;
    }
    !matches!(
        alpha_only.as_str(),
        "stream"
            | "streams"
            | "video"
            | "videos"
            | "movie"
            | "movies"
            | "series"
            | "episode"
            | "episodes"
            | "file"
            | "play"
            | "player"
            | "playlist"
            | "default"
            | "unknown"
            | "untitled"
            | "clip"
            | "channel"
            | "stremio"
            | "direct stream"
    )
}

fn normalize_series_title_cmp(input: &str) -> String {
    input
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_leading_article_cmp(s: &str) -> &str {
    for prefix in ["the ", "a ", "an "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    s
}

fn is_word_bounded_match(needle: &str, haystack: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(needle) {
        let start = offset + pos;
        let end = start + needle.len();
        let before_ok = start == 0 || bytes[start - 1] == b' ';
        let after_ok = end == bytes.len() || bytes[end] == b' ';
        if before_ok && after_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn is_series_library_item(item: &StremioLibraryItem) -> bool {
    if item.removed {
        return false;
    }
    match item.media_type.as_deref().map(str::trim) {
        Some(t) if t.eq_ignore_ascii_case("series") || t.eq_ignore_ascii_case("anime") => true,
        Some(t) if t.eq_ignore_ascii_case("movie") => false,
        _ => item
            .state
            .video_id
            .as_deref()
            .and_then(parse_stremio_video_id)
            .is_some(),
    }
}

fn is_movie_library_item(item: &StremioLibraryItem) -> bool {
    !item.removed
        && item
            .media_type
            .as_deref()
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("movie"))
}

fn parse_library_item_timestamp(item: &StremioLibraryItem) -> Option<chrono::DateTime<Utc>> {
    item.state
        .last_watched
        .as_deref()
        .or(item.mtime.as_deref())
        .or(item.ctime.as_deref())
        .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw.trim()).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

fn match_library_item_by_titles_scored<F>(
    items: &[StremioLibraryItem],
    parsed_titles: &[(String, Option<u32>)],
    has_episode_hint: bool,
    predicate: F,
) -> Option<(StremioLibraryItem, (i32, i32, i64))>
where
    F: Fn(&StremioLibraryItem) -> bool,
{
    let norm_targets: Vec<String> = parsed_titles
        .iter()
        .map(|(t, _)| normalize_series_title_cmp(t))
        .filter(|s| !s.is_empty())
        .collect();
    if norm_targets.is_empty() {
        return None;
    }
    let min_score = if has_episode_hint { 70 } else { 90 };

    items
        .iter()
        .filter(|item| predicate(item))
        .filter_map(|item| {
            let item_name = item.name.as_deref()?;
            let norm_item = normalize_series_title_cmp(item_name);
            if norm_item.is_empty() {
                return None;
            }
            let item_no_art = strip_leading_article_cmp(&norm_item);
            let best_score = norm_targets
                .iter()
                .map(|target| {
                    if norm_item == *target {
                        100
                    } else {
                        let target_no_art = strip_leading_article_cmp(target);
                        if !item_no_art.is_empty() && item_no_art == target_no_art {
                            90
                        } else {
                            let (shorter, longer) = if norm_item.len() <= target.len() {
                                (norm_item.as_str(), target.as_str())
                            } else {
                                (target.as_str(), norm_item.as_str())
                            };
                            if is_word_bounded_match(shorter, longer)
                                && shorter.len().saturating_mul(100) / longer.len().max(1) >= 65
                            {
                                70
                            } else {
                                0
                            }
                        }
                    }
                })
                .max()
                .unwrap_or(0);

            if best_score < min_score {
                return None;
            }
            let ts = parse_library_item_timestamp(item)
                .map(|dt| dt.timestamp())
                .unwrap_or(i64::MIN);
            let canonical_bonus = i32::from(
                item.id.starts_with("tt") || item.id.to_ascii_lowercase().starts_with("kitsu:"),
            );
            Some((item.clone(), (best_score, canonical_bonus, ts)))
        })
        .max_by_key(|(_, key)| *key)
}

fn match_movie_library_item_by_titles(
    items: &[StremioLibraryItem],
    parsed_titles: &[(String, Option<u32>)],
    relaxed_threshold: bool,
) -> Option<(StremioLibraryItem, (i32, i32, i64))> {
    match_library_item_by_titles_scored(
        items,
        parsed_titles,
        relaxed_threshold,
        is_movie_library_item,
    )
}

fn find_recent_stremio_series_library_item(
    items: &[StremioLibraryItem],
    now: chrono::DateTime<Utc>,
    max_age_secs: i64,
) -> Option<StremioLibraryItem> {
    items
        .iter()
        .filter(|item| is_series_library_item(item))
        .filter_map(|item| {
            let ts = parse_library_item_timestamp(item)?;
            let age_secs = now.signed_duration_since(ts).num_seconds();
            if (-60..=max_age_secs).contains(&age_secs) {
                Some((ts, item.clone()))
            } else {
                None
            }
        })
        .max_by_key(|(ts, _)| *ts)
        .map(|(_, item)| item)
}

fn find_recent_stremio_movie_library_item(
    items: &[StremioLibraryItem],
    now: chrono::DateTime<Utc>,
    max_age_secs: i64,
) -> Option<StremioLibraryItem> {
    items
        .iter()
        .filter(|item| is_movie_library_item(item))
        .filter_map(|item| {
            let ts = parse_library_item_timestamp(item)?;
            let age_secs = now.signed_duration_since(ts).num_seconds();
            if (-60..=max_age_secs).contains(&age_secs) {
                Some((ts, item.clone()))
            } else {
                None
            }
        })
        .max_by_key(|(ts, _)| *ts)
        .map(|(_, item)| item)
}

/// Re-runs Stremio context enrichment on the currently active media (e.g. immediately after signing in).
pub async fn refresh_stremio_context_for_active_media(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
) {
    let enrich_seq = state.bump_stremio_enrich_seq();
    let composed = state.compose_playback_state().await;
    let Some(media) = composed.media else {
        return;
    };
    let youtube_id = state
        .overlay
        .read()
        .ok()
        .and_then(|ov| ov.active_youtube_id.clone())
        .or_else(|| extract_youtube_id_from_url(&media.url));
    enrich_loaded_media_with_seq(app, state, &media, youtube_id, true, enrich_seq).await;
}

/// Applies `WindowMode` to the native `OverlayHost` and Tauri window state.
pub async fn apply_window_mode(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    mode: WindowMode,
) -> Result<(), String> {
    if !matches!(mode, WindowMode::GameHook) {
        let had_attached_game = state
            .game_hook
            .lock()
            .ok()
            .is_some_and(|hook| hook.attached_game().is_some());
        if had_attached_game {
            state.bump_game_watch_seq();
            if let Ok(mut hook) = state.game_hook.lock() {
                let _ = hook.detach();
            }
            if let Ok(mut ov) = state.overlay.write() {
                ov.attached_game = None;
            }
        }
        apply_game_click_through(app, state, false);
    }

    {
        let mut host = state
            .overlay_host
            .lock()
            .map_err(|_| "overlay host lock poisoned".to_string())?;
        host.set_window_mode(to_overlay_window_mode(mode))
            .map_err(|e| e.to_string())?;
    }

    let topmost = matches!(mode, WindowMode::Overlay | WindowMode::GameHook);
    if let Ok(mut ov) = state.overlay.write() {
        ov.window_mode = mode;
        ov.always_on_top = topmost;
    }

    if let Some(app_handle) = app {
        if let Some(win) = app_handle.get_webview_window("main") {
            let _ = win.set_always_on_top(topmost);
            let _ = win.set_fullscreen(matches!(mode, WindowMode::Fullscreen));
            let _ = win.set_decorations(false);
        }
    }

    state.broadcast_rpc(RpcEvent::WindowModeChanged { mode });
    emit_state_and_rpc(app, state).await;
    state.mark_preferences_dirty();
    emit_prefs_changed(app, state);
    Ok(())
}

/// Applies uniform opacity (`0.15..=1.0`) to the native `OverlayHost`.
pub async fn apply_opacity(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    opacity: f64,
) -> Result<(), String> {
    if !opacity.is_finite() || !(OPACITY_MIN..=OPACITY_MAX).contains(&opacity) {
        return Err(format!(
            "opacity must be between {OPACITY_MIN} and {OPACITY_MAX}"
        ));
    }

    {
        let mut host = state
            .overlay_host
            .lock()
            .map_err(|_| "overlay host lock poisoned".to_string())?;
        host.set_opacity(opacity as f32)
            .map_err(|e| e.to_string())?;
    }

    if let Ok(mut ov) = state.overlay.write() {
        ov.opacity = opacity;
    }

    emit_state_and_rpc(app, state).await;
    state.mark_preferences_dirty();
    emit_prefs_changed(app, state);
    Ok(())
}

/// Applies always-on-top posture to both `OverlayHost` and the Tauri `main` window.
pub async fn apply_always_on_top(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    always_on_top: bool,
) -> Result<(), String> {
    {
        let mut host = state
            .overlay_host
            .lock()
            .map_err(|_| "overlay host lock poisoned".to_string())?;
        host.set_always_on_top(always_on_top)
            .map_err(|e| e.to_string())?;
    }
    if let Ok(mut ov) = state.overlay.write() {
        ov.always_on_top = always_on_top;
    }
    if let Some(app_handle) = app {
        if let Some(win) = app_handle.get_webview_window("main") {
            let _ = win.set_always_on_top(always_on_top);
        }
        if let Some(web_win) = app_handle.get_webview_window("web-player") {
            let _ = web_win.set_always_on_top(always_on_top);
        }
    }
    state.mark_preferences_dirty();
    emit_prefs_changed(app, state);
    Ok(())
}

/// Updates and persists the Hold-to-Boost speed multiplier.
pub async fn apply_hold_boost_multiplier(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    multiplier: f64,
) -> Result<f64, String> {
    if !multiplier.is_finite() {
        return Err("hold boost multiplier must be finite".to_string());
    }
    let clamped = multiplier.clamp(HOLD_BOOST_MIN, HOLD_BOOST_MAX);
    let tr = {
        let mut skipper = state
            .silence_skipper
            .lock()
            .map_err(|_| "silence skipper lock poisoned".to_string())?;
        skipper.set_hold_boost_multiplier(clamped)
    };
    if let Ok(mut ov) = state.overlay.write() {
        ov.hold_boost_multiplier = clamped;
    }
    if tr.speed_changed {
        state
            .engine
            .set_effective_speed(
                tr.new_effective_speed,
                tr.state.silence_active,
                tr.state.hold_boost_active,
            )
            .await
            .map_err(|e| e.to_string())?;
        state.broadcast_rpc(RpcEvent::Speed {
            speed: tr.state.base_speed,
            effective_speed: tr.new_effective_speed,
            silence_active: Some(tr.state.silence_active),
            hold_boost_active: Some(tr.state.hold_boost_active),
        });
        emit_state_and_rpc(app, state).await;
    }
    state.mark_preferences_dirty();
    emit_prefs_changed(app, state);
    Ok(clamped)
}

/// Updates the `MediaEngine` buffering preset and persists user preferences.
pub async fn apply_buffer_preset(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    preset: BufferPreset,
) -> Result<(), String> {
    state
        .engine
        .set_buffer_preset(preset)
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(mut ov) = state.overlay.write() {
        ov.buffer_preset = preset;
    }
    state.mark_preferences_dirty();
    emit_prefs_changed(app, state);
    Ok(())
}

/// Updates segment auto-skip preferences and marks preferences dirty.
pub fn apply_skip_preferences(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    prefs: SkipPreferences,
) {
    if let Ok(mut guard) = state.skip_prefs.write() {
        *guard = prefs.clone();
    }
    if let Ok(mut tracker) = state.segment_tracker.lock() {
        tracker.set_auto_skip_categories(prefs.auto_skip_categories.iter().copied());
    }
    state.mark_preferences_dirty();
    emit_prefs_changed(app, state);
}

/// Converts raw Tauri monitor geometry into a cross-platform [`MonitorWorkArea`].
pub fn monitor_work_area_from_parts(
    id: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale_factor: f64,
    is_primary: bool,
) -> MonitorWorkArea {
    let safe_scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let dpi = (safe_scale * 96.0).round().clamp(1.0, 960.0) as u32;
    let rect = Rect::new(
        x,
        y,
        i32::try_from(width).unwrap_or(1920),
        i32::try_from(height).unwrap_or(1080),
    );
    MonitorWorkArea {
        id,
        work_area: rect,
        monitor_area: rect,
        dpi,
        scale_factor: safe_scale,
        is_primary,
    }
}

/// Enumerates monitors cross-platform using Win32 taskbar-aware work areas on Windows
/// and Tauri's `available_monitors()` on macOS/Linux.
pub fn enumerate_tauri_monitors(app: &AppHandle) -> Vec<MonitorWorkArea> {
    #[cfg(target_os = "windows")]
    {
        if let Ok(monitors) = overlay_win32::enumerate_monitors() {
            if !monitors.is_empty() {
                return monitors;
            }
        }
    }

    let Some(main_win) = app.get_webview_window("main") else {
        return Vec::new();
    };
    let primary_name = main_win
        .primary_monitor()
        .ok()
        .flatten()
        .and_then(|m| m.name().cloned());
    let Ok(monitors) = main_win.available_monitors() else {
        return Vec::new();
    };

    monitors
        .into_iter()
        .enumerate()
        .map(|(idx, m)| {
            let pos = m.position();
            let size = m.size();
            let name = m
                .name()
                .cloned()
                .unwrap_or_else(|| format!("monitor-{idx}"));
            let is_primary = primary_name
                .as_deref()
                .map(|p| p == name)
                .unwrap_or(idx == 0);
            monitor_work_area_from_parts(
                name,
                pos.x,
                pos.y,
                size.width,
                size.height,
                m.scale_factor(),
                is_primary,
            )
        })
        .collect()
}

fn normalize_inspector_tab(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "speed" => Some("speed"),
        "transform" => Some("transform"),
        "color" => Some("color"),
        "audio" => Some("audio"),
        "tracks" => Some("tracks"),
        "queue" => Some("queue"),
        "sync" => Some("sync"),
        "overlay" => Some("overlay"),
        "keys" => Some("keys"),
        "episodes" => Some("episodes"),
        "players" => Some("players"),
        _ => None,
    }
}

/// Builds the initial WebView2 URL for the `inspector` window, encoding any valid tab so
/// cold-start launches open directly on the requested tab before IPC events arrive.
pub fn build_inspector_window_url(tab: Option<&str>, fallback_tab: &str) -> String {
    let validated = match tab {
        Some(explicit) => normalize_inspector_tab(explicit),
        None => normalize_inspector_tab(fallback_tab),
    };
    match validated {
        Some(t) => format!("index.html?window=inspector&tab={t}"),
        None => "index.html?window=inspector".to_string(),
    }
}

/// Positions and shows/hides the side-anchored `inspector` popover window next to `main`,
/// lazily constructing the WebView2 window only on first `open == true`.
pub fn sync_inspector_window(
    app: &AppHandle,
    state: &Arc<AppState>,
    open: bool,
    tab: Option<String>,
) -> Result<(), String> {
    let effective_tab = if let Ok(mut ov) = state.overlay.write() {
        ov.inspector_open = open;
        if let Some(ref t) = tab {
            ov.inspector_tab = normalize_inspector_tab(t)
                .map(str::to_string)
                .unwrap_or_else(|| t.clone());
        }
        ov.inspector_tab.clone()
    } else {
        tab.clone().unwrap_or_else(|| "speed".to_string())
    };

    if !open {
        if let Some(inspector) = app.get_webview_window("inspector") {
            let _ = inspector.hide();
        }
        let _ = app.emit(
            "floatplay://inspector-changed",
            InspectorChangedPayload { open, tab },
        );
        return Ok(());
    }

    let inspector_url = build_inspector_window_url(tab.as_deref(), &effective_tab);
    let inspector = match app.get_webview_window("inspector") {
        Some(existing) => existing,
        None => WebviewWindowBuilder::new(app, "inspector", WebviewUrl::App(inspector_url.into()))
            .title("FloatPlay Inspector")
            .inner_size(340.0, 440.0)
            .resizable(false)
            .decorations(false)
            .transparent(true)
            .always_on_top(true)
            .skip_taskbar(true)
            .shadow(false)
            .visible(false)
            .build()
            .map_err(|e| format!("failed to build inspector window: {e}"))?,
    };

    if let Some(main_win) = app.get_webview_window("main") {
        if let (Ok(pos), Ok(size)) = (main_win.outer_position(), main_win.outer_size()) {
            let overlay_rect = Rect::new(
                pos.x,
                pos.y,
                i32::try_from(size.width).unwrap_or(480),
                i32::try_from(size.height).unwrap_or(270),
            );
            let monitors = enumerate_tauri_monitors(app);
            let placement =
                compute_inspector_bounds(overlay_rect, &monitors, &SnapConfig::default());
            let _ = inspector.set_position(Position::Physical(PhysicalPosition::new(
                placement.bounds.x,
                placement.bounds.y,
            )));
            let _ = inspector.set_size(Size::Physical(PhysicalSize::new(
                u32::try_from(placement.bounds.width.max(200)).unwrap_or(340),
                u32::try_from(placement.bounds.height.max(200)).unwrap_or(440),
            )));
        }
    }
    let excluded = state
        .overlay
        .read()
        .map(|ov| ov.exclude_from_capture)
        .unwrap_or(false);
    crate::web_player::apply_window_affinity_by_label(app, "inspector", excluded);
    let _ = inspector.show();
    let _ = inspector.set_always_on_top(true);
    let _ = inspector.set_focus();

    let _ = app.emit(
        "floatplay://inspector-changed",
        InspectorChangedPayload { open, tab },
    );
    Ok(())
}

/// Repositions the `inspector` window beside `main` if it is currently open.
pub fn reposition_inspector_if_open(app: &AppHandle, state: &Arc<AppState>) {
    let is_open = state
        .overlay
        .read()
        .map(|ov| ov.inspector_open)
        .unwrap_or(false);
    if !is_open {
        return;
    }

    let Some(main_win) = app.get_webview_window("main") else {
        return;
    };
    let Some(inspector) = app.get_webview_window("inspector") else {
        return;
    };
    if let (Ok(pos), Ok(size)) = (main_win.outer_position(), main_win.outer_size()) {
        let overlay_rect = Rect::new(
            pos.x,
            pos.y,
            i32::try_from(size.width).unwrap_or(480),
            i32::try_from(size.height).unwrap_or(270),
        );
        let monitors = enumerate_tauri_monitors(app);
        let placement = compute_inspector_bounds(overlay_rect, &monitors, &SnapConfig::default());
        let _ = inspector.set_position(Position::Physical(PhysicalPosition::new(
            placement.bounds.x,
            placement.bounds.y,
        )));
    }
}

/// Toggles visibility of the `main` overlay window (global show/hide hotkey & tray menu).
pub fn toggle_main_visibility(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let visible = win.is_visible().unwrap_or(true);
        if visible {
            let _ = win.hide();
            if let Some(state) = app.try_state::<Arc<AppState>>() {
                if let Ok(mut host) = state.overlay_host.lock() {
                    let _ = host.set_visible(false);
                }
            }
            if let Some(inspector) = app.get_webview_window("inspector") {
                let _ = inspector.hide();
            }
            if let Some(web_win) = app.get_webview_window("web-player") {
                let _ = web_win.hide();
            }
        } else {
            let click_through = app
                .try_state::<Arc<AppState>>()
                .and_then(|s| s.overlay_host.lock().ok().map(|h| h.is_click_through()))
                .unwrap_or(false);
            let _ = win.show();
            let _ = win.unminimize();
            if !click_through {
                let _ = win.set_focus();
            }
            let is_webview = app
                .try_state::<Arc<AppState>>()
                .and_then(|s| {
                    s.overlay
                        .read()
                        .ok()
                        .map(|ov| ov.playback_backend == PlaybackBackend::Webview)
                })
                .unwrap_or(false);
            if is_webview {
                if let Some(web_win) = app.get_webview_window("web-player") {
                    let _ = web_win.show();
                }
            } else if let Some(state) = app.try_state::<Arc<AppState>>() {
                if let Ok(mut host) = state.overlay_host.lock() {
                    let _ = host.set_visible(true);
                }
            }
        }
    }
}

/// Applies or clears click-through input routing on both the backing video surface
/// and the overlay WebView windows (`main` and `web-player`).
pub fn apply_game_click_through(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    click_through: bool,
) {
    if let Ok(mut host) = state.overlay_host.lock() {
        let _ = host.set_click_through(click_through);
    }
    if let Some(app_handle) = app {
        for label in ["main", "web-player"] {
            if let Some(win) = app_handle.get_webview_window(label) {
                let _ = win.set_ignore_cursor_events(click_through);
            }
        }
    }
}

/// Detaches any attached game overlay, restores cursor input & `Overlay` window mode,
/// and broadcasts updated playback state across Tauri windows and local RPC clients.
pub async fn detach_game_overlay_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
) -> Result<PlaybackState, String> {
    state.bump_game_watch_seq();
    {
        let mut hook = state
            .game_hook
            .lock()
            .map_err(|_| "game hook lock poisoned".to_string())?;
        hook.detach().map_err(|e| e.to_string())?;
    }
    apply_game_click_through(app, state, false);
    {
        let mut host = state
            .overlay_host
            .lock()
            .map_err(|_| "overlay host lock poisoned".to_string())?;
        let _ = host.set_window_mode(to_overlay_window_mode(WindowMode::Overlay));
    }
    if let Some(app_handle) = app {
        if let Some(win) = app_handle.get_webview_window("main") {
            let _ = win.set_always_on_top(true);
            let _ = win.set_decorations(false);
        }
    }
    if let Ok(mut ov) = state.overlay.write() {
        ov.attached_game = None;
        if ov.window_mode == WindowMode::GameHook {
            ov.window_mode = WindowMode::Overlay;
        }
        ov.last_error = None;
    }
    state.broadcast_rpc(RpcEvent::WindowModeChanged {
        mode: WindowMode::Overlay,
    });
    let composed = state.compose_playback_state().await;
    if let Some(app_handle) = app {
        let _ = app_handle.emit("floatplay://state", &composed);
    }
    state.broadcast_rpc(RpcEvent::State {
        state: state.rpc_playback_state(composed.clone()),
    });
    Ok(composed)
}

/// Watches the attached game process and keeps the FloatPlay overlay above the
/// focused game window, automatically detaching if the game closes.
pub fn spawn_game_overlay_watcher(
    app: AppHandle,
    state: Arc<AppState>,
    attached_pid: u32,
    watch_seq: u64,
) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(750));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;

        loop {
            interval.tick().await;
            if state.current_game_watch_seq() != watch_seq {
                break;
            }

            let still_alive = state
                .game_hook
                .lock()
                .map(|hook| {
                    hook.attached_game().is_some_and(|g| g.pid == attached_pid)
                        && hook.is_attached_process_alive()
                })
                .unwrap_or(false);

            if !still_alive {
                info!(
                    pid = attached_pid,
                    "attached game exited; detaching game overlay"
                );
                let _ = detach_game_overlay_internal(Some(&app), &state).await;
                break;
            }

            let main_visible = app
                .get_webview_window("main")
                .and_then(|w| w.is_visible().ok())
                .unwrap_or(false);
            if main_visible && overlay_win32::foreground_window_pid() == Some(attached_pid) {
                if let Ok(mut host) = state.overlay_host.lock() {
                    let _ = host.reassert_topmost();
                }
                if let Some(web_win) = app.get_webview_window("web-player") {
                    let _ = web_win.set_always_on_top(true);
                    crate::web_player::sync_web_player_bounds(&app, &state);
                }
            }
        }
    });
}

/// Toggles in-game cursor/HUD input capture when attached via `overlay_win32`,
/// or toggles main overlay focus/visibility when not attached.
pub fn handle_game_cursor_hotkey(app: &AppHandle, state: &Arc<AppState>) {
    let toggled = {
        if let Ok(mut hook) = state.game_hook.lock() {
            if hook.attached_game().is_some() {
                hook.toggle_input_mode()
                    .ok()
                    .map(|mode| (mode, hook.target_window_hwnd()))
            } else {
                None
            }
        } else {
            None
        }
    };

    if let Some((mode, target_hwnd)) = toggled {
        let pass_through = matches!(mode, overlay_win32::InGameInputMode::PassThrough);
        apply_game_click_through(Some(app), state, pass_through);
        info!(?mode, pass_through, "Toggled in-game overlay input mode");
        if let Some(win) = app.get_webview_window("main") {
            if !pass_through {
                let _ = win.show();
                let _ = win.set_focus();
            }
        }
        if pass_through {
            if let Some(hwnd) = target_hwnd {
                let _ = overlay_win32::focus_window_hwnd(hwnd);
            }
            if let Ok(mut host) = state.overlay_host.lock() {
                let _ = host.reassert_topmost();
            }
        }
        return;
    }

    // Fallback when not hooked into an exclusive fullscreen game: toggle HUD focus/visibility.
    if let Some(win) = app.get_webview_window("main") {
        if win.is_visible().unwrap_or(false) {
            let _ = win.set_focus();
        } else {
            let _ = win.show();
            let _ = win.set_focus();
        }
    }
}

/// `local_rpc::PlayerControlBridge` backed by [`AppState`] and [`AppHandle`].
pub struct HostRpcBridge {
    pub state: Arc<AppState>,
    pub app: Option<AppHandle>,
}

impl HostRpcBridge {
    pub fn new(state: Arc<AppState>, app: Option<AppHandle>) -> Self {
        Self { state, app }
    }
}

#[async_trait]
impl PlayerControlBridge for HostRpcBridge {
    async fn state(&self) -> Result<PlaybackState, LocalRpcError> {
        let composed = self.state.compose_playback_state().await;
        Ok(self.state.rpc_playback_state(composed))
    }

    async fn open_media(&self, payload: OpenMediaPayload) -> Result<(), LocalRpcError> {
        open_media_unified_with_options(
            self.app.as_ref(),
            &self.state,
            payload,
            false,
            false,
            None,
            Vec::new(),
            None,
            false,
            true,
        )
        .await
        .map(|_| ())
        .map_err(LocalRpcError::PlayerControl)
    }

    async fn open_ytdlp_media(
        &self,
        original: OpenMediaPayload,
        resolved: YtDlpMediaInfo,
    ) -> Result<(), LocalRpcError> {
        let youtube_id = resolved.youtube_id.clone();
        let chapters = resolved.chapters.clone();
        let origin_url_hint = resolved
            .webpage_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !is_ephemeral_stream_url(s))
            .map(str::to_string)
            .or_else(|| {
                let raw = original.url.trim();
                (!raw.is_empty() && !is_ephemeral_stream_url(raw)).then(|| raw.to_string())
            });
        let mut merged = resolved.to_open_media_payload(
            original.headers.as_ref(),
            original.start_time_sec,
            original.source_origin,
        );
        if merged.title.is_none() {
            merged.title = original.title;
        }
        if let Some(orig_subs) = original.subtitles {
            let mut subs = merged.subtitles.unwrap_or_default();
            subs.extend(orig_subs);
            merged.subtitles = Some(subs);
        }
        merged.imdb_id = original.imdb_id;
        merged.media_type = original.media_type;
        merged.season = original.season;
        merged.episode = original.episode;
        merged.is_live = resolved.is_live || original.is_live;
        if merged.is_live {
            merged.start_time_sec = None;
        }

        let duration_hint_sec = resolved.duration_sec;
        let audio_tracks = resolved.audio_tracks.clone();
        open_media_unified_impl(
            self.app.as_ref(),
            &self.state,
            merged,
            OpenMediaUnifiedOptions {
                extract_with_ytdlp: false,
                persist_resolve_with_ytdlp: true,
                allow_file_url: false,
                youtube_id_hint: youtube_id,
                preloaded_chapters: chapters,
                preloaded_audio_tracks: audio_tracks,
                origin_url_hint,
                duration_hint_sec,
                start_paused: false,
                mark_explicit: true,
            },
        )
        .await
        .map(|_| ())
        .map_err(LocalRpcError::PlayerControl)
    }

    async fn add_to_queue(
        &self,
        payload: OpenMediaPayload,
        resolve_with_ytdlp: Option<bool>,
        play_next: bool,
        thumbnail_url: Option<String>,
        duration_sec: Option<f64>,
    ) -> Result<usize, LocalRpcError> {
        let dto = crate::queue::enqueue_item(
            self.app.as_ref(),
            &self.state,
            payload,
            resolve_with_ytdlp,
            play_next,
            duration_sec,
            thumbnail_url,
            false,
        )
        .await
        .map_err(LocalRpcError::InvalidPayload)?;
        Ok(dto.items.iter().filter(|item| !item.played).count())
    }

    async fn queue_length(&self) -> Result<usize, LocalRpcError> {
        let dto = crate::queue::get_queue_state(&self.state).await;
        Ok(dto.items.iter().filter(|item| !item.played).count())
    }

    async fn set_paused(&self, paused: bool) -> Result<(), LocalRpcError> {
        if self.state.watch_together.is_host_only_guest() {
            self.state.watch_together.notify_host_only_blocked().await;
            return Err(LocalRpcError::PlayerControl(
                "Host-only controls are active".to_string(),
            ));
        }
        self.state.engine.set_paused(paused).await?;
        if self.state.watch_together.is_active() {
            let pos = self.state.engine.state().await.time_pos_sec;
            self.state
                .watch_together
                .on_local_pause_changed(paused, pos)
                .await;
        }
        emit_state_and_rpc(self.app.as_ref(), &self.state).await;
        Ok(())
    }

    async fn toggle_pause(&self) -> Result<bool, LocalRpcError> {
        if self.state.watch_together.is_host_only_guest() {
            self.state.watch_together.notify_host_only_blocked().await;
            return Err(LocalRpcError::PlayerControl(
                "Host-only controls are active".to_string(),
            ));
        }
        let next = self.state.engine.toggle_pause().await?;
        if self.state.watch_together.is_active() {
            let pos = self.state.engine.state().await.time_pos_sec;
            self.state
                .watch_together
                .on_local_pause_changed(next, pos)
                .await;
        }
        emit_state_and_rpc(self.app.as_ref(), &self.state).await;
        Ok(next)
    }

    async fn seek(&self, time_sec: f64, relative: bool) -> Result<(), LocalRpcError> {
        if self.state.watch_together.is_host_only_guest() {
            self.state.watch_together.notify_host_only_blocked().await;
            return Err(LocalRpcError::PlayerControl(
                "Host-only controls are active".to_string(),
            ));
        }
        let prev = if self.state.watch_together.is_active() {
            Some(self.state.engine.state().await)
        } else {
            None
        };
        self.state.engine.seek(time_sec, relative).await?;
        if let Some(prev_snap) = prev {
            let target = if relative {
                (prev_snap.time_pos_sec + time_sec).max(0.0)
            } else {
                time_sec.max(0.0)
            };
            self.state
                .watch_together
                .on_local_seek(target, prev_snap.paused)
                .await;
        }
        Ok(())
    }

    async fn frame_step(&self, direction: FrameStepDirection) -> Result<(), LocalRpcError> {
        self.state.engine.frame_step(direction).await?;
        emit_state_and_rpc(self.app.as_ref(), &self.state).await;
        Ok(())
    }

    async fn apply_modifiers(
        &self,
        patch: PartialVideoModifiers,
    ) -> Result<VideoModifiers, LocalRpcError> {
        apply_modifiers_internal(self.app.as_ref(), &self.state, patch)
            .await
            .map_err(LocalRpcError::PlayerControl)
    }

    async fn reset_modifiers(&self) -> Result<VideoModifiers, LocalRpcError> {
        reset_modifiers_internal(self.app.as_ref(), &self.state)
            .await
            .map_err(LocalRpcError::PlayerControl)
    }

    async fn set_window_mode(&self, mode: WindowMode) -> Result<(), LocalRpcError> {
        apply_window_mode(self.app.as_ref(), &self.state, mode)
            .await
            .map_err(LocalRpcError::PlayerControl)
    }

    async fn set_opacity(&self, opacity: f64) -> Result<(), LocalRpcError> {
        apply_opacity(self.app.as_ref(), &self.state, opacity)
            .await
            .map_err(LocalRpcError::InvalidRequest)
    }

    async fn select_track(
        &self,
        track_type: TrackType,
        track_id: Option<u64>,
    ) -> Result<(), LocalRpcError> {
        select_track_internal(self.app.as_ref(), &self.state, track_type, track_id)
            .await
            .map_err(LocalRpcError::PlayerControl)
    }

    async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), LocalRpcError> {
        add_subtitle_prepared(self.app.as_ref(), &self.state, subtitle)
            .await
            .map_err(LocalRpcError::PlayerControl)
    }

    async fn close_media(&self) -> Result<(), LocalRpcError> {
        close_media_internal(self.app.as_ref(), &self.state)
            .await
            .map_err(LocalRpcError::PlayerControl)
    }

    async fn exit_app(&self) -> Result<(), LocalRpcError> {
        close_media_internal(self.app.as_ref(), &self.state)
            .await
            .map_err(LocalRpcError::PlayerControl)?;
        if let Some(app) = self.app.as_ref() {
            crate::begin_graceful_shutdown(app);
        }
        Ok(())
    }

    fn subscribe_events(&self) -> broadcast::Receiver<RpcEvent> {
        self.state.rpc_events_tx.subscribe()
    }
}

/// Spawns the background loop forwarding `EngineEvent`s, SilenceSkipper 40ms guards,
/// A-B loop bounds, SegmentSkipTracker auto-skips, and local resume persistence.
pub fn spawn_engine_event_loop(app: AppHandle, state: Arc<AppState>) {
    let mut engine_rx = state.engine.subscribe_events();

    tauri::async_runtime::spawn(async move {
        let mut guard_tick = tokio::time::interval(Duration::from_millis(25));
        guard_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                recv = engine_rx.recv() => {
                    match recv {
                        Ok(event) => {
                            handle_engine_event(&app, &state, event).await;
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(skipped, "desktop engine event forwarder lagged");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = guard_tick.tick() => {
                    if state.watch_together.is_active() {
                        continue;
                    }
                    let transition = {
                        let Ok(mut skipper) = state.silence_skipper.lock() else {
                            continue;
                        };
                        if skipper.is_speech_return_pending() {
                            let tr = skipper.tick(Instant::now());
                            if tr.speed_changed { Some(tr) } else { None }
                        } else {
                            None
                        }
                    };
                    if let Some(tr) = transition {
                        let _ = state.engine.set_effective_speed(
                            tr.new_effective_speed,
                            tr.state.silence_active,
                            tr.state.hold_boost_active,
                        ).await;
                        state.broadcast_rpc(RpcEvent::Speed {
                            speed: tr.state.base_speed,
                            effective_speed: tr.new_effective_speed,
                            silence_active: Some(tr.state.silence_active),
                            hold_boost_active: Some(tr.state.hold_boost_active),
                        });
                        emit_state_and_rpc(Some(&app), &state).await;
                    }
                }
            }
        }
    });
}

/// Evaluates pending timeline skip segments only when `auto_skip_enabled` is explicitly `true`.
pub fn evaluate_auto_skip_if_enabled(
    state: &AppState,
    time_pos_sec: f64,
) -> Option<media_intel::SkipAction> {
    let prefs = state
        .skip_prefs
        .read()
        .map(|p| p.clone())
        .unwrap_or_default();
    if !prefs.auto_skip_enabled {
        return None;
    }
    let mut tracker = state.segment_tracker.lock().ok()?;
    tracker.evaluate_filtered(time_pos_sec, |seg| match seg.source {
        mpv_bridge::SkipSegmentSource::Sponsorblock => prefs.sponsor_block_enabled,
        mpv_bridge::SkipSegmentSource::Aniskip => prefs.ani_skip_enabled,
        mpv_bridge::SkipSegmentSource::Introdb => prefs.intro_db_enabled,
        mpv_bridge::SkipSegmentSource::Chapter => prefs.chapter_auto_skip_enabled,
        mpv_bridge::SkipSegmentSource::Manual => true,
    })
}

async fn handle_engine_event(app: &AppHandle, state: &Arc<AppState>, event: EngineEvent) {
    process_engine_event(Some(app), state, event).await;
}

/// Processes a [`MediaEngine`] event and emits updates to Tauri windows (if provided) and RPC clients.
pub async fn process_engine_event(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    event: EngineEvent,
) {
    match event {
        EngineEvent::TimePos {
            time_pos_sec,
            duration_sec,
            buffered_sec,
        } => {
            if let Some(app_handle) = app {
                let _ = app_handle.emit(
                    "floatplay://time-pos",
                    TimePosEventPayload {
                        time_pos_sec,
                        duration_sec,
                        buffered_sec,
                    },
                );
            }
            state.broadcast_rpc(RpcEvent::TimePos {
                time_pos_sec,
                duration_sec,
                buffered_sec,
            });

            if time_pos_sec > 0.5 {
                confirm_pending_addon_playback(app, state, true).await;
            }

            // Enforce A-B loop without stalling the event-forwarding task on slow seeks.
            let ab_target = state.overlay.read().ok().and_then(|ov| {
                match (ov.ab_loop.enabled, ov.ab_loop.a_sec, ov.ab_loop.b_sec) {
                    (true, Some(a), Some(b)) if b > a && time_pos_sec >= b => Some(a),
                    _ => None,
                }
            });
            if let Some(a_sec) = ab_target {
                let engine = Arc::clone(&state.engine);
                tokio::spawn(async move {
                    let _ = engine.seek(a_sec, false).await;
                });
                return;
            }

            // Evaluate auto-skip segments strictly when auto-skip is explicitly enabled.
            let skip_action = evaluate_auto_skip_if_enabled(state, time_pos_sec);

            if let Some(action) = skip_action {
                let engine = Arc::clone(&state.engine);
                let seek_to_sec = action.seek_to_sec;
                tokio::spawn(async move {
                    let _ = engine.seek(seek_to_sec, false).await;
                });
                let expires_at_ms = Utc::now().timestamp_millis() + action.undo_window_ms as i64;
                if let Some(app_handle) = app {
                    let _ = app_handle.emit(
                        "floatplay://skip-toast",
                        SkipUndoToastPayload {
                            segment: action.segment,
                            from_sec: action.original_time_sec,
                            to_sec: action.seek_to_sec,
                            expires_at_ms,
                        },
                    );
                }
            }

            let active_is_live = state
                .overlay
                .read()
                .map(|ov| ov.active_media_is_live)
                .unwrap_or(false);
            if active_is_live {
                return;
            }

            // Keep sync `active_resume` timestamp/duration fresh and persist periodically (every ~5s delta).
            let mut is_first_resume_save = false;
            if let Ok(mut guard) = state.active_resume.lock() {
                if let Some(ref mut active) = *guard {
                    if active.playback_backend == "mpv" && !active.is_live {
                        active.time_pos_sec = time_pos_sec.max(0.0);
                        if let Some(dur) = duration_sec.filter(|d| d.is_finite() && *d > 0.0) {
                            active.duration_sec = dur;
                        }
                        is_first_resume_save = active.last_saved_key.is_none();
                    }
                }
            }

            let should_save_resume = state
                .last_resume_saved_sec
                .lock()
                .map(|mut last| {
                    if (time_pos_sec - *last).abs() >= 5.0 {
                        *last = time_pos_sec;
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);

            if should_save_resume {
                flush_active_resume_async(app, state, None, is_first_resume_save).await;
            }

            // Periodically sync Stremio cloud playback progress (~30s throttle).
            let should_sync_stremio = state
                .last_stremio_sync_at
                .lock()
                .map(|mut last| {
                    let due = last
                        .map(|inst| inst.elapsed() >= Duration::from_secs(30))
                        .unwrap_or(true);
                    if due && time_pos_sec > 5.0 {
                        *last = Some(Instant::now());
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if should_sync_stremio {
                spawn_stremio_progress_sync(state, time_pos_sec, duration_sec.unwrap_or(0.0)).await;
            }

            // Background prefetch of the next Stremio episode's streams once playback crosses 75%.
            let dur_for_prefetch = duration_sec.unwrap_or(0.0);
            if dur_for_prefetch > 30.0 && (time_pos_sec / dur_for_prefetch) >= 0.75 {
                let prefetch_target = state.overlay.read().ok().and_then(|ov| {
                    let ctx = ov.stremio_context.as_ref()?;
                    let next_ep = find_next_stremio_episode(ctx)?;
                    let key = format!(
                        "{}:{}:{}",
                        ctx.imdb_id.to_ascii_lowercase(),
                        next_ep.season,
                        next_ep.episode
                    );
                    Some((key, ctx.imdb_id.clone(), next_ep.season, next_ep.episode))
                });
                if let Some((key, imdb_id, season, episode)) = prefetch_target {
                    let should_spawn = state
                        .next_episode_prefetched_key
                        .lock()
                        .map(|mut guard| {
                            if guard.as_ref() == Some(&key) {
                                false
                            } else {
                                *guard = Some(key);
                                true
                            }
                        })
                        .unwrap_or(false);
                    if should_spawn {
                        let bg_state = Arc::clone(state);
                        tauri::async_runtime::spawn(async move {
                            let _ = fetch_episode_streams_with_options(
                                None, &bg_state, &imdb_id, season, episode, None, false,
                            )
                            .await;
                        });
                    }
                }
            }
        }
        EngineEvent::Paused { paused } => {
            if paused {
                let snap = state.engine.state().await;
                if !snap.is_live {
                    if let Ok(mut guard) = state.active_resume.lock() {
                        if let Some(ref mut active) = *guard {
                            if active.playback_backend == "mpv" {
                                if snap.time_pos_sec.is_finite() && snap.time_pos_sec >= 0.0 {
                                    active.time_pos_sec = snap.time_pos_sec;
                                }
                                if snap.duration_sec.is_finite() && snap.duration_sec > 0.0 {
                                    active.duration_sec = snap.duration_sec;
                                }
                            }
                        }
                    }
                    if let Ok(mut last) = state.last_resume_saved_sec.lock() {
                        *last = snap.time_pos_sec;
                    }
                    flush_active_resume_async(app, state, None, true).await;
                    if snap.time_pos_sec > 5.0 {
                        spawn_stremio_progress_sync(state, snap.time_pos_sec, snap.duration_sec)
                            .await;
                    }
                }
            }
            if state.watch_together.is_active() {
                let pos = state.engine.state().await.time_pos_sec;
                state
                    .watch_together
                    .on_engine_pause_changed(paused, pos)
                    .await;
            }
            state.broadcast_rpc(RpcEvent::Paused { paused });
            emit_state_and_rpc(app, state).await;
        }
        EngineEvent::Speed {
            speed,
            effective_speed,
        } => {
            let st = state.engine.state().await;
            state.broadcast_rpc(RpcEvent::Speed {
                speed,
                effective_speed,
                silence_active: Some(st.silence_active),
                hold_boost_active: Some(st.hold_boost_active),
            });
            emit_state_and_rpc(app, state).await;
        }
        EngineEvent::TracksChanged { tracks } => {
            let has_av_track = tracks
                .iter()
                .any(|t| matches!(t.track_type, TrackType::Video | TrackType::Audio));
            if has_av_track {
                confirm_pending_addon_playback(app, state, false).await;
            }
            if let Some(updated_subs) = sync_available_subtitles_with_tracks(state, &tracks) {
                emit_available_subtitles(app, &updated_subs);
            }
            if let Some(updated_audio) = sync_available_audio_tracks_with_tracks(state, &tracks) {
                emit_available_audio_tracks(app, &updated_audio);
            }
            let enrich_seq = state.current_stremio_enrich_seq();
            restore_tracks_from_current_list(app, state, enrich_seq, &tracks).await;
            let current_tracks = state.engine.state().await.tracks;
            let broadcast_tracks = if current_tracks.is_empty() {
                tracks
            } else {
                current_tracks
            };
            state.broadcast_rpc(RpcEvent::TracksChanged {
                tracks: broadcast_tracks,
            });
            emit_state_and_rpc(app, state).await;
        }
        EngineEvent::ChaptersChanged { chapters } => {
            let dur = state.engine.state().await.duration_sec;
            let chapter_segs =
                chapters_to_skip_segments(&chapters, if dur > 0.0 { Some(dur) } else { None });
            let updated_segments = if let Ok(mut tracker) = state.segment_tracker.lock() {
                let mut combined: Vec<_> = tracker
                    .segments()
                    .iter()
                    .filter(|s| s.source != mpv_bridge::SkipSegmentSource::Chapter)
                    .cloned()
                    .collect();
                combined.extend(chapter_segs);
                let sorted = merge_and_sort_segments(combined);
                tracker.update_segments(sorted.clone());
                Some(sorted)
            } else {
                None
            };
            if let Some(segments) = updated_segments {
                state.broadcast_rpc(RpcEvent::SkipSegments { segments });
            }
            emit_state_and_rpc(app, state).await;
        }
        EngineEvent::SilenceLog { .. } => {
            if state.watch_together.is_active() {
                return;
            }
            let transition = {
                let Ok(mut skipper) = state.silence_skipper.lock() else {
                    return;
                };
                skipper
                    .on_engine_event(&event)
                    .filter(|tr| tr.speed_changed)
            };
            if let Some(tr) = transition {
                let _ = state
                    .engine
                    .set_effective_speed(
                        tr.new_effective_speed,
                        tr.state.silence_active,
                        tr.state.hold_boost_active,
                    )
                    .await;
                state.broadcast_rpc(RpcEvent::Speed {
                    speed: tr.state.base_speed,
                    effective_speed: tr.new_effective_speed,
                    silence_active: Some(tr.state.silence_active),
                    hold_boost_active: Some(tr.state.hold_boost_active),
                });
                emit_state_and_rpc(app, state).await;
            }
        }
        EngineEvent::CropDetected { .. } => {
            emit_state_and_rpc(app, state).await;
        }
        EngineEvent::Eof { reason_error } => {
            if reason_error.is_none() {
                let snap = state.engine.state().await;
                if !snap.is_live {
                    if let Ok(mut guard) = state.active_resume.lock() {
                        if let Some(ref mut active) = *guard {
                            if active.playback_backend == "mpv" {
                                if snap.time_pos_sec.is_finite() && snap.time_pos_sec >= 0.0 {
                                    active.time_pos_sec = snap.time_pos_sec;
                                }
                                if snap.duration_sec.is_finite() && snap.duration_sec > 0.0 {
                                    active.duration_sec = snap.duration_sec;
                                }
                            }
                        }
                    }
                    flush_active_resume_async(app, state, Some(true), true).await;
                }
                // Clear dedupe guard so manual replay of the finished item is permitted immediately.
                crate::queue::clear_last_started(state);
                // EOF precedence: Up-Next Queue > Stremio Next Episode.
                if !state.watch_together.suppress_active_room_auto_advance()
                    && crate::queue::advance_on_eof(app, state, snap.is_live).await
                {
                    emit_state_and_rpc(app, state).await;
                    return;
                }
            }
            if let Some(err) = reason_error
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let unconfirmed = state.overlay.write().ok().and_then(|mut ov| {
                    let pending = ov.pending_addon_playback.take()?;
                    if pending.confirmed_playing {
                        None
                    } else {
                        Some(pending)
                    }
                });
                if let Some(pending) = unconfirmed {
                    handle_addon_playback_failure(
                        app,
                        state,
                        &pending.imdb_id,
                        pending.season,
                        pending.episode,
                        &pending.episode_title,
                        &pending.stream,
                        &pending.stream_key,
                        StremioPlayerFallbackReason::PlaybackError,
                        Some(err),
                        None,
                    )
                    .await;
                }
            }
            emit_state_and_rpc(app, state).await;
        }
        EngineEvent::Closed {
            last_time_pos_sec,
            url,
        } => {
            if state.try_consume_pending_mpv_close_event() {
                return;
            }
            let (is_webview, was_live, origin_from_ov) = state
                .overlay
                .write()
                .map(|mut ov| {
                    if ov.playback_backend == PlaybackBackend::Webview {
                        return (true, false, None);
                    }
                    let prev_live = ov.active_media_is_live;
                    let origin = ov.origin_media_url.take();
                    ov.active_media_is_live = false;
                    ov.loading_media_label = None;
                    ov.canonical_media_url = None;
                    ov.available_subtitles.clear();
                    ov.available_audio_tracks.clear();
                    ov.available_audio_headers.clear();
                    ov.available_audio_track_headers.clear();
                    ov.last_effective_sub_scale = None;
                    (false, prev_live, origin)
                })
                .unwrap_or((false, false, None));
            if is_webview {
                return;
            }
            crate::queue::clear_active_item_on_close(state);
            crate::context_profiles::clear_active_profile_on_close(app, state).await;
            if let Ok(mut prefetched) = state.next_episode_prefetched_key.lock() {
                *prefetched = None;
            }
            emit_available_subtitles(app, &[]);
            emit_available_audio_tracks(app, &[]);
            if !was_live && last_time_pos_sec > 5.0 {
                let ctx_info = state.overlay.read().ok().and_then(|ov| {
                    ov.stremio_context.as_ref().map(|c| {
                        (
                            c.imdb_id.clone(),
                            c.active_season,
                            c.active_episode,
                            Some(c.series_title.clone()),
                        )
                    })
                });
                if let Some((imdb_id, season, episode, title)) = ctx_info {
                    spawn_stremio_progress_sync_for_media(
                        state,
                        Some(imdb_id),
                        season,
                        episode,
                        title,
                        last_time_pos_sec,
                        0.0,
                    )
                    .await;
                } else {
                    spawn_stremio_progress_sync(state, last_time_pos_sec, 0.0).await;
                }
            }

            let active_state = state
                .active_resume
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|r| (r.playback_backend, r.closed_emitted)));
            match active_state {
                Some(("mpv", false)) => {
                    if let Ok(mut guard) = state.active_resume.lock() {
                        if let Some(ref mut active) = *guard {
                            if last_time_pos_sec.is_finite() && last_time_pos_sec > 0.0 {
                                active.time_pos_sec = last_time_pos_sec;
                            }
                        }
                    }
                    flush_active_resume_async(app, state, None, true).await;
                    emit_closed_for_active_resume_if_needed(state, None);
                    if let Ok(mut guard) = state.active_resume.lock() {
                        if guard.as_ref().is_some_and(|r| r.playback_backend == "mpv") {
                            *guard = None;
                        }
                    }
                }
                Some(("mpv", true)) => {
                    if let Ok(mut guard) = state.active_resume.lock() {
                        if guard.as_ref().is_some_and(|r| r.playback_backend == "mpv") {
                            *guard = None;
                        }
                    }
                }
                Some(("webview", _)) => {}
                _ => {
                    let safe_url = origin_from_ov
                        .filter(|u| !u.trim().is_empty() && !is_ephemeral_stream_url(u))
                        .map(|u| canonicalize_resume_url(&u))
                        .or_else(|| {
                            url.filter(|u| !u.trim().is_empty() && !is_ephemeral_stream_url(u))
                                .map(|u| canonicalize_resume_url(&u))
                        });
                    if !was_live && (safe_url.is_some() || last_time_pos_sec > 0.0) {
                        state.broadcast_rpc(RpcEvent::Closed {
                            last_time_pos_sec,
                            url: safe_url,
                        });
                    }
                }
            }
            emit_state_and_rpc(app, state).await;
        }
        EngineEvent::StateChanged { state: eng_state } => {
            let composed = state.merge_host_fields(eng_state);
            if state.watch_together.is_active()
                && state
                    .watch_together
                    .observe_buffering_edge(composed.buffering)
            {
                state
                    .watch_together
                    .on_local_buffering_changed(composed.buffering, composed.time_pos_sec)
                    .await;
            }
            if let Some(app_handle) = app {
                let _ = app_handle.emit("floatplay://state", &composed);
            }
            state.broadcast_rpc(RpcEvent::State {
                state: state.rpc_playback_state(composed),
            });
        }
    }
}

async fn confirm_pending_addon_playback(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    require_not_buffering: bool,
) {
    let pending_expected_url = state.overlay.read().ok().and_then(|ov| {
        ov.pending_addon_playback
            .as_ref()
            .filter(|p| !p.confirmed_playing)
            .map(|p| p.expected_url.clone())
    });
    let Some(expected_url) = pending_expected_url else {
        return;
    };

    let snap = state.engine.state().await;
    if require_not_buffering && snap.buffering {
        return;
    }
    if !snap.media.as_ref().is_none_or(|m| m.url == expected_url) {
        return;
    }

    let cleared_fallback = state
        .overlay
        .write()
        .map(|mut ov| {
            let confirmed = match ov.pending_addon_playback {
                Some(ref mut pending) if pending.expected_url == expected_url => {
                    pending.confirmed_playing = true;
                    true
                }
                _ => false,
            };
            if confirmed {
                ov.stremio_player_fallback.take().is_some()
            } else {
                false
            }
        })
        .unwrap_or(false);
    if cleared_fallback {
        emit_stremio_player_fallback(app, None);
    }
}

/// Forwards `OriginAuthStore` 1-time approval prompts to the HUD via `floatplay://auth-required`.
pub fn spawn_auth_prompt_forwarder(app: AppHandle, state: Arc<AppState>) {
    let mut prompt_rx = state.auth_store.subscribe_prompts();
    tauri::async_runtime::spawn(async move {
        loop {
            match prompt_rx.recv().await {
                Ok(prompt) => {
                    if let Some(win) = app.get_webview_window("main") {
                        let _ = win.show();
                        let _ = win.unminimize();
                        let _ = win.set_focus();
                    }
                    let _ = app.emit(
                        "floatplay://auth-required",
                        RpcAuthPromptPayload {
                            origin: prompt.origin,
                            message: prompt.message,
                        },
                    );
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

fn strip_cli_outer_quotes(raw: &str) -> &str {
    let mut s = raw.trim();
    while s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s = s[1..s.len() - 1].trim();
    }
    s
}

fn cli_path_has_sub_ext(raw: &str) -> bool {
    let cleaned = raw.split(['?', '#']).next().unwrap_or(raw);
    let Some(file_name) = cleaned.rsplit(['/', '\\']).next() else {
        return false;
    };
    let Some((_, ext)) = file_name.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "srt" | "vtt" | "ass" | "ssa" | "sub" | "idx" | "smi"
    )
}

fn rejoin_cli_subtitle_value(initial_raw: &str, remaining: &[String]) -> (String, usize) {
    let initial = strip_cli_outer_quotes(initial_raw);
    if initial.is_empty()
        || initial.contains("://")
        || cli_path_has_sub_ext(initial)
        || Path::new(initial).is_file()
    {
        return (initial.to_string(), 0);
    }
    let mut joined = initial.to_string();
    for (offset, next_raw) in remaining.iter().enumerate() {
        let part = strip_cli_outer_quotes(next_raw);
        if part.is_empty() || part.starts_with('-') || part.contains("://") {
            break;
        }
        joined.push(' ');
        joined.push_str(part);
        if cli_path_has_sub_ext(&joined) || Path::new(&joined).is_file() {
            return (joined, offset + 1);
        }
    }
    (initial.to_string(), 0)
}

fn strip_external_player_option_args(args: &[String], skip_executable_name: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let slice: &[String] = if skip_executable_name && !args.is_empty() {
        &args[1..]
    } else {
        args
    };
    let mut idx = 0usize;
    while idx < slice.len() {
        let trimmed = strip_cli_outer_quotes(&slice[idx]);
        let lower = trimmed.to_ascii_lowercase();
        if lower == "--stremio-desktop" {
            idx += 1;
            continue;
        }
        if let Some((flag, val)) = trimmed.split_once('=') {
            let flag_lower = flag.trim().to_ascii_lowercase();
            if matches!(
                flag_lower.as_str(),
                "--start-time" | "--start" | "--sub-file" | "--sub" | "--title" | "--meta-title"
            ) {
                let consumed = if matches!(flag_lower.as_str(), "--sub-file" | "--sub") {
                    rejoin_cli_subtitle_value(val, &slice[idx + 1..]).1
                } else {
                    0
                };
                idx += 1 + consumed;
                continue;
            }
        }
        if matches!(
            lower.as_str(),
            "--start-time" | "--start" | "--sub-file" | "--sub" | "--title" | "--meta-title"
        ) {
            if let Some(next) = slice.get(idx + 1) {
                let next_trimmed = strip_cli_outer_quotes(next);
                if !next_trimmed.is_empty() && !next_trimmed.starts_with('-') {
                    let consumed = if matches!(lower.as_str(), "--sub-file" | "--sub") {
                        rejoin_cli_subtitle_value(next_trimmed, &slice[idx + 2..]).1
                    } else {
                        0
                    };
                    idx += 2 + consumed;
                    continue;
                }
            }
        }
        out.push(slice[idx].clone());
        idx += 1;
    }
    out
}

fn cli_subtitle_urls_to_inputs(raw_subs: &[String]) -> (Vec<SubtitleInput>, bool) {
    let mut out = Vec::new();
    let mut has_local_file = false;
    for raw in raw_subs {
        let trimmed = raw.trim().trim_matches('"').trim_matches('\'').trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed_http = url::Url::parse(trimmed).ok().filter(|u| {
            u.scheme().eq_ignore_ascii_case("http") || u.scheme().eq_ignore_ascii_case("https")
        });
        let parsed_file = url::Url::parse(trimmed)
            .ok()
            .filter(|u| u.scheme().eq_ignore_ascii_case("file"));

        let (sub_url, source, label) = if parsed_http.is_some() {
            let label = parsed_http
                .as_ref()
                .and_then(|u| u.path_segments()?.next_back())
                .filter(|s| !s.is_empty())
                .unwrap_or("External Subtitle")
                .to_string();
            (trimmed.to_string(), SubtitleSource::External, label)
        } else if parsed_file.is_some() {
            has_local_file = true;
            let label = Path::new(trimmed)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("External Subtitle")
                .to_string();
            (trimmed.to_string(), SubtitleSource::Local, label)
        } else {
            has_local_file = true;
            let path = Path::new(trimmed);
            let url = path_to_file_url(path).unwrap_or_else(|_| trimmed.to_string());
            let label = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("External Subtitle")
                .to_string();
            (url, SubtitleSource::Local, label)
        };
        out.push(SubtitleInput {
            url: sub_url,
            lang: "und".to_string(),
            label,
            is_default: Some(true),
            source: Some(source),
        });
    }
    (out, has_local_file)
}

fn prune_cli_subs_cache_dir(dir: &Path, max_files: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.is_file() {
                return None;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            Some((modified, path))
        })
        .collect();
    if files.len() < max_files {
        return;
    }
    files.sort_by_key(|(mtime, _)| *mtime);
    let remove_count = files.len().saturating_sub(max_files.saturating_sub(1));
    for (_, old_path) in files.into_iter().take(remove_count) {
        let _ = std::fs::remove_file(old_path);
    }
}

fn cache_one_cli_subtitle_sync(raw_val: &str, cli_subs_dir: &Path) -> Option<String> {
    static CLI_SUB_SEQ: AtomicU64 = AtomicU64::new(1);

    let clean = raw_val.trim().trim_matches('"').trim_matches('\'').trim();
    if clean.is_empty() {
        return None;
    }
    let lower = clean.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return None;
    }

    let src_path = if lower.starts_with("file://") {
        url::Url::parse(clean)
            .ok()
            .filter(|u| u.scheme().eq_ignore_ascii_case("file"))
            .and_then(|u| u.to_file_path().ok())?
    } else {
        PathBuf::from(clean)
    };
    if !src_path.is_file() {
        return None;
    }
    if src_path.starts_with(cli_subs_dir) {
        return None;
    }

    if std::fs::create_dir_all(cli_subs_dir).is_err() {
        return None;
    }
    prune_cli_subs_cache_dir(cli_subs_dir, 24);

    let ext = src_path
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty() && e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or("srt");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = CLI_SUB_SEQ.fetch_add(1, Ordering::Relaxed);
    let dest_path = cli_subs_dir.join(format!("sub_{nanos}_{seq}.{ext}"));

    if std::fs::copy(&src_path, &dest_path).is_err() {
        return None;
    }
    Some(dest_path.to_string_lossy().to_string())
}

/// Synchronously copies local `--sub-file` / `--sub` files referenced in CLI `args` into
/// `app_data_dir/subtitle-cache/cli-subs/` and rewrites those flags to the durable copies.
///
/// Must run synchronously before returning from `single_instance` handoff or startup so external
/// launchers (e.g. Stremio `server.js`) cannot unlink temporary subtitle files on exit.
pub fn cache_cli_local_subtitles_sync(
    args: &[String],
    skip_executable_name: bool,
    app_data_dir: &Path,
) -> Vec<String> {
    let cli_subs_dir = app_data_dir.join("subtitle-cache").join("cli-subs");
    let mut out = Vec::with_capacity(args.len());
    let mut idx = 0usize;
    if skip_executable_name && !args.is_empty() {
        out.push(args[0].clone());
        idx = 1;
    }

    while idx < args.len() {
        let raw = &args[idx];
        let trimmed = strip_cli_outer_quotes(raw);
        if let Some((flag, val)) = trimmed.split_once('=') {
            let flag_trim = flag.trim();
            if flag_trim.eq_ignore_ascii_case("--sub-file")
                || flag_trim.eq_ignore_ascii_case("--sub")
            {
                let (rejoined, consumed) = rejoin_cli_subtitle_value(val, &args[idx + 1..]);
                if let Some(cached) = cache_one_cli_subtitle_sync(&rejoined, &cli_subs_dir) {
                    out.push(format!("{flag_trim}={cached}"));
                    idx += 1 + consumed;
                    continue;
                }
            }
        }

        if trimmed.eq_ignore_ascii_case("--sub-file") || trimmed.eq_ignore_ascii_case("--sub") {
            if let Some(next_raw) = args.get(idx + 1) {
                let next_trimmed = strip_cli_outer_quotes(next_raw);
                if !next_trimmed.is_empty() && !next_trimmed.starts_with('-') {
                    let (rejoined, consumed) =
                        rejoin_cli_subtitle_value(next_trimmed, &args[idx + 2..]);
                    out.push(raw.clone());
                    if let Some(cached) = cache_one_cli_subtitle_sync(&rejoined, &cli_subs_dir) {
                        out.push(cached);
                        idx += 2 + consumed;
                        continue;
                    }
                    out.push(next_raw.clone());
                    idx += 2;
                    continue;
                }
            }
        }

        out.push(raw.clone());
        idx += 1;
    }

    out
}

pub(crate) fn apply_external_cli_options(
    payload: &mut OpenMediaPayload,
    opts: &local_rpc::ExternalPlayerCliOptions,
    cli_subs: &[SubtitleInput],
) {
    if let Some(start) = opts.start_time_sec.filter(|s| s.is_finite()) {
        if opts.from_stremio_desktop {
            // Stremio Desktop's WebView shell sends `--start-time=0` on external launches;
            // keep `start_time_sec` unset so FloatPlay/Stremio resume still applies.
            if start > 0.0 {
                payload.start_time_sec = Some(start);
            }
        } else if payload.start_time_sec.is_none() {
            payload.start_time_sec = Some(start);
        }
    }
    if let Some(ref title) = opts.title {
        if payload.title.is_none() || opts.from_stremio_desktop {
            payload.title = Some(title.clone());
        }
    }
    if opts.from_stremio_desktop && payload.source_origin.as_deref() != Some("stremio-m3u") {
        payload.source_origin = Some("stremio-desktop".to_string());
    }
    if !cli_subs.is_empty() {
        let mut subs = payload.subtitles.take().unwrap_or_default();
        subs.extend(cli_subs.iter().cloned());
        payload.subtitles = Some(subs);
    }
}

/// Returns `true` when `args` contains a playable deep link, playlist, video file, or URL.
pub fn cli_args_contain_playable_target(args: &[String], skip_executable_name: bool) -> bool {
    let filtered_wake: Vec<String> = args
        .iter()
        .enumerate()
        .filter(|(i, arg)| {
            (skip_executable_name && *i == 0)
                || arg.as_str() != crate::native_messaging::WAKE_CLI_FLAG
        })
        .map(|(_, arg)| arg.clone())
        .collect();
    let cli_opts = parse_external_player_cli_options(&filtered_wake, skip_executable_name);
    let filtered = strip_external_player_option_args(&filtered_wake, skip_executable_name);
    let _ = cli_opts;
    classify_cli_args(filtered, false, false)
        .into_iter()
        .any(|res| {
            matches!(
                res,
                Ok(CliTarget::DeepLink(
                    ParsedFloatPlayUri::Play { .. } | ParsedFloatPlayUri::Open { .. }
                )) | Ok(CliTarget::PlaylistFile(_))
                    | Ok(CliTarget::VideoFile(_))
                    | Ok(CliTarget::StreamUrl { .. })
            )
        })
}

/// Processes CLI arguments, file-associated `.m3u`/`.m3u8` playlists, video files, and `floatplay://` URIs.
///
/// Security: `allow_file_url_in_deep_link` is always `false`, while direct OS file paths and `file://`
/// arguments passed through trusted local CLI/single-instance invocations are converted and allowed.
pub async fn handle_cli_args(
    app: &AppHandle,
    state: &Arc<AppState>,
    args: Vec<String>,
    skip_executable_name: bool,
) {
    let args: Vec<String> = args
        .into_iter()
        .enumerate()
        .filter(|(i, arg)| {
            (skip_executable_name && *i == 0) || arg != crate::native_messaging::WAKE_CLI_FLAG
        })
        .map(|(_, arg)| arg)
        .collect();
    let args = cache_cli_local_subtitles_sync(&args, skip_executable_name, &state.app_data_dir);
    let cli_opts = parse_external_player_cli_options(&args, skip_executable_name);
    let (cli_subs, has_local_cli_sub) = cli_subtitle_urls_to_inputs(&cli_opts.subtitle_urls);
    let filtered_args = strip_external_player_option_args(&args, skip_executable_name);
    let classified = classify_cli_args(filtered_args, false, false);
    for result in classified {
        match result {
            Ok(CliTarget::DeepLink(parsed)) => match parsed {
                ParsedFloatPlayUri::Wake { .. } => {
                    if let Some(win) = app.get_webview_window("main") {
                        let _ = win.show();
                        let _ = win.unminimize();
                        let _ = win.set_focus();
                    }
                }
                ParsedFloatPlayUri::Queue {
                    payload,
                    resolve_with_ytdlp,
                    play_next,
                    thumbnail_url,
                    duration_sec,
                } => {
                    if let Err(err) = crate::queue::enqueue_item(
                        Some(app),
                        state,
                        payload,
                        resolve_with_ytdlp,
                        play_next,
                        duration_sec,
                        thumbnail_url,
                        false,
                    )
                    .await
                    {
                        warn!(error = %err, "failed to enqueue deep-link payload");
                    }
                }
                ParsedFloatPlayUri::Room(invite) => {
                    if let Some(win) = app.get_webview_window("main") {
                        let _ = win.show();
                        let _ = win.unminimize();
                        let _ = win.set_focus();
                    }
                    if let Some(relay_url) = invite.relay_url.clone() {
                        let wt = Arc::clone(&state.watch_together);
                        let code = invite.room_code.clone();
                        let token = invite.token.clone();
                        let display_name = invite.display_name.clone();
                        tauri::async_runtime::spawn(async move {
                            if let Err(err) = wt
                                .join_room(crate::watch_together::JoinWatchTogetherRoomOptions {
                                    invite_or_code: code,
                                    relay_url: Some(relay_url),
                                    token,
                                    display_name,
                                })
                                .await
                            {
                                warn!(error = %err, "failed to join Watch-Together room from deep link");
                            }
                        });
                    } else {
                        let _ = sync_inspector_window(app, state, true, Some("sync".to_string()));
                    }
                }
                ParsedFloatPlayUri::Play { mut payload }
                | ParsedFloatPlayUri::Open { mut payload } => {
                    state.explicit_media_open.store(true, Ordering::SeqCst);
                    if let Some(win) = app.get_webview_window("main") {
                        let _ = win.show();
                        let _ = win.unminimize();
                        let _ = win.set_focus();
                    }
                    apply_external_cli_options(&mut payload, &cli_opts, &cli_subs);
                    if let Err(err) =
                        open_media_unified(Some(app), state, payload, true, false, None, Vec::new())
                            .await
                    {
                        warn!(error = %err, "failed to open deep-link payload");
                    }
                    break;
                }
            },
            Ok(CliTarget::PlaylistFile(path)) => match tokio::fs::read_to_string(&path).await {
                Ok(content) => match parse_stremio_m3u_payloads(&content) {
                    Ok(mut payloads) => {
                        if let Some(mut first) = payloads.drain(..1).next() {
                            state.explicit_media_open.store(true, Ordering::SeqCst);
                            apply_external_cli_options(&mut first, &cli_opts, &cli_subs);
                            if let Err(err) = open_media_unified(
                                Some(app),
                                state,
                                first,
                                false,
                                true,
                                None,
                                Vec::new(),
                            )
                            .await
                            {
                                warn!(path = %path.display(), error = %err, "failed to open M3U item");
                            }
                            break;
                        }
                    }
                    Err(err) => {
                        warn!(path = %path.display(), error = %err, "invalid M3U playlist");
                    }
                },
                Err(err) => {
                    warn!(path = %path.display(), error = %err, "failed to read M3U playlist");
                }
            },
            Ok(CliTarget::VideoFile(path)) => match path_to_file_url(&path) {
                Ok(file_url) => {
                    state.explicit_media_open.store(true, Ordering::SeqCst);
                    let title = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(str::to_string);
                    let mut payload = OpenMediaPayload {
                        url: file_url,
                        title,
                        source_origin: Some("local-file".to_string()),
                        ..Default::default()
                    };
                    apply_external_cli_options(&mut payload, &cli_opts, &cli_subs);
                    if let Err(err) =
                        open_media_unified(Some(app), state, payload, false, true, None, Vec::new())
                            .await
                    {
                        warn!(path = %path.display(), error = %err, "failed to open local video");
                    }
                    break;
                }
                Err(err) => warn!(path = %path.display(), error = %err, "invalid file URL"),
            },
            Ok(CliTarget::StreamUrl { url, .. }) => {
                state.explicit_media_open.store(true, Ordering::SeqCst);
                let mut payload = OpenMediaPayload {
                    url,
                    source_origin: Some("cli-stream".to_string()),
                    ..Default::default()
                };
                apply_external_cli_options(&mut payload, &cli_opts, &cli_subs);
                if let Err(err) = open_media_unified(
                    Some(app),
                    state,
                    payload,
                    false,
                    has_local_cli_sub,
                    None,
                    Vec::new(),
                )
                .await
                {
                    warn!(error = %err, "failed to open stream URL");
                }
                break;
            }
            Ok(CliTarget::Ignored(_)) => {}
            Err(err) => {
                warn!(error = %err, "rejected CLI argument");
            }
        }
    }
}

/// Computes Stremio's `video_id` (`<imdb>:<season>:<episode>` for series, `<imdb>` for movies).
pub fn stremio_video_id(imdb_id: &str, season: Option<u32>, episode: Option<u32>) -> String {
    match (season, episode) {
        (Some(s), Some(e)) => format!("{imdb_id}:{s}:{e}"),
        _ => imdb_id.to_string(),
    }
}

/// Resolves whether FloatPlay should auto-seek to Stremio's cloud `timeOffset`.
///
/// Precedence:
/// 1. Explicit positive `start_time_sec` passed in the open request always wins (returns `None`).
///    Non-positive `0.0` (e.g. Stremio external launcher default) does not block Stremio resume.
/// 2. If `current_pos_sec >= 8.0`, the user has already scrubbed/started playing (returns `None`).
/// 3. Matches `library_item.state.video_id` against `stremio_video_id(imdb_id, season, episode)`.
/// 4. Auto-seeks only when `time_offset > 5_000` ms and `< 95%` of `duration` (when `duration > 0`).
pub fn resolve_stremio_resume_sec(
    explicit_start_sec: Option<f64>,
    library_item: Option<&StremioLibraryItem>,
    imdb_id: &str,
    season: Option<u32>,
    episode: Option<u32>,
    current_pos_sec: f64,
) -> Option<f64> {
    if explicit_start_sec.is_some_and(|s| s > 0.0) || current_pos_sec >= 8.0 {
        return None;
    }
    let item = library_item?;
    let expected_vid = stremio_video_id(imdb_id, season, episode);
    let vid_matches = match item.state.video_id.as_deref() {
        Some(vid) => vid == expected_vid,
        None => season.is_none() && episode.is_none() && item.id == imdb_id,
    };
    if !vid_matches {
        return None;
    }

    let offset_ms = item.state.time_offset;
    if offset_ms <= 5_000 {
        return None;
    }
    let duration_ms = item.state.duration;
    if duration_ms > 0 && (offset_ms as f64) >= (duration_ms as f64) * 0.95 {
        return None;
    }

    Some(offset_ms as f64 / 1000.0)
}

fn resolve_episode_thumbnail(
    imdb_id: &str,
    season: u32,
    episode: u32,
    explicit: Option<&str>,
    series_poster: Option<&str>,
) -> Option<String> {
    if let Some(url) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(url.to_string());
    }
    let trimmed_imdb = imdb_id.trim();
    if trimmed_imdb.starts_with("tt") && episode > 0 {
        return Some(format!(
            "https://episodes.metahub.space/{trimmed_imdb}/{season}/{episode}/w780.jpg"
        ));
    }
    series_poster
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Infers `(season, episode)` when `season` is `None` and an absolute/single-season
/// `episode` number was extracted (e.g. `[SubsPlease] Tempal - Item no Chikara - 10`).
pub fn infer_season_episode_from_series_meta(
    meta: &CinemetaSeriesMeta,
    season: Option<u32>,
    episode: Option<u32>,
) -> (Option<u32>, Option<u32>) {
    if season.is_some() {
        return (season, episode);
    }
    let Some(abs_ep) = episode.filter(|&e| e > 0) else {
        return (season, episode);
    };

    let mut seasons_map: std::collections::BTreeMap<u32, Vec<u32>> =
        std::collections::BTreeMap::new();
    for v in &meta.videos {
        if v.season == 0 || v.episode == 0 {
            continue;
        }
        seasons_map.entry(v.season).or_default().push(v.episode);
    }
    if seasons_map.is_empty() {
        return (season, episode);
    }
    for eps in seasons_map.values_mut() {
        eps.sort_unstable();
        eps.dedup();
    }

    let matching_seasons: Vec<u32> = seasons_map
        .iter()
        .filter(|(_, eps)| eps.contains(&abs_ep))
        .map(|(&s, _)| s)
        .collect();
    if let Some(&first_match) = matching_seasons.first() {
        return (Some(first_match), Some(abs_ep));
    }

    let mut remaining = abs_ep;
    for (&s, eps) in &seasons_map {
        let count = u32::try_from(eps.len()).unwrap_or(u32::MAX);
        if remaining <= count {
            if let Some(&mapped_ep) = eps.get((remaining - 1) as usize) {
                return (Some(s), Some(mapped_ep));
            }
        }
        remaining = remaining.saturating_sub(count);
    }

    // Ongoing single-season show where the latest episode hasn't been indexed yet.
    if seasons_map.len() == 1 {
        if let Some((&only_season, _)) = seasons_map.iter().next() {
            return (Some(only_season), Some(abs_ep));
        }
    }

    (None, Some(abs_ep))
}

/// Builds [`StremioSeriesContextDto`] strictly from Stremio DB series metadata (`meta.videos`),
/// optionally attaching `local_file_index` to matching DB episodes when `info_hash` is active.
#[allow(clippy::too_many_arguments)]
pub fn build_stremio_series_context(
    imdb_id: &str,
    meta: Option<&CinemetaSeriesMeta>,
    torrent_files: &[StremioTorrentFile],
    info_hash: Option<&str>,
    active_file_index: Option<u32>,
    active_season: Option<u32>,
    active_episode: Option<u32>,
    watched_video_id: Option<&str>,
    addon_streams_available: bool,
    active_player: Option<StremioPlayerPreference>,
) -> Option<StremioSeriesContextDto> {
    let series_meta = meta?;
    if series_meta.videos.is_empty() {
        return None;
    }

    let (eff_active_season, eff_active_episode) =
        infer_season_episode_from_series_meta(series_meta, active_season, active_episode);
    let normalized_hash = info_hash
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(str::to_string);
    let has_active_hash = normalized_hash.is_some();

    let resolved_torrent_files: Vec<(Option<u32>, Option<u32>, u32)> = if has_active_hash {
        torrent_files
            .iter()
            .map(|f| {
                if f.season.is_none() && f.episode.is_some() {
                    let (inf_s, inf_e) =
                        infer_season_episode_from_series_meta(series_meta, None, f.episode);
                    (inf_s, inf_e, f.index)
                } else {
                    (f.season, f.episode, f.index)
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let mut episodes = Vec::new();
    let mut seasons_set = BTreeSet::new();
    let mut seen_episodes = BTreeSet::new();
    let series_poster = series_meta.poster.as_deref();
    let has_explicit_se = eff_active_season.is_some() && eff_active_episode.is_some();

    for ep in &series_meta.videos {
        if ep.episode == 0 && ep.season == 0 {
            continue;
        }
        if !seen_episodes.insert((ep.season, ep.episode)) {
            continue;
        }

        let local_file_index = if has_active_hash {
            resolved_torrent_files
                .iter()
                .find(|(fs, fe, _)| *fs == Some(ep.season) && *fe == Some(ep.episode))
                .map(|(_, _, idx)| *idx)
        } else {
            None
        };

        let is_current = if has_explicit_se {
            eff_active_season == Some(ep.season) && eff_active_episode == Some(ep.episode)
        } else {
            active_file_index.is_some() && local_file_index == active_file_index
        };

        let ep_id = if ep.id.trim().is_empty() {
            format!("{imdb_id}:{}:{}", ep.season, ep.episode)
        } else {
            ep.id.clone()
        };
        let fallback_ep_id = format!("{imdb_id}:{}:{}", ep.season, ep.episode);
        let watched = watched_video_id
            .is_some_and(|vid| vid == ep_id.as_str() || vid == fallback_ep_id.as_str());
        let title = ep
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("Episode {}", ep.episode));
        let thumbnail = resolve_episode_thumbnail(
            imdb_id,
            ep.season,
            ep.episode,
            ep.thumbnail.as_deref(),
            series_poster,
        );

        seasons_set.insert(ep.season);
        episodes.push(StremioEpisodeItemDto {
            id: ep_id,
            season: ep.season,
            episode: ep.episode,
            title,
            thumbnail,
            released: ep.released.clone(),
            local_file_index,
            is_current,
            watched,
        });
    }

    if episodes.is_empty() {
        return None;
    }

    episodes.sort_by_key(|ep| (ep.season, ep.episode));
    let series_title = if series_meta.name.trim().is_empty() {
        imdb_id.to_string()
    } else {
        series_meta.name.clone()
    };
    let active_binge_group = active_player.as_ref().and_then(|p| p.binge_group.clone());

    Some(StremioSeriesContextDto {
        imdb_id: imdb_id.to_string(),
        series_title,
        media_type: "series".to_string(),
        active_info_hash: normalized_hash,
        active_file_index,
        active_season: eff_active_season,
        active_episode: eff_active_episode,
        seasons: seasons_set.into_iter().collect(),
        episodes,
        addon_streams_available,
        active_binge_group,
        active_player,
    })
}

/// Builds a movie [`StremioSeriesContextDto`] for the Inspector `Players` tab.
pub fn build_stremio_movie_context(
    imdb_id: &str,
    movie_title: &str,
    info_hash: Option<&str>,
    active_file_index: Option<u32>,
    addon_streams_available: bool,
    active_player: Option<StremioPlayerPreference>,
) -> StremioSeriesContextDto {
    let normalized_hash = info_hash
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(str::to_string);
    let clean_title = if movie_title.trim().is_empty() {
        imdb_id.to_string()
    } else {
        movie_title.trim().to_string()
    };
    let active_binge_group = active_player.as_ref().and_then(|p| p.binge_group.clone());
    StremioSeriesContextDto {
        imdb_id: imdb_id.to_string(),
        series_title: clean_title,
        media_type: "movie".to_string(),
        active_info_hash: normalized_hash,
        active_file_index,
        active_season: None,
        active_episode: None,
        seasons: Vec::new(),
        episodes: Vec::new(),
        addon_streams_available,
        active_binge_group,
        active_player,
    }
}

/// Strictly selects the immediate next episode in ascending `(season, episode)` order,
/// skipping Season 0 specials unless `ctx.active_season == Some(0)` and prioritizing
/// `(ctx.active_season, ctx.active_episode)` before `ep.is_current`.
pub fn find_next_stremio_episode(ctx: &StremioSeriesContextDto) -> Option<StremioEpisodeItemDto> {
    if ctx.media_type == "movie" || ctx.episodes.is_empty() {
        return None;
    }
    let include_specials = ctx.active_season == Some(0);
    let mut ordered: Vec<&StremioEpisodeItemDto> = ctx
        .episodes
        .iter()
        .filter(|ep| include_specials || ep.season > 0)
        .collect();
    if ordered.is_empty() {
        return None;
    }
    ordered.sort_by_key(|ep| (ep.season, ep.episode));

    let current_idx = match (ctx.active_season, ctx.active_episode) {
        (Some(s), Some(e)) => ordered
            .iter()
            .position(|ep| ep.season == s && ep.episode == e),
        _ => ordered.iter().position(|ep| ep.is_current),
    }?;

    ordered.get(current_idx + 1).map(|ep| (*ep).clone())
}

pub fn emit_stremio_auth(app: Option<&AppHandle>, auth: &StremioAuthStateDto) {
    if let Some(app_handle) = app {
        let _ = app_handle.emit("floatplay://stremio-auth", auth);
    }
}

pub fn emit_stremio_addons(app: Option<&AppHandle>, addons: &[StremioUserAddonDto]) {
    if let Some(app_handle) = app {
        let _ = app_handle.emit("floatplay://stremio-addons", addons);
    }
}

pub fn emit_stremio_context(app: Option<&AppHandle>, ctx: Option<&StremioSeriesContextDto>) {
    if let Some(app_handle) = app {
        let _ = app_handle.emit("floatplay://stremio-context", ctx);
    }
}

pub fn emit_stremio_player_fallback(
    app: Option<&AppHandle>,
    fallback: Option<&StremioPlayerFallbackDto>,
) {
    if let Some(app_handle) = app {
        let _ = app_handle.emit("floatplay://stremio-player-fallback", fallback);
    }
}

pub fn normalize_stremio_addon_id(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized = if trimmed.len() >= 10 && trimmed[..10].eq_ignore_ascii_case("stremio://") {
        format!("https://{}", &trimmed[10..])
    } else {
        trimmed.to_string()
    };
    let without_manifest = if normalized.len() >= 14
        && normalized[normalized.len() - 14..].eq_ignore_ascii_case("/manifest.json")
    {
        &normalized[..normalized.len() - 14]
    } else {
        normalized.as_str()
    };
    without_manifest.trim_end_matches('/').to_ascii_lowercase()
}

pub fn session_to_auth_dto(
    session: Option<&StremioSession>,
    custom_addons: &[String],
    status_message: Option<String>,
) -> StremioAuthStateDto {
    match session {
        Some(s) => StremioAuthStateDto {
            connected: true,
            email: Some(s.email.clone()),
            sync_progress_enabled: s.sync_progress_enabled,
            status_message,
            custom_addons: custom_addons.to_vec(),
        },
        None => StremioAuthStateDto {
            connected: false,
            email: None,
            sync_progress_enabled: true,
            status_message,
            custom_addons: custom_addons.to_vec(),
        },
    }
}

pub fn clear_stremio_playback_state(state: &Arc<AppState>, clear_account_addons: bool) {
    state.bump_stremio_enrich_seq();
    if clear_account_addons {
        if let Ok(mut guard) = state.stremio_account_addons.write() {
            guard.clear();
        }
        if let Ok(mut loaded) = state.stremio_addons_disk_loaded.lock() {
            *loaded = None;
        }
        if let Ok(mut cache) = state.episode_streams_cache.lock() {
            cache.clear();
        }
        let cache_path = stremio_addons_cache_path(&state.app_data_dir);
        let _ = std::fs::remove_file(cache_path);
    }
    if let Ok(mut prefetched) = state.next_episode_prefetched_key.lock() {
        *prefetched = None;
    }
    if let Ok(mut ov) = state.overlay.write() {
        ov.ab_loop = Default::default();
        ov.active_youtube_id = None;
        ov.last_error = None;
        ov.loading_media_label = None;
        ov.canonical_media_url = None;
        ov.origin_media_url = None;
        ov.active_media_is_live = false;
        ov.stremio_context = None;
        ov.active_player = None;
        ov.active_binge_group = None;
        ov.pending_addon_playback = None;
        ov.stremio_player_fallback = None;
        ov.last_episode_streams = None;
        ov.failed_stream_keys.clear();
        ov.failed_stream_target = None;
        ov.available_subtitles.clear();
        ov.available_audio_tracks.clear();
        ov.available_audio_headers.clear();
        ov.available_audio_track_headers.clear();
        ov.last_effective_sub_scale = None;
    }
}

/// Internal bundle pairing a Stremio addon descriptor with its serialized UI DTO.
#[derive(Debug, Clone)]
pub struct ResolvedUserAddon {
    pub descriptor: StremioAddonDescriptor,
    pub dto: StremioUserAddonDto,
}

fn descriptor_to_user_addon_dto(
    desc: &StremioAddonDescriptor,
    source: StremioAddonSource,
    enabled: bool,
) -> StremioUserAddonDto {
    let id = desc.canonical_id();
    let description = desc
        .manifest
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let logo = desc
        .manifest
        .logo
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    StremioUserAddonDto {
        id,
        manifest_id: desc.manifest.id.clone(),
        name: desc.display_name(),
        description,
        logo,
        transport_url: desc.transport_url.clone(),
        source,
        enabled,
        supports_series_streams: desc.supports_any_series_stream(),
        supports_movie_streams: desc.supports_any_movie_stream(),
    }
}

fn fallback_custom_addon_descriptor(raw_url: &str) -> StremioAddonDescriptor {
    let canonical = normalize_stremio_addon_id(raw_url);
    let host = url::Url::parse(raw_url.trim())
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| canonical.clone());
    StremioAddonDescriptor {
        transport_url: raw_url.trim().to_string(),
        transport_name: Some(host.clone()),
        manifest: StremioAddonManifest {
            id: canonical,
            name: host,
            description: Some("Custom Stremio addon".to_string()),
            resources: vec![StremioAddonResource::Name("stream".to_string())],
            types: vec!["series".to_string()],
            ..Default::default()
        },
    }
}

/// Resolves merged Account + Custom addons annotated with persisted `enabled` flags.
/// Coalesces concurrent callers behind `addon_resolve_lock` and uses stale-while-revalidate
/// disk caching (`stremio_addons_cache.json`, 15m TTL).
/// Returns an empty list when no Stremio account is connected.
pub async fn resolve_user_addons(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    refresh: bool,
) -> Result<Vec<ResolvedUserAddon>, String> {
    let (resolved, needs_swr_refresh) = resolve_user_addons_core(app, state, refresh).await?;
    if needs_swr_refresh
        && !state
            .stremio_swr_refresh_in_flight
            .swap(true, Ordering::AcqRel)
    {
        let bg_state = Arc::clone(state);
        let bg_app = app.cloned();
        tauri::async_runtime::spawn(async move {
            let res = resolve_user_addons_core(bg_app.as_ref(), &bg_state, true).await;
            bg_state
                .stremio_swr_refresh_in_flight
                .store(false, Ordering::Release);
            if let Ok((refreshed, _)) = res {
                let dtos: Vec<StremioUserAddonDto> = refreshed.into_iter().map(|r| r.dto).collect();
                emit_stremio_addons(bg_app.as_ref(), &dtos);
            }
        });
    }
    Ok(resolved)
}

async fn resolve_user_addons_core(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    refresh: bool,
) -> Result<(Vec<ResolvedUserAddon>, bool), String> {
    let _resolve_guard = state.addon_resolve_lock.lock().await;

    let (auth_key, custom_urls, disabled_ids) = {
        let store = state.profile_store.lock().await;
        let disabled: HashSet<String> = store
            .disabled_stremio_addons()
            .iter()
            .map(|id| normalize_stremio_addon_id(id))
            .collect();
        (
            store.stremio_session().map(|s| s.auth_key.clone()),
            store.custom_stremio_addons().to_vec(),
            disabled,
        )
    };

    let Some(auth_key) = auth_key else {
        if let Ok(mut guard) = state.stremio_account_addons.write() {
            guard.clear();
        }
        if let Ok(mut loaded) = state.stremio_addons_disk_loaded.lock() {
            *loaded = None;
        }
        return Ok((Vec::new(), false));
    };

    let mut disk_cache_hit = false;
    let mut needs_swr_refresh = false;
    if !refresh {
        let already_loaded_for_key = state
            .stremio_addons_disk_loaded
            .lock()
            .map(|g| g.as_deref() == Some(auth_key.as_str()))
            .unwrap_or(false);
        if !already_loaded_for_key {
            if let Ok(Some(disk_cache)) = load_stremio_addons_cache_async(&state.app_data_dir).await
            {
                if disk_cache.account_key.as_deref() == Some(auth_key.as_str()) {
                    if let Ok(mut guard) = state.stremio_account_addons.write() {
                        if guard.is_empty() {
                            *guard = disk_cache.account_addons.clone();
                        }
                    }
                    if !disk_cache.custom_addons.is_empty() {
                        if let Ok(mut guard) = state.stremio_custom_addons.write() {
                            for (k, v) in &disk_cache.custom_addons {
                                guard.entry(k.clone()).or_insert_with(|| v.clone());
                            }
                        }
                    }
                    if let Ok(mut loaded) = state.stremio_addons_disk_loaded.lock() {
                        *loaded = Some(auth_key.clone());
                    }
                    disk_cache_hit = true;
                    let missing_catalog_manifests = disk_cache
                        .account_addons
                        .iter()
                        .any(|a| a.declares_catalog_resource() && a.manifest.catalogs.is_empty());
                    needs_swr_refresh = disk_cache.is_stale(STREMIO_ADDONS_DISK_CACHE_STALE_AGE)
                        || missing_catalog_manifests;
                }
            }
        }
    }

    let cached_account = state
        .stremio_account_addons
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();

    let mut account_addons = cached_account;
    let mut refreshed_account = false;
    if refresh || (account_addons.is_empty() && !disk_cache_hit) {
        match state.stremio_api.get_addon_collection(&auth_key).await {
            Ok(list) => {
                if let Ok(mut guard) = state.stremio_account_addons.write() {
                    *guard = list.clone();
                }
                if let Ok(mut loaded) = state.stremio_addons_disk_loaded.lock() {
                    *loaded = Some(auth_key.clone());
                }
                account_addons = list;
                refreshed_account = true;
            }
            Err(err) => {
                if refresh || (account_addons.is_empty() && custom_urls.is_empty()) {
                    return Err(err.to_string());
                }
                debug!(error = %err, "failed to refresh Stremio account addons; using fallback");
            }
        }
    }

    let mut seen_ids = HashSet::new();
    let mut resolved = Vec::new();

    for desc in &account_addons {
        let id = desc.canonical_id();
        if id.is_empty() || !seen_ids.insert(id.clone()) {
            continue;
        }
        let enabled = !disabled_ids.contains(&id);
        let dto = descriptor_to_user_addon_dto(desc, StremioAddonSource::Account, enabled);
        resolved.push(ResolvedUserAddon {
            descriptor: desc.clone(),
            dto,
        });
    }

    let mut fetched_custom = false;
    if !custom_urls.is_empty() {
        let cached_custom = state
            .stremio_custom_addons
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let mut to_fetch = Vec::new();
        let mut custom_descriptors: HashMap<String, StremioAddonDescriptor> = HashMap::new();

        for url in &custom_urls {
            let id = normalize_stremio_addon_id(url);
            if id.is_empty() || seen_ids.contains(&id) {
                continue;
            }
            if !refresh {
                if let Some(desc) = cached_custom.get(&id) {
                    custom_descriptors.insert(id, desc.clone());
                    continue;
                }
            }
            to_fetch.push((id, url.clone()));
        }

        if !to_fetch.is_empty() {
            let mut set = tokio::task::JoinSet::new();
            for (id, url) in to_fetch {
                let api = state.stremio_api.clone();
                set.spawn(async move {
                    let res = tokio::time::timeout(
                        Duration::from_secs(8),
                        api.fetch_addon_descriptor(&url),
                    )
                    .await;
                    (id, url, res)
                });
            }

            let mut newly_cached = Vec::new();
            while let Some(joined) = set.join_next().await {
                if let Ok((id, url, res)) = joined {
                    match res {
                        Ok(Ok(desc)) => {
                            let canonical = desc.canonical_id();
                            newly_cached.push((canonical.clone(), desc.clone()));
                            custom_descriptors.insert(id, desc);
                            fetched_custom = true;
                        }
                        Ok(Err(err)) => {
                            debug!(url = %url, error = %err, "failed to fetch custom Stremio addon manifest");
                            custom_descriptors.insert(id, fallback_custom_addon_descriptor(&url));
                        }
                        Err(_) => {
                            debug!(url = %url, "timed out fetching custom Stremio addon manifest");
                            custom_descriptors.insert(id, fallback_custom_addon_descriptor(&url));
                        }
                    }
                }
            }

            if !newly_cached.is_empty() {
                if let Ok(mut guard) = state.stremio_custom_addons.write() {
                    for (k, v) in newly_cached {
                        guard.insert(k, v);
                    }
                }
            }
        }

        for url in &custom_urls {
            let id = normalize_stremio_addon_id(url);
            if id.is_empty() || !seen_ids.insert(id.clone()) {
                continue;
            }
            let desc = custom_descriptors
                .remove(&id)
                .unwrap_or_else(|| fallback_custom_addon_descriptor(url));
            let enabled = !disabled_ids.contains(&id);
            let dto = descriptor_to_user_addon_dto(&desc, StremioAddonSource::Custom, enabled);
            resolved.push(ResolvedUserAddon {
                descriptor: desc,
                dto,
            });
        }
    }

    if refreshed_account || fetched_custom {
        let custom_snapshot = state
            .stremio_custom_addons
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let disk_cache = StremioAddonsDiskCache {
            account_addons,
            custom_addons: custom_snapshot,
            fetched_at_unix_sec: Utc::now().timestamp().max(0) as u64,
            account_key: Some(auth_key),
        };
        if let Err(err) = save_stremio_addons_cache_async(&state.app_data_dir, &disk_cache).await {
            debug!(error = %err, "failed to persist Stremio addons disk cache");
        }
    }

    if refreshed_account && app.is_some() {
        let dtos: Vec<StremioUserAddonDto> = resolved.iter().map(|r| r.dto.clone()).collect();
        emit_stremio_addons(app, &dtos);
    }

    Ok((resolved, needs_swr_refresh))
}

/// Non-blocking startup / post-login warmup that populates `stremio_account_addons`
/// and notifies connected UI windows.
pub async fn warmup_stremio_addons(app: Option<&AppHandle>, state: &Arc<AppState>) {
    match resolve_user_addons(app, state, false).await {
        Ok(resolved) => {
            let dtos: Vec<StremioUserAddonDto> = resolved.iter().map(|r| r.dto.clone()).collect();
            emit_stremio_addons(app, &dtos);
            let has_series_stream = dtos.iter().any(|a| a.enabled && a.supports_series_streams);
            let has_movie_stream = dtos.iter().any(|a| a.enabled && a.supports_movie_streams);
            let updated_ctx = state.overlay.write().ok().and_then(|mut ov| {
                let ctx = ov.stremio_context.as_mut()?;
                ctx.addon_streams_available = if ctx.media_type == "movie" {
                    has_movie_stream
                } else {
                    has_series_stream
                };
                Some(ctx.clone())
            });
            if let Some(ctx) = updated_ctx {
                emit_stremio_context(app, Some(&ctx));
            }
        }
        Err(err) => {
            debug!(error = %err, "Stremio addon warmup failed");
        }
    }
}

/// Queries enabled user addons (or explicit `addon_ids` subset) for a specific episode,
/// using the 5-minute TTL `episode_streams_cache` unless `force_refresh` is true.
pub async fn fetch_episode_streams_internal(
    state: &Arc<AppState>,
    imdb_id: &str,
    season: u32,
    episode: u32,
    addon_ids: Option<&[String]>,
) -> Result<StremioEpisodeStreamsResponseDto, String> {
    fetch_episode_streams_with_options(None, state, imdb_id, season, episode, addon_ids, false)
        .await
}

fn resolve_effective_stremio_media_type(
    state: &Arc<AppState>,
    imdb_id: &str,
    season: u32,
    episode: u32,
    explicit_media_type: Option<&str>,
) -> &'static str {
    if let Some(mt) = explicit_media_type {
        if mt.trim().eq_ignore_ascii_case("movie") {
            return "movie";
        }
        return "series";
    }
    if season == 0 && episode == 0 {
        let is_movie_ctx = state
            .overlay
            .read()
            .ok()
            .and_then(|ov| {
                ov.stremio_context.as_ref().map(|ctx| {
                    ctx.imdb_id.eq_ignore_ascii_case(imdb_id) && ctx.media_type == "movie"
                })
            })
            .unwrap_or(false);
        if is_movie_ctx {
            return "movie";
        }
    }
    "series"
}

/// Progressive variant of [`fetch_episode_streams_internal`] that emits
/// `floatplay://stremio-episode-streams-partial` as each addon responds and supports `force_refresh`.
pub async fn fetch_episode_streams_with_options(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    imdb_id: &str,
    season: u32,
    episode: u32,
    addon_ids: Option<&[String]>,
    force_refresh: bool,
) -> Result<StremioEpisodeStreamsResponseDto, String> {
    fetch_episode_streams_with_media_type(
        app,
        state,
        imdb_id,
        season,
        episode,
        addon_ids,
        force_refresh,
        None,
    )
    .await
}

/// Queries enabled user addons (or explicit `addon_ids` subset) for a series episode or movie.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_episode_streams_with_media_type(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    imdb_id: &str,
    season: u32,
    episode: u32,
    addon_ids: Option<&[String]>,
    force_refresh: bool,
    media_type: Option<&str>,
) -> Result<StremioEpisodeStreamsResponseDto, String> {
    let is_signed_in = {
        let store = state.profile_store.lock().await;
        store.stremio_session().is_some()
    };
    if !is_signed_in {
        return Err("Sign in to your Stremio account in Sync to load episode streams.".to_string());
    }

    let eff_media_type =
        resolve_effective_stremio_media_type(state, imdb_id, season, episode, media_type);
    let is_movie = eff_media_type == "movie";
    let (eff_season, eff_episode) = if is_movie { (0, 0) } else { (season, episode) };

    let resolved = resolve_user_addons(None, state, false).await?;
    let requested_set: Option<HashSet<String>> = addon_ids.and_then(|ids| {
        let normalized: HashSet<String> = ids
            .iter()
            .map(|id| normalize_stremio_addon_id(id))
            .filter(|id| !id.is_empty())
            .collect();
        if normalized.is_empty() {
            None
        } else {
            Some(normalized)
        }
    });

    let target_addons: Vec<StremioAddonDescriptor> = resolved
        .into_iter()
        .filter(|item| match &requested_set {
            Some(req) => req.contains(&item.dto.id),
            None => item.dto.enabled,
        })
        .map(|item| item.descriptor)
        .collect();

    if target_addons.is_empty() {
        if let Ok(mut ov) = state.overlay.write() {
            ov.last_episode_streams =
                Some(((imdb_id.to_string(), eff_season, eff_episode), Vec::new()));
        }
        let resp = StremioEpisodeStreamsResponseDto {
            imdb_id: imdb_id.to_string(),
            season: eff_season,
            episode: eff_episode,
            streams: Vec::new(),
            queried_addons: 0,
            errors: Vec::new(),
        };
        emit_stremio_episode_streams_partial(
            app,
            &StremioEpisodeStreamsPartialDto {
                imdb_id: imdb_id.to_string(),
                season: eff_season,
                episode: eff_episode,
                streams: Vec::new(),
                queried_addons: 0,
                total_addons: 0,
                done: true,
                errors: Vec::new(),
            },
        );
        return Ok(resp);
    }

    let mut addon_key_list: Vec<String> = target_addons.iter().map(|a| a.canonical_id()).collect();
    addon_key_list.sort();
    addon_key_list.dedup();
    let cache_key: EpisodeStreamsCacheKey = (
        imdb_id.trim().to_ascii_lowercase(),
        eff_media_type.to_string(),
        eff_season,
        eff_episode,
        addon_key_list,
    );

    if !force_refresh {
        let cached = state
            .episode_streams_cache
            .lock()
            .ok()
            .and_then(|mut c| c.get(&cache_key));
        if let Some(resp) = cached {
            if let Ok(mut ov) = state.overlay.write() {
                ov.last_episode_streams = Some((
                    (imdb_id.to_string(), eff_season, eff_episode),
                    resp.streams.clone(),
                ));
            }
            emit_stremio_episode_streams_partial(
                app,
                &StremioEpisodeStreamsPartialDto {
                    imdb_id: resp.imdb_id.clone(),
                    season: resp.season,
                    episode: resp.episode,
                    streams: resp.streams.clone(),
                    queried_addons: resp.queried_addons,
                    total_addons: resp.queried_addons,
                    done: true,
                    errors: resp.errors.clone(),
                },
            );
            return Ok(resp);
        }
    }

    let total_addons = target_addons
        .iter()
        .filter(|a| {
            let supports = if is_movie {
                a.supports_movie_stream(imdb_id)
            } else {
                a.supports_series_stream(imdb_id)
            };
            supports && !a.base_url().is_empty()
        })
        .count();

    let mut acc_streams: Vec<StremioAddonStream> = Vec::new();
    let mut acc_errors: Vec<String> = Vec::new();
    let mut queried_count = 0usize;

    let report = if is_movie {
        state
            .stremio_api
            .fetch_movie_streams_streaming(&target_addons, imdb_id, |_addon, res| {
                queried_count += 1;
                match res {
                    Ok(streams) => acc_streams.extend_from_slice(streams),
                    Err(err) => acc_errors.push(err.to_string()),
                }
                emit_stremio_episode_streams_partial(
                    app,
                    &StremioEpisodeStreamsPartialDto {
                        imdb_id: imdb_id.to_string(),
                        season: eff_season,
                        episode: eff_episode,
                        streams: acc_streams.clone(),
                        queried_addons: queried_count,
                        total_addons,
                        done: false,
                        errors: acc_errors.clone(),
                    },
                );
            })
            .await
    } else {
        state
            .stremio_api
            .fetch_episode_streams_streaming(
                &target_addons,
                imdb_id,
                eff_season,
                eff_episode,
                |_addon, res| {
                    queried_count += 1;
                    match res {
                        Ok(streams) => acc_streams.extend_from_slice(streams),
                        Err(err) => acc_errors.push(err.to_string()),
                    }
                    emit_stremio_episode_streams_partial(
                        app,
                        &StremioEpisodeStreamsPartialDto {
                            imdb_id: imdb_id.to_string(),
                            season: eff_season,
                            episode: eff_episode,
                            streams: acc_streams.clone(),
                            queried_addons: queried_count,
                            total_addons,
                            done: false,
                            errors: acc_errors.clone(),
                        },
                    );
                },
            )
            .await
    };

    let response = StremioEpisodeStreamsResponseDto {
        imdb_id: imdb_id.to_string(),
        season: eff_season,
        episode: eff_episode,
        streams: report.streams,
        queried_addons: report.queried_addons,
        errors: report.errors,
    };

    if !response.streams.is_empty() || response.errors.is_empty() {
        if let Ok(mut cache) = state.episode_streams_cache.lock() {
            cache.insert(cache_key, response.clone());
        }
    }

    if let Ok(mut ov) = state.overlay.write() {
        ov.last_episode_streams = Some((
            (imdb_id.to_string(), eff_season, eff_episode),
            response.streams.clone(),
        ));
    }

    emit_stremio_episode_streams_partial(
        app,
        &StremioEpisodeStreamsPartialDto {
            imdb_id: response.imdb_id.clone(),
            season: response.season,
            episode: response.episode,
            streams: response.streams.clone(),
            queried_addons: response.queried_addons,
            total_addons,
            done: true,
            errors: response.errors.clone(),
        },
    );

    Ok(response)
}

/// Auto-picks the highest-priority stream when no addon player is locked yet:
/// preferred `binge_group` -> direct HTTP URL -> torrent `info_hash` -> first stream.
pub fn pick_best_stremio_addon_stream(
    streams: &[StremioAddonStream],
    preferred_binge_group: Option<&str>,
) -> Option<StremioAddonStream> {
    if streams.is_empty() {
        return None;
    }
    if let Some(bg) = preferred_binge_group
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(matched) = streams
            .iter()
            .find(|s| s.binge_group.as_deref().map(str::trim) == Some(bg))
        {
            return Some(matched.clone());
        }
    }
    if let Some(direct) = streams.iter().find(|s| {
        s.url
            .as_deref()
            .map(str::trim)
            .is_some_and(|u| !u.is_empty())
    }) {
        return Some(direct.clone());
    }
    streams
        .iter()
        .find(|s| {
            s.info_hash
                .as_deref()
                .map(str::trim)
                .is_some_and(|h| !h.is_empty())
        })
        .cloned()
        .or_else(|| streams.first().cloned())
}

fn effective_stream_key(stream: &StremioAddonStream) -> String {
    let trimmed = stream.stream_key.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        compute_stream_key(stream)
    }
}

fn is_stream_failed(stream: &StremioAddonStream, failed_keys: &[String]) -> bool {
    if failed_keys.is_empty() {
        return false;
    }
    let eff = effective_stream_key(stream);
    let computed = compute_stream_key(stream);
    failed_keys.iter().any(|fk| fk == &eff || fk == &computed)
}

#[allow(clippy::too_many_arguments)]
pub async fn build_stremio_fallback_dto(
    state: &Arc<AppState>,
    imdb_id: &str,
    season: u32,
    episode: u32,
    episode_title: &str,
    reason_kind: StremioPlayerFallbackReason,
    failed_addon_id: Option<&str>,
    failed_addon_name: Option<&str>,
    failed_player_label: Option<&str>,
    candidate_streams: Option<Vec<StremioAddonStream>>,
    failed_keys: &[String],
    error_detail: Option<&str>,
) -> StremioPlayerFallbackDto {
    build_stremio_fallback_dto_with_media_type(
        state,
        imdb_id,
        season,
        episode,
        episode_title,
        reason_kind,
        failed_addon_id,
        failed_addon_name,
        failed_player_label,
        candidate_streams,
        failed_keys,
        error_detail,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn build_stremio_fallback_dto_with_media_type(
    state: &Arc<AppState>,
    imdb_id: &str,
    season: u32,
    episode: u32,
    episode_title: &str,
    reason_kind: StremioPlayerFallbackReason,
    failed_addon_id: Option<&str>,
    failed_addon_name: Option<&str>,
    failed_player_label: Option<&str>,
    candidate_streams: Option<Vec<StremioAddonStream>>,
    failed_keys: &[String],
    error_detail: Option<&str>,
    media_type: Option<&str>,
) -> StremioPlayerFallbackDto {
    let eff_media_type =
        resolve_effective_stremio_media_type(state, imdb_id, season, episode, media_type);
    let is_movie = eff_media_type == "movie";
    let has_disabled_addons = match resolve_user_addons(None, state, false).await {
        Ok(list) => list.iter().any(|a| {
            let supports = if is_movie {
                a.dto.supports_movie_streams
            } else {
                a.dto.supports_series_streams
            };
            supports && !a.dto.enabled
        }),
        Err(_) => false,
    };

    let raw_streams = if let Some(streams) = candidate_streams {
        streams
    } else {
        let cached = state.overlay.read().ok().and_then(|ov| {
            let ((c_id, c_s, c_e), ref list) = ov.last_episode_streams.as_ref()?;
            if c_id.eq_ignore_ascii_case(imdb_id) && *c_s == season && *c_e == episode {
                Some(list.clone())
            } else {
                None
            }
        });
        match cached {
            Some(list) => list,
            None => fetch_episode_streams_with_media_type(
                None,
                state,
                imdb_id,
                season,
                episode,
                None,
                false,
                Some(eff_media_type),
            )
            .await
            .map(|r| r.streams)
            .unwrap_or_default(),
        }
    };

    let remaining: Vec<StremioAddonStream> = raw_streams
        .into_iter()
        .filter(|s| !is_stream_failed(s, failed_keys))
        .collect();

    let norm_failed_addon = failed_addon_id
        .map(normalize_stremio_addon_id)
        .filter(|s| !s.is_empty());

    let (same_addon_streams, other_addon_streams): (Vec<_>, Vec<_>) =
        if let Some(ref target_addon) = norm_failed_addon {
            remaining
                .into_iter()
                .partition(|s| normalize_stremio_addon_id(&s.addon_id) == *target_addon)
        } else {
            (Vec::new(), remaining)
        };

    let effective_reason = if reason_kind == StremioPlayerFallbackReason::PathNotFound
        && same_addon_streams.is_empty()
        && other_addon_streams.is_empty()
    {
        StremioPlayerFallbackReason::NoStreamsFound
    } else {
        reason_kind
    };

    let addon_label = failed_addon_name.unwrap_or("addon");
    let player_label = failed_player_label.unwrap_or(addon_label);
    let message = match effective_reason {
        StremioPlayerFallbackReason::AddonDisabled => format!(
            "{addon_label} is currently disabled for S{season:02}E{episode:02}. Re-enable {addon_label} or choose a player from another addon."
        ),
        StremioPlayerFallbackReason::StreamLaunchFailed
        | StremioPlayerFallbackReason::PlaybackError => {
            let detail = error_detail
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| format!(" ({s})"))
                .unwrap_or_default();
            let guidance = if !same_addon_streams.is_empty() {
                format!("Try another player from {addon_label} or switch addons.")
            } else if !other_addon_streams.is_empty() {
                "Switch to a different addon.".to_string()
            } else {
                "Enable more addons or choose another source.".to_string()
            };
            format!("\"{player_label}\" from {addon_label} failed to play{detail}. {guidance}")
        }
        StremioPlayerFallbackReason::PathNotFound => {
            if !same_addon_streams.is_empty() {
                format!(
                    "\"{player_label}\" from {addon_label} isn't available for S{season:02}E{episode:02}. Try another player from {addon_label} or switch addons."
                )
            } else if !other_addon_streams.is_empty() {
                format!(
                    "{addon_label} has no matching player for S{season:02}E{episode:02}. Switch to a different addon."
                )
            } else {
                format!("No streams found from enabled addons for S{season:02}E{episode:02}.")
            }
        }
        StremioPlayerFallbackReason::NoStreamsFound => {
            format!("No streams found from enabled addons for S{season:02}E{episode:02}.")
        }
    };

    StremioPlayerFallbackDto {
        imdb_id: imdb_id.to_string(),
        season,
        episode,
        episode_title: episode_title.to_string(),
        reason_kind: effective_reason,
        message,
        failed_addon_id: failed_addon_id.map(str::to_string),
        failed_addon_name: failed_addon_name.map(str::to_string),
        failed_player_label: failed_player_label.map(str::to_string),
        same_addon_streams,
        other_addon_streams,
        has_disabled_addons,
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_addon_playback_failure(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    imdb_id: &str,
    season: u32,
    episode: u32,
    episode_title: &str,
    stream: &StremioAddonStream,
    stream_key: &str,
    reason_kind: StremioPlayerFallbackReason,
    error_detail: Option<&str>,
    media_type: Option<&str>,
) -> StremioPlayerFallbackDto {
    let failed_keys = if let Ok(mut ov) = state.overlay.write() {
        let target = (imdb_id.to_ascii_lowercase(), season, episode);
        if ov.failed_stream_target.as_ref() != Some(&target) {
            ov.failed_stream_keys.clear();
            ov.failed_stream_target = Some(target);
        }
        if !stream_key.trim().is_empty() && !ov.failed_stream_keys.iter().any(|k| k == stream_key) {
            ov.failed_stream_keys.push(stream_key.to_string());
        }
        ov.last_error = None;
        ov.failed_stream_keys.clone()
    } else {
        vec![stream_key.to_string()]
    };

    let player_label = stream
        .name
        .clone()
        .or_else(|| stream.player_signature.clone())
        .unwrap_or_else(|| stream.addon_name.clone());

    let fallback = build_stremio_fallback_dto_with_media_type(
        state,
        imdb_id,
        season,
        episode,
        episode_title,
        reason_kind,
        Some(&stream.addon_id),
        Some(&stream.addon_name),
        Some(&player_label),
        None,
        &failed_keys,
        error_detail,
        media_type,
    )
    .await;

    if let Ok(mut ov) = state.overlay.write() {
        ov.stremio_player_fallback = Some(fallback.clone());
    }
    emit_stremio_player_fallback(app, Some(&fallback));
    emit_state_and_rpc(app, state).await;
    fallback
}

fn resolve_episode_title_for_fallback(
    state: &Arc<AppState>,
    imdb_id: &str,
    season: u32,
    episode: u32,
    full_title: &str,
) -> String {
    if let Ok(ov) = state.overlay.read() {
        if let Some(ref ctx) = ov.stremio_context {
            if ctx.imdb_id.eq_ignore_ascii_case(imdb_id) {
                if let Some(ep) = ctx
                    .episodes
                    .iter()
                    .find(|ep| ep.season == season && ep.episode == episode)
                {
                    return ep.title.clone();
                }
            }
        }
    }
    full_title
        .rsplit(" — ")
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("Episode {episode}"))
}

#[allow(clippy::too_many_arguments)]
pub async fn play_stremio_local_episode_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    info_hash: String,
    file_index: u32,
    title: String,
    imdb_id: String,
    season: u32,
    episode: u32,
) -> Result<PlaybackState, String> {
    let hash = info_hash.trim();
    if hash.is_empty() {
        return Err("infoHash must not be empty".to_string());
    }
    let url = format!("{}/{hash}/{file_index}", state.stremio_local.base_url());
    let payload = OpenMediaPayload {
        url,
        title: Some(title),
        imdb_id: Some(imdb_id),
        media_type: Some("series".to_string()),
        season: Some(season),
        episode: Some(episode),
        source_origin: Some("stremio-local".to_string()),
        ..Default::default()
    };
    open_media_unified(app, state, payload, false, false, None, Vec::new()).await
}

pub async fn play_stremio_addon_stream_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    stream: StremioAddonStreamDto,
    imdb_id: String,
    season: u32,
    episode: u32,
    title: String,
) -> Result<PlaybackState, String> {
    play_stremio_addon_stream_with_media_type(
        app, state, stream, imdb_id, season, episode, title, None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn play_stremio_addon_stream_with_media_type(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    mut stream: StremioAddonStreamDto,
    imdb_id: String,
    season: u32,
    episode: u32,
    title: String,
    media_type: Option<&str>,
) -> Result<PlaybackState, String> {
    let eff_media_type =
        resolve_effective_stremio_media_type(state, &imdb_id, season, episode, media_type);
    let is_movie = eff_media_type == "movie";
    let (eff_season, eff_episode) = if is_movie { (0, 0) } else { (season, episode) };

    let norm_addon_id = normalize_stremio_addon_id(&stream.addon_id);
    if !norm_addon_id.is_empty() {
        stream.addon_id = norm_addon_id;
    }
    if stream.player_signature.is_none() {
        stream.player_signature =
            compute_player_signature(stream.name.as_deref(), stream.title.as_deref());
    }
    let stream_key = effective_stream_key(&stream);
    if stream.stream_key.trim().is_empty() {
        stream.stream_key = stream_key.clone();
    }

    let pref = StremioPlayerPreference::from_stream(&stream);
    let episode_title = if is_movie {
        title.clone()
    } else {
        resolve_episode_title_for_fallback(state, &imdb_id, eff_season, eff_episode, &title)
    };

    if let Ok(mut ov) = state.overlay.write() {
        let target = (imdb_id.to_ascii_lowercase(), eff_season, eff_episode);
        if ov.failed_stream_target.as_ref() != Some(&target) {
            ov.failed_stream_keys.clear();
            ov.failed_stream_target = Some(target);
        }
        ov.active_player = Some(pref.clone());
        ov.active_binge_group = pref.binge_group.clone();
        if let Some(ref mut ctx) = ov.stremio_context {
            if ctx.imdb_id.eq_ignore_ascii_case(&imdb_id) {
                ctx.active_player = Some(pref.clone());
                ctx.active_binge_group = pref.binge_group.clone();
            }
        }
    }

    let url = if let Some(direct_url) = stream.url.clone().filter(|u| !u.trim().is_empty()) {
        direct_url
    } else if let Some(hash) = stream.info_hash.clone().filter(|h| !h.trim().is_empty()) {
        match state
            .stremio_local
            .ensure_torrent_stream_with_options(
                &hash,
                stream.file_idx,
                &stream.sources,
                (!is_movie).then_some(eff_season),
                (!is_movie).then_some(eff_episode),
            )
            .await
        {
            Ok(resolved_url) => resolved_url,
            Err(err) => {
                let err_msg = err.to_string();
                if let Ok(mut ov) = state.overlay.write() {
                    ov.pending_addon_playback = None;
                }
                handle_addon_playback_failure(
                    app,
                    state,
                    &imdb_id,
                    eff_season,
                    eff_episode,
                    &episode_title,
                    &stream,
                    &stream_key,
                    StremioPlayerFallbackReason::StreamLaunchFailed,
                    Some(&err_msg),
                    Some(eff_media_type),
                )
                .await;
                return Err(err_msg);
            }
        }
    } else {
        return Err("Selected stream has neither a URL nor an infoHash".to_string());
    };

    if let Ok(mut ov) = state.overlay.write() {
        ov.pending_addon_playback = Some(PendingAddonPlayback {
            imdb_id: imdb_id.clone(),
            season: eff_season,
            episode: eff_episode,
            episode_title: episode_title.clone(),
            stream: stream.clone(),
            stream_key: stream_key.clone(),
            expected_url: url.clone(),
            confirmed_playing: false,
        });
    }

    let payload = OpenMediaPayload {
        url,
        title: Some(title),
        headers: stream.proxy_headers.clone(),
        imdb_id: Some(imdb_id.clone()),
        media_type: Some(eff_media_type.to_string()),
        season: (!is_movie).then_some(eff_season),
        episode: (!is_movie).then_some(eff_episode),
        source_origin: Some("stremio-addon".to_string()),
        ..Default::default()
    };

    match open_media_unified(app, state, payload, false, false, None, Vec::new()).await {
        Ok(playback_state) => Ok(playback_state),
        Err(err_msg) => {
            if let Ok(mut ov) = state.overlay.write() {
                ov.pending_addon_playback = None;
            }
            handle_addon_playback_failure(
                app,
                state,
                &imdb_id,
                eff_season,
                eff_episode,
                &episode_title,
                &stream,
                &stream_key,
                StremioPlayerFallbackReason::StreamLaunchFailed,
                Some(&err_msg),
                Some(eff_media_type),
            )
            .await;
            Err(err_msg)
        }
    }
}

pub async fn play_next_stremio_episode_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
) -> Result<NextStremioEpisodeResultDto, String> {
    let is_signed_in = {
        let store = state.profile_store.lock().await;
        store.stremio_session().is_some()
    };
    if !is_signed_in {
        return Ok(NextStremioEpisodeResultDto {
            switched: false,
            next_episode: None,
            fallback: None,
            message: Some(
                "Sign in to Stremio with an active series to play the next episode.".to_string(),
            ),
        });
    }

    let (ctx, locked_player) = match state.overlay.read() {
        Ok(ov) => (
            ov.stremio_context.clone(),
            ov.active_player.clone().or_else(|| {
                ov.stremio_context
                    .as_ref()
                    .and_then(|c| c.active_player.clone())
            }),
        ),
        Err(_) => return Err("overlay state lock poisoned".to_string()),
    };

    let Some(ctx) = ctx else {
        return Ok(NextStremioEpisodeResultDto {
            switched: false,
            next_episode: None,
            fallback: None,
            message: Some("No active Stremio series context.".to_string()),
        });
    };

    let Some(next_ep) = find_next_stremio_episode(&ctx) else {
        return Ok(NextStremioEpisodeResultDto {
            switched: false,
            next_episode: None,
            fallback: None,
            message: Some("No next episode available in series.".to_string()),
        });
    };

    let ep_title = format!(
        "{} · S{:02}E{:02} — {}",
        ctx.series_title, next_ep.season, next_ep.episode, next_ep.title
    );

    let failed_keys = if let Ok(mut ov) = state.overlay.write() {
        let target = (
            ctx.imdb_id.to_ascii_lowercase(),
            next_ep.season,
            next_ep.episode,
        );
        if ov.failed_stream_target.as_ref() != Some(&target) {
            ov.failed_stream_keys.clear();
            ov.failed_stream_target = Some(target);
        }
        ov.failed_stream_keys.clone()
    } else {
        Vec::new()
    };

    if let Some(pref) = locked_player {
        let user_addons = resolve_user_addons(app, state, false).await?;
        let locked_norm_id = normalize_stremio_addon_id(&pref.addon_id);
        let locked_enabled = user_addons
            .iter()
            .find(|a| a.dto.id == locked_norm_id)
            .is_some_and(|a| a.dto.enabled);
        let failed_player_label = pref
            .stream_name
            .clone()
            .or_else(|| pref.player_signature.clone())
            .unwrap_or_else(|| pref.addon_name.clone());

        if !locked_enabled {
            let streams_resp = fetch_episode_streams_internal(
                state,
                &ctx.imdb_id,
                next_ep.season,
                next_ep.episode,
                None,
            )
            .await?;
            let fallback = build_stremio_fallback_dto(
                state,
                &ctx.imdb_id,
                next_ep.season,
                next_ep.episode,
                &next_ep.title,
                StremioPlayerFallbackReason::AddonDisabled,
                Some(&pref.addon_id),
                Some(&pref.addon_name),
                Some(&failed_player_label),
                Some(streams_resp.streams),
                &failed_keys,
                None,
            )
            .await;
            if let Ok(mut ov) = state.overlay.write() {
                ov.stremio_player_fallback = Some(fallback.clone());
            }
            emit_stremio_player_fallback(app, Some(&fallback));
            let msg = fallback.message.clone();
            return Ok(NextStremioEpisodeResultDto {
                switched: false,
                next_episode: Some(next_ep),
                fallback: Some(fallback),
                message: Some(msg),
            });
        }

        // Query ONLY the locked addon first so fast locked addons start immediately without
        // waiting on slower addons; fall back to all enabled addons only on miss or failure.
        let locked_resp = fetch_episode_streams_internal(
            state,
            &ctx.imdb_id,
            next_ep.season,
            next_ep.episode,
            Some(std::slice::from_ref(&locked_norm_id)),
        )
        .await?;

        if let Some(matched) = match_stream_for_player_path(
            &locked_resp.streams,
            &pref,
            ctx.active_info_hash.as_deref(),
            &failed_keys,
        ) {
            match play_stremio_addon_stream_internal(
                app,
                state,
                matched,
                ctx.imdb_id.clone(),
                next_ep.season,
                next_ep.episode,
                ep_title,
            )
            .await
            {
                Ok(_) => {
                    return Ok(NextStremioEpisodeResultDto {
                        switched: true,
                        next_episode: Some(next_ep),
                        fallback: None,
                        message: None,
                    });
                }
                Err(err_msg) => {
                    // Refresh full streams if other addons were not queried yet so fallback lists alternatives.
                    if let Ok(all_resp) = fetch_episode_streams_internal(
                        state,
                        &ctx.imdb_id,
                        next_ep.season,
                        next_ep.episode,
                        None,
                    )
                    .await
                    {
                        let existing_fb = state
                            .overlay
                            .read()
                            .ok()
                            .and_then(|ov| ov.stremio_player_fallback.clone());
                        if let Some(prev_fb) = existing_fb {
                            let updated_fb = build_stremio_fallback_dto(
                                state,
                                &ctx.imdb_id,
                                next_ep.season,
                                next_ep.episode,
                                &next_ep.title,
                                prev_fb.reason_kind,
                                prev_fb.failed_addon_id.as_deref(),
                                prev_fb.failed_addon_name.as_deref(),
                                prev_fb.failed_player_label.as_deref(),
                                Some(all_resp.streams),
                                &failed_keys,
                                Some(&err_msg),
                            )
                            .await;
                            if let Ok(mut ov) = state.overlay.write() {
                                ov.stremio_player_fallback = Some(updated_fb.clone());
                            }
                            emit_stremio_player_fallback(app, Some(&updated_fb));
                        }
                    }
                    let fb = state
                        .overlay
                        .read()
                        .ok()
                        .and_then(|ov| ov.stremio_player_fallback.clone());
                    return Ok(NextStremioEpisodeResultDto {
                        switched: false,
                        next_episode: Some(next_ep),
                        fallback: fb,
                        message: Some(err_msg),
                    });
                }
            }
        }

        // Locked addon missed: query all enabled addons to offer same/other addon alternatives.
        let streams_resp = fetch_episode_streams_internal(
            state,
            &ctx.imdb_id,
            next_ep.season,
            next_ep.episode,
            None,
        )
        .await?;

        let fallback = build_stremio_fallback_dto(
            state,
            &ctx.imdb_id,
            next_ep.season,
            next_ep.episode,
            &next_ep.title,
            StremioPlayerFallbackReason::PathNotFound,
            Some(&pref.addon_id),
            Some(&pref.addon_name),
            Some(&failed_player_label),
            Some(streams_resp.streams),
            &failed_keys,
            None,
        )
        .await;
        if let Ok(mut ov) = state.overlay.write() {
            ov.stremio_player_fallback = Some(fallback.clone());
        }
        emit_stremio_player_fallback(app, Some(&fallback));
        let msg = fallback.message.clone();
        return Ok(NextStremioEpisodeResultDto {
            switched: false,
            next_episode: Some(next_ep),
            fallback: Some(fallback),
            message: Some(msg),
        });
    }

    // No locked player yet: use instant local torrent file if available,
    // otherwise auto-pick best stream from enabled addons and lock onto its player path.
    if let (Some(file_idx), Some(ref hash)) = (next_ep.local_file_index, &ctx.active_info_hash) {
        match play_stremio_local_episode_internal(
            app,
            state,
            hash.clone(),
            file_idx,
            ep_title,
            ctx.imdb_id.clone(),
            next_ep.season,
            next_ep.episode,
        )
        .await
        {
            Ok(_) => {
                return Ok(NextStremioEpisodeResultDto {
                    switched: true,
                    next_episode: Some(next_ep),
                    fallback: None,
                    message: None,
                });
            }
            Err(err_msg) => {
                return Ok(NextStremioEpisodeResultDto {
                    switched: false,
                    next_episode: Some(next_ep),
                    fallback: None,
                    message: Some(err_msg),
                });
            }
        }
    }

    let streams_resp =
        fetch_episode_streams_internal(state, &ctx.imdb_id, next_ep.season, next_ep.episode, None)
            .await?;
    let available: Vec<StremioAddonStream> = streams_resp
        .streams
        .into_iter()
        .filter(|s| !is_stream_failed(s, &failed_keys))
        .collect();

    let Some(best) = pick_best_stremio_addon_stream(&available, ctx.active_binge_group.as_deref())
    else {
        let fallback = build_stremio_fallback_dto(
            state,
            &ctx.imdb_id,
            next_ep.season,
            next_ep.episode,
            &next_ep.title,
            StremioPlayerFallbackReason::NoStreamsFound,
            None,
            None,
            None,
            Some(Vec::new()),
            &failed_keys,
            None,
        )
        .await;
        if let Ok(mut ov) = state.overlay.write() {
            ov.stremio_player_fallback = Some(fallback.clone());
        }
        emit_stremio_player_fallback(app, Some(&fallback));
        let msg = fallback.message.clone();
        return Ok(NextStremioEpisodeResultDto {
            switched: false,
            next_episode: Some(next_ep),
            fallback: Some(fallback),
            message: Some(msg),
        });
    };

    match play_stremio_addon_stream_internal(
        app,
        state,
        best,
        ctx.imdb_id.clone(),
        next_ep.season,
        next_ep.episode,
        ep_title,
    )
    .await
    {
        Ok(_) => Ok(NextStremioEpisodeResultDto {
            switched: true,
            next_episode: Some(next_ep),
            fallback: None,
            message: None,
        }),
        Err(err_msg) => {
            let fb = state
                .overlay
                .read()
                .ok()
                .and_then(|ov| ov.stremio_player_fallback.clone());
            Ok(NextStremioEpisodeResultDto {
                switched: false,
                next_episode: Some(next_ep),
                fallback: fb,
                message: Some(err_msg),
            })
        }
    }
}

/// Spawns a non-blocking write-back of playback progress to Stremio (`datastorePut`)
/// using the currently loaded engine media (or `ov.stremio_context` fallback).
pub async fn spawn_stremio_progress_sync(
    state: &Arc<AppState>,
    time_pos_sec: f64,
    duration_sec: f64,
) {
    let snap = state.engine.state().await;
    if snap.is_live {
        return;
    }
    let (mut imdb_id, mut season, mut episode, mut title) = match snap.media {
        Some(m) => (m.imdb_id, m.season, m.episode, m.title),
        None => (None, None, None, None),
    };
    if imdb_id.is_none() {
        if let Ok(ov) = state.overlay.read() {
            if let Some(ref ctx) = ov.stremio_context {
                imdb_id = Some(ctx.imdb_id.clone());
                if season.is_none() {
                    season = ctx.active_season;
                }
                if episode.is_none() {
                    episode = ctx.active_episode;
                }
                if title.is_none() {
                    title = Some(ctx.series_title.clone());
                }
            }
        }
    }
    let dur = if duration_sec > 0.0 {
        duration_sec
    } else {
        snap.duration_sec
    };
    spawn_stremio_progress_sync_for_media(
        state,
        imdb_id,
        season,
        episode,
        title,
        time_pos_sec,
        dur,
    )
    .await;
}

pub async fn spawn_stremio_progress_sync_for_media(
    state: &Arc<AppState>,
    imdb_id: Option<String>,
    season: Option<u32>,
    episode: Option<u32>,
    title: Option<String>,
    time_pos_sec: f64,
    duration_sec: f64,
) {
    let Some(imdb_id) = imdb_id.filter(|id| !id.trim().is_empty()) else {
        return;
    };
    let session = {
        let store = state.profile_store.lock().await;
        store.stremio_session().cloned()
    };
    let Some(session) = session.filter(|s| s.sync_progress_enabled) else {
        return;
    };

    let video_id = stremio_video_id(&imdb_id, season, episode);
    let media_type = if season.is_some() && episode.is_some() {
        "series"
    } else {
        "movie"
    };
    let offset_ms = (time_pos_sec.max(0.0) * 1000.0) as u64;
    let duration_ms = (duration_sec.max(0.0) * 1000.0) as u64;
    let now_iso = Utc::now().to_rfc3339();
    let item = StremioLibraryItem {
        id: imdb_id,
        name: title,
        media_type: Some(media_type.to_string()),
        mtime: Some(now_iso.clone()),
        state: StremioLibraryItemState {
            last_watched: Some(now_iso),
            time_watched: offset_ms,
            time_offset: offset_ms,
            duration: duration_ms,
            video_id: Some(video_id),
            ..Default::default()
        },
        ..Default::default()
    };

    let client = state.stremio_api.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(err) = client.put_library_progress(&session.auth_key, &item).await {
            debug!(error = %err, "failed to sync playback progress to Stremio");
        }
    });
}

/// Converts opened media metadata into a privacy-safe [`local_rpc::watch_together::WatchTogetherMedia`]
/// identity (never leaking loopback `127.0.0.1:11470`, debrid tokens, or full local filesystem paths).
pub fn watch_together_media_from_open(
    payload: &OpenMediaPayload,
    origin_url: &str,
    yt_id: Option<&str>,
    duration_hint_sec: Option<f64>,
) -> Option<local_rpc::watch_together::WatchTogetherMedia> {
    use local_rpc::watch_together::{
        extract_basename, validate_watch_together_media, WatchTogetherMedia,
    };

    let (is_stremio_local, local_hash, local_file_idx) = parse_stremio_local_url(&payload.url);
    if let Some(imdb_id) = payload
        .imdb_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let candidate = WatchTogetherMedia::Stremio {
            imdb_id: imdb_id.to_string(),
            season: payload.season,
            episode: payload.episode,
            title: payload.title.clone(),
            info_hash: if is_stremio_local { local_hash } else { None },
            file_idx: if is_stremio_local {
                local_file_idx
            } else {
                None
            },
        };
        if validate_watch_together_media(&candidate).is_ok() {
            return Some(candidate);
        }
    }

    let yt_video_id = yt_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| extract_youtube_video_id(origin_url));
    if let Some(video_id) = yt_video_id {
        let url = format!("https://www.youtube.com/watch?v={video_id}");
        let candidate = WatchTogetherMedia::Youtube {
            video_id,
            url,
            title: payload.title.clone(),
            is_live: payload.is_live,
        };
        if validate_watch_together_media(&candidate).is_ok() {
            return Some(candidate);
        }
    }

    let check_url = if !origin_url.trim().is_empty() && !is_ephemeral_stream_url(origin_url) {
        origin_url.trim()
    } else {
        payload.url.trim()
    };
    if let Ok(parsed) = url::Url::parse(check_url) {
        if parsed.scheme().eq_ignore_ascii_case("file") {
            let path = parsed.to_file_path().ok();
            let file_name = path
                .as_deref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| extract_basename(check_url));
            let file_size_bytes = path
                .as_deref()
                .and_then(|p| std::fs::metadata(p).ok())
                .map(|m| m.len());
            let candidate = WatchTogetherMedia::LocalFile {
                file_name,
                duration_sec: duration_hint_sec.filter(|d| d.is_finite() && *d > 0.0),
                file_size_bytes,
            };
            return validate_watch_together_media(&candidate)
                .ok()
                .map(|()| candidate);
        }
        if matches!(parsed.scheme(), "http" | "https")
            && !is_stremio_local
            && is_safe_watch_together_stream_url(&parsed)
        {
            let candidate = WatchTogetherMedia::StreamUrl {
                url: check_url.to_string(),
                title: payload.title.clone(),
                is_live: payload.is_live,
            };
            if validate_watch_together_media(&candidate).is_ok() {
                return Some(candidate);
            }
        }
    }

    None
}

fn is_safe_watch_together_stream_url(parsed: &url::Url) -> bool {
    const DEBRID_DOMAIN_NEEDLES: &[&str] = &[
        "real-debrid",
        "alldebrid",
        "premiumize",
        "torbox",
        "debrid-link",
        "offcloud",
        "easynews",
    ];
    const SECRET_QUERY_KEYS: &[&str] = &[
        "token",
        "api_key",
        "apikey",
        "sig",
        "signature",
        "auth",
        "auth_key",
        "access_token",
        "key",
        "secret",
        "pass",
        "password",
        "hash",
        "session",
        "expires",
        "hdnts",
        "policy",
    ];

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(raw_host) = parsed.host_str() else {
        return false;
    };
    let host = raw_host
        .trim_matches(|c| c == '[' || c == ']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return false;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        let is_disallowed = match ip {
            std::net::IpAddr::V4(v4) => is_disallowed_ipv4(v4),
            std::net::IpAddr::V6(v6) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    is_disallowed_ipv4(mapped)
                } else {
                    let seg0 = v6.segments()[0];
                    v6.is_loopback()
                        || v6.is_unspecified()
                        || (seg0 & 0xfe00) == 0xfc00 // ULA fc00::/7
                        || (seg0 & 0xffc0) == 0xfe80 // link-local fe80::/10
                }
            }
        };
        if is_disallowed {
            return false;
        }
    }
    if host == "rdeb.io"
        || host.ends_with(".rdeb.io")
        || DEBRID_DOMAIN_NEEDLES.iter().any(|needle| {
            host.split('.')
                .any(|label| label == *needle || label.ends_with(&format!("-{needle}")))
        })
    {
        return false;
    }
    if let Some(query) = parsed.query() {
        for pair in query.split('&') {
            if let Some((raw_key, _)) = pair.split_once('=') {
                let key = raw_key.trim().to_ascii_lowercase();
                if SECRET_QUERY_KEYS.contains(&key.as_str())
                    || key.starts_with("x-amz-")
                    || key.starts_with("x-goog-")
                {
                    return false;
                }
            }
        }
    }
    true
}

fn is_disallowed_ipv4(v4: std::net::Ipv4Addr) -> bool {
    let octets = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || (octets[0] == 100 && (octets[1] & 0b1100_0000) == 64) // CGNAT / Tailscale 100.64.0.0/10
}

/// Host adapter connecting [`crate::watch_together::WatchTogetherController`] to `AppState`.
pub struct HostWatchTogetherAdapter {
    state: std::sync::Weak<AppState>,
    app: Option<AppHandle>,
}

impl HostWatchTogetherAdapter {
    pub fn new(state: std::sync::Weak<AppState>, app: Option<AppHandle>) -> Self {
        Self { state, app }
    }
}

#[async_trait::async_trait]
impl crate::watch_together::WatchTogetherHostAdapter for HostWatchTogetherAdapter {
    async fn snapshot_playback(&self) -> PlaybackState {
        match self.state.upgrade() {
            Some(state) => state.compose_playback_state().await,
            None => PlaybackState::default(),
        }
    }

    async fn current_media_identity(
        &self,
    ) -> Option<local_rpc::watch_together::WatchTogetherMedia> {
        let state = self.state.upgrade()?;
        let snap = state.engine.state().await;
        let media = snap.media?;
        let (origin_url, yt_id) = state
            .overlay
            .read()
            .ok()
            .map(|ov| {
                (
                    ov.origin_media_url
                        .clone()
                        .or_else(|| ov.canonical_media_url.clone())
                        .unwrap_or_else(|| media.url.clone()),
                    ov.active_youtube_id.clone(),
                )
            })
            .unwrap_or_else(|| (media.url.clone(), None));
        let duration_hint =
            (snap.duration_sec.is_finite() && snap.duration_sec > 0.0).then_some(snap.duration_sec);
        watch_together_media_from_open(&media, &origin_url, yt_id.as_deref(), duration_hint)
    }

    async fn apply_remote_paused(&self, paused: bool) -> Result<(), String> {
        let Some(state) = self.state.upgrade() else {
            return Ok(());
        };
        state
            .engine
            .set_paused(paused)
            .await
            .map_err(|e| e.to_string())?;
        emit_state_and_rpc(self.app.as_ref(), &state).await;
        Ok(())
    }

    async fn apply_remote_seek(&self, target_sec: f64) -> Result<(), String> {
        let Some(state) = self.state.upgrade() else {
            return Ok(());
        };
        state
            .engine
            .seek(target_sec.max(0.0), false)
            .await
            .map_err(|e| e.to_string())
    }

    async fn apply_remote_effective_speed(&self, effective_speed: f64) -> Result<(), String> {
        let Some(state) = self.state.upgrade() else {
            return Ok(());
        };
        state
            .engine
            .set_effective_speed(effective_speed, false, false)
            .await
            .map_err(|e| e.to_string())
    }

    async fn apply_remote_base_speed(&self, speed: f64) -> Result<(), String> {
        let Some(state) = self.state.upgrade() else {
            return Ok(());
        };
        let updated = state
            .engine
            .apply_modifiers(PartialVideoModifiers {
                speed: Some(speed),
                ..Default::default()
            })
            .await
            .map_err(|e| e.to_string())?;
        if let Ok(mut ov) = state.overlay.write() {
            ov.modifiers.speed = updated.speed;
        }
        if let Ok(mut skipper) = state.silence_skipper.lock() {
            skipper.set_base_speed(updated.speed);
        }
        emit_state_and_rpc(self.app.as_ref(), &state).await;
        Ok(())
    }

    async fn restore_local_effective_speed(&self) -> Result<(), String> {
        let Some(state) = self.state.upgrade() else {
            return Ok(());
        };
        let (eff, sil, hb) = state
            .silence_skipper
            .lock()
            .map(|sk| {
                let st = sk.state();
                (st.effective_speed, st.silence_active, st.hold_boost_active)
            })
            .unwrap_or((1.0, false, false));
        state
            .engine
            .set_effective_speed(eff, sil, hb)
            .await
            .map_err(|e| e.to_string())
    }

    async fn open_remote_media(
        &self,
        media: &local_rpc::watch_together::WatchTogetherMedia,
        start_time_sec: f64,
    ) -> Result<crate::watch_together::MediaOpenOutcome, String> {
        use crate::watch_together::MediaOpenOutcome;
        use local_rpc::watch_together::WatchTogetherMedia;

        let Some(state) = self.state.upgrade() else {
            return Ok(MediaOpenOutcome::Mismatch {
                message: "Host shutting down.".to_string(),
                suggested_file_name: None,
            });
        };

        if let Some(current) = self.current_media_identity().await {
            if current.identity_key() == media.identity_key() {
                return Ok(MediaOpenOutcome::AlreadyActive);
            }
        }

        match media {
            WatchTogetherMedia::Youtube {
                url,
                title,
                is_live,
                video_id,
            } => {
                open_media_unified(
                    self.app.as_ref(),
                    &state,
                    OpenMediaPayload {
                        url: url.clone(),
                        title: title.clone(),
                        start_time_sec: (!*is_live && start_time_sec > 0.0)
                            .then_some(start_time_sec),
                        is_live: *is_live,
                        source_origin: Some("watch-together".to_string()),
                        ..Default::default()
                    },
                    true,
                    false,
                    Some(video_id.clone()),
                    Vec::new(),
                )
                .await?;
                Ok(MediaOpenOutcome::Opened)
            }
            WatchTogetherMedia::StreamUrl {
                url,
                title,
                is_live,
            } => {
                open_media_unified(
                    self.app.as_ref(),
                    &state,
                    OpenMediaPayload {
                        url: url.clone(),
                        title: title.clone(),
                        start_time_sec: (!*is_live && start_time_sec > 0.0)
                            .then_some(start_time_sec),
                        is_live: *is_live,
                        source_origin: Some("watch-together".to_string()),
                        ..Default::default()
                    },
                    false,
                    false,
                    None,
                    Vec::new(),
                )
                .await?;
                Ok(MediaOpenOutcome::Opened)
            }
            WatchTogetherMedia::Stremio {
                imdb_id,
                season,
                episode,
                title,
                info_hash,
                file_idx,
            } => {
                if let (Some(hash), Some(idx)) = (info_hash.as_deref(), *file_idx) {
                    let local_url = format!("{}/{hash}/{idx}", state.stremio_local.base_url());
                    if state.stremio_local.fetch_torrent_stats(hash).await.is_ok() {
                        open_media_unified(
                            self.app.as_ref(),
                            &state,
                            OpenMediaPayload {
                                url: local_url,
                                title: title.clone(),
                                imdb_id: Some(imdb_id.clone()),
                                season: *season,
                                episode: *episode,
                                start_time_sec: (start_time_sec > 0.0).then_some(start_time_sec),
                                source_origin: Some("stremio-desktop".to_string()),
                                ..Default::default()
                            },
                            false,
                            false,
                            None,
                            Vec::new(),
                        )
                        .await?;
                        return Ok(MediaOpenOutcome::Opened);
                    }
                }
                let display = title.as_deref().unwrap_or(imdb_id.as_str());
                Ok(MediaOpenOutcome::Mismatch {
                    message: format!(
                        "Open \"{display}\" in Stremio to sync with the Watch-Together room."
                    ),
                    suggested_file_name: None,
                })
            }
            WatchTogetherMedia::LocalFile { file_name, .. } => Ok(MediaOpenOutcome::Mismatch {
                message: format!("Open matching local file: {file_name}"),
                suggested_file_name: Some(file_name.clone()),
            }),
        }
    }

    fn emit_state(&self, state: crate::watch_together::WatchTogetherStateDto) {
        if let Some(app_handle) = &self.app {
            let _ = app_handle.emit("floatplay://watch-together", &state);
        }
    }

    fn persist_settings(&self, display_name: Option<String>, custom_relay_url: Option<String>) {
        let Some(state) = self.state.upgrade() else {
            return;
        };
        if let Ok(mut ov) = state.overlay.write() {
            ov.watch_together_display_name = display_name;
            ov.watch_together_relay_url = custom_relay_url;
        }
        state.mark_preferences_dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_matching_sub_track_id_secondary_never_falls_back_to_primary() {
        let tracks = vec![
            TrackInfo {
                id: 1,
                track_type: TrackType::Sub,
                lang: Some("en".to_string()),
                title: Some("English".to_string()),
                codec: None,
                selected: true,
                default: None,
                forced: None,
                external: Some(true),
                channels: None,
                sample_rate_hz: None,
                width: None,
                height: None,
            },
            TrackInfo {
                id: 2,
                track_type: TrackType::Sub,
                lang: Some("pt-BR".to_string()),
                title: Some("Portuguese".to_string()),
                codec: None,
                selected: false,
                default: None,
                forced: None,
                external: Some(true),
                channels: None,
                sample_rate_hz: None,
                width: None,
                height: None,
            },
        ];

        // Primary preserves existing fallback behavior.
        assert_eq!(
            find_matching_sub_track_id(&tracks, "Unmatched", "sub.srt", false),
            Some(1)
        );
        // Secondary must never match or fall back to the selected primary track.
        assert_eq!(
            find_matching_sub_track_id(&tracks, "Unmatched", "sub.srt", true),
            None
        );
        assert_eq!(
            find_matching_sub_track_id(&tracks, "English", "sub.srt", true),
            None
        );
        assert_eq!(
            find_matching_sub_track_id(&tracks, "Portuguese", "sub.srt", true),
            Some(2)
        );
    }

    #[tokio::test]
    async fn maybe_enrich_active_queue_item_metadata_backfills_title_thumb_and_duration() {
        use local_rpc::{AuthConfig, OriginAuthStore, YtDlpManager};
        use media_intel::ProfileStore;
        use mpv_bridge::MockMpvEngine;
        use overlay_win32::{MockGameHookBackend, NoopOverlayHost};

        let dir = std::env::temp_dir().join(format!(
            "floatplay_title_enrich_{}_{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let state = Arc::new(
            AppState::new(
                Arc::new(MockMpvEngine::new()),
                dir.clone(),
                dir.join("shaders"),
                Box::new(NoopOverlayHost::default()),
                Box::new(MockGameHookBackend::default()),
                ProfileStore::new(dir.join("floatplay_store.json")),
                OriginAuthStore::in_memory(AuthConfig::default()),
                Arc::new(YtDlpManager::new(&dir)),
                None,
            )
            .unwrap(),
        );

        // Non-YouTube page without thumbnail/duration and with generic title.
        let url = "https://vimeo.com/123456789";
        let q = crate::queue::enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: url.to_string(),
                title: Some("Vimeo".to_string()),
                ..Default::default()
            },
            Some(true),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let id = q.items[0].id.clone();
        state.overlay.write().unwrap().active_queue_item_id = Some(id.clone());

        // Generic title, missing thumbnail (normalized from hqdefault), and missing duration are backfilled.
        maybe_enrich_active_queue_item_metadata(
            None,
            &state,
            url,
            url,
            Some("Real Video Title"),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"),
            Some(212.5),
        )
        .await;
        let updated = crate::queue::get_queue_state(&state).await;
        assert_eq!(
            updated.items[0].payload.title.as_deref(),
            Some("Real Video Title")
        );
        assert_eq!(
            updated.items[0].thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg")
        );
        assert_eq!(updated.items[0].duration_sec, Some(212.5));

        // Once real title, thumbnail, and duration are present, they are not overwritten.
        maybe_enrich_active_queue_item_metadata(
            None,
            &state,
            url,
            url,
            Some("Other Title"),
            Some("https://cdn.example.com/other.jpg"),
            Some(999.0),
        )
        .await;
        let unchanged = crate::queue::get_queue_state(&state).await;
        assert_eq!(
            unchanged.items[0].payload.title.as_deref(),
            Some("Real Video Title")
        );
        assert_eq!(
            unchanged.items[0].thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg")
        );
        assert_eq!(unchanged.items[0].duration_sec, Some(212.5));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
