//! Smart Context Profile CRUD, resolution, and non-leaking modifier application.
//!
//! Global defaults live in `OverlayRuntimeState::base_global_modifiers`. When a
//! `ContextProfile` (`Imdb` > `Domain` > `Preset`) matches the active media, its
//! partial modifier patch is layered on top of `base_global_modifiers` without
//! overwriting global `UserPreferences`. Closing media or switching to unprofiled
//! media cleanly reverts back to `base_global_modifiers`.

use std::sync::Arc;

use media_intel::{
    extract_domain_from_url, generate_id, is_ephemeral_stream_url, normalize_profile_key,
    now_rfc3339, ContextProfile, ContextProfileKeyType,
};
use mpv_bridge::{
    PartialAudioSettings, PartialColorSettings, PartialSilenceSkipConfig,
    PartialSubtitleStyleSettings, PartialVideoModifiers, PlaybackBackend, SkipSegmentCategory,
    VideoModifiers,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use tracing::debug;

use crate::state::AppState;

/// Tauri event name carrying [`ContextProfilesStateDto`] updates.
pub const PROFILES_CHANGED_EVENT: &str = "floatplay://profiles-changed";

/// Frontend-synchronized Context Profiles snapshot emitted on `floatplay://profiles-changed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ContextProfilesStateDto {
    pub profiles: Vec<ContextProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_imdb_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_title: Option<String>,
    pub active_profile_dirty: bool,
}

/// Payload accepted by `save_context_profile`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveContextProfileInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub key_type: ContextProfileKeyType,
    pub key: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modifiers: Option<PartialVideoModifiers>,
    #[serde(default)]
    pub include_crop: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_skip_categories: Option<Vec<SkipSegmentCategory>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_audio_lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_sub_lang: Option<String>,
}

/// Emits `floatplay://profiles-changed` to all Tauri windows when running inside Tauri.
pub fn emit_profiles_changed(app: Option<&AppHandle>, dto: &ContextProfilesStateDto) {
    if let Some(app_handle) = app {
        let _ = app_handle.emit(PROFILES_CHANGED_EVENT, dto);
    }
}

/// Returns `true` for loopback hosts (`127.0.0.1`, `localhost`, `::1`) so local Stremio
/// torrent streams (`http://127.0.0.1:11470/...`) are matched by IMDb/Preset rather than localhost.
#[must_use]
pub fn is_loopback_domain(domain: &str) -> bool {
    let norm = domain
        .trim()
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    norm == "localhost"
        || norm == "127.0.0.1"
        || norm == "::1"
        || norm.starts_with("127.")
        || norm.ends_with(".localhost")
}

