use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use local_rpc::{AuthDecisionRequest, RpcEvent};
use media_intel::profiles::{HOLD_BOOST_MAX, HOLD_BOOST_MIN};
use media_intel::{
    compute_hash_for_url_fast, extract_youtube_video_id, fetch_subtitles_from_addons, generate_id,
    normalize_sub_lang_code, parse_release_info, parse_stremio_local_url, rank_subtitles,
    stremio_addons_cache_path, Bookmark, OpenSubtitlesSearchQuery, ResumeEntry,
    StremioSubtitleQuery, SubtitleSearchResult, TraktDevicePollOutcome,
    DEFAULT_RECENT_RESUMES_LIMIT, MAX_RESUME_ENTRIES, STREMIO_STREAM_PORT,
};
use mpv_bridge::{
    AbLoopState, BufferPreset, FrameStepDirection, GameProcessInfo, OpenMediaPayload,
    PartialVideoModifiers, PlatformCapabilities, PlaybackBackend, PlaybackState, SubtitleInput,
    TrackType, VideoModifiers, WindowMode,
};
use overlay_win32::WindowMode as OverlayWindowMode;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut};

use crate::player::{
    add_subtitle_prepared, apply_always_on_top, apply_buffer_preset, apply_game_click_through,
    apply_hold_boost_multiplier, apply_modifiers_internal, apply_opacity, apply_skip_preferences,
    apply_window_mode, attach_dropped_subtitle_file_internal, close_media_internal,
    collect_enabled_subtitle_addon_bases, detach_game_overlay_internal, emit_bookmarks_changed,
    emit_prefs_changed, emit_resumes_changed, emit_state_and_rpc, emit_stremio_addons,
    emit_stremio_auth, emit_stremio_context, emit_stremio_player_fallback,
    fetch_episode_streams_with_media_type, flush_active_resume_async,
    load_available_audio_track_internal, load_available_secondary_subtitle_internal,
    load_available_subtitle_internal, normalize_stremio_addon_id, open_media_unified,
    open_media_unified_with_options, play_next_stremio_episode_internal,
    play_stremio_addon_stream_with_media_type, play_stremio_local_episode_internal,
    refresh_stremio_context_for_active_media, reset_modifiers_internal, resolve_user_addons,
    search_subtitle_dialogue_internal, select_secondary_subtitle_internal, select_track_internal,
    session_to_auth_dto, set_preferred_sub_lang_internal, spawn_game_overlay_watcher,
    sync_inspector_window,
};
use crate::state::{
    candidate_to_game_info, is_ephemeral_stream_url, AppState, AvailableAudioTrackDto,
    AvailableSubtitleDto, NextStremioEpisodeResultDto, OpenSubtitlesCandidateDto, SkipPreferences,
    SkipUndoToastPayload, StremioAddonStreamDto, StremioAuthStateDto,
    StremioDesktopIntegrationStatus, StremioEpisodeStreamsResponseDto, StremioPlayerFallbackDto,
    StremioSeriesContextDto, StremioUserAddonDto, TraktAuthStateDto, TraktDeviceCodeInfoDto,
    UserPreferencesDto,
};
use crate::web_player::{
    apply_capture_affinity_to_tauri_windows, close_web_player as close_web_player_window,
    dispatch_web_player_command, WebPlayerCommand,
};

fn is_webview_backend(state: &AppState) -> bool {
    state
        .overlay
        .read()
        .map(|ov| ov.playback_backend == PlaybackBackend::Webview)
        .unwrap_or(false)
}

#[tauri::command]
pub async fn get_playback_state(state: State<'_, Arc<AppState>>) -> Result<PlaybackState, String> {
    Ok(state.compose_playback_state().await)
}

#[tauri::command]
pub async fn get_user_preferences(
    state: State<'_, Arc<AppState>>,
) -> Result<UserPreferencesDto, String> {
    Ok(state.user_preferences_dto())
}

#[tauri::command]
pub async fn mark_ui_ready(state: State<'_, Arc<AppState>>) -> Result<f64, String> {
    let ms = state.startup_timer.mark("t_ui_interactive_ms");
    state.startup_timer.emit_summary("ui_ready");
    Ok(ms)
}

#[tauri::command]
pub async fn open_media(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    payload: OpenMediaPayload,
    resolve_with_ytdlp: Option<bool>,
) -> Result<PlaybackState, String> {
    open_media_unified(
        Some(&app),
        &state,
        payload,
        resolve_with_ytdlp.unwrap_or(false),
        true,
        None,
        Vec::new(),
    )
    .await
}

#[tauri::command]
pub async fn close_media(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    close_media_internal(Some(&app), &state).await
}

#[tauri::command]
pub async fn set_paused(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    paused: bool,
) -> Result<(), String> {
    if is_webview_backend(&state) {
        dispatch_web_player_command(&app, WebPlayerCommand::SetPaused(paused));
        emit_state_and_rpc(Some(&app), &state).await;
        return Ok(());
    }
    if state.watch_together.is_host_only_guest() {
        state.watch_together.notify_host_only_blocked().await;
        return Err("Host-only controls are active".to_string());
    }
    state
        .engine
        .set_paused(paused)
        .await
        .map_err(|e| e.to_string())?;
    if state.watch_together.is_active() {
        let pos = state.engine.state().await.time_pos_sec;
        state
            .watch_together
            .on_local_pause_changed(paused, pos)
            .await;
    }
    emit_state_and_rpc(Some(&app), &state).await;
    Ok(())
}

