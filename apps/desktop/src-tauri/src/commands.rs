use std::collections::HashMap;
use std::sync::Arc;

use local_rpc::{AuthDecisionRequest, RpcEvent};
use media_intel::profiles::{HOLD_BOOST_MAX, HOLD_BOOST_MIN};
use media_intel::{
    compute_media_key, generate_id, normalize_lang_code, parse_release_info, rank_subtitles,
    Bookmark, OpenSubtitlesSearchQuery, StremioSubtitleQuery, TraktDevicePollOutcome,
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
    apply_always_on_top, apply_buffer_preset, apply_hold_boost_multiplier, apply_opacity,
    apply_skip_preferences, apply_window_mode, emit_bookmarks_changed, emit_prefs_changed,
    emit_state_and_rpc, emit_stremio_context, open_media_unified, spawn_stremio_progress_sync,
    sync_inspector_window,
};
use crate::state::{
    candidate_to_game_info, AppState, OpenSubtitlesCandidateDto, SkipPreferences,
    StremioAddonStreamDto, StremioAuthStateDto, StremioSeriesContextDto, TraktAuthStateDto,
    TraktDeviceCodeInfoDto, UserPreferencesDto,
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
    if is_webview_backend(&state) {
        close_web_player_window(Some(&app), &state);
        if let Ok(mut host) = state.overlay_host.lock() {
            let _ = host.set_visible(true);
        }
    } else {
        let snap = state.engine.state().await;
        if snap.media.is_some() && !snap.is_live && snap.time_pos_sec > 5.0 {
            spawn_stremio_progress_sync(&state, snap.time_pos_sec, snap.duration_sec).await;
        }
    }
    state
        .engine
        .close_media()
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(mut ov) = state.overlay.write() {
        ov.ab_loop = AbLoopState::default();
        ov.active_youtube_id = None;
        ov.last_error = None;
        ov.loading_media_label = None;
        ov.canonical_media_url = None;
        ov.active_media_is_live = false;
        ov.stremio_context = None;
        ov.active_binge_group = None;
    }
    if let Ok(mut tracker) = state.segment_tracker.lock() {
        tracker.reset(Vec::new());
    }
    emit_stremio_context(Some(&app), None);
    emit_state_and_rpc(Some(&app), &state).await;
    Ok(())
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
    state
        .engine
        .set_paused(paused)
        .await
        .map_err(|e| e.to_string())?;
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
    let next = state
        .engine
        .toggle_pause()
        .await
        .map_err(|e| e.to_string())?;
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
    state
        .engine
        .seek(time_sec, relative)
        .await
        .map_err(|e| e.to_string())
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
    let web_vol = modifiers.audio.as_ref().and_then(|a| a.volume);
    let web_speed = modifiers.speed;
    let updated = state
        .engine
        .apply_modifiers(modifiers)
        .await
        .map_err(|e| e.to_string())?;

    if is_webview_backend(&state) {
        if let Some(vol) = web_vol {
            dispatch_web_player_command(&app, WebPlayerCommand::SetVolume(vol));
        }
        if let Some(spd) = web_speed {
            dispatch_web_player_command(&app, WebPlayerCommand::SetSpeed(spd));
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

    if let Ok(mut ov) = state.overlay.write() {
        ov.modifiers = updated.clone();
    }

    emit_state_and_rpc(Some(&app), &state).await;
    state.mark_preferences_dirty();
    emit_prefs_changed(Some(&app), &state);
    Ok(updated)
}

#[tauri::command]
pub async fn reset_modifiers(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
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
    if let Ok(mut ov) = state.overlay.write() {
        ov.modifiers = updated.clone();
    }

    emit_state_and_rpc(Some(&app), &state).await;
    state.mark_preferences_dirty();
    emit_prefs_changed(Some(&app), &state);
    Ok(updated)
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
        skipper.set_hold_boost(active)
    };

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
    state
        .engine
        .select_track(track_type, track_id)
        .await
        .map_err(|e| e.to_string())?;
    emit_state_and_rpc(Some(&app), &state).await;
    Ok(())
}

#[tauri::command]
pub async fn add_subtitle(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    subtitle: SubtitleInput,
) -> Result<(), String> {
    state
        .engine
        .add_subtitle(subtitle)
        .await
        .map_err(|e| e.to_string())?;
    emit_state_and_rpc(Some(&app), &state).await;
    Ok(())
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
    let snap = state.engine.state().await;
    let media_key = match snap.media {
        Some(ref m) => compute_media_key(m.imdb_id.as_deref(), m.season, m.episode, &m.url),
        None => "local".to_string(),
    };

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
    let target_end = {
        let tracker = state
            .segment_tracker
            .lock()
            .map_err(|_| "segment tracker lock poisoned".to_string())?;
        tracker
            .segments()
            .iter()
            .find(|s| s.id == segment_id)
            .map(|s| s.end_sec)
    };
    if let Some(end_sec) = target_end {
        state
            .engine
            .seek(end_sec, false)
            .await
            .map_err(|e| e.to_string())?;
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

#[tauri::command]
pub async fn search_opensubtitles(
    state: State<'_, Arc<AppState>>,
    query: Option<String>,
    lang: Option<String>,
    imdb_id: Option<String>,
) -> Result<Vec<OpenSubtitlesCandidateDto>, String> {
    let snap = state.engine.state().await;
    let media = snap.media.as_ref();

    let norm_lang = normalize_lang_code(lang.as_deref().unwrap_or("en"));
    let query_text = query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| media.and_then(|m| m.title.clone()));

    let mut resolved_imdb = imdb_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| media.and_then(|m| m.imdb_id.clone()));

    let mut season = media.and_then(|m| m.season);
    let mut episode = media.and_then(|m| m.episode);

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

    let mut combined = Vec::new();
    if let Some(ref imdb) = resolved_imdb {
        let stremio_query = StremioSubtitleQuery {
            imdb_id: imdb.clone(),
            season,
            episode,
            video_hash: None,
            video_size: None,
            filename: query_text.clone(),
        };
        if let Ok(list) = state.stremio_subs.fetch_subtitles(&stremio_query).await {
            combined.extend(list);
        }
    }

    let rest_query = OpenSubtitlesSearchQuery {
        moviehash: None,
        moviebytesize: None,
        imdb_id: resolved_imdb,
        season_number: season,
        episode_number: episode,
        query: query_text.clone(),
        languages: vec![norm_lang.clone()],
    };
    if let Ok(list) = state.opensubs_rest.search(&rest_query).await {
        combined.extend(list);
    }

    rank_subtitles(
        &mut combined,
        std::slice::from_ref(&norm_lang),
        query_text.as_deref(),
    );

    let mut out = Vec::new();
    for cand in combined.into_iter().take(25) {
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
        out.push(OpenSubtitlesCandidateDto {
            id: cand.id,
            title: cand.release_name.unwrap_or_else(|| cand.label.clone()),
            lang: cand.lang,
            label: cand.label,
            url,
            downloads: cand.download_count,
            hash_matched: cand.moviehash_match,
        });
    }

    Ok(out)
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
    };

    match attach_res {
        Ok(candidate) => {
            let game_info = candidate_to_game_info(&candidate);
            {
                let mut host = state
                    .overlay_host
                    .lock()
                    .map_err(|_| "overlay host lock poisoned".to_string())?;
                let _ = host.set_window_mode(OverlayWindowMode::GameHook);
            }
            if let Ok(mut ov) = state.overlay.write() {
                ov.attached_game = Some(game_info);
                ov.window_mode = WindowMode::GameHook;
                ov.always_on_top = true;
                ov.last_error = None;
            }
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
    {
        let mut hook = state
            .game_hook
            .lock()
            .map_err(|_| "game hook lock poisoned".to_string())?;
        hook.detach().map_err(|e| e.to_string())?;
    }
    {
        let mut host = state
            .overlay_host
            .lock()
            .map_err(|_| "overlay host lock poisoned".to_string())?;
        let _ = host.set_window_mode(OverlayWindowMode::Overlay);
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
    let _ = app.emit("floatplay://state", &composed);
    state.broadcast_rpc(RpcEvent::State {
        state: composed.clone(),
    });
    Ok(composed)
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
    close_web_player_window(Some(&app), &state);
    if let Ok(mut host) = state.overlay_host.lock() {
        let _ = host.set_visible(true);
    }
    let composed = state.compose_playback_state().await;
    let _ = app.emit("floatplay://state", &composed);
    state.broadcast_rpc(RpcEvent::State {
        state: composed.clone(),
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

fn session_to_auth_dto(
    session: Option<&media_intel::StremioSession>,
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

#[tauri::command]
pub async fn login_stremio(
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
    Ok(dto)
}

#[tauri::command]
pub async fn connect_stremio_auth_key(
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
    Ok(dto)
}

#[tauri::command]
pub async fn set_stremio_sync_enabled(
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
    Ok(dto)
}

#[tauri::command]
pub async fn disconnect_stremio(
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
    media_intel::write_snapshot_bytes_async(save_path, save_bytes)
        .await
        .map_err(|e| e.to_string())?;
    Ok(dto)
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
    let addon_label = if descriptor.manifest.name.trim().is_empty() {
        descriptor.base_url()
    } else {
        descriptor.manifest.name.clone()
    };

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
    if let Ok(mut ov) = state.overlay.write() {
        if let Some(ref mut ctx) = ov.stremio_context {
            ctx.addon_streams_available = true;
            emit_stremio_context(Some(&app), Some(ctx));
        }
    }
    Ok(dto)
}

#[tauri::command]
pub async fn remove_stremio_addon(
    state: State<'_, Arc<AppState>>,
    manifest_url: String,
) -> Result<StremioAuthStateDto, String> {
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
    Ok(dto)
}

#[tauri::command]
pub fn get_stremio_series_context(
    state: State<'_, Arc<AppState>>,
) -> Option<StremioSeriesContextDto> {
    state
        .overlay
        .read()
        .ok()
        .and_then(|ov| ov.stremio_context.clone())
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
    open_media_unified(Some(&app), &state, payload, false, false, None, Vec::new()).await
}

#[tauri::command]
pub async fn fetch_stremio_episode_streams(
    state: State<'_, Arc<AppState>>,
    imdb_id: String,
    season: u32,
    episode: u32,
) -> Result<Vec<StremioAddonStreamDto>, String> {
    let (auth_key, custom_urls) = {
        let store = state.profile_store.lock().await;
        (
            store.stremio_session().map(|s| s.auth_key.clone()),
            store.custom_stremio_addons().to_vec(),
        )
    };
    if auth_key.is_none() && custom_urls.is_empty() {
        return Err(
            "Sign in to your Stremio account in Sync or add an addon manifest URL (e.g. Torrentio) to fetch streams."
                .to_string(),
        );
    }

    let mut addons = Vec::new();
    let mut seen_bases = std::collections::HashSet::new();
    let mut collection_errors = Vec::new();

    if let Some(key) = auth_key {
        match state.stremio_api.get_addon_collection(&key).await {
            Ok(list) => {
                for addon in list {
                    let base = addon.base_url().to_ascii_lowercase();
                    if seen_bases.insert(base) {
                        addons.push(addon);
                    }
                }
            }
            Err(err) => collection_errors.push(format!("Stremio account addons: {err}")),
        }
    }

    if !custom_urls.is_empty() {
        let mut handles = Vec::with_capacity(custom_urls.len());
        for url in custom_urls {
            let api = state.stremio_api.clone();
            handles.push(tokio::spawn(async move {
                (url.clone(), api.fetch_addon_descriptor(&url).await)
            }));
        }
        for handle in handles {
            if let Ok((url, res)) = handle.await {
                match res {
                    Ok(addon) => {
                        let base = addon.base_url().to_ascii_lowercase();
                        if seen_bases.insert(base) {
                            addons.push(addon);
                        }
                    }
                    Err(err) => collection_errors.push(format!("Custom addon ({url}): {err}")),
                }
            }
        }
    }

    if addons.is_empty() {
        if !collection_errors.is_empty() {
            return Err(collection_errors.join("; "));
        }
        return Ok(Vec::new());
    }

    let report = state
        .stremio_api
        .fetch_episode_streams_with_report(&addons, &imdb_id, season, episode)
        .await;
    if report.streams.is_empty() && (!report.errors.is_empty() || !collection_errors.is_empty()) {
        let mut all_errors = collection_errors;
        all_errors.extend(report.errors);
        return Err(all_errors.join("; "));
    }
    Ok(report.streams)
}

#[tauri::command]
pub async fn play_stremio_addon_stream(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    stream: StremioAddonStreamDto,
    imdb_id: String,
    season: u32,
    episode: u32,
    title: String,
) -> Result<PlaybackState, String> {
    let headers = stream.proxy_headers.clone();
    let binge_group = stream.binge_group.clone();
    let url = if let Some(direct_url) = stream.url.filter(|u| !u.trim().is_empty()) {
        direct_url
    } else if let Some(hash) = stream.info_hash.filter(|h| !h.trim().is_empty()) {
        state
            .stremio_local
            .ensure_torrent_stream_with_options(
                &hash,
                stream.file_idx,
                &stream.sources,
                Some(season),
                Some(episode),
            )
            .await
            .map_err(|e| e.to_string())?
    } else {
        return Err("Selected stream has neither a URL nor an infoHash".to_string());
    };

    if let Ok(mut ov) = state.overlay.write() {
        ov.active_binge_group = binge_group;
    }

    let payload = OpenMediaPayload {
        url,
        title: Some(title),
        headers,
        imdb_id: Some(imdb_id),
        season: Some(season),
        episode: Some(episode),
        source_origin: Some("stremio-addon".to_string()),
        ..Default::default()
    };
    open_media_unified(Some(&app), &state, payload, false, false, None, Vec::new()).await
}