/// Extracts a profileable domain from `raw_url`, returning `None` for loopback, `file://`,
/// or ephemeral stream URLs.
#[must_use]
pub fn extract_profileable_domain(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || is_ephemeral_stream_url(trimmed) {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let domain = extract_domain_from_url(trimmed)?;
    (!is_loopback_domain(&domain)).then_some(domain)
}

/// Captures reusable profile modifiers from live [`VideoModifiers`].
///
/// Deliberately omits `audio.volume`, `audio.delay_ms`, `sub_delay_ms`, and transient
/// framing (`zoom`/`pan`/`rotate`/`flip`) so profiles never clobber user volume or
/// Stremio per-item A/V and subtitle delays.
#[must_use]
pub fn capture_profile_modifiers(
    mods: &VideoModifiers,
    include_crop: bool,
) -> PartialVideoModifiers {
    let clean = mods.clamp();
    PartialVideoModifiers {
        speed: Some(clean.speed),
        pitch_correction: Some(clean.pitch_correction),
        silence_skip: Some(PartialSilenceSkipConfig {
            enabled: Some(clean.silence_skip.enabled),
            threshold_db: Some(clean.silence_skip.threshold_db),
            min_silence_sec: Some(clean.silence_skip.min_silence_sec),
            skip_speed: Some(clean.silence_skip.skip_speed),
        }),
        zoom: None,
        pan_x: None,
        pan_y: None,
        crop: if include_crop { clean.crop } else { None },
        aspect_override: clean.aspect_override,
        rotate_deg: None,
        flip_h: None,
        flip_v: None,
        color: Some(PartialColorSettings {
            brightness: Some(clean.color.brightness),
            contrast: Some(clean.color.contrast),
            saturation: Some(clean.color.saturation),
            gamma: Some(clean.color.gamma),
            hue: Some(clean.color.hue),
        }),
        sharpen: Some(clean.sharpen),
        deband: Some(clean.deband),
        shader_preset: Some(clean.shader_preset),
        audio: Some(PartialAudioSettings {
            volume: None,
            night_mode: Some(clean.audio.night_mode),
            eq_bands_db: Some(clean.audio.eq_bands_db),
            delay_ms: None,
        }),
        sub_delay_ms: None,
        subtitle: Some(PartialSubtitleStyleSettings {
            scale: Some(clean.subtitle.scale),
            pos: Some(clean.subtitle.pos),
            bg_opacity: Some(clean.subtitle.bg_opacity),
            outline_size: Some(clean.subtitle.outline_size),
            color: Some(clean.subtitle.color),
            outline_color: Some(clean.subtitle.outline_color),
            secondary_pos: Some(clean.subtitle.secondary_pos),
            auto_scale_pip: Some(clean.subtitle.auto_scale_pip),
        }),
    }
}

/// Strips volume and per-item delay fields from an arbitrary profile modifier patch
/// before persisting or computing dirty comparisons against the active session.
#[must_use]
pub fn sanitize_profile_modifier_patch(patch: &PartialVideoModifiers) -> PartialVideoModifiers {
    let mut clean = patch.clone();
    clean.sub_delay_ms = None;
    if let Some(ref mut audio) = clean.audio {
        audio.volume = None;
        audio.delay_ms = None;
        if audio.night_mode.is_none() && audio.eq_bands_db.is_none() {
            clean.audio = None;
        }
    }
    clean
}

/// Builds the full target [`VideoModifiers`] for a playback session by layering `profile_patch`
/// over `base_global` while preserving the caller's live `volume`, `sub_delay_ms`, and `audio.delay_ms`.
#[must_use]
pub fn compose_modifiers_with_profile(
    base_global: &VideoModifiers,
    profile_patch: Option<&PartialVideoModifiers>,
    live_volume: f64,
    live_sub_delay_ms: f64,
    live_audio_delay_ms: f64,
) -> VideoModifiers {
    let mut effective = match profile_patch {
        Some(patch) => base_global
            .merge(&sanitize_profile_modifier_patch(patch))
            .clamp(),
        None => base_global.clamp(),
    };
    effective.audio.volume = if live_volume.is_finite() {
        live_volume.clamp(mpv_bridge::VOLUME_MIN, mpv_bridge::VOLUME_MAX)
    } else {
        base_global.audio.volume
    };
    effective.sub_delay_ms = if live_sub_delay_ms.is_finite() {
        live_sub_delay_ms.clamp(-60_000.0, 60_000.0)
    } else {
        base_global.sub_delay_ms
    };
    effective.audio.delay_ms = if live_audio_delay_ms.is_finite() {
        live_audio_delay_ms.clamp(-10_000.0, 10_000.0)
    } else {
        base_global.audio.delay_ms
    };
    effective
}

/// Converts a full [`VideoModifiers`] snapshot into a [`PartialVideoModifiers`] patch that
/// applies all profile-managed fields without touching volume, delays, or framing transforms.
#[must_use]
pub fn modifiers_to_profile_apply_patch(target: &VideoModifiers) -> PartialVideoModifiers {
    capture_profile_modifiers(target, true)
}

/// Checks whether the live modifiers have drifted from the active profile baseline
/// (ignoring volume, delays, and transient zoom/pan/rotate/flip).
#[must_use]
pub fn is_active_profile_dirty(
    live_mods: &VideoModifiers,
    base_global: &VideoModifiers,
    active_profile_patch: Option<&PartialVideoModifiers>,
) -> bool {
    let Some(patch) = active_profile_patch else {
        return false;
    };
    let expected = base_global
        .merge(&sanitize_profile_modifier_patch(patch))
        .clamp();
    let expected_cap = capture_profile_modifiers(&expected, patch.crop.is_some());
    let live_cap = capture_profile_modifiers(live_mods, patch.crop.is_some());
    expected_cap != live_cap
}

async fn resolve_active_media_context(
    state: &Arc<AppState>,
) -> (Option<String>, Option<String>, Option<String>) {
    let eng = state.engine.state().await;
    let (origin_url, ctx_imdb, ctx_title) = state
        .overlay
        .read()
        .ok()
        .map(|ov| {
            let origin = ov
                .origin_media_url
                .clone()
                .or_else(|| ov.canonical_media_url.clone());
            let (imdb, title) = ov
                .stremio_context
                .as_ref()
                .map(|c| (Some(c.imdb_id.clone()), Some(c.series_title.clone())))
                .unwrap_or((None, None));
            (origin, imdb, title)
        })
        .unwrap_or((None, None, None));

    let media_url = origin_url
        .as_deref()
        .or_else(|| eng.media.as_ref().map(|m| m.url.as_str()))
        .unwrap_or("");
    let domain = extract_profileable_domain(media_url);
    let imdb_id = eng
        .media
        .as_ref()
        .and_then(|m| m.imdb_id.clone())
        .or(ctx_imdb)
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_ascii_lowercase());
    let title = eng
        .media
        .as_ref()
        .and_then(|m| m.title.clone())
        .or(ctx_title)
        .filter(|s| !s.trim().is_empty());
    (domain, imdb_id, title)
}

