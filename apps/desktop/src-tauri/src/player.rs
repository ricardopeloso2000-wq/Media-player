use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use local_rpc::{
    classify_cli_args, extract_youtube_id_from_url, is_direct_stream_url,
    is_youtube_chunked_proxy_candidate, path_to_file_url, validate_open_media_payload, CliTarget,
    LocalRpcError, ParsedFloatPlayUri, PlayerControlBridge, RpcEvent, YtDlpMediaInfo,
};
use media_intel::profiles::{HOLD_BOOST_MAX, HOLD_BOOST_MIN};
use media_intel::{
    chapters_to_skip_segments, compute_media_key, compute_opensubtitles_hash_file,
    compute_opensubtitles_hash_http, compute_player_signature, compute_stream_key,
    extract_domain_from_url, extract_stream_url_hints, match_stream_for_player_path,
    merge_and_sort_segments, parse_release_info, parse_stremio_local_url,
    parse_stremio_m3u_payloads, parse_stremio_video_id, rank_subtitles, select_best_subtitle,
    write_snapshot_bytes_async, CinemetaSeriesMeta, ResumeEntry, StremioAddonDescriptor,
    StremioAddonManifest, StremioAddonResource, StremioAddonStream, StremioLibraryItem,
    StremioLibraryItemState, StremioPlayerPreference, StremioSession, StremioSubtitleQuery,
    StremioTorrentFile,
};
use mpv_bridge::{
    BufferPreset, ChapterInfo, EngineEvent, FrameStepDirection, LazyMpvEngine, LibMpvConfig,
    OpenMediaPayload, PartialVideoModifiers, PlaybackBackend, PlaybackState, SkipSegment,
    SubtitleInput, TrackType, VideoModifiers, WindowMode, OPACITY_MAX, OPACITY_MIN,
};
use overlay_win32::{compute_inspector_bounds, MonitorWorkArea, Rect, SnapConfig};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Position, Size, WebviewUrl,
    WebviewWindowBuilder,
};
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use crate::state::{
    to_overlay_window_mode, AppState, InspectorChangedPayload, NextStremioEpisodeResultDto,
    PendingAddonPlayback, RpcAuthPromptPayload, SkipPreferences, SkipUndoToastPayload,
    StremioAddonSource, StremioAddonStreamDto, StremioAuthStateDto, StremioEpisodeItemDto,
    StremioEpisodeStreamsResponseDto, StremioPlayerFallbackDto, StremioPlayerFallbackReason,
    StremioSeriesContextDto, StremioUserAddonDto, TimePosEventPayload,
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
/// and WebSocket RPC clients (`RpcEvent::State`).
pub async fn emit_state_and_rpc(app: Option<&AppHandle>, state: &Arc<AppState>) {
    let snapshot = state.compose_playback_state().await;
    if let Some(app_handle) = app {
        let _ = app_handle.emit("floatplay://state", &snapshot);
    }
    state.broadcast_rpc(RpcEvent::State { state: snapshot });
}

/// Emits the current [`UserPreferencesDto`] to all Tauri windows (`floatplay://prefs-changed`).
pub fn emit_prefs_changed(app: Option<&AppHandle>, state: &Arc<AppState>) {
    if let Some(app_handle) = app {
        let dto = state.user_preferences_dto();
        let _ = app_handle.emit("floatplay://prefs-changed", &dto);
    }
}

/// Emits active media bookmarks to all Tauri windows (`floatplay://bookmarks-changed`).
pub async fn emit_bookmarks_changed(app: Option<&AppHandle>, state: &Arc<AppState>) {
    if let Some(app_handle) = app {
        let bookmarks = state.active_bookmarks().await;
        let _ = app_handle.emit("floatplay://bookmarks-changed", &bookmarks);
    }
}

/// Opens media through the unified desktop + RPC pipeline:
/// validates URL policy, optionally resolves with `yt-dlp`, applies saved Smart Context Profiles
/// and local resume positions, loads into `MediaEngine`, and triggers async metadata/segment enrichment.
pub async fn open_media_unified(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    mut payload: OpenMediaPayload,
    resolve_with_ytdlp: bool,
    allow_file_url: bool,
    youtube_id_hint: Option<String>,
    preloaded_chapters: Vec<ChapterInfo>,
) -> Result<PlaybackState, String> {
    let open_started = Instant::now();
    validate_open_media_payload(&payload, allow_file_url).map_err(|e| e.to_string())?;

    if payload.playback_backend == PlaybackBackend::Webview
        || crate::web_player::is_drm_streaming_url(&payload.url)
    {
        state.bump_stremio_enrich_seq();
        payload.playback_backend = PlaybackBackend::Webview;
        let _ = state.engine.close_media().await;
        if let Ok(mut host) = state.overlay_host.lock() {
            let _ = host.set_visible(false);
        }
        let had_fallback = {
            if let Ok(mut ov) = state.overlay.write() {
                ov.playback_backend = PlaybackBackend::Webview;
                ov.web_player_url = Some(payload.url.clone());
                ov.web_player_payload = Some(payload.clone());
                ov.ab_loop = Default::default();
                ov.last_error = None;
                ov.loading_media_label = None;
                ov.canonical_media_url = None;
                ov.active_media_is_live = payload.is_live;
                ov.active_youtube_id = None;
                ov.stremio_context = None;
                ov.active_player = None;
                ov.active_binge_group = None;
                ov.pending_addon_playback = None;
                ov.failed_stream_keys.clear();
                ov.failed_stream_target = None;
                ov.stremio_player_fallback.take().is_some()
            } else {
                false
            }
        };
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
            crate::web_player::open_web_player(
                app_handle,
                state,
                &payload.url,
                payload.start_time_sec,
            )?;
        }
        let composed = state.compose_playback_state().await;
        if let Some(app_handle) = app {
            let _ = app_handle.emit("floatplay://state", &composed);
        }
        state.broadcast_rpc(RpcEvent::State {
            state: composed.clone(),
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
    if let Ok(mut ov) = state.overlay.write() {
        ov.loading_media_label = Some(loading_label);
        ov.last_error = None;
    }
    emit_state_and_rpc(app, state).await;

    let mut yt_id = youtube_id_hint.or_else(|| extract_youtube_id_from_url(&payload.url));
    let mut chapters = preloaded_chapters;

    let ytdlp_started = Instant::now();
    if resolve_with_ytdlp && !is_direct_stream_url(&payload.url) {
        match state
            .ytdlp
            .extract(&payload.url, payload.headers.as_ref())
            .await
        {
            Ok(resolved) => {
                if yt_id.is_none() {
                    yt_id = resolved.youtube_id.clone();
                }
                if chapters.is_empty() && !resolved.chapters.is_empty() {
                    chapters = resolved.chapters.clone();
                }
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
                if let Ok(mut ov) = state.overlay.write() {
                    ov.loading_media_label = None;
                    ov.last_error = Some(msg.clone());
                }
                emit_state_and_rpc(app, state).await;
                return Err(msg);
            }
        }
    }

    if payload.is_live {
        payload.start_time_sec = None;
    }

    let ytdlp_ms = ytdlp_started.elapsed().as_millis();
    let explicit_start_time_provided = payload.start_time_sec.is_some();

    // Sync previous Stremio playback progress in the background without blocking media open.
    let prev_state = state.engine.state().await;
    if let Some(ref prev_media) = prev_state.media {
        if !prev_state.is_live && prev_state.time_pos_sec > 5.0 {
            let sync_state = Arc::clone(state);
            let imdb_id = prev_media.imdb_id.clone();
            let season = prev_media.season;
            let episode = prev_media.episode;
            let title = prev_media.title.clone();
            let pos = prev_state.time_pos_sec;
            let dur = prev_state.duration_sec;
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
    let domain = extract_domain_from_url(&payload.url);
    let media_key = compute_media_key(
        payload.imdb_id.as_deref(),
        payload.season,
        payload.episode,
        &payload.url,
    );

    let (profile_patch, stremio_signed_in) = {
        let store = state.profile_store.lock().await;
        if !payload.is_live && payload.start_time_sec.is_none() {
            if let Some(resume) = store.get_resume(&media_key) {
                let near_end =
                    resume.duration_sec > 0.0 && resume.time_pos_sec >= resume.duration_sec * 0.95;
                if resume.time_pos_sec > 5.0 && !near_end {
                    payload.start_time_sec = Some(resume.time_pos_sec);
                }
            }
        }
        (
            store
                .resolve_profile_for_media(domain.as_deref(), payload.imdb_id.as_deref(), None)
                .map(|p| p.modifiers.clone()),
            store.stremio_session().is_some(),
        )
    };

    if let Some(patch) = profile_patch {
        if prev_state.modifiers.merge(&patch).clamp() != prev_state.modifiers {
            if let Err(err) = state.engine.apply_modifiers(patch).await {
                debug!(error = %err, "failed to apply context profile modifiers");
            }
        }
    }

    // Invalidate any prior in-flight enrichment before resetting host per-playback state,
    // preserving same-series Stremio context in-place when signed in.
    let enrich_seq = state.bump_stremio_enrich_seq();
    let is_addon_origin = payload.source_origin.as_deref() == Some("stremio-addon");
    let (is_stremio_local, local_hash, local_file_idx) = parse_stremio_local_url(&payload.url);
    let (preserved_ctx, cleared_fallback) = {
        let mut preserved_ctx = None;
        let mut cleared_fallback = false;
        if let Ok(mut ov) = state.overlay.write() {
            ov.ab_loop = Default::default();
            ov.last_error = None;
            ov.canonical_media_url = Some(payload.url.clone());
            ov.active_media_is_live = payload.is_live;
            ov.active_youtube_id = yt_id.clone();
            cleared_fallback = ov.stremio_player_fallback.take().is_some();

            if !is_addon_origin {
                ov.active_player = None;
                ov.active_binge_group = None;
                ov.pending_addon_playback = None;
            }

            let incoming_series_id = payload
                .imdb_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let is_same_series = stremio_signed_in
                && incoming_series_id.is_some_and(|new_id| {
                    ov.stremio_context
                        .as_ref()
                        .is_some_and(|ctx| ctx.imdb_id.eq_ignore_ascii_case(new_id))
                });

            if is_same_series {
                let next_active_player = ov.active_player.clone();
                let next_binge_group = ov.active_binge_group.clone();
                if let Some(ref mut ctx) = ov.stremio_context {
                    ctx.active_season = payload.season;
                    ctx.active_episode = payload.episode;
                    ctx.active_info_hash = if is_stremio_local {
                        local_hash.clone()
                    } else {
                        None
                    };
                    ctx.active_file_index = if is_stremio_local {
                        local_file_idx
                    } else {
                        None
                    };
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
                    preserved_ctx = Some(ctx.clone());
                }
            } else {
                ov.stremio_context = None;
            }

            let next_target = match (incoming_series_id, payload.season, payload.episode) {
                (Some(id), Some(s), Some(e)) => Some((id.to_ascii_lowercase(), s, e)),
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

    let initial_segments = if !payload.is_live && !chapters.is_empty() {
        chapters_to_skip_segments(&chapters, None)
    } else {
        Vec::new()
    };
    if let Ok(mut tracker) = state.segment_tracker.lock() {
        tracker.reset(initial_segments.clone());
    }

    let mut engine_payload = payload.clone();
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
                    let token = proxy.register(audio_url.clone(), upstream_headers);
                    engine_payload.audio_url = Some(proxy.stream_url(&base_url, &token));
                }
            }
        }
    }

    let load_started = Instant::now();
    if let Err(err) = state.engine.load_media(engine_payload).await {
        let msg = err.to_string();
        if let Ok(mut ov) = state.overlay.write() {
            ov.loading_media_label = None;
            ov.canonical_media_url = None;
            ov.active_media_is_live = false;
            ov.last_error = Some(msg.clone());
        }
        emit_state_and_rpc(app, state).await;
        return Err(msg);
    }
    if let Ok(mut ov) = state.overlay.write() {
        ov.loading_media_label = None;
    }
    let load_media_ms = load_started.elapsed().as_millis();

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
        enrich_loaded_media_with_seq(
            app_bg.as_ref(),
            &state_bg,
            &payload_bg,
            yt_id,
            explicit_start_time_provided,
            enrich_seq,
        )
        .await;
    });

    let composed = state.compose_playback_state().await;
    if let Some(app_handle) = app {
        let _ = app_handle.emit("floatplay://state", &composed);
    }
    state.broadcast_rpc(RpcEvent::State {
        state: composed.clone(),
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
    if payload.is_live {
        return;
    }

    let (sponsor_enabled, ani_skip_enabled) = state
        .skip_prefs
        .read()
        .map(|p| (p.sponsor_block_enabled, p.ani_skip_enabled))
        .unwrap_or((true, true));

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
        let stremio_session = {
            let store = state.profile_store.lock().await;
            store.stremio_session().cloned()
        };

        let source_is_stremio = payload
            .source_origin
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().starts_with("stremio"));
        let skip_series_lookup = youtube_id.is_some() && !source_is_stremio;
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

            if !has_supplied_subs {
                if let Some(ref imdb_id) = known_imdb {
                    auto_attach_best_subtitle(
                        state,
                        payload,
                        imdb_id,
                        sub_season,
                        sub_episode,
                        filename_hint.clone(),
                    )
                    .await;
                }
            }

            return resolve_aniskip_segments(
                state,
                ani_skip_enabled,
                payload.is_live,
                sub_episode,
                known_imdb.as_deref(),
                filename_hint.as_deref().or(payload.title.as_deref()),
                None,
            )
            .await;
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

        let mut resolved_series_id = payload
            .imdb_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| url_hints.series_id.clone());
        let mut season = payload.season;
        let mut episode = payload.episode;

        if let Some(file) = active_torrent_file {
            season = season.or(file.season);
            episode = episode.or(file.episode);
        }

        let explicit_title_hint = payload
            .title
            .as_deref()
            .filter(|t| is_usable_media_hint(t))
            .map(str::to_string);

        let torrent_file_hint = active_torrent_file.map(|f| {
            let parsed_file = parse_release_info(&f.name);
            if parsed_file.title.chars().any(|c| c.is_alphabetic()) {
                f.name.clone()
            } else if let Some(ref t_name) = torrent_stats.name {
                format!("{t_name}/{}", f.name)
            } else {
                f.name.clone()
            }
        });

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
        if let Some(ref h) = torrent_file_hint {
            push_hint(h);
        }
        if let Some(ref h) = torrent_stats.name {
            push_hint(h);
        }

        let release_hint = hint_candidates.first().cloned();

        let mut parsed_titles: Vec<(String, Option<u32>)> = Vec::new();
        for hint in &hint_candidates {
            let rel = parse_release_info(hint);
            season = season.or(rel.season);
            episode = episode.or(rel.episode);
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

        let has_parseable_title = !parsed_titles.is_empty();
        let has_episode_hint = season.is_some()
            || episode.is_some()
            || is_multi_episode_torrent
            || is_stremio_local
            || source_is_stremio;

        // Resolve canonical series ID + matching Stremio library item:
        // (a) explicit / URL ID -> single library item fetch
        // (b) matching Stremio library item by series name
        // (c) Cinemeta series catalog resolution by name
        // (d) recent Stremio libraryItem (within 10m) only for opaque Stremio stream URLs
        let mut library_item: Option<StremioLibraryItem> = None;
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
        } else {
            let library_items = match state.stremio_api.get_library_items(&session.auth_key).await {
                Ok(items) => items,
                Err(err) => {
                    debug!(error = %err, "Stremio library items listing failed");
                    Vec::new()
                }
            };

            if let Some(matched_item) =
                match_library_item_by_titles(&library_items, &parsed_titles, has_episode_hint)
            {
                resolved_series_id = Some(matched_item.id.clone());
                library_item = Some(matched_item);
            }
            if resolved_series_id.is_none() {
                for (cand_title, cand_year) in &parsed_titles {
                    match state
                        .cinemeta
                        .resolve_series_by_name(cand_title, *cand_year, has_episode_hint)
                        .await
                    {
                        Ok(Some(meta)) => {
                            resolved_series_id = Some(meta.id.clone());
                            library_item = library_items
                                .iter()
                                .find(|it| it.id.eq_ignore_ascii_case(&meta.id))
                                .cloned();
                            break;
                        }
                        Ok(None) => {}
                        Err(err) => {
                            debug!(title = %cand_title, error = %err, "Cinemeta resolve_series_by_name failed");
                        }
                    }
                }
            }

            if resolved_series_id.is_none()
                && (is_stremio_local || source_is_stremio)
                && !has_parseable_title
            {
                if let Some(recent_item) =
                    find_recent_stremio_series_library_item(&library_items, Utc::now(), 600)
                {
                    resolved_series_id = Some(recent_item.id.clone());
                    library_item = Some(recent_item);
                }
            }
        }

        if season.is_none() && episode.is_none() && (is_stremio_local || source_is_stremio) {
            if let (Some(ref sid), Some(ref item)) = (&resolved_series_id, &library_item) {
                if let Some((vid_series, vid_season, vid_ep)) = item
                    .state
                    .video_id
                    .as_deref()
                    .and_then(parse_stremio_video_id)
                {
                    if vid_series.eq_ignore_ascii_case(sid) {
                        season = Some(vid_season);
                        episode = Some(vid_ep);
                    }
                }
            }
        }

        // Fetch Stremio DB series metadata (Cinemeta first, fallback to user meta addons),
        // hydrate/check user addons, and auto-attach subtitles concurrently.
        let addons_fut = resolve_user_addons(app, state, false);
        let cinemeta_series_fut = async {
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
        let subs_fut = async {
            if has_supplied_subs {
                return;
            }
            let Some(ref sid) = resolved_series_id else {
                return;
            };
            let imdb_for_subs = if sid.to_ascii_lowercase().starts_with("tt") {
                Some(sid.clone())
            } else {
                url_hints.imdb_id.clone()
            };
            let Some(imdb_id) = imdb_for_subs else {
                return;
            };
            auto_attach_best_subtitle(
                state,
                payload,
                &imdb_id,
                season,
                episode,
                release_hint.clone(),
            )
            .await;
        };

        let (resolved_addons_res, cinemeta_meta, ()) =
            tokio::join!(addons_fut, cinemeta_series_fut, subs_fut);

        let mut series_meta = cinemeta_meta;
        if series_meta.as_ref().is_none_or(|m| m.videos.is_empty()) {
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
                    season,
                    episode,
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
            Ok(list) => list
                .iter()
                .any(|a| a.dto.enabled && a.dto.supports_series_streams),
            Err(_) => true,
        };

        let series_title = series_meta
            .as_ref()
            .map(|m| m.name.trim().to_string())
            .filter(|t| !t.is_empty());

        if let Some(ref series_id) = resolved_series_id {
            let (active_player, active_binge_group) = state
                .overlay
                .read()
                .map(|ov| (ov.active_player.clone(), ov.active_binge_group.clone()))
                .unwrap_or((None, None));

            if let Some(mut ctx) = build_stremio_series_context(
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
            ) {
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

        let imdb_for_aniskip = resolved_series_id
            .as_deref()
            .filter(|s| s.to_ascii_lowercase().starts_with("tt"))
            .or(url_hints.imdb_id.as_deref());
        resolve_aniskip_segments(
            state,
            ani_skip_enabled,
            payload.is_live,
            episode,
            imdb_for_aniskip,
            release_hint.as_deref(),
            series_title.as_deref(),
        )
        .await
    };

    let (sponsor_segments, aniskip_segments) = tokio::join!(sponsor_fut, subs_and_stremio_fut);
    let mut discovered_segments: Vec<SkipSegment> =
        Vec::with_capacity(sponsor_segments.len() + aniskip_segments.len());
    discovered_segments.extend(sponsor_segments);
    discovered_segments.extend(aniskip_segments);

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

async fn resolve_aniskip_segments(
    state: &Arc<AppState>,
    ani_skip_enabled: bool,
    is_live: bool,
    episode: Option<u32>,
    imdb_id: Option<&str>,
    release_hint: Option<&str>,
    series_title: Option<&str>,
) -> Vec<SkipSegment> {
    if !ani_skip_enabled || is_live {
        return Vec::new();
    }
    let Some(ep) = episode else {
        return Vec::new();
    };
    let mut mal_id = state.aniskip.resolve_mal_id(imdb_id, release_hint).await;
    if mal_id.is_none() {
        if let Some(st) = series_title {
            if release_hint != Some(st) {
                mal_id = state.aniskip.resolve_mal_id(None, Some(st)).await;
            }
        }
    }
    if mal_id.is_none() {
        if let Some(hint) = release_hint {
            let parsed = parse_release_info(hint);
            let clean_title = parsed.title.trim();
            if !clean_title.is_empty()
                && Some(clean_title) != release_hint
                && Some(clean_title) != series_title
            {
                mal_id = state.aniskip.resolve_mal_id(None, Some(clean_title)).await;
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

async fn auto_attach_best_subtitle(
    state: &Arc<AppState>,
    payload: &OpenMediaPayload,
    imdb_id: &str,
    season: Option<u32>,
    episode: Option<u32>,
    filename: Option<String>,
) {
    let (video_hash, video_size) =
        compute_hash_for_url(&state.http_client, &payload.url, payload.headers.as_ref()).await;
    let query = StremioSubtitleQuery {
        imdb_id: imdb_id.to_string(),
        season,
        episode,
        video_hash,
        video_size,
        filename,
    };
    if let Ok(mut candidates) = state.stremio_subs.fetch_subtitles(&query).await {
        let prefs = vec!["en".to_string()];
        rank_subtitles(&mut candidates, &prefs, query.filename.as_deref());
        if let Some(best) = select_best_subtitle(&candidates, &prefs, query.filename.as_deref()) {
            if let Some(sub_input) = best.to_subtitle_input(Some(true)) {
                if let Err(err) = state.engine.add_subtitle(sub_input).await {
                    debug!(error = %err, "failed to attach auto-discovered subtitle");
                }
            }
        }
    }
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

fn parse_library_item_timestamp(item: &StremioLibraryItem) -> Option<chrono::DateTime<Utc>> {
    item.state
        .last_watched
        .as_deref()
        .or(item.mtime.as_deref())
        .or(item.ctime.as_deref())
        .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw.trim()).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

fn match_library_item_by_titles(
    items: &[StremioLibraryItem],
    parsed_titles: &[(String, Option<u32>)],
    has_episode_hint: bool,
) -> Option<StremioLibraryItem> {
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
        .filter(|item| is_series_library_item(item))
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
            Some(((best_score, canonical_bonus, ts), item.clone()))
        })
        .max_by_key(|(key, _)| *key)
        .map(|(_, item)| item)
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

async fn compute_hash_for_url(
    client: &reqwest::Client,
    url_str: &str,
    headers: Option<&std::collections::BTreeMap<String, String>>,
) -> (Option<String>, Option<u64>) {
    if let Ok(parsed) = url::Url::parse(url_str) {
        if parsed.scheme().eq_ignore_ascii_case("file") {
            if let Ok(path) = parsed.to_file_path() {
                if let Ok((h, sz)) = compute_opensubtitles_hash_file(&path).await {
                    return (Some(h), Some(sz));
                }
            }
            return (None, None);
        }
        if parsed.scheme().eq_ignore_ascii_case("http")
            || parsed.scheme().eq_ignore_ascii_case("https")
        {
            let custom: Option<HashMap<String, String>> =
                headers.map(|h| h.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
            if let Ok((h, sz)) =
                compute_opensubtitles_hash_http(client, url_str, custom.as_ref()).await
            {
                return (Some(h), Some(sz));
            }
        }
    }
    (None, None)
}

/// Applies `WindowMode` to the native `OverlayHost` and Tauri window state.
pub async fn apply_window_mode(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    mode: WindowMode,
) -> Result<(), String> {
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
        "sync" => Some("sync"),
        "keys" => Some("keys"),
        "episodes" => Some("episodes"),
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
            let _ = win.show();
            let _ = win.unminimize();
            let _ = win.set_focus();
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

/// Toggles in-game cursor/HUD input capture when attached via `overlay_win32`,
/// or toggles main overlay focus/visibility when not attached.
pub fn handle_game_cursor_hotkey(app: &AppHandle, state: &Arc<AppState>) {
    let toggled_mode = {
        if let Ok(mut hook) = state.game_hook.lock() {
            if hook.attached_game().is_some() {
                hook.toggle_input_mode().ok()
            } else {
                None
            }
        } else {
            None
        }
    };

    if let Some(mode) = toggled_mode {
        info!(?mode, "Toggled in-game overlay input mode");
        if let Some(win) = app.get_webview_window("main") {
            if matches!(mode, overlay_win32::InGameInputMode::Captured) {
                let _ = win.show();
                let _ = win.set_focus();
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
        Ok(self.state.compose_playback_state().await)
    }

    async fn open_media(&self, payload: OpenMediaPayload) -> Result<(), LocalRpcError> {
        open_media_unified(
            self.app.as_ref(),
            &self.state,
            payload,
            false,
            false,
            None,
            Vec::new(),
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
        merged.season = original.season;
        merged.episode = original.episode;
        merged.is_live = resolved.is_live || original.is_live;
        if merged.is_live {
            merged.start_time_sec = None;
        }

        open_media_unified(
            self.app.as_ref(),
            &self.state,
            merged,
            false,
            false,
            youtube_id,
            chapters,
        )
        .await
        .map(|_| ())
        .map_err(LocalRpcError::PlayerControl)
    }

    async fn set_paused(&self, paused: bool) -> Result<(), LocalRpcError> {
        self.state.engine.set_paused(paused).await?;
        emit_state_and_rpc(self.app.as_ref(), &self.state).await;
        Ok(())
    }

    async fn toggle_pause(&self) -> Result<bool, LocalRpcError> {
        let next = self.state.engine.toggle_pause().await?;
        emit_state_and_rpc(self.app.as_ref(), &self.state).await;
        Ok(next)
    }

    async fn seek(&self, time_sec: f64, relative: bool) -> Result<(), LocalRpcError> {
        self.state.engine.seek(time_sec, relative).await?;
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
        let updated = self.state.engine.apply_modifiers(patch).await?;
        let transition = {
            if let Ok(mut skipper) = self.state.silence_skipper.lock() {
                let tr_base = skipper.set_base_speed(updated.speed);
                let tr_cfg = skipper.set_config(updated.silence_skip);
                if tr_base.speed_changed || tr_cfg.speed_changed {
                    Some((
                        tr_cfg.new_effective_speed,
                        tr_cfg.state.silence_active,
                        tr_cfg.state.hold_boost_active,
                    ))
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some((eff, s_act, h_act)) = transition {
            let _ = self
                .state
                .engine
                .set_effective_speed(eff, s_act, h_act)
                .await;
        }
        if let Ok(mut ov) = self.state.overlay.write() {
            ov.modifiers = updated.clone();
        }
        emit_state_and_rpc(self.app.as_ref(), &self.state).await;
        self.state.mark_preferences_dirty();
        emit_prefs_changed(self.app.as_ref(), &self.state);
        Ok(updated)
    }

    async fn reset_modifiers(&self) -> Result<VideoModifiers, LocalRpcError> {
        let updated = self.state.engine.reset_modifiers().await?;
        if let Ok(mut skipper) = self.state.silence_skipper.lock() {
            skipper.set_base_speed(updated.speed);
            skipper.set_config(updated.silence_skip);
            skipper.set_hold_boost(false);
        }
        if let Ok(mut ov) = self.state.overlay.write() {
            ov.modifiers = updated.clone();
        }
        emit_state_and_rpc(self.app.as_ref(), &self.state).await;
        self.state.mark_preferences_dirty();
        emit_prefs_changed(self.app.as_ref(), &self.state);
        Ok(updated)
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
        self.state.engine.select_track(track_type, track_id).await?;
        emit_state_and_rpc(self.app.as_ref(), &self.state).await;
        Ok(())
    }

    async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), LocalRpcError> {
        self.state.engine.add_subtitle(subtitle).await?;
        emit_state_and_rpc(self.app.as_ref(), &self.state).await;
        Ok(())
    }

    async fn close_media(&self) -> Result<(), LocalRpcError> {
        self.state.engine.close_media().await?;
        clear_stremio_playback_state(&self.state, false);
        if let Ok(mut tracker) = self.state.segment_tracker.lock() {
            tracker.reset(Vec::new());
        }
        emit_stremio_context(self.app.as_ref(), None);
        emit_stremio_player_fallback(self.app.as_ref(), None);
        emit_state_and_rpc(self.app.as_ref(), &self.state).await;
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
    tracker
        .evaluate(time_pos_sec)
        .filter(|act| match act.segment.source {
            mpv_bridge::SkipSegmentSource::Sponsorblock => prefs.sponsor_block_enabled,
            mpv_bridge::SkipSegmentSource::Aniskip => prefs.ani_skip_enabled,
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

            // Enforce A-B loop.
            let ab_target = state.overlay.read().ok().and_then(|ov| {
                match (ov.ab_loop.enabled, ov.ab_loop.a_sec, ov.ab_loop.b_sec) {
                    (true, Some(a), Some(b)) if b > a && time_pos_sec >= b => Some(a),
                    _ => None,
                }
            });
            if let Some(a_sec) = ab_target {
                let _ = state.engine.seek(a_sec, false).await;
                return;
            }

            // Evaluate auto-skip segments strictly when auto-skip is explicitly enabled.
            let skip_action = evaluate_auto_skip_if_enabled(state, time_pos_sec);

            if let Some(action) = skip_action {
                let _ = state.engine.seek(action.seek_to_sec, false).await;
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

            // Periodically persist local resume timestamp (every ~5s delta).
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
                let snap = state.engine.state().await;
                if !snap.is_live {
                    if let Some(media) = snap.media {
                        let canonical_url = state
                            .overlay
                            .read()
                            .ok()
                            .and_then(|ov| ov.canonical_media_url.clone())
                            .unwrap_or_else(|| media.url.clone());
                        let media_key = compute_media_key(
                            media.imdb_id.as_deref(),
                            media.season,
                            media.episode,
                            &canonical_url,
                        );
                        let prepared = {
                            let mut store = state.profile_store.lock().await;
                            store.upsert_resume(ResumeEntry {
                                media_key,
                                url: canonical_url,
                                title: media.title,
                                imdb_id: media.imdb_id,
                                season: media.season,
                                episode: media.episode,
                                time_pos_sec,
                                duration_sec: duration_sec.unwrap_or(snap.duration_sec),
                                updated_at: String::new(),
                            });
                            store.prepare_save_bytes()
                        };
                        if let Ok((save_path, save_bytes)) = prepared {
                            let _ = write_snapshot_bytes_async(save_path, save_bytes).await;
                        }
                    }
                }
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
        }
        EngineEvent::Paused { paused } => {
            if paused {
                let snap = state.engine.state().await;
                if !snap.is_live && snap.time_pos_sec > 5.0 {
                    spawn_stremio_progress_sync(state, snap.time_pos_sec, snap.duration_sec).await;
                }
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
            state.broadcast_rpc(RpcEvent::TracksChanged { tracks });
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
            let was_live = state
                .overlay
                .write()
                .map(|mut ov| {
                    let prev = ov.active_media_is_live;
                    ov.active_media_is_live = false;
                    ov.loading_media_label = None;
                    ov.canonical_media_url = None;
                    prev
                })
                .unwrap_or(false);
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
            state.broadcast_rpc(RpcEvent::Closed {
                last_time_pos_sec,
                url,
            });
            emit_state_and_rpc(app, state).await;
        }
        EngineEvent::StateChanged { state: eng_state } => {
            let composed = state.merge_host_fields(eng_state);
            if let Some(app_handle) = app {
                let _ = app_handle.emit("floatplay://state", &composed);
            }
            state.broadcast_rpc(RpcEvent::State { state: composed });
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
    let classified = classify_cli_args(args, skip_executable_name, false);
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
                ParsedFloatPlayUri::Play { payload } | ParsedFloatPlayUri::Open { payload } => {
                    if let Some(win) = app.get_webview_window("main") {
                        let _ = win.show();
                        let _ = win.unminimize();
                        let _ = win.set_focus();
                    }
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
                        if let Some(first) = payloads.drain(..1).next() {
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
                    let title = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(str::to_string);
                    let payload = OpenMediaPayload {
                        url: file_url,
                        title,
                        source_origin: Some("local-file".to_string()),
                        ..Default::default()
                    };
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
                let payload = OpenMediaPayload {
                    url,
                    source_origin: Some("cli-stream".to_string()),
                    ..Default::default()
                };
                if let Err(err) =
                    open_media_unified(Some(app), state, payload, false, false, None, Vec::new())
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
/// 1. Explicit `start_time_sec` passed in the open request always wins (returns `None`).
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
    if explicit_start_sec.is_some() || current_pos_sec >= 8.0 {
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

    let mut episodes = Vec::new();
    let mut seasons_set = BTreeSet::new();
    let mut seen_episodes = BTreeSet::new();
    let series_poster = series_meta.poster.as_deref();
    let normalized_hash = info_hash
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(str::to_string);
    let has_active_hash = normalized_hash.is_some();
    let has_explicit_se = active_season.is_some() || active_episode.is_some();

    for ep in &series_meta.videos {
        if ep.episode == 0 && ep.season == 0 {
            continue;
        }
        if !seen_episodes.insert((ep.season, ep.episode)) {
            continue;
        }

        let local_file_index = if has_active_hash {
            torrent_files
                .iter()
                .find(|f| f.season == Some(ep.season) && f.episode == Some(ep.episode))
                .map(|f| f.index)
        } else {
            None
        };

        let is_current = if has_explicit_se {
            active_season == Some(ep.season) && active_episode == Some(ep.episode)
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
        active_info_hash: normalized_hash,
        active_file_index,
        active_season,
        active_episode,
        seasons: seasons_set.into_iter().collect(),
        episodes,
        addon_streams_available,
        active_binge_group,
        active_player,
    })
}

/// Strictly selects the immediate next episode in ascending `(season, episode)` order,
/// skipping Season 0 specials unless `ctx.active_season == Some(0)` and prioritizing
/// `(ctx.active_season, ctx.active_episode)` before `ep.is_current`.
pub fn find_next_stremio_episode(ctx: &StremioSeriesContextDto) -> Option<StremioEpisodeItemDto> {
    if ctx.episodes.is_empty() {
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
    }
    if let Ok(mut ov) = state.overlay.write() {
        ov.ab_loop = Default::default();
        ov.active_youtube_id = None;
        ov.last_error = None;
        ov.loading_media_label = None;
        ov.canonical_media_url = None;
        ov.active_media_is_live = false;
        ov.stremio_context = None;
        ov.active_player = None;
        ov.active_binge_group = None;
        ov.pending_addon_playback = None;
        ov.stremio_player_fallback = None;
        ov.last_episode_streams = None;
        ov.failed_stream_keys.clear();
        ov.failed_stream_target = None;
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
/// Returns an empty list when no Stremio account is connected.
pub async fn resolve_user_addons(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    refresh: bool,
) -> Result<Vec<ResolvedUserAddon>, String> {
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
        return Ok(Vec::new());
    };

    let cached_account = state
        .stremio_account_addons
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();

    let mut account_addons = cached_account;
    let mut refreshed_account = false;
    if refresh || account_addons.is_empty() {
        match state.stremio_api.get_addon_collection(&auth_key).await {
            Ok(list) => {
                if let Ok(mut guard) = state.stremio_account_addons.write() {
                    *guard = list.clone();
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

    for desc in account_addons {
        let id = desc.canonical_id();
        if id.is_empty() || !seen_ids.insert(id.clone()) {
            continue;
        }
        let enabled = !disabled_ids.contains(&id);
        let dto = descriptor_to_user_addon_dto(&desc, StremioAddonSource::Account, enabled);
        resolved.push(ResolvedUserAddon {
            descriptor: desc,
            dto,
        });
    }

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
            let mut handles = Vec::with_capacity(to_fetch.len());
            for (id, url) in to_fetch {
                let api = state.stremio_api.clone();
                handles.push(tokio::spawn(async move {
                    let res = api.fetch_addon_descriptor(&url).await;
                    (id, url, res)
                }));
            }

            let mut newly_cached = Vec::new();
            for handle in handles {
                if let Ok((id, url, res)) = handle.await {
                    match res {
                        Ok(desc) => {
                            let canonical = desc.canonical_id();
                            newly_cached.push((canonical.clone(), desc.clone()));
                            custom_descriptors.insert(id, desc);
                        }
                        Err(err) => {
                            debug!(url = %url, error = %err, "failed to fetch custom Stremio addon manifest");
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

    if refreshed_account && app.is_some() {
        let dtos: Vec<StremioUserAddonDto> = resolved.iter().map(|r| r.dto.clone()).collect();
        emit_stremio_addons(app, &dtos);
    }

    Ok(resolved)
}

/// Non-blocking startup / post-login warmup that populates `stremio_account_addons`
/// and notifies connected UI windows.
pub async fn warmup_stremio_addons(app: Option<&AppHandle>, state: &Arc<AppState>) {
    match resolve_user_addons(app, state, false).await {
        Ok(resolved) => {
            let dtos: Vec<StremioUserAddonDto> = resolved.iter().map(|r| r.dto.clone()).collect();
            emit_stremio_addons(app, &dtos);
            let has_stream_addon = dtos.iter().any(|a| a.enabled && a.supports_series_streams);
            let updated_ctx = state.overlay.write().ok().and_then(|mut ov| {
                let ctx = ov.stremio_context.as_mut()?;
                ctx.addon_streams_available = has_stream_addon;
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

/// Queries enabled user addons (or explicit `addon_ids` subset) for a specific episode
/// and caches results in `ov.last_episode_streams`.
pub async fn fetch_episode_streams_internal(
    state: &Arc<AppState>,
    imdb_id: &str,
    season: u32,
    episode: u32,
    addon_ids: Option<&[String]>,
) -> Result<StremioEpisodeStreamsResponseDto, String> {
    let is_signed_in = {
        let store = state.profile_store.lock().await;
        store.stremio_session().is_some()
    };
    if !is_signed_in {
        return Err("Sign in to your Stremio account in Sync to load episode streams.".to_string());
    }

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
            ov.last_episode_streams = Some(((imdb_id.to_string(), season, episode), Vec::new()));
        }
        return Ok(StremioEpisodeStreamsResponseDto {
            imdb_id: imdb_id.to_string(),
            season,
            episode,
            streams: Vec::new(),
            queried_addons: 0,
            errors: Vec::new(),
        });
    }

    let report = state
        .stremio_api
        .fetch_episode_streams_with_report(&target_addons, imdb_id, season, episode)
        .await;

    if let Ok(mut ov) = state.overlay.write() {
        ov.last_episode_streams = Some((
            (imdb_id.to_string(), season, episode),
            report.streams.clone(),
        ));
    }

    Ok(StremioEpisodeStreamsResponseDto {
        imdb_id: imdb_id.to_string(),
        season,
        episode,
        streams: report.streams,
        queried_addons: report.queried_addons,
        errors: report.errors,
    })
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
    let has_disabled_addons = match resolve_user_addons(None, state, false).await {
        Ok(list) => list
            .iter()
            .any(|a| a.dto.supports_series_streams && !a.dto.enabled),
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
            None => fetch_episode_streams_internal(state, imdb_id, season, episode, None)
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

    let fallback = build_stremio_fallback_dto(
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
    mut stream: StremioAddonStreamDto,
    imdb_id: String,
    season: u32,
    episode: u32,
    title: String,
) -> Result<PlaybackState, String> {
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
    let episode_title =
        resolve_episode_title_for_fallback(state, &imdb_id, season, episode, &title);

    if let Ok(mut ov) = state.overlay.write() {
        let target = (imdb_id.to_ascii_lowercase(), season, episode);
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
                Some(season),
                Some(episode),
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
                    season,
                    episode,
                    &episode_title,
                    &stream,
                    &stream_key,
                    StremioPlayerFallbackReason::StreamLaunchFailed,
                    Some(&err_msg),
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
            season,
            episode,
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
        season: Some(season),
        episode: Some(episode),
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
                season,
                episode,
                &episode_title,
                &stream,
                &stream_key,
                StremioPlayerFallbackReason::StreamLaunchFailed,
                Some(&err_msg),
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

        let streams_resp = fetch_episode_streams_internal(
            state,
            &ctx.imdb_id,
            next_ep.season,
            next_ep.episode,
            None,
        )
        .await?;

        if !locked_enabled {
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

        if let Some(matched) = match_stream_for_player_path(
            &streams_resp.streams,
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
