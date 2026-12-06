use std::collections::{BTreeSet, HashMap};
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
    compute_opensubtitles_hash_http, extract_domain_from_url, merge_and_sort_segments,
    parse_release_info, parse_stremio_local_url, parse_stremio_m3u_payloads, rank_subtitles,
    select_best_subtitle, write_snapshot_bytes_async, CinemetaSeriesMeta, ResumeEntry,
    StremioLibraryItem, StremioLibraryItemState, StremioSubtitleQuery, StremioTorrentFile,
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
    to_overlay_window_mode, AppState, InspectorChangedPayload, RpcAuthPromptPayload,
    SkipPreferences, SkipUndoToastPayload, StremioEpisodeItemDto, StremioSeriesContextDto,
    TimePosEventPayload,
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
        payload.playback_backend = PlaybackBackend::Webview;
        let _ = state.engine.close_media().await;
        if let Ok(mut host) = state.overlay_host.lock() {
            let _ = host.set_visible(false);
        }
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

    let profile_patch = {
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
        store
            .resolve_profile_for_media(domain.as_deref(), payload.imdb_id.as_deref(), None)
            .map(|p| p.modifiers.clone())
    };

    if let Some(patch) = profile_patch {
        if prev_state.modifiers.merge(&patch).clamp() != prev_state.modifiers {
            if let Err(err) = state.engine.apply_modifiers(patch).await {
                debug!(error = %err, "failed to apply context profile modifiers");
            }
        }
    }

    // Reset host per-playback state before loading.
    {
        if let Ok(mut ov) = state.overlay.write() {
            ov.ab_loop = Default::default();
            ov.last_error = None;
            ov.canonical_media_url = Some(payload.url.clone());
            ov.active_media_is_live = payload.is_live;
            ov.active_youtube_id = yt_id.clone();
            ov.stremio_context = None;
            if payload.source_origin.as_deref() != Some("stremio-addon") {
                ov.active_binge_group = None;
            }
        }
        if let Ok(mut saved) = state.last_resume_saved_sec.lock() {
            *saved = payload.start_time_sec.unwrap_or(0.0);
        }
        if let Ok(mut last_sync) = state.last_stremio_sync_at.lock() {
            *last_sync = None;
        }
    }
    emit_stremio_context(app, None);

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
            guard
                .as_ref()
                .map(|h| (h.http_url(), h.stream_proxy()))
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
        enrich_loaded_media(
            app_bg.as_ref(),
            &state_bg,
            &payload_bg,
            yt_id,
            explicit_start_time_provided,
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

async fn enrich_loaded_media(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    payload: &OpenMediaPayload,
    youtube_id: Option<String>,
    explicit_start_time_provided: bool,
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
        let mut resolved_imdb = payload.imdb_id.clone();
        let mut season = payload.season;
        let mut episode = payload.episode;

        let (is_stremio_local, info_hash, active_file_index) =
            parse_stremio_local_url(&payload.url);
        let (stremio_session, has_custom_addons) = {
            let store = state.profile_store.lock().await;
            (
                store.stremio_session().cloned(),
                !store.custom_stremio_addons().is_empty(),
            )
        };

        let has_supplied_subs = payload
            .subtitles
            .as_ref()
            .map(|s| !s.is_empty())
            .unwrap_or(false);

        // Fetch Stremio local torrent metadata BEFORE resolving Cinemeta IMDb ID so numeric URL
        // segments like `/11470/<hash>/64` never get mistaken for a movie title (e.g. "Journal 64").
        let torrent_stats = match info_hash {
            Some(ref hash) => match state.stremio_local.fetch_torrent_stats(hash).await {
                Ok(stats) => stats,
                Err(err) => {
                    debug!(info_hash = %hash, error = %err, "Stremio local stats.json lookup failed");
                    media_intel::StremioTorrentStats::default()
                }
            },
            None => media_intel::StremioTorrentStats::default(),
        };
        let torrent_files = torrent_stats.files;

        let is_usable_hint = |raw: &str| -> bool {
            let trimmed = raw.trim();
            !trimmed.is_empty()
                && !trimmed.starts_with("http://")
                && !trimmed.starts_with("https://")
                && trimmed.chars().any(|c| c.is_alphabetic())
        };

        let active_torrent_file = active_file_index
            .and_then(|idx| torrent_files.iter().find(|f| f.index == idx))
            .or_else(|| torrent_files.first());

        let is_multi_episode_torrent = torrent_files.len() > 1
            || torrent_files
                .iter()
                .any(|f| f.season.is_some() || f.episode.is_some());

        if let Some(file) = active_torrent_file {
            if season.is_none() {
                season = file.season;
            }
            if episode.is_none() {
                episode = file.episode;
            }
        }

        let explicit_title_hint = payload
            .title
            .as_deref()
            .filter(|t| is_usable_hint(t))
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

        let url_tail_hint = if is_stremio_local {
            None
        } else {
            payload
                .url
                .rsplit(['/', '\\'])
                .next()
                .filter(|seg| is_usable_hint(seg))
                .map(str::to_string)
        };

        let release_hint = explicit_title_hint
            .clone()
            .or_else(|| torrent_file_hint.clone())
            .or_else(|| torrent_stats.name.clone())
            .or(url_tail_hint);

        let mut hint_candidates = Vec::new();
        if let Some(ref h) = explicit_title_hint {
            hint_candidates.push(h.clone());
        }
        if let Some(ref h) = torrent_file_hint {
            if !hint_candidates.iter().any(|existing| existing == h) {
                hint_candidates.push(h.clone());
            }
        }
        if let Some(ref h) = torrent_stats.name {
            if is_usable_hint(h) && !hint_candidates.iter().any(|existing| existing == h) {
                hint_candidates.push(h.clone());
            }
        }
        if hint_candidates.is_empty() {
            if let Some(ref h) = release_hint {
                hint_candidates.push(h.clone());
            }
        }

        for hint in &hint_candidates {
            let mut rel = parse_release_info(hint);
            if season.is_none() {
                season = rel.season;
            }
            if episode.is_none() {
                episode = rel.episode;
            }
            if resolved_imdb.is_none() {
                resolved_imdb = rel.imdb_id.clone();
            }
            if resolved_imdb.is_none() && rel.title.chars().any(|c| c.is_alphabetic()) {
                if rel.season.is_none() {
                    rel.season = season;
                }
                if rel.episode.is_none() {
                    rel.episode = episode;
                }
                if rel.season.is_none() && rel.episode.is_none() && is_multi_episode_torrent {
                    rel.season = Some(1);
                }
                if let Ok(Some(meta)) = state.cinemeta.resolve_imdb_id(&rel).await {
                    resolved_imdb = Some(meta.id);
                }
            }
            if resolved_imdb.is_some() {
                break;
            }
        }

        let series_meta_fut = async {
            let imdb_id = resolved_imdb.as_ref()?;
            if season.is_none() && episode.is_none() && !is_stremio_local {
                return None;
            }
            match state.cinemeta.fetch_series_meta(imdb_id).await {
                Ok(meta) => meta,
                Err(err) => {
                    debug!(imdb_id = %imdb_id, error = %err, "Cinemeta series meta lookup failed");
                    None
                }
            }
        };

        let library_item_fut = async {
            let (Some(ref imdb_id), Some(ref session)) = (&resolved_imdb, &stremio_session) else {
                return None;
            };
            match state
                .stremio_api
                .get_library_item(&session.auth_key, imdb_id)
                .await
            {
                Ok(item) => item,
                Err(err) => {
                    debug!(imdb_id = %imdb_id, error = %err, "Stremio library item lookup failed");
                    None
                }
            }
        };

        let subs_fut = async {
            if has_supplied_subs {
                return;
            }
            let Some(imdb_id) = resolved_imdb.clone() else {
                return;
            };
            let (video_hash, video_size) =
                compute_hash_for_url(&state.http_client, &payload.url, payload.headers.as_ref())
                    .await;
            let query = StremioSubtitleQuery {
                imdb_id,
                season,
                episode,
                video_hash,
                video_size,
                filename: release_hint.clone(),
            };
            if let Ok(mut candidates) = state.stremio_subs.fetch_subtitles(&query).await {
                let prefs = vec!["en".to_string()];
                rank_subtitles(&mut candidates, &prefs, query.filename.as_deref());
                if let Some(best) =
                    select_best_subtitle(&candidates, &prefs, query.filename.as_deref())
                {
                    if let Some(sub_input) = best.to_subtitle_input(Some(true)) {
                        if let Err(err) = state.engine.add_subtitle(sub_input).await {
                            debug!(error = %err, "failed to attach auto-discovered subtitle");
                        }
                    }
                }
            }
        };

        let (series_meta, library_item, ()) =
            tokio::join!(series_meta_fut, library_item_fut, subs_fut);

        if let (Some(ref imdb_id), Some(ref item)) = (&resolved_imdb, &library_item) {
            if !payload.is_live {
                let current_pos_sec = state.engine.state().await.time_pos_sec;
                if let Some(seek_sec) = resolve_stremio_resume_sec(
                    if explicit_start_time_provided {
                        Some(payload.start_time_sec.unwrap_or(0.0))
                    } else {
                        None
                    },
                    Some(item),
                    imdb_id,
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
        let addon_streams_available = stremio_session.is_some() || has_custom_addons;

        let series_title = series_meta
            .as_ref()
            .map(|m| m.name.trim().to_string())
            .filter(|t| !t.is_empty());

        if let Some(ref imdb_id) = resolved_imdb {
            if let Some(mut ctx) = build_stremio_series_context(
                imdb_id,
                series_meta.as_ref(),
                &torrent_files,
                info_hash.as_deref(),
                active_file_index,
                season,
                episode,
                watched_video_id,
                addon_streams_available,
            ) {
                if let Ok(mut ov) = state.overlay.write() {
                    ctx.active_binge_group = ov.active_binge_group.clone();
                    ov.stremio_context = Some(ctx.clone());
                }
                emit_stremio_context(app, Some(&ctx));
            }
        }

        let aniskip_segments = if ani_skip_enabled && !payload.is_live {
            if let Some(ep) = episode {
                let mut mal_id = state
                    .aniskip
                    .resolve_mal_id(resolved_imdb.as_deref(), release_hint.as_deref())
                    .await;
                if mal_id.is_none() {
                    if let Some(st) = series_title.as_deref() {
                        if release_hint.as_deref() != Some(st) {
                            mal_id = state.aniskip.resolve_mal_id(None, Some(st)).await;
                        }
                    }
                }
                if mal_id.is_none() {
                    if let Some(ref hint) = release_hint {
                        let parsed = parse_release_info(hint);
                        let clean_title = parsed.title.trim();
                        if !clean_title.is_empty()
                            && Some(clean_title) != release_hint.as_deref()
                            && Some(clean_title) != series_title.as_deref()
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
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        aniskip_segments
    };

    let (sponsor_segments, aniskip_segments) = tokio::join!(sponsor_fut, subs_and_stremio_fut);
    let mut discovered_segments: Vec<SkipSegment> =
        Vec::with_capacity(sponsor_segments.len() + aniskip_segments.len());
    discovered_segments.extend(sponsor_segments);
    discovered_segments.extend(aniskip_segments);

    if !discovered_segments.is_empty() {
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

/// Positions and shows/hides the side-anchored `inspector` popover window next to `main`,
/// lazily constructing the WebView2 window only on first `open == true`.
pub fn sync_inspector_window(
    app: &AppHandle,
    state: &Arc<AppState>,
    open: bool,
    tab: Option<String>,
) -> Result<(), String> {
    if let Ok(mut ov) = state.overlay.write() {
        ov.inspector_open = open;
        if let Some(ref t) = tab {
            ov.inspector_tab = t.clone();
        }
    }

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

    let inspector = match app.get_webview_window("inspector") {
        Some(existing) => existing,
        None => WebviewWindowBuilder::new(
            app,
            "inspector",
            WebviewUrl::App("index.html?window=inspector".into()),
        )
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
        if let Ok(mut ov) = self.state.overlay.write() {
            ov.ab_loop = Default::default();
            ov.active_youtube_id = None;
            ov.loading_media_label = None;
            ov.canonical_media_url = None;
            ov.active_media_is_live = false;
            ov.stremio_context = None;
            ov.active_binge_group = None;
        }
        if let Ok(mut tracker) = self.state.segment_tracker.lock() {
            tracker.reset(Vec::new());
        }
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
    match event {
        EngineEvent::TimePos {
            time_pos_sec,
            duration_sec,
            buffered_sec,
        } => {
            let _ = app.emit(
                "floatplay://time-pos",
                TimePosEventPayload {
                    time_pos_sec,
                    duration_sec,
                    buffered_sec,
                },
            );
            state.broadcast_rpc(RpcEvent::TimePos {
                time_pos_sec,
                duration_sec,
                buffered_sec,
            });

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
                let _ = app.emit(
                    "floatplay://skip-toast",
                    SkipUndoToastPayload {
                        segment: action.segment,
                        from_sec: action.original_time_sec,
                        to_sec: action.seek_to_sec,
                        expires_at_ms,
                    },
                );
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
            emit_state_and_rpc(Some(app), state).await;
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
            emit_state_and_rpc(Some(app), state).await;
        }
        EngineEvent::TracksChanged { tracks } => {
            state.broadcast_rpc(RpcEvent::TracksChanged { tracks });
            emit_state_and_rpc(Some(app), state).await;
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
            emit_state_and_rpc(Some(app), state).await;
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
                emit_state_and_rpc(Some(app), state).await;
            }
        }
        EngineEvent::CropDetected { .. } => {
            emit_state_and_rpc(Some(app), state).await;
        }
        EngineEvent::Eof { .. } => {
            emit_state_and_rpc(Some(app), state).await;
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
            emit_state_and_rpc(Some(app), state).await;
        }
        EngineEvent::StateChanged { state: eng_state } => {
            let composed = state.merge_host_fields(eng_state);
            let _ = app.emit("floatplay://state", &composed);
            state.broadcast_rpc(RpcEvent::State { state: composed });
        }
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

/// Merges Cinemeta series metadata and Stremio local torrent files into [`StremioSeriesContextDto`].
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
) -> Option<StremioSeriesContextDto> {
    let mut episodes = Vec::new();
    let mut seasons_set = BTreeSet::new();
    let mut seen_episodes = BTreeSet::new();
    let series_poster = meta.and_then(|m| m.poster.as_deref());

    if let Some(series_meta) = meta {
        for ep in &series_meta.videos {
            if ep.episode == 0 && ep.season == 0 {
                continue;
            }
            if !seen_episodes.insert((ep.season, ep.episode)) {
                continue;
            }
            let local_file_index = torrent_files
                .iter()
                .find(|f| f.season == Some(ep.season) && f.episode == Some(ep.episode))
                .map(|f| f.index);
            let is_current = (active_season == Some(ep.season)
                && active_episode == Some(ep.episode))
                || (active_file_index.is_some() && local_file_index == active_file_index);
            let watched = watched_video_id == Some(ep.id.as_str());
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
                id: if ep.id.trim().is_empty() {
                    format!("{imdb_id}:{}:{}", ep.season, ep.episode)
                } else {
                    ep.id.clone()
                },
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
    }

    // Always merge any local torrent episodes that were missing from Cinemeta metadata.
    for f in torrent_files {
        if let (Some(s), Some(e)) = (f.season, f.episode) {
            if !seen_episodes.insert((s, e)) {
                continue;
            }
            let id = format!("{imdb_id}:{s}:{e}");
            let is_current = (active_season == Some(s) && active_episode == Some(e))
                || active_file_index == Some(f.index);
            let watched = watched_video_id == Some(id.as_str());
            let thumbnail = resolve_episode_thumbnail(imdb_id, s, e, None, series_poster);
            seasons_set.insert(s);
            episodes.push(StremioEpisodeItemDto {
                id,
                season: s,
                episode: e,
                title: format!("Episode {e}"),
                thumbnail,
                released: None,
                local_file_index: Some(f.index),
                is_current,
                watched,
            });
        }
    }

    // Ensure the currently playing episode is always represented in the list.
    if let (Some(s), Some(e)) = (active_season, active_episode) {
        if seen_episodes.insert((s, e)) {
            let id = format!("{imdb_id}:{s}:{e}");
            let watched = watched_video_id == Some(id.as_str());
            let thumbnail = resolve_episode_thumbnail(imdb_id, s, e, None, series_poster);
            seasons_set.insert(s);
            episodes.push(StremioEpisodeItemDto {
                id,
                season: s,
                episode: e,
                title: format!("Episode {e}"),
                thumbnail,
                released: None,
                local_file_index: active_file_index,
                is_current: true,
                watched,
            });
        }
    }

    if episodes.is_empty() {
        return None;
    }

    episodes.sort_by_key(|ep| (ep.season, ep.episode));
    let series_title = meta
        .map(|m| m.name.clone())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| imdb_id.to_string());

    Some(StremioSeriesContextDto {
        imdb_id: imdb_id.to_string(),
        series_title,
        active_info_hash: info_hash.map(str::to_string),
        active_file_index,
        active_season,
        active_episode,
        seasons: seasons_set.into_iter().collect(),
        episodes,
        addon_streams_available,
        active_binge_group: None,
    })
}

pub fn emit_stremio_context(app: Option<&AppHandle>, ctx: Option<&StremioSeriesContextDto>) {
    if let Some(app_handle) = app {
        let _ = app_handle.emit("floatplay://stremio-context", ctx);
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