/// Builds the current [`ContextProfilesStateDto`] snapshot for Tauri IPC and events.
pub async fn list_profiles_state(state: &Arc<AppState>) -> ContextProfilesStateDto {
    let (current_domain, current_imdb_id, current_title) =
        resolve_active_media_context(state).await;
    let (profiles, active_profile_id, dirty) = {
        let store = state.profile_store.lock().await;
        let profiles = store.list_profiles().to_vec();
        let (active_id, dirty) = state
            .overlay
            .read()
            .ok()
            .map(|ov| {
                let dirty = is_active_profile_dirty(
                    &ov.modifiers,
                    &ov.base_global_modifiers,
                    ov.active_profile_modifiers.as_ref(),
                );
                (ov.active_profile_id.clone(), dirty)
            })
            .unwrap_or((None, false));
        (profiles, active_id, dirty)
    };
    ContextProfilesStateDto {
        profiles,
        active_profile_id,
        current_domain,
        current_imdb_id,
        current_title,
        active_profile_dirty: dirty,
    }
}

/// Saves or updates a [`ContextProfile`], persists atomically, applies it immediately if it
/// matches the active media (or is explicitly edited while active), and emits `floatplay://profiles-changed`.
pub async fn save_profile(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    input: SaveContextProfileInput,
) -> Result<ContextProfilesStateDto, String> {
    let normalized_key = normalize_profile_key(input.key_type, &input.key);
    if normalized_key.is_empty() {
        return Err("profile key must not be empty".to_string());
    }
    if input.key_type == ContextProfileKeyType::Domain && is_loopback_domain(&normalized_key) {
        return Err("cannot save a domain profile for localhost/127.0.0.1".to_string());
    }
    let clean_name = if input.name.trim().is_empty() {
        normalized_key.clone()
    } else {
        input.name.trim().to_string()
    };

    let modifier_patch = match input.modifiers {
        Some(raw) => sanitize_profile_modifier_patch(&raw),
        None => {
            let live_mods = state.overlay.read().ok().map(|ov| ov.modifiers.clone());
            match live_mods {
                Some(ref m) => capture_profile_modifiers(m, input.include_crop),
                None => PartialVideoModifiers::default(),
            }
        }
    };

    let profile_id = input
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| generate_id("prof"));

    let profile = ContextProfile {
        id: profile_id,
        key_type: input.key_type,
        key: normalized_key,
        name: clean_name,
        modifiers: modifier_patch,
        auto_skip_categories: input.auto_skip_categories,
        preferred_audio_lang: input
            .preferred_audio_lang
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty()),
        preferred_sub_lang: input
            .preferred_sub_lang
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty()),
        updated_at: now_rfc3339(),
    };

    let (stored_id, saved_profile) = {
        let mut store = state.profile_store.lock().await;
        // Preserve existing id if upserting by matching (key_type, normalized_key).
        let existing_id = store
            .get_profile(profile.key_type, &profile.key)
            .map(|p| p.id.clone());
        let mut to_save = profile;
        if let Some(ref eid) = existing_id {
            if input.id.is_none() {
                to_save.id = eid.clone();
            }
        }
        let saved_id = to_save.id.clone();
        store.upsert_profile(to_save.clone());
        (saved_id, to_save)
    };
    state
        .persist_profile_store_async()
        .await
        .map_err(|e| e.to_string())?;

    // Check if the saved profile now governs the currently playing media.
    let (domain, imdb_id, _) = resolve_active_media_context(state).await;
    let should_activate = {
        let store = state.profile_store.lock().await;
        let current_active = state
            .overlay
            .read()
            .ok()
            .and_then(|ov| ov.active_profile_id.clone());
        current_active.as_deref() == Some(stored_id.as_str())
            || store
                .resolve_profile_for_media(domain.as_deref(), imdb_id.as_deref(), None)
                .is_some_and(|p| p.id == stored_id)
    };
    if should_activate {
        apply_profile_modifiers_to_engine(app, state, Some(&saved_profile)).await;
    }

    let dto = list_profiles_state(state).await;
    emit_profiles_changed(app, &dto);
    Ok(dto)
}