#[tauri::command]
pub async fn toggle_pause(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<bool, String> {
    if is_webview_backend(&state) {
        dispatch_web_player_command(&app, WebPlayerCommand::TogglePause);
        emit_state_and_rpc(Some(&app), &state).await;
        return Ok(false);
    }
    if state.watch_together.is_host_only_guest() {
        state.watch_together.notify_host_only_blocked().await;
        return Err("Host-only controls are active".to_string());
    }
    let next = state
        .engine
        .toggle_pause()
        .await
        .map_err(|e| e.to_string())?;
    if state.watch_together.is_active() {
        let pos = state.engine.state().await.time_pos_sec;
        state.watch_together.on_local_pause_changed(next, pos).await;
    }
    emit_state_and_rpc(Some(&app), &state).await;
    Ok(next)
}

#[tauri::command]
pub async fn seek_media(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    time_sec: f64,
    relative: bool,
) -> Result<(), String> {
    if is_webview_backend(&state) {
        dispatch_web_player_command(&app, WebPlayerCommand::Seek { time_sec, relative });
        return Ok(());
    }
    if state.watch_together.is_host_only_guest() {
        state.watch_together.notify_host_only_blocked().await;
        return Err("Host-only controls are active".to_string());
    }
    let prev = if state.watch_together.is_active() {
        Some(state.engine.state().await)
    } else {
        None
    };
    state
        .engine
        .seek(time_sec, relative)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(prev_snap) = prev {
        let target = if relative {
            (prev_snap.time_pos_sec + time_sec).max(0.0)
        } else {
            time_sec.max(0.0)
        };
        state
            .watch_together
            .on_local_seek(target, prev_snap.paused)
            .await;
    }
    Ok(())
}

#[tauri::command]
pub async fn frame_step(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    direction: FrameStepDirection,
) -> Result<(), String> {
    state
        .engine
        .frame_step(direction)
        .await
        .map_err(|e| e.to_string())?;
    emit_state_and_rpc(Some(&app), &state).await;
    Ok(())
}

#[tauri::command]
pub async fn set_modifiers(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    modifiers: PartialVideoModifiers,
) -> Result<VideoModifiers, String> {
    apply_modifiers_internal(Some(&app), &state, modifiers).await
}

#[tauri::command]
pub async fn reset_modifiers(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<VideoModifiers, String> {
    reset_modifiers_internal(Some(&app), &state).await
}

#[tauri::command]
pub async fn set_window_mode(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    mode: WindowMode,
) -> Result<(), String> {
    apply_window_mode(Some(&app), &state, mode).await
}

#[tauri::command]
pub async fn set_opacity(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    opacity: f64,
) -> Result<(), String> {
    apply_opacity(Some(&app), &state, opacity).await
}

#[tauri::command]
pub async fn set_always_on_top(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    always_on_top: bool,
) -> Result<(), String> {
    apply_always_on_top(Some(&app), &state, always_on_top).await
}

#[tauri::command]
pub async fn set_hold_boost(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    active: bool,
    multiplier: Option<f64>,
) -> Result<(), String> {
    let mut multiplier_updated = false;
    let clamped_multiplier = match multiplier {
        Some(mult) => {
            if !mult.is_finite() {
                return Err("hold boost multiplier must be finite".to_string());
            }
            let clamped = mult.clamp(HOLD_BOOST_MIN, HOLD_BOOST_MAX);
            if let Ok(mut ov) = state.overlay.write() {
                if (ov.hold_boost_multiplier - clamped).abs() > 1e-6 {
                    ov.hold_boost_multiplier = clamped;
                    multiplier_updated = true;
                }
            }
            Some(clamped)
        }
        None => None,
    };

    let tr = {
        let mut skipper = state
            .silence_skipper
            .lock()
            .map_err(|_| "silence skipper lock poisoned".to_string())?;
        if let Some(mult) = clamped_multiplier {
            skipper.set_hold_boost_multiplier(mult);
        }
        if state.watch_together.is_active() {
            skipper.set_hold_boost(false)
        } else {
            skipper.set_hold_boost(active)
        }
    };

    if !state.watch_together.is_active() {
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
    }
    emit_state_and_rpc(Some(&app), &state).await;
    if multiplier_updated {
        state.mark_preferences_dirty();
        emit_prefs_changed(Some(&app), &state);
    }
    Ok(())
}

#[tauri::command]
pub async fn set_hold_boost_multiplier(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    multiplier: f64,
) -> Result<f64, String> {
    apply_hold_boost_multiplier(Some(&app), &state, multiplier).await
}

#[tauri::command]
pub async fn set_buffer_preset(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    preset: BufferPreset,
) -> Result<(), String> {
    apply_buffer_preset(Some(&app), &state, preset).await
}

#[tauri::command]
pub async fn auto_blackbar_crop(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<PlaybackState, String> {
    state
        .engine
        .detect_crop()
        .await
        .map_err(|e| e.to_string())?;
    let composed = state.compose_playback_state().await;
    let _ = app.emit("floatplay://state", &composed);
    state.broadcast_rpc(RpcEvent::State {
        state: composed.clone(),
    });
    Ok(composed)
}

#[tauri::command]
pub async fn select_track(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    track_type: TrackType,
    track_id: Option<u64>,
) -> Result<(), String> {
    select_track_internal(Some(&app), &state, track_type, track_id).await
}

#[tauri::command]
pub async fn add_subtitle(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    subtitle: SubtitleInput,
) -> Result<(), String> {
    add_subtitle_prepared(Some(&app), &state, subtitle).await
}

#[tauri::command]
pub async fn select_secondary_subtitle(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    track_id: Option<u64>,
) -> Result<(), String> {
    select_secondary_subtitle_internal(Some(&app), &state, track_id).await
}

#[tauri::command]
pub async fn load_available_secondary_subtitle(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    sub_id: String,
) -> Result<PlaybackState, String> {
    load_available_secondary_subtitle_internal(Some(&app), &state, &sub_id).await
}

#[tauri::command]
pub async fn attach_dropped_subtitle_file(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    path: String,
) -> Result<(), String> {
    attach_dropped_subtitle_file_internal(Some(&app), &state, &path).await
}

#[tauri::command]
pub async fn search_subtitle_dialogue(
    state: State<'_, Arc<AppState>>,
    query: String,
    target: Option<String>,
) -> Result<SubtitleSearchResult, String> {
    search_subtitle_dialogue_internal(&state, &query, target.as_deref()).await
}

#[tauri::command]
pub async fn get_available_subtitles(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<AvailableSubtitleDto>, String> {
    Ok(state
        .overlay
        .read()
        .map(|ov| ov.available_subtitles.clone())
        .unwrap_or_default())
}

#[tauri::command]
pub async fn load_available_subtitle(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    sub_id: String,
) -> Result<PlaybackState, String> {
    load_available_subtitle_internal(Some(&app), &state, &sub_id).await
}

#[tauri::command]
pub async fn get_available_audio_tracks(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<AvailableAudioTrackDto>, String> {
    Ok(state
        .overlay
        .read()
        .map(|ov| ov.available_audio_tracks.clone())
        .unwrap_or_default())
}

#[tauri::command]
pub async fn load_available_audio_track(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    audio_id: String,
) -> Result<PlaybackState, String> {
    load_available_audio_track_internal(Some(&app), &state, &audio_id).await
}

#[tauri::command]
pub async fn set_preferred_sub_lang(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    lang: String,
) -> Result<UserPreferencesDto, String> {
    set_preferred_sub_lang_internal(Some(&app), &state, &lang).await
}

#[tauri::command]
pub async fn open_command_palette(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
        let _ = win.emit("floatplay://open-command-palette", ());
    } else {
        let _ = app.emit_to("main", "floatplay://open-command-palette", ());
    }
    Ok(())
}

#[tauri::command]
pub fn get_stremio_desktop_integration() -> StremioDesktopIntegrationStatus {
    crate::stremio_desktop::get_status()
}

#[tauri::command]
pub async fn install_stremio_desktop_integration() -> Result<StremioDesktopIntegrationStatus, String>
{
    tauri::async_runtime::spawn_blocking(crate::stremio_desktop::install_integration)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn uninstall_stremio_desktop_integration(
) -> Result<StremioDesktopIntegrationStatus, String> {
    tauri::async_runtime::spawn_blocking(crate::stremio_desktop::uninstall_integration)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn open_windows_default_apps() -> Result<(), String> {
    crate::stremio_desktop::open_windows_default_apps()
}

#[tauri::command]
pub async fn toggle_inspector(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    open: Option<bool>,
    tab: Option<String>,
) -> Result<(), String> {
    let current_open = state
        .overlay
        .read()
        .map(|ov| ov.inspector_open)
        .unwrap_or(false);
    let target_open = open.unwrap_or(!current_open);
    sync_inspector_window(&app, &state, target_open, tab)
}

#[tauri::command]
pub async fn get_bookmarks(state: State<'_, Arc<AppState>>) -> Result<Vec<Bookmark>, String> {
    Ok(state.active_bookmarks().await)
}

#[tauri::command]
pub async fn add_bookmark(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    label: String,
    time_sec: f64,
    note: Option<String>,
) -> Result<Bookmark, String> {
    let media_key = state
        .active_media_key()
        .await
        .unwrap_or_else(|| "local".to_string());

    let clean_label = if label.trim().is_empty() {
        format!("Marker {}s", time_sec.round() as i64)
    } else {
        label.trim().to_string()
    };

    let bookmark = Bookmark {
        id: generate_id("bm"),
        media_key,
        time_sec: time_sec.max(0.0),
        label: clean_label,
        note,
        created_at: String::new(),
    };

    let (save_path, save_bytes) = {
        let mut store = state.profile_store.lock().await;
        store.add_bookmark(bookmark.clone());
        store.prepare_save_bytes().map_err(|e| e.to_string())?
    };
    media_intel::write_snapshot_bytes_async(save_path, save_bytes)
        .await
        .map_err(|e| e.to_string())?;

    emit_bookmarks_changed(Some(&app), &state).await;
    Ok(bookmark)
}

#[tauri::command]
pub async fn remove_bookmark(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<(), String> {
    let (save_path, save_bytes) = {
        let mut store = state.profile_store.lock().await;
        store.remove_bookmark(&id);
        store.prepare_save_bytes().map_err(|e| e.to_string())?
    };
    media_intel::write_snapshot_bytes_async(save_path, save_bytes)
        .await
        .map_err(|e| e.to_string())?;
    emit_bookmarks_changed(Some(&app), &state).await;
    Ok(())
}

#[tauri::command]
pub async fn set_ab_loop(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    point: String,
    time_sec: Option<f64>,
) -> Result<AbLoopState, String> {
    let fallback_pos = state.engine.state().await.time_pos_sec;
    let t = time_sec.unwrap_or(fallback_pos).max(0.0);

    let next_loop = {
        let mut ov = state
            .overlay
            .write()
            .map_err(|_| "overlay state lock poisoned".to_string())?;
        let prev = ov.ab_loop;
        let next = match point.as_str() {
            "clear" => AbLoopState::default(),
            "toggle" => {
                let valid = matches!((prev.a_sec, prev.b_sec), (Some(a), Some(b)) if b > a);
                AbLoopState {
                    a_sec: prev.a_sec,
                    b_sec: prev.b_sec,
                    enabled: valid && !prev.enabled,
                }
            }
            "a" => {
                let valid = prev.b_sec.is_some_and(|b| b > t);
                AbLoopState {
                    a_sec: Some(t),
                    b_sec: prev.b_sec,
                    enabled: valid,
                }
            }
            "b" => {
                let valid = prev.a_sec.is_some_and(|a| t > a);
                AbLoopState {
                    a_sec: prev.a_sec,
                    b_sec: Some(t),
                    enabled: valid,
                }
            }
            other => return Err(format!("invalid A-B loop point `{other}`")),
        };
        ov.ab_loop = next;
        next
    };

    emit_state_and_rpc(Some(&app), &state).await;
    Ok(next_loop)
}

#[tauri::command]
pub async fn skip_segment(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    segment_id: String,
) -> Result<(), String> {
    let current_time_sec = state.engine.state().await.time_pos_sec;
    let skip_action = {
        let mut tracker = state
            .segment_tracker
            .lock()
            .map_err(|_| "segment tracker lock poisoned".to_string())?;
        tracker.record_manual_skip(&segment_id, current_time_sec)
    };
    if let Some(action) = skip_action {
        state
            .engine
            .seek(action.seek_to_sec, false)
            .await
            .map_err(|e| e.to_string())?;
        let expires_at_ms = chrono::Utc::now().timestamp_millis() + action.undo_window_ms as i64;
        let _ = app.emit(
            "floatplay://skip-toast",
            SkipUndoToastPayload {
                segment: action.segment,
                from_sec: action.original_time_sec,
                to_sec: action.seek_to_sec,
                expires_at_ms,
            },
        );
        emit_state_and_rpc(Some(&app), &state).await;
    }
    Ok(())
}

#[tauri::command]
pub async fn undo_last_skip(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    let rewind_sec = {
        let mut tracker = state
            .segment_tracker
            .lock()
            .map_err(|_| "segment tracker lock poisoned".to_string())?;
        tracker.undo_last_skip()
    };
    if let Some(pos) = rewind_sec {
        state
            .engine
            .seek(pos, false)
            .await
            .map_err(|e| e.to_string())?;
        emit_state_and_rpc(Some(&app), &state).await;
    }
    Ok(())
}

#[tauri::command]
pub async fn set_skip_preferences(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    prefs: SkipPreferences,
) -> Result<(), String> {
    apply_skip_preferences(Some(&app), &state, prefs);
    Ok(())
}

#[tauri::command]
pub async fn respond_rpc_auth(
    state: State<'_, Arc<AppState>>,
    origin: String,
    approved: bool,
) -> Result<(), String> {
    state
        .auth_store
        .resolve_decision(AuthDecisionRequest {
            prompt_id: None,
            origin: Some(origin),
            approved,
            remember: !approved,
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub async fn search_opensubtitles_internal(
    state: &Arc<AppState>,
    query: Option<String>,
    lang: Option<String>,
    imdb_id: Option<String>,
) -> Result<Vec<OpenSubtitlesCandidateDto>, String> {
    let snap = state.engine.state().await;
    let media = snap.media.as_ref();

    let raw_lang = lang
        .as_deref()
        .map(normalize_sub_lang_code)
        .filter(|s| !s.is_empty() && s != "system")
        .unwrap_or_else(|| state.effective_sub_lang());
    let norm_lang = if raw_lang.is_empty() || raw_lang == "off" {
        state.system_sub_lang.clone()
    } else {
        raw_lang
    };

    let (ctx_imdb, ctx_season, ctx_episode, ctx_title) = state
        .overlay
        .read()
        .ok()
        .and_then(|ov| {
            ov.stremio_context.as_ref().map(|c| {
                (
                    Some(c.imdb_id.clone()),
                    c.active_season,
                    c.active_episode,
                    Some(c.series_title.clone()),
                )
            })
        })
        .unwrap_or((None, None, None, None));

    let query_text = query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| media.and_then(|m| m.title.clone()))
        .or(ctx_title);

    let mut resolved_imdb = imdb_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| media.and_then(|m| m.imdb_id.clone()))
        .or(ctx_imdb);

    let mut season = media.and_then(|m| m.season).or(ctx_season);
    let mut episode = media.and_then(|m| m.episode).or(ctx_episode);

    if resolved_imdb.is_none() {
        if let Some(ref q) = query_text {
            let rel = parse_release_info(q);
            if season.is_none() {
                season = rel.season;
            }
            if episode.is_none() {
                episode = rel.episode;
            }
            resolved_imdb = rel.imdb_id.clone();
            if resolved_imdb.is_none() && !rel.title.trim().is_empty() {
                if let Ok(Some(meta)) = state.cinemeta.resolve_imdb_id(&rel).await {
                    resolved_imdb = Some(meta.id);
                }
            }
        }
    }

    let hash_fut = async {
        match media {
            Some(m) => {
                compute_hash_for_url_fast(&state.http_client, &m.url, m.headers.as_ref()).await
            }
            None => (None, None),
        }
    };
    let ((video_hash, video_size), addon_bases) =
        tokio::join!(hash_fut, collect_enabled_subtitle_addon_bases(None, state),);

    let stremio_video_hash = video_hash.clone();
    let stremio_fut = async {
        let Some(ref imdb) = resolved_imdb else {
            return Vec::new();
        };
        let stremio_query = StremioSubtitleQuery {
            imdb_id: imdb.clone(),
            season,
            episode,
            video_hash: stremio_video_hash,
            video_size,
            filename: query_text.clone(),
        };
        let (os_v3, user_addons) = tokio::join!(
            tokio::time::timeout(
                std::time::Duration::from_secs(6),
                state.stremio_subs.fetch_subtitles(&stremio_query)
            ),
            fetch_subtitles_from_addons(&state.http_client, &addon_bases, &stremio_query),
        );
        let mut list = Vec::new();
        if let Ok(Ok(v3_list)) = os_v3 {
            list.extend(v3_list);
        }
        list.extend(user_addons);
        list
    };

    let rest_query = OpenSubtitlesSearchQuery {
        moviehash: video_hash,
        moviebytesize: video_size,
        imdb_id: resolved_imdb.clone(),
        season_number: season,
        episode_number: episode,
        query: query_text.clone(),
        languages: vec![norm_lang.clone()],
    };
    let rest_fut = state.opensubs_rest.search(&rest_query);

    let (stremio_list, rest_res) = tokio::join!(stremio_fut, rest_fut);
    let mut combined = stremio_list;
    if let Ok(rest_list) = rest_res {
        combined.extend(rest_list);
    }

    rank_subtitles(
        &mut combined,
        std::slice::from_ref(&norm_lang),
        query_text.as_deref(),
    );

    let mut seen_urls = std::collections::HashSet::new();
    let mut out = Vec::new();
    for cand in combined.into_iter().take(40) {
        let url = match cand.url {
            Some(u) if !u.trim().is_empty() => u,
            _ => {
                if let Some(fid) = cand.file_id {
                    match state.opensubs_rest.fetch_download_link(fid).await {
                        Ok(dl) => dl.link,
                        Err(_) => continue,
                    }
                } else {
                    continue;
                }
            }
        };
        if !seen_urls.insert(url.trim().to_string()) {
            continue;
        }
        out.push(OpenSubtitlesCandidateDto {
            id: cand.id,
            title: cand.release_name.unwrap_or_else(|| cand.label.clone()),
            lang: cand.lang,
            label: cand.label,
            url,
            downloads: cand.download_count,
            hash_matched: cand.moviehash_match,
        });
        if out.len() >= 25 {
            break;
        }
    }

    Ok(out)
}

#[tauri::command]
pub async fn search_opensubtitles(
    state: State<'_, Arc<AppState>>,
    query: Option<String>,
    lang: Option<String>,
    imdb_id: Option<String>,
) -> Result<Vec<OpenSubtitlesCandidateDto>, String> {
    search_opensubtitles_internal(&state, query, lang, imdb_id).await
}

#[tauri::command]
pub async fn start_trakt_device_auth(
    state: State<'_, Arc<AppState>>,
) -> Result<TraktDeviceCodeInfoDto, String> {
    let Some(client) = state.trakt_client.as_ref() else {
        return Err(
            "Trakt client credentials are not configured (set FLOATPLAY_TRAKT_CLIENT_ID and FLOATPLAY_TRAKT_CLIENT_SECRET)"
                .to_string(),
        );
    };

    let code = client
        .request_device_code()
        .await
        .map_err(|e| e.to_string())?;
    Ok(TraktDeviceCodeInfoDto {
        device_code: code.device_code,
        user_code: code.user_code,
        verification_url: code.verification_url,
        expires_in_sec: code.expires_in,
        interval_sec: code.interval,
    })
}

#[tauri::command]
pub async fn poll_trakt_device_auth(
    state: State<'_, Arc<AppState>>,
    device_code: String,
) -> Result<TraktAuthStateDto, String> {
    let Some(client) = state.trakt_client.as_ref() else {
        return Err("Trakt client credentials are not configured".to_string());
    };

    match client
        .poll_device_token_once(&device_code)
        .await
        .map_err(|e| e.to_string())?
    {
        TraktDevicePollOutcome::Authorized(token) => {
            if let Ok(mut guard) = state.trakt_token.write() {
                *guard = Some(token);
            }
            if let Ok(mut user) = state.trakt_username.write() {
                *user = Some("Trakt Connected".to_string());
            }
            Ok(TraktAuthStateDto {
                connected: true,
                username: Some("Trakt Connected".to_string()),
                pending_code: None,
                status_message: Some("Scrobble & resume sync active".to_string()),
            })
        }
        TraktDevicePollOutcome::Pending | TraktDevicePollOutcome::SlowDown => {
            Ok(TraktAuthStateDto {
                connected: false,
                username: None,
                pending_code: None,
                status_message: Some("Waiting for authorization at trakt.tv/activate".to_string()),
            })
        }
        TraktDevicePollOutcome::Expired => Err("Trakt device code expired".to_string()),
        TraktDevicePollOutcome::Denied => Err("Trakt authorization denied by user".to_string()),
    }
}

#[tauri::command]
pub async fn disconnect_trakt(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    if let Ok(mut guard) = state.trakt_token.write() {
        *guard = None;
    }
    if let Ok(mut user) = state.trakt_username.write() {
        *user = None;
    }
    Ok(())
}

#[tauri::command]
pub async fn list_game_processes(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<GameProcessInfo>, String> {
    let hook = state
        .game_hook
        .lock()
        .map_err(|_| "game hook lock poisoned".to_string())?;
    let candidates = hook
        .list_candidates(&state.game_hook_config.user_exclusions)
        .map_err(|e| e.to_string())?;
    Ok(candidates.iter().map(candidate_to_game_info).collect())
}

#[tauri::command]
pub async fn attach_game_overlay(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    pid: u32,
) -> Result<PlaybackState, String> {
    let attach_res = {
        let mut hook = state
            .game_hook
            .lock()
            .map_err(|_| "game hook lock poisoned".to_string())?;
        hook.attach(pid, &state.game_hook_config)
            .map(|c| (c, hook.input_mode()))
    };

    match attach_res {
        Ok((candidate, initial_mode)) => {
            let game_info = candidate_to_game_info(&candidate);
            {
                let mut host = state
                    .overlay_host
                    .lock()
                    .map_err(|_| "overlay host lock poisoned".to_string())?;
                let _ = host.set_window_mode(OverlayWindowMode::GameHook);
            }
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.set_always_on_top(true);
                let _ = win.set_decorations(false);
            }
            let pass_through = matches!(initial_mode, overlay_win32::InGameInputMode::PassThrough);
            apply_game_click_through(Some(&app), &state, pass_through);
            if let Ok(mut ov) = state.overlay.write() {
                ov.attached_game = Some(game_info);
                ov.window_mode = WindowMode::GameHook;
                ov.always_on_top = true;
                ov.last_error = None;
            }
            let watch_seq = state.bump_game_watch_seq();
            spawn_game_overlay_watcher(app.clone(), Arc::clone(&state), candidate.pid, watch_seq);
            state.broadcast_rpc(RpcEvent::WindowModeChanged {
                mode: WindowMode::GameHook,
            });
            let composed = state.compose_playback_state().await;
            let _ = app.emit("floatplay://state", &composed);
            state.broadcast_rpc(RpcEvent::State {
                state: composed.clone(),
            });
            Ok(composed)
        }
        Err(err) => {
            let msg = err.to_string();
            if let Ok(mut ov) = state.overlay.write() {
                ov.last_error = Some(msg.clone());
            }
            emit_state_and_rpc(Some(&app), &state).await;
            Err(msg)
        }
    }
}

#[tauri::command]
pub async fn detach_game_overlay(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<PlaybackState, String> {
    detach_game_overlay_internal(Some(&app), &state).await
}

#[tauri::command]
pub async fn get_keybinds(
    state: State<'_, Arc<AppState>>,
) -> Result<HashMap<String, String>, String> {
    let store = state.profile_store.lock().await;
    Ok(store.keybinds().clone())
}

#[tauri::command]
pub async fn set_keybinds(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    keybinds: HashMap<String, String>,
) -> Result<HashMap<String, String>, String> {
    let (save_path, save_bytes) = {
        let mut store = state.profile_store.lock().await;
        store.set_keybinds(keybinds.clone());
        store.prepare_save_bytes().map_err(|e| e.to_string())?
    };
    media_intel::write_snapshot_bytes_async(save_path, save_bytes)
        .await
        .map_err(|e| e.to_string())?;

    if let Some(reg) = app.try_state::<Arc<crate::GlobalShortcutRegistry>>() {
        let (prev_game, prev_hide) = reg
            .0
            .read()
            .map(|guard| *guard)
            .map_err(|_| "global shortcut lock poisoned".to_string())?;

        let next_game = keybinds
            .get("globalGameCursor")
            .and_then(|s| s.parse::<Shortcut>().ok())
            .unwrap_or(prev_game);
        let next_hide = keybinds
            .get("globalShowHide")
            .and_then(|s| s.parse::<Shortcut>().ok())
            .unwrap_or(prev_hide);

        let gs = app.global_shortcut();
        if next_game != prev_game {
            let _ = gs.unregister(prev_game);
            if let Err(err) = gs.register(next_game) {
                let _ = gs.register(prev_game);
                return Err(format!(
                    "Failed to register global game-cursor shortcut: {err}"
                ));
            }
        }
        if next_hide != prev_hide {
            let _ = gs.unregister(prev_hide);
            if let Err(err) = gs.register(next_hide) {
                let _ = gs.register(prev_hide);
                return Err(format!(
                    "Failed to register global show/hide shortcut: {err}"
                ));
            }
        }

        if let Ok(mut guard) = reg.0.write() {
            *guard = (next_game, next_hide);
        }
    }

    let _ = app.emit("floatplay://keybinds-changed", &keybinds);
    Ok(keybinds)
}

#[tauri::command]
pub async fn set_exclude_from_capture(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    excluded: bool,
) -> Result<PlaybackState, String> {
    {
        let mut host = state
            .overlay_host
            .lock()
            .map_err(|_| "overlay host lock poisoned".to_string())?;
        host.set_exclude_from_capture(excluded)
            .map_err(|e| e.to_string())?;
    }
    apply_capture_affinity_to_tauri_windows(&app, excluded);
    if let Ok(mut ov) = state.overlay.write() {
        ov.exclude_from_capture = excluded;
        if excluded {
            ov.screen_share_mode = false;
        }
    }

    let (save_path, save_bytes) = {
        let mut store = state.profile_store.lock().await;
        store.set_exclude_from_capture(excluded);
        store.prepare_save_bytes().map_err(|e| e.to_string())?
    };
    media_intel::write_snapshot_bytes_async(save_path, save_bytes)
        .await
        .map_err(|e| e.to_string())?;

    let composed = state.compose_playback_state().await;
    let _ = app.emit("floatplay://state", &composed);
    state.broadcast_rpc(RpcEvent::State {
        state: composed.clone(),
    });
    Ok(composed)
}

#[tauri::command]
pub async fn set_screen_share_mode(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    enabled: bool,
) -> Result<PlaybackState, String> {
    {
        let mut host = state
            .overlay_host
            .lock()
            .map_err(|_| "overlay host lock poisoned".to_string())?;
        host.set_screen_share_mode(enabled)
            .map_err(|e| e.to_string())?;
    }
    if enabled {
        apply_capture_affinity_to_tauri_windows(&app, false);
    }
    if let Ok(mut ov) = state.overlay.write() {
        ov.screen_share_mode = enabled;
        if enabled {
            ov.exclude_from_capture = false;
        }
    }

    if enabled {
        let (save_path, save_bytes) = {
            let mut store = state.profile_store.lock().await;
            store.set_exclude_from_capture(false);
            store.prepare_save_bytes().map_err(|e| e.to_string())?
        };
        media_intel::write_snapshot_bytes_async(save_path, save_bytes)
            .await
            .map_err(|e| e.to_string())?;
    }

    let composed = state.compose_playback_state().await;
    let _ = app.emit("floatplay://state", &composed);
    state.broadcast_rpc(RpcEvent::State {
        state: composed.clone(),
    });
    Ok(composed)
}

#[tauri::command]
pub async fn close_web_player(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<PlaybackState, String> {
    flush_active_resume_async(Some(&app), &state, None, true).await;
    if let Ok(mut guard) = state.active_resume.lock() {
        if guard
            .as_ref()
            .is_some_and(|r| r.playback_backend == "webview")
        {
            *guard = None;
        }
    }
    if let Ok(mut ov) = state.overlay.write() {
        if ov.playback_backend == PlaybackBackend::Webview {
            ov.origin_media_url = None;
        }
    }
    close_web_player_window(Some(&app), &state);
    if let Ok(mut host) = state.overlay_host.lock() {
        let _ = host.set_visible(true);
    }
    let composed = state.compose_playback_state().await;
    let _ = app.emit("floatplay://state", &composed);
    state.broadcast_rpc(RpcEvent::State {
        state: state.rpc_playback_state(composed.clone()),
    });
    Ok(composed)
}

#[tauri::command]
pub fn get_platform_capabilities() -> PlatformCapabilities {
    #[cfg(target_os = "windows")]
    {
        PlatformCapabilities::for_platform(
            mpv_bridge::PlatformOs::Windows,
            mpv_bridge::DisplayServer::Win32,
        )
    }
    #[cfg(target_os = "macos")]
    {
        PlatformCapabilities::for_platform(
            mpv_bridge::PlatformOs::Macos,
            mpv_bridge::DisplayServer::Cocoa,
        )
    }
    #[cfg(target_os = "linux")]
    {
        let ds = match overlay_win32::detect_linux_display_server() {
            overlay_win32::LinuxDisplayServer::X11 => mpv_bridge::DisplayServer::X11,
            overlay_win32::LinuxDisplayServer::Wayland => mpv_bridge::DisplayServer::Wayland,
            overlay_win32::LinuxDisplayServer::Unknown => mpv_bridge::DisplayServer::Unknown,
        };
        PlatformCapabilities::for_platform(mpv_bridge::PlatformOs::Linux, ds)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        PlatformCapabilities::for_platform(
            mpv_bridge::PlatformOs::Linux,
            mpv_bridge::DisplayServer::Unknown,
        )
    }
}

#[tauri::command]
pub async fn get_stremio_auth_state(
    state: State<'_, Arc<AppState>>,
) -> Result<StremioAuthStateDto, String> {
    let store = state.profile_store.lock().await;
    Ok(session_to_auth_dto(
        store.stremio_session(),
        store.custom_stremio_addons(),
        None,
    ))
}

async fn finish_stremio_sign_in(app: &AppHandle, state: &Arc<AppState>, dto: &StremioAuthStateDto) {
    if let Ok(mut cache) = state.episode_streams_cache.lock() {
        cache.clear();
    }
    if let Ok(mut loaded) = state.stremio_addons_disk_loaded.lock() {
        *loaded = None;
    }
    emit_stremio_auth(Some(app), dto);
    if let Ok(resolved) = resolve_user_addons(None, state, true).await {
        let dtos: Vec<StremioUserAddonDto> = resolved.into_iter().map(|r| r.dto).collect();
        emit_stremio_addons(Some(app), &dtos);
    }
    let app_bg = app.clone();
    let state_bg = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        refresh_stremio_context_for_active_media(Some(&app_bg), &state_bg).await;
    });
}

#[tauri::command]
pub async fn login_stremio(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    email: String,
    password: String,
) -> Result<StremioAuthStateDto, String> {
    let session = state
        .stremio_api
        .login(&email, &password)
        .await
        .map_err(|e| e.to_string())?;
    let (dto, save_path, save_bytes) = {
        let mut store = state.profile_store.lock().await;
        store.set_stremio_session(session.clone());
        let dto = session_to_auth_dto(
            Some(&session),
            store.custom_stremio_addons(),
            Some("Connected to Stremio".to_string()),
        );
        let (path, bytes) = store.prepare_save_bytes().map_err(|e| e.to_string())?;
        (dto, path, bytes)
    };
    media_intel::write_snapshot_bytes_async(save_path, save_bytes)
        .await
        .map_err(|e| e.to_string())?;
    finish_stremio_sign_in(&app, &state, &dto).await;
    Ok(dto)
}

#[tauri::command]
pub async fn connect_stremio_auth_key(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    auth_key: String,
) -> Result<StremioAuthStateDto, String> {
    let session = state
        .stremio_api
        .validate_auth_key(&auth_key)
        .await
        .map_err(|e| e.to_string())?;
    let (dto, save_path, save_bytes) = {
        let mut store = state.profile_store.lock().await;
        store.set_stremio_session(session.clone());
        let dto = session_to_auth_dto(
            Some(&session),
            store.custom_stremio_addons(),
            Some("Connected to Stremio".to_string()),
        );
        let (path, bytes) = store.prepare_save_bytes().map_err(|e| e.to_string())?;
        (dto, path, bytes)
    };
    media_intel::write_snapshot_bytes_async(save_path, save_bytes)
        .await
        .map_err(|e| e.to_string())?;
    finish_stremio_sign_in(&app, &state, &dto).await;
    Ok(dto)
}

#[tauri::command]
pub async fn set_stremio_sync_enabled(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    enabled: bool,
) -> Result<StremioAuthStateDto, String> {
    let (dto, save_path, save_bytes) = {
        let mut store = state.profile_store.lock().await;
        let Some(mut session) = store.stremio_session().cloned() else {
            return Err("Not connected to a Stremio account".to_string());
        };
        session.sync_progress_enabled = enabled;
        store.set_stremio_session(session.clone());
        let dto = session_to_auth_dto(Some(&session), store.custom_stremio_addons(), None);
        let (path, bytes) = store.prepare_save_bytes().map_err(|e| e.to_string())?;
        (dto, path, bytes)
    };
    media_intel::write_snapshot_bytes_async(save_path, save_bytes)
        .await
        .map_err(|e| e.to_string())?;
    emit_stremio_auth(Some(&app), &dto);
    Ok(dto)
}

#[tauri::command]
pub async fn disconnect_stremio(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<StremioAuthStateDto, String> {
    let (dto, save_path, save_bytes) = {
        let mut store = state.profile_store.lock().await;
        store.clear_stremio_session();
        let dto = session_to_auth_dto(
            None,
            store.custom_stremio_addons(),
            Some("Disconnected from Stremio".to_string()),
        );
        let (path, bytes) = store.prepare_save_bytes().map_err(|e| e.to_string())?;
        (dto, path, bytes)
    };
    state.bump_stremio_enrich_seq();
    media_intel::write_snapshot_bytes_async(save_path, save_bytes)
        .await
        .map_err(|e| e.to_string())?;

    if let Ok(mut guard) = state.stremio_account_addons.write() {
        guard.clear();
    }
    if let Ok(mut loaded) = state.stremio_addons_disk_loaded.lock() {
        *loaded = None;
    }
    if let Ok(mut cache) = state.episode_streams_cache.lock() {
        cache.clear();
    }
    if let Ok(mut prefetched) = state.next_episode_prefetched_key.lock() {
        *prefetched = None;
    }
    let _ = tokio::fs::remove_file(stremio_addons_cache_path(&state.app_data_dir)).await;
    if let Ok(mut ov) = state.overlay.write() {
        ov.stremio_context = None;
        ov.active_player = None;
        ov.active_binge_group = None;
        ov.pending_addon_playback = None;
        ov.stremio_player_fallback = None;
        ov.last_episode_streams = None;
        ov.failed_stream_keys.clear();
        ov.failed_stream_target = None;
    }

    emit_stremio_auth(Some(&app), &dto);
    emit_stremio_addons(Some(&app), &[]);
    emit_stremio_context(Some(&app), None);
    emit_stremio_player_fallback(Some(&app), None);
    Ok(dto)
}

fn update_context_addon_availability(
    app: &AppHandle,
    state: &Arc<AppState>,
    addons: &[StremioUserAddonDto],
) {
    let has_stream_addon = addons
        .iter()
        .any(|a| a.enabled && a.supports_series_streams);
    let updated_ctx = state.overlay.write().ok().and_then(|mut ov| {
        let ctx = ov.stremio_context.as_mut()?;
        ctx.addon_streams_available = has_stream_addon;
        Some(ctx.clone())
    });
    if let Some(ctx) = updated_ctx {
        emit_stremio_context(Some(app), Some(&ctx));
    }
}

#[tauri::command]
pub async fn list_stremio_addons(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    refresh: Option<bool>,
) -> Result<Vec<StremioUserAddonDto>, String> {
    let do_refresh = refresh.unwrap_or(false);
    if do_refresh {
        if let Ok(mut cache) = state.episode_streams_cache.lock() {
            cache.clear();
        }
    }
    let resolved = resolve_user_addons(None, &state, do_refresh).await?;
    let dtos: Vec<StremioUserAddonDto> = resolved.into_iter().map(|r| r.dto).collect();
    emit_stremio_addons(Some(&app), &dtos);
    update_context_addon_availability(&app, &state, &dtos);
    Ok(dtos)
}

#[tauri::command]
pub async fn set_stremio_addon_enabled(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    addon_id: String,
    enabled: bool,
) -> Result<Vec<StremioUserAddonDto>, String> {
    let (save_path, save_bytes) = {
        let mut store = state.profile_store.lock().await;
        store.set_stremio_addon_enabled(&addon_id, enabled);
        store.prepare_save_bytes().map_err(|e| e.to_string())?
    };
    media_intel::write_snapshot_bytes_async(save_path, save_bytes)
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(mut cache) = state.episode_streams_cache.lock() {
        cache.clear();
    }

    let resolved = resolve_user_addons(None, &state, false).await?;
    let dtos: Vec<StremioUserAddonDto> = resolved.into_iter().map(|r| r.dto).collect();
    emit_stremio_addons(Some(&app), &dtos);
    update_context_addon_availability(&app, &state, &dtos);
    Ok(dtos)
}

#[tauri::command]
pub async fn add_stremio_addon(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    manifest_url: String,
) -> Result<StremioAuthStateDto, String> {
    let descriptor = state
        .stremio_api
        .fetch_addon_descriptor(&manifest_url)
        .await
        .map_err(|e| format!("Failed to load addon manifest: {e}"))?;
    let addon_label = descriptor.display_name();
    let canonical_id = descriptor.canonical_id();
    if let Ok(mut cache) = state.stremio_custom_addons.write() {
        cache.insert(canonical_id, descriptor.clone());
    }

    let (dto, save_path, save_bytes) = {
        let mut store = state.profile_store.lock().await;
        store
            .add_custom_stremio_addon(&descriptor.transport_url)
            .map_err(|e| e.to_string())?;
        let dto = session_to_auth_dto(
            store.stremio_session(),
            store.custom_stremio_addons(),
            Some(format!("Added Stremio addon: {addon_label}")),
        );
        let (path, bytes) = store.prepare_save_bytes().map_err(|e| e.to_string())?;
        (dto, path, bytes)
    };
    media_intel::write_snapshot_bytes_async(save_path, save_bytes)
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(mut cache) = state.episode_streams_cache.lock() {
        cache.clear();
    }

    emit_stremio_auth(Some(&app), &dto);
    if let Ok(resolved) = resolve_user_addons(None, &state, false).await {
        let dtos: Vec<StremioUserAddonDto> = resolved.into_iter().map(|r| r.dto).collect();
        emit_stremio_addons(Some(&app), &dtos);
        update_context_addon_availability(&app, &state, &dtos);
    }
    Ok(dto)
}

#[tauri::command]
pub async fn remove_stremio_addon(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    manifest_url: String,
) -> Result<StremioAuthStateDto, String> {
    let norm_id = normalize_stremio_addon_id(&manifest_url);
    if let Ok(mut cache) = state.stremio_custom_addons.write() {
        cache.remove(&norm_id);
    }
    let (dto, save_path, save_bytes) = {
        let mut store = state.profile_store.lock().await;
        store.remove_custom_stremio_addon(&manifest_url);
        let dto = session_to_auth_dto(
            store.stremio_session(),
            store.custom_stremio_addons(),
            Some("Removed Stremio addon".to_string()),
        );
        let (path, bytes) = store.prepare_save_bytes().map_err(|e| e.to_string())?;
        (dto, path, bytes)
    };
    media_intel::write_snapshot_bytes_async(save_path, save_bytes)
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(mut cache) = state.episode_streams_cache.lock() {
        cache.clear();
    }

    emit_stremio_auth(Some(&app), &dto);
    if let Ok(resolved) = resolve_user_addons(None, &state, false).await {
        let dtos: Vec<StremioUserAddonDto> = resolved.into_iter().map(|r| r.dto).collect();
        emit_stremio_addons(Some(&app), &dtos);
        update_context_addon_availability(&app, &state, &dtos);
    }
    Ok(dto)
}

#[tauri::command]
pub async fn get_stremio_series_context(
    state: State<'_, Arc<AppState>>,
) -> Result<Option<StremioSeriesContextDto>, String> {
    let signed_in = {
        let store = state.profile_store.lock().await;
        store.stremio_session().is_some()
    };
    if !signed_in {
        return Ok(None);
    }
    Ok(state
        .overlay
        .read()
        .ok()
        .and_then(|ov| ov.stremio_context.clone()))
}

#[tauri::command]
pub async fn get_stremio_player_fallback(
    state: State<'_, Arc<AppState>>,
) -> Result<Option<StremioPlayerFallbackDto>, String> {
    let signed_in = {
        let store = state.profile_store.lock().await;
        store.stremio_session().is_some()
    };
    if !signed_in {
        return Ok(None);
    }
    Ok(state
        .overlay
        .read()
        .ok()
        .and_then(|ov| ov.stremio_player_fallback.clone()))
}

#[tauri::command]
pub async fn dismiss_stremio_player_fallback(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    if let Ok(mut ov) = state.overlay.write() {
        ov.stremio_player_fallback = None;
    }
    emit_stremio_player_fallback(Some(&app), None);
    Ok(())
}

#[tauri::command]
pub async fn clear_stremio_active_player(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<Option<StremioSeriesContextDto>, String> {
    let updated_ctx = state
        .overlay
        .write()
        .map_err(|_| "overlay state lock poisoned".to_string())
        .map(|mut ov| {
            ov.active_player = None;
            ov.active_binge_group = None;
            if let Some(ref mut ctx) = ov.stremio_context {
                ctx.active_player = None;
                ctx.active_binge_group = None;
            }
            ov.stremio_context.clone()
        })?;
    emit_stremio_context(Some(&app), updated_ctx.as_ref());
    Ok(updated_ctx)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn play_stremio_local_episode(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    info_hash: String,
    file_index: u32,
    title: String,
    imdb_id: String,
    season: u32,
    episode: u32,
) -> Result<PlaybackState, String> {
    play_stremio_local_episode_internal(
        Some(&app),
        &state,
        info_hash,
        file_index,
        title,
        imdb_id,
        season,
        episode,
    )
    .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn fetch_stremio_episode_streams(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    imdb_id: String,
    season: u32,
    episode: u32,
    addon_ids: Option<Vec<String>>,
    force_refresh: Option<bool>,
    media_type: Option<String>,
) -> Result<StremioEpisodeStreamsResponseDto, String> {
    fetch_episode_streams_with_media_type(
        Some(&app),
        &state,
        &imdb_id,
        season,
        episode,
        addon_ids.as_deref(),
        force_refresh.unwrap_or(false),
        media_type.as_deref(),
    )
    .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn play_stremio_addon_stream(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    stream: StremioAddonStreamDto,
    imdb_id: String,
    season: u32,
    episode: u32,
    title: String,
    media_type: Option<String>,
) -> Result<PlaybackState, String> {
    play_stremio_addon_stream_with_media_type(
        Some(&app),
        &state,
        stream,
        imdb_id,
        season,
        episode,
        title,
        media_type.as_deref(),
    )
    .await
}

#[tauri::command]
pub async fn play_next_stremio_episode(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<NextStremioEpisodeResultDto, String> {
    play_next_stremio_episode_internal(Some(&app), &state).await
}

pub(crate) fn stremio_local_socket_addr(raw_url: &str) -> String {
    url::Url::parse(raw_url.trim())
        .ok()
        .and_then(|parsed| {
            let host = parsed.host_str()?.to_string();
            let port = parsed
                .port_or_known_default()
                .unwrap_or(STREMIO_STREAM_PORT);
            Some(format!("{host}:{port}"))
        })
        .unwrap_or_else(|| format!("127.0.0.1:{STREMIO_STREAM_PORT}"))
}

pub(crate) async fn is_tcp_endpoint_reachable(addr: &str) -> bool {
    matches!(
        tokio::time::timeout(
            std::time::Duration::from_millis(400),
            tokio::net::TcpStream::connect(addr),
        )
        .await,
        Ok(Ok(_))
    )
}

/// Ensures a Stremio local streaming server is reachable, launching Stremio if needed and polling until ready.
pub(crate) async fn ensure_stremio_local_server_running<F>(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    socket_addr: &str,
    launcher: F,
    timeout: std::time::Duration,
    poll_interval: std::time::Duration,
) -> Result<(), String>
where
    F: FnOnce() -> Result<String, String>,
{
    if is_tcp_endpoint_reachable(socket_addr).await {
        return Ok(());
    }

    let start_seq = state.media_open_seq.load(Ordering::SeqCst);
    let starting_label = "Starting Stremio…".to_string();
    if let Ok(mut ov) = state.overlay.write() {
        ov.loading_media_label = Some(starting_label.clone());
        ov.last_error = None;
    }
    emit_state_and_rpc(app, state).await;

    if let Err(launch_err) = launcher() {
        tracing::warn!(error = %launch_err, addr = %socket_addr, "failed to launch Stremio Desktop");
        let msg = "Stremio's local streaming server isn't running and FloatPlay couldn't start Stremio automatically. Open Stremio Desktop first, then try Play Again.".to_string();
        if state.media_open_seq.load(Ordering::SeqCst) == start_seq {
            if let Ok(mut ov) = state.overlay.write() {
                if ov.loading_media_label.as_deref() == Some(starting_label.as_str()) {
                    ov.loading_media_label = None;
                }
                ov.last_error = Some(msg.clone());
            }
            emit_state_and_rpc(app, state).await;
        }
        return Err(msg);
    }

    let deadline = tokio::time::Instant::now() + timeout;
    let safe_poll = poll_interval.max(std::time::Duration::from_millis(10));
    loop {
        if state.media_open_seq.load(Ordering::SeqCst) != start_seq {
            return Err("Playback request was superseded by another video.".to_string());
        }
        if is_tcp_endpoint_reachable(socket_addr).await {
            if poll_interval >= std::time::Duration::from_millis(100) {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            if state.media_open_seq.load(Ordering::SeqCst) != start_seq {
                return Err("Playback request was superseded by another video.".to_string());
            }
            if let Ok(mut ov) = state.overlay.write() {
                if ov.loading_media_label.as_deref() == Some(starting_label.as_str()) {
                    ov.loading_media_label = None;
                }
            }
            return Ok(());
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        tokio::time::sleep(safe_poll.min(deadline - now)).await;
    }

    let msg = "Started Stremio, but its local streaming server didn't become ready in time. Wait a moment for Stremio to finish loading, then try Play Again.".to_string();
    if state.media_open_seq.load(Ordering::SeqCst) == start_seq {
        if let Ok(mut ov) = state.overlay.write() {
            if ov.loading_media_label.as_deref() == Some(starting_label.as_str()) {
                ov.loading_media_label = None;
            }
            ov.last_error = Some(msg.clone());
        }
        emit_state_and_rpc(app, state).await;
    }
    Err(msg)
}

async fn remove_resume_and_persist(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    trimmed_key: &str,
    prune_ephemeral: bool,
) -> Result<(bool, Vec<ResumeEntry>), String> {
    if let Ok(mut guard) = state.active_resume.lock() {
        if let Some(ref mut active) = *guard {
            if active.last_saved_key.as_deref() == Some(trimmed_key) {
                active.last_saved_key = None;
            }
        }
    }

    let (changed, recent) = {
        let mut store = state.profile_store.lock().await;
        let removed = store.remove_resume(trimmed_key);
        let pruned = prune_ephemeral && store.prune_ephemeral_resumes();
        let changed = removed || pruned;
        let recent: Vec<ResumeEntry> = store
            .recent_resumes(DEFAULT_RECENT_RESUMES_LIMIT)
            .into_iter()
            .cloned()
            .collect();
        (changed, recent)
    };
    if changed {
        state
            .persist_profile_store_async()
            .await
            .map_err(|e| e.to_string())?;
        emit_resumes_changed(app, &recent);
    }
    Ok((changed, recent))
}

/// Lists up to `limit` (default [`DEFAULT_RECENT_RESUMES_LIMIT`], max [`MAX_RESUME_ENTRIES`]) newest-first resume entries.
pub async fn get_recent_resumes_internal(
    state: &Arc<AppState>,
    limit: Option<usize>,
) -> Vec<ResumeEntry> {
    let cap = limit
        .unwrap_or(DEFAULT_RECENT_RESUMES_LIMIT)
        .clamp(1, MAX_RESUME_ENTRIES);
    let store = state.profile_store.lock().await;
    store.recent_resumes(cap).into_iter().cloned().collect()
}

/// Reopens a saved [`ResumeEntry`] by `media_key` (or restarts from `0.0` if `restart` / `completed` / >= 95%).
pub async fn resume_media_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    media_key: &str,
    restart: Option<bool>,
) -> Result<PlaybackState, String> {
    state.explicit_media_open.store(true, Ordering::SeqCst);
    let trimmed_key = media_key.trim();
    if trimmed_key.is_empty() {
        return Err("mediaKey must not be empty".to_string());
    }
    let entry = {
        let store = state.profile_store.lock().await;
        store
            .get_resume(trimmed_key)
            .cloned()
            .ok_or_else(|| format!("resume entry `{trimmed_key}` not found"))?
    };

    if entry.url.trim().is_empty() || is_ephemeral_stream_url(&entry.url) {
        let _ = remove_resume_and_persist(app, state, trimmed_key, true).await?;
        let msg = "This saved entry used an expired or video-only temporary stream link. Please reopen the video from its original page.".to_string();
        if let Ok(mut ov) = state.overlay.write() {
            ov.last_error = Some(msg.clone());
        }
        emit_state_and_rpc(app, state).await;
        return Err(msg);
    }

    if parse_stremio_local_url(&entry.url).0 {
        let socket_addr = stremio_local_socket_addr(&entry.url);
        if !is_tcp_endpoint_reachable(&socket_addr).await {
            if app.is_some() {
                ensure_stremio_local_server_running(
                    app,
                    state,
                    &socket_addr,
                    crate::stremio_desktop::launch_stremio_desktop,
                    std::time::Duration::from_secs(15),
                    std::time::Duration::from_millis(300),
                )
                .await?;
            } else {
                let msg = "Stremio's local streaming server isn't running. Open Stremio Desktop first, then try Play Again.".to_string();
                if let Ok(mut ov) = state.overlay.write() {
                    ov.last_error = Some(msg.clone());
                }
                emit_state_and_rpc(app, state).await;
                return Err(msg);
            }
        }
    }

    let near_end = entry.duration_sec > 0.0 && (entry.time_pos_sec / entry.duration_sec) >= 0.95;
    let start_time_sec = if restart.unwrap_or(false) || entry.completed || near_end {
        Some(0.0)
    } else if entry.time_pos_sec > 0.0 {
        Some(entry.time_pos_sec)
    } else {
        None
    };

    let playback_backend = match entry.playback_backend.as_deref() {
        Some("webview") => PlaybackBackend::Webview,
        _ => PlaybackBackend::Mpv,
    };
    let resolve_with_ytdlp = playback_backend != PlaybackBackend::Webview
        && (entry.resolve_with_ytdlp || extract_youtube_video_id(&entry.url).is_some());

    let payload = OpenMediaPayload {
        url: entry.url.clone(),
        title: entry.title.clone(),
        imdb_id: entry.imdb_id.clone(),
        season: entry.season,
        episode: entry.episode,
        start_time_sec,
        is_live: false,
        source_origin: entry.source_origin.clone(),
        playback_backend,
        ..Default::default()
    };

    open_media_unified_with_options(
        app,
        state,
        payload,
        resolve_with_ytdlp,
        true,
        None,
        Vec::new(),
        Some(entry.url),
        false,
        true,
    )
    .await
}

/// Removes a single [`ResumeEntry`] from `ProfileStore`, saves atomically, and emits `floatplay://resumes-changed`.
pub async fn remove_resume_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    media_key: &str,
) -> Result<Vec<ResumeEntry>, String> {
    let (_, recent) = remove_resume_and_persist(app, state, media_key.trim(), false).await?;
    Ok(recent)
}

/// Clears all saved resume entries from `ProfileStore`, saves atomically, and emits `floatplay://resumes-changed`.
pub async fn clear_resumes_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
) -> Result<(), String> {
    if let Ok(mut guard) = state.active_resume.lock() {
        if let Some(ref mut active) = *guard {
            active.last_saved_key = None;
        }
    }

    {
        let mut store = state.profile_store.lock().await;
        store.clear_resumes();
    }
    state
        .persist_profile_store_async()
        .await
        .map_err(|e| e.to_string())?;
    emit_resumes_changed(app, &[]);
    Ok(())
}

/// Toggles startup auto-restore (`auto_restore_last_media`), persists atomically, and emits `floatplay://prefs-changed`.
pub async fn set_auto_restore_last_media_internal(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    enabled: bool,
) -> Result<UserPreferencesDto, String> {
    if let Ok(mut ov) = state.overlay.write() {
        ov.auto_restore_last_media = enabled;
    }
    {
        let mut store = state.profile_store.lock().await;
        store.preferences_mut().auto_restore_last_media = enabled;
    }
    state
        .persist_profile_store_async()
        .await
        .map_err(|e| e.to_string())?;
    emit_prefs_changed(app, state);
    Ok(state.user_preferences_dto())
}

#[tauri::command]
pub async fn get_recent_resumes(
    state: State<'_, Arc<AppState>>,
    limit: Option<usize>,
) -> Result<Vec<ResumeEntry>, String> {
    Ok(get_recent_resumes_internal(&state, limit).await)
}

#[tauri::command]
pub async fn resume_media(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    media_key: String,
    restart: Option<bool>,
) -> Result<PlaybackState, String> {
    resume_media_internal(Some(&app), &state, &media_key, restart).await
}

#[tauri::command]
pub async fn remove_resume(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    media_key: String,
) -> Result<Vec<ResumeEntry>, String> {
    remove_resume_internal(Some(&app), &state, &media_key).await
}

#[tauri::command]
pub async fn clear_resumes(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    clear_resumes_internal(Some(&app), &state).await
}

#[tauri::command]
pub async fn set_auto_restore_last_media(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    enabled: bool,
) -> Result<UserPreferencesDto, String> {
    set_auto_restore_last_media_internal(Some(&app), &state, enabled).await
}

// ---------------------------------------------------------------------------
// Feature 3: Scrubber Hover Thumbnails Metadata
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_thumbnail_metadata(
    state: State<'_, Arc<AppState>>,
) -> Result<local_rpc::ThumbnailMetadata, String> {
    Ok(state
        .overlay
        .read()
        .map(|ov| ov.thumbnail_metadata.clone())
        .unwrap_or_else(|_| local_rpc::ThumbnailMetadata::none(0)))
}

// ---------------------------------------------------------------------------
// Feature 2: Up-Next Queue, Smart Context Profiles & Sleep Timer
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_queue(
    state: State<'_, Arc<AppState>>,
) -> Result<crate::queue::QueueStateDto, String> {
    Ok(crate::queue::get_queue_state(&state).await)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn add_to_queue(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    payload: OpenMediaPayload,
    resolve_with_ytdlp: Option<bool>,
    play_next: Option<bool>,
    duration_sec: Option<f64>,
    thumbnail_url: Option<String>,
) -> Result<crate::queue::QueueStateDto, String> {
    crate::queue::enqueue_item(
        Some(&app),
        &state,
        payload,
        resolve_with_ytdlp,
        play_next.unwrap_or(false),
        duration_sec,
        thumbnail_url,
        true,
    )
    .await
}

#[tauri::command]
pub async fn remove_from_queue(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<crate::queue::QueueStateDto, String> {
    crate::queue::remove_item(Some(&app), &state, &id).await
}

#[tauri::command]
pub async fn reorder_queue_item(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    id: String,
    to_index: usize,
) -> Result<crate::queue::QueueStateDto, String> {
    crate::queue::reorder_item(Some(&app), &state, &id, to_index).await
}

#[tauri::command]
pub async fn play_queue_item(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<PlaybackState, String> {
    crate::queue::play_item(Some(&app), &state, &id).await
}

#[tauri::command]
pub async fn play_next_in_queue(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<Option<PlaybackState>, String> {
    crate::queue::play_next(Some(&app), &state).await
}

#[tauri::command]
pub async fn clear_queue(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    played_only: Option<bool>,
) -> Result<crate::queue::QueueStateDto, String> {
    crate::queue::clear(Some(&app), &state, played_only.unwrap_or(false)).await
}

#[tauri::command]
pub async fn set_queue_auto_advance(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    enabled: bool,
) -> Result<crate::queue::QueueStateDto, String> {
    crate::queue::set_auto_advance(Some(&app), &state, enabled).await
}

#[tauri::command]
pub async fn list_context_profiles(
    state: State<'_, Arc<AppState>>,
) -> Result<crate::context_profiles::ContextProfilesStateDto, String> {
    Ok(crate::context_profiles::list_profiles_state(&state).await)
}

#[tauri::command]
pub async fn save_context_profile(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    input: crate::context_profiles::SaveContextProfileInput,
) -> Result<crate::context_profiles::ContextProfilesStateDto, String> {
    crate::context_profiles::save_profile(Some(&app), &state, input).await
}

#[tauri::command]
pub async fn delete_context_profile(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<crate::context_profiles::ContextProfilesStateDto, String> {
    crate::context_profiles::delete_profile(Some(&app), &state, &id).await
}

#[tauri::command]
pub async fn apply_context_profile(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    id: Option<String>,
) -> Result<crate::context_profiles::ContextProfilesStateDto, String> {
    crate::context_profiles::apply_profile(Some(&app), &state, id.as_deref()).await
}

#[tauri::command]
pub async fn get_sleep_timer_state(
    state: State<'_, Arc<AppState>>,
) -> Result<crate::sleep_timer::SleepTimerStateDto, String> {
    Ok(state.sleep_timer.state_dto())
}

#[tauri::command]
pub async fn start_sleep_timer(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    mode: crate::sleep_timer::SleepTimerMode,
    duration_sec: Option<u64>,
    action: Option<crate::sleep_timer::SleepTimerAction>,
) -> Result<crate::sleep_timer::SleepTimerStateDto, String> {
    state
        .sleep_timer
        .start(Some(&app), &state, mode, duration_sec, action)
        .await
}

#[tauri::command]
pub async fn extend_sleep_timer(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    extra_sec: u64,
) -> Result<crate::sleep_timer::SleepTimerStateDto, String> {
    state
        .sleep_timer
        .extend(Some(&app), &state, extra_sec)
        .await
}

#[tauri::command]
pub async fn cancel_sleep_timer(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<crate::sleep_timer::SleepTimerStateDto, String> {
    Ok(state.sleep_timer.cancel(Some(&app), &state).await)
}

// ---------------------------------------------------------------------------
// Feature 4: Lightweight Watch-Together Room
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn get_watch_together_state(
    state: State<'_, Arc<AppState>>,
) -> Result<crate::watch_together::WatchTogetherStateDto, String> {
    Ok(state.watch_together.state().await)
}

#[tauri::command]
pub async fn create_watch_together_room(
    state: State<'_, Arc<AppState>>,
    options: crate::watch_together::CreateWatchTogetherRoomOptions,
) -> Result<crate::watch_together::WatchTogetherStateDto, String> {
    state.watch_together.create_room(options).await
}

#[tauri::command]
pub async fn join_watch_together_room(
    state: State<'_, Arc<AppState>>,
    options: crate::watch_together::JoinWatchTogetherRoomOptions,
) -> Result<crate::watch_together::WatchTogetherStateDto, String> {
    state.watch_together.join_room(options).await
}

#[tauri::command]
pub async fn leave_watch_together_room(
    state: State<'_, Arc<AppState>>,
) -> Result<crate::watch_together::WatchTogetherStateDto, String> {
    Ok(state.watch_together.leave_room().await)
}

#[tauri::command]
pub async fn set_watch_together_control_mode(
    state: State<'_, Arc<AppState>>,
    control_mode: local_rpc::watch_together::RoomControlMode,
) -> Result<crate::watch_together::WatchTogetherStateDto, String> {
    state.watch_together.set_control_mode(control_mode).await
}

#[tauri::command]
pub async fn update_watch_together_settings(
    state: State<'_, Arc<AppState>>,
    display_name: Option<String>,
    custom_relay_url: Option<String>,
) -> Result<crate::watch_together::WatchTogetherStateDto, String> {
    state
        .watch_together
        .update_settings(display_name, custom_relay_url)
        .await
}

#[tauri::command]
pub async fn force_watch_together_resync(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    state.watch_together.force_resync().await
}