/// Deletes a [`ContextProfile`] by `id`. If it was active, reverts live modifiers back to
/// `base_global_modifiers`.
pub async fn delete_profile(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    id: &str,
) -> Result<ContextProfilesStateDto, String> {
    let trimmed = id.trim();
    let removed = {
        let mut store = state.profile_store.lock().await;
        store.remove_profile(trimmed)
    };
    if removed {
        state
            .persist_profile_store_async()
            .await
            .map_err(|e| e.to_string())?;
    }

    let was_active = state
        .overlay
        .read()
        .ok()
        .is_some_and(|ov| ov.active_profile_id.as_deref() == Some(trimmed));
    if was_active {
        apply_profile_modifiers_to_engine(app, state, None).await;
    }

    let dto = list_profiles_state(state).await;
    emit_profiles_changed(app, &dto);
    Ok(dto)
}

/// Explicitly applies a saved profile by `id`, or reverts to `base_global_modifiers` when `None`.
pub async fn apply_profile(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    id: Option<&str>,
) -> Result<ContextProfilesStateDto, String> {
    let profile = match id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(target_id) => {
            let store = state.profile_store.lock().await;
            let found = store
                .get_profile_by_id(target_id)
                .cloned()
                .ok_or_else(|| format!("context profile `{target_id}` not found"))?;
            Some(found)
        }
        None => None,
    };

    apply_profile_modifiers_to_engine(app, state, profile.as_ref()).await;
    let dto = list_profiles_state(state).await;
    emit_profiles_changed(app, &dto);
    Ok(dto)
}

/// Resolves the highest-precedence profile (`Imdb` > `Domain` > `Preset`) for newly opened media
/// and layers it over `base_global_modifiers` without leaking into global `UserPreferences`.
/// Returns the matched profile's modifier patch (if any) so `sync_item_delays_for_open` can keep
/// Stremio item-level delays higher-precedence than profile delays.
pub async fn resolve_and_apply_for_open(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    lookup_url: &str,
    imdb_id: Option<&str>,
) -> Option<PartialVideoModifiers> {
    let domain = extract_profileable_domain(lookup_url);
    let matched = {
        let store = state.profile_store.lock().await;
        store
            .resolve_profile_for_media(domain.as_deref(), imdb_id, None)
            .cloned()
    };

    let patch_for_delays = matched.as_ref().map(|p| p.modifiers.clone());
    apply_profile_modifiers_to_engine(app, state, matched.as_ref()).await;
    let dto = list_profiles_state(state).await;
    emit_profiles_changed(app, &dto);
    patch_for_delays
}

/// Re-resolves `ContextProfile(Imdb)` after async Stremio enrichment discovers an `imdb_id`
/// for a local torrent stream (`127.0.0.1:11470/...`), guarded by `expected_enrich_seq`.
pub async fn re_resolve_after_imdb_enrichment(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    expected_enrich_seq: u64,
    imdb_id: &str,
) -> bool {
    if state.current_stremio_enrich_seq() != expected_enrich_seq {
        return false;
    }
    let trimmed = imdb_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    let matched = {
        let store = state.profile_store.lock().await;
        store
            .get_profile(ContextProfileKeyType::Imdb, trimmed)
            .cloned()
    };
    let Some(profile) = matched else {
        return false;
    };
    let already_active = state
        .overlay
        .read()
        .ok()
        .is_some_and(|ov| ov.active_profile_id.as_deref() == Some(profile.id.as_str()));
    if already_active || state.current_stremio_enrich_seq() != expected_enrich_seq {
        return false;
    }
    apply_profile_modifiers_to_engine(app, state, Some(&profile)).await;
    let dto = list_profiles_state(state).await;
    emit_profiles_changed(app, &dto);
    true
}

/// Reverts active profile state back to global defaults when media is closed.
pub async fn clear_active_profile_on_close(app: Option<&AppHandle>, state: &Arc<AppState>) {
    let had_active = state
        .overlay
        .read()
        .ok()
        .is_some_and(|ov| ov.active_profile_id.is_some());
    if had_active {
        apply_profile_modifiers_to_engine(app, state, None).await;
    }
    let dto = list_profiles_state(state).await;
    emit_profiles_changed(app, &dto);
}

async fn apply_profile_modifiers_to_engine(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    profile: Option<&ContextProfile>,
) {
    let (base_global, live_mods, is_webview) = state
        .overlay
        .read()
        .ok()
        .map(|ov| {
            (
                ov.base_global_modifiers.clone(),
                ov.modifiers.clone(),
                ov.playback_backend == PlaybackBackend::Webview,
            )
        })
        .unwrap_or_else(|| (VideoModifiers::default(), VideoModifiers::default(), false));

    let sanitized_patch = profile.map(|p| sanitize_profile_modifier_patch(&p.modifiers));
    let wt_active = state.watch_together.is_active();
    let target = compose_modifiers_with_profile(
        &base_global,
        sanitized_patch.as_ref(),
        live_mods.audio.volume,
        live_mods.sub_delay_ms,
        live_mods.audio.delay_ms,
    );
    let mut apply_patch = modifiers_to_profile_apply_patch(&target);
    if wt_active {
        // Keep room playback speed and DriftController nudges untouched while Watch-Together is active.
        apply_patch.speed = None;
    }

    if let Ok(mut ov) = state.overlay.write() {
        ov.active_profile_id = profile.map(|p| p.id.clone());
        ov.active_profile_modifiers = sanitized_patch;
    }

    match state.engine.apply_modifiers(apply_patch).await {
        Ok(updated) => {
            if let Ok(mut ov) = state.overlay.write() {
                ov.modifiers = updated.clone();
            }
            if !wt_active {
                if let Ok(mut skipper) = state.silence_skipper.lock() {
                    let tr1 = skipper.set_base_speed(updated.speed);
                    let tr2 = skipper.set_config(updated.silence_skip);
                    let _ = (tr1, tr2);
                }
                let effective_speed = state.silence_skipper.lock().ok().map(|sk| {
                    (
                        sk.state().base_speed,
                        sk.state().silence_active,
                        sk.state().hold_boost_active,
                    )
                });
                if let Some((speed, silence_active, hold_boost_active)) = effective_speed {
                    let _ = state
                        .engine
                        .set_effective_speed(speed, silence_active, hold_boost_active)
                        .await;
                }
                if is_webview {
                    if let Some(app_handle) = app {
                        crate::web_player::dispatch_web_player_command(
                            app_handle,
                            crate::web_player::WebPlayerCommand::SetSpeed(updated.speed),
                        );
                    }
                }
            }
        }
        Err(err) => {
            debug!(error = %err, "failed to apply context profile modifiers");
        }
    }

    crate::player::emit_state_and_rpc(app, state).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use local_rpc::{AuthConfig, OriginAuthStore, YtDlpManager};
    use media_intel::ProfileStore;
    use mpv_bridge::{MockMpvEngine, ShaderPreset};
    use overlay_win32::{MockGameHookBackend, NoopOverlayHost};

    async fn make_test_state() -> Arc<AppState> {
        let dir = std::env::temp_dir().join(format!(
            "floatplay_ctx_prof_test_{}_{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let engine = Arc::new(MockMpvEngine::new());
        mpv_bridge::MediaEngine::apply_modifiers(
            &*engine,
            PartialVideoModifiers {
                audio: Some(PartialAudioSettings {
                    volume: Some(75.0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut store = ProfileStore::new(dir.join("floatplay_store.json"));
        store.preferences_mut().modifiers.speed = 1.0;
        store.preferences_mut().modifiers.audio.volume = 75.0;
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
    fn loopback_filtering_and_capture_omits_volume_and_delays() {
        assert!(is_loopback_domain("127.0.0.1"));
        assert!(is_loopback_domain("localhost"));
        assert!(!is_loopback_domain("youtube.com"));
        assert!(extract_profileable_domain("http://127.0.0.1:11470/hash/0").is_none());
        assert!(extract_profileable_domain("file:///home/u/v.mkv").is_none());
        assert_eq!(
            extract_profileable_domain("https://www.youtube.com/watch?v=dQw4w9WgXcQ").as_deref(),
            Some("youtube.com")
        );

        let mut mods = VideoModifiers {
            speed: 1.75,
            shader_preset: ShaderPreset::Anime4kFast,
            sub_delay_ms: 300.0,
            zoom: 1.5,
            ..VideoModifiers::default()
        };
        mods.audio.volume = 140.0;
        mods.audio.delay_ms = -250.0;
        mods.audio.night_mode = true;

        let captured = capture_profile_modifiers(&mods, false);
        assert_eq!(captured.speed, Some(1.75));
        assert_eq!(captured.shader_preset, Some(ShaderPreset::Anime4kFast));
        assert_eq!(captured.audio.and_then(|a| a.night_mode), Some(true));
        assert!(captured.audio.and_then(|a| a.volume).is_none());
        assert!(captured.audio.and_then(|a| a.delay_ms).is_none());
        assert!(captured.sub_delay_ms.is_none());
        assert!(captured.zoom.is_none());
    }

    #[tokio::test]
    async fn profile_save_apply_revert_never_leaks_into_base_global_modifiers() {
        let state = make_test_state().await;
        let saved = save_profile(
            None,
            &state,
            SaveContextProfileInput {
                id: None,
                key_type: ContextProfileKeyType::Domain,
                key: "www.youtube.com".to_string(),
                name: "YouTube Lecture".to_string(),
                modifiers: Some(PartialVideoModifiers {
                    speed: Some(1.5),
                    audio: Some(PartialAudioSettings {
                        volume: Some(10.0), // must be stripped!
                        night_mode: Some(true),
                        delay_ms: Some(500.0), // must be stripped!
                        ..Default::default()
                    }),
                    sub_delay_ms: Some(-400.0), // must be stripped!
                    ..Default::default()
                }),
                include_crop: false,
                auto_skip_categories: None,
                preferred_audio_lang: None,
                preferred_sub_lang: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(saved.profiles.len(), 1);
        let prof_id = saved.profiles[0].id.clone();

        // Apply profile and verify volume & delays were untouched while speed & night_mode applied.
        let applied = apply_profile(None, &state, Some(&prof_id)).await.unwrap();
        assert_eq!(applied.active_profile_id.as_deref(), Some(prof_id.as_str()));
        let eng = state.engine.state().await;
        assert!((eng.modifiers.speed - 1.5).abs() < 1e-6);
        assert!(eng.modifiers.audio.night_mode);
        assert!((eng.modifiers.audio.volume - 75.0).abs() < 1e-6);
        assert!((eng.modifiers.audio.delay_ms - 0.0).abs() < 1e-6);
        assert!((eng.modifiers.sub_delay_ms - 0.0).abs() < 1e-6);
        // base_global_modifiers stays at 1.0x.
        assert!((state.overlay.read().unwrap().base_global_modifiers.speed - 1.0).abs() < 1e-6);

        // Deleting active profile cleanly reverts back to base_global_modifiers.
        let after_del = delete_profile(None, &state, &prof_id).await.unwrap();
        assert!(after_del.profiles.is_empty());
        assert!(after_del.active_profile_id.is_none());
        assert!((state.engine.state().await.modifiers.speed - 1.0).abs() < 1e-6);
        assert!(!state.engine.state().await.modifiers.audio.night_mode);
    }
}
