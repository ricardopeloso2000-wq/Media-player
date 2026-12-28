//! Persistent Up-Next playback queue service layered over [`media_intel::ProfileStore`].
//!
//! All mutations follow the repository lock order (`profile_store_write_lock` -> `profile_store`)
//! and never hold `profile_store` across disk I/O or `MediaEngine::load_media`.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use local_rpc::validate_open_media_payload;
use media_intel::{extract_youtube_video_id, generate_id, is_ephemeral_stream_url, QueueItem};
use mpv_bridge::{OpenMediaPayload, PlaybackBackend, PlaybackState};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use tracing::warn;

use crate::state::AppState;

/// Tauri event name carrying [`QueueStateDto`] updates.
pub const QUEUE_CHANGED_EVENT: &str = "floatplay://queue-changed";

/// Frontend-synchronized playback queue snapshot emitted on `floatplay://queue-changed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct QueueStateDto {
    pub items: Vec<QueueItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_item_id: Option<String>,
    pub auto_advance: bool,
}

/// Emits `floatplay://queue-changed` to all Tauri windows when running inside Tauri
/// and broadcasts `RpcEvent::QueueChanged` to connected WebSocket RPC clients.
pub fn emit_queue_changed(app: Option<&AppHandle>, state: &AppState, dto: &QueueStateDto) {
    if let Some(app_handle) = app {
        let _ = app_handle.emit(QUEUE_CHANGED_EVENT, dto);
    }
    let queue_length = dto.items.iter().filter(|item| !item.played).count();
    state.broadcast_rpc(local_rpc::RpcEvent::QueueChanged { queue_length });
}

/// Returns the current [`QueueStateDto`] without touching disk.
pub async fn get_queue_state(state: &Arc<AppState>) -> QueueStateDto {
    let (active_item_id, auto_advance) = state
        .overlay
        .read()
        .map(|ov| (ov.active_queue_item_id.clone(), ov.queue_auto_advance))
        .unwrap_or((None, true));
    let items = {
        let store = state.profile_store.lock().await;
        store.queue().to_vec()
    };
    QueueStateDto {
        items,
        active_item_id,
        auto_advance,
    }
}

/// Validates and adds an item to the persistent queue, honoring `allow_file_url`
/// (`true` only for trusted desktop UI IPC, strictly `false` for RPC and `floatplay://queue`).
#[allow(clippy::too_many_arguments)]
pub async fn enqueue_item(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    payload: OpenMediaPayload,
    resolve_with_ytdlp: Option<bool>,
    play_next: bool,
    duration_sec: Option<f64>,
    thumbnail_url: Option<String>,
    allow_file_url: bool,
) -> Result<QueueStateDto, String> {
    validate_open_media_payload(&payload, allow_file_url).map_err(|e| e.to_string())?;
    if payload.url.trim().is_empty() || is_ephemeral_stream_url(&payload.url) {
        return Err("cannot queue an empty or temporary expiring stream URL".to_string());
    }

    let should_resolve = resolve_with_ytdlp.unwrap_or_else(|| {
        payload.playback_backend != PlaybackBackend::Webview
            && extract_youtube_video_id(&payload.url).is_some()
    });
    let (after_id, auto_advance) = state
        .overlay
        .read()
        .map(|ov| (ov.active_queue_item_id.clone(), ov.queue_auto_advance))
        .unwrap_or((None, true));

    let item = QueueItem {
        id: generate_id("q"),
        payload,
        added_at: String::new(),
        played: false,
        last_played_at: None,
        resolve_with_ytdlp: should_resolve,
        duration_sec,
        thumbnail_url,
    };

    let items = {
        let mut store = state.profile_store.lock().await;
        if store
            .enqueue_with_position(item, play_next, after_id.as_deref())
            .is_none()
        {
            return Err("queue item URL could not be normalized".to_string());
        }
        store.queue().to_vec()
    };
    state
        .persist_profile_store_async()
        .await
        .map_err(|e| e.to_string())?;

    let dto = QueueStateDto {
        items,
        active_item_id: after_id,
        auto_advance,
    };
    emit_queue_changed(app, state, &dto);
    Ok(dto)
}

/// Removes a single queue item by `id` and persists the updated queue.
pub async fn remove_item(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    id: &str,
) -> Result<QueueStateDto, String> {
    let trimmed = id.trim();
    let (removed, items) = {
        let mut store = state.profile_store.lock().await;
        let removed = store.remove_queue_item(trimmed);
        (removed, store.queue().to_vec())
    };

    let (active_item_id, auto_advance) = if let Ok(mut ov) = state.overlay.write() {
        if ov.active_queue_item_id.as_deref() == Some(trimmed) {
            ov.active_queue_item_id = None;
        }
        (ov.active_queue_item_id.clone(), ov.queue_auto_advance)
    } else {
        (None, true)
    };

    if removed {
        state
            .persist_profile_store_async()
            .await
            .map_err(|e| e.to_string())?;
    }

    let dto = QueueStateDto {
        items,
        active_item_id,
        auto_advance,
    };
    emit_queue_changed(app, state, &dto);
    Ok(dto)
}

/// Moves queue item `id` to `to_index` (clamped to queue bounds) and persists the new order.
pub async fn reorder_item(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    id: &str,
    to_index: usize,
) -> Result<QueueStateDto, String> {
    let (changed, items) = {
        let mut store = state.profile_store.lock().await;
        let changed = store.reorder_queue_item(id.trim(), to_index);
        (changed, store.queue().to_vec())
    };
    if changed {
        state
            .persist_profile_store_async()
            .await
            .map_err(|e| e.to_string())?;
    }
    let (active_item_id, auto_advance) = state
        .overlay
        .read()
        .map(|ov| (ov.active_queue_item_id.clone(), ov.queue_auto_advance))
        .unwrap_or((None, true));
    let dto = QueueStateDto {
        items,
        active_item_id,
        auto_advance,
    };
    if changed {
        emit_queue_changed(app, state, &dto);
    }
    Ok(dto)
}

/// Clears either played items (`played_only == true`, preserving the currently playing item)
/// or the entire queue (`played_only == false`).
pub async fn clear(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    played_only: bool,
) -> Result<QueueStateDto, String> {
    let prev_active = state
        .overlay
        .read()
        .ok()
        .and_then(|ov| ov.active_queue_item_id.clone());

    let (changed, items) = {
        let mut store = state.profile_store.lock().await;
        let changed = if played_only {
            store.clear_played_queue_items(prev_active.as_deref()) > 0
        } else {
            let had_items = !store.queue().is_empty();
            store.clear_queue();
            had_items
        };
        (changed, store.queue().to_vec())
    };

    let (active_item_id, auto_advance) = if let Ok(mut ov) = state.overlay.write() {
        if !played_only {
            ov.active_queue_item_id = None;
        }
        (ov.active_queue_item_id.clone(), ov.queue_auto_advance)
    } else {
        (None, true)
    };

    if changed {
        state
            .persist_profile_store_async()
            .await
            .map_err(|e| e.to_string())?;
    }

    let dto = QueueStateDto {
        items,
        active_item_id,
        auto_advance,
    };
    emit_queue_changed(app, state, &dto);
    Ok(dto)
}

/// Enables or disables automatic advancing to the next queued item on clean EOF.
pub async fn set_auto_advance(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    enabled: bool,
) -> Result<QueueStateDto, String> {
    let active_item_id = if let Ok(mut ov) = state.overlay.write() {
        ov.queue_auto_advance = enabled;
        ov.active_queue_item_id.clone()
    } else {
        None
    };

    let items = {
        let mut store = state.profile_store.lock().await;
        store.preferences_mut().queue_auto_advance = enabled;
        store.queue().to_vec()
    };
    state
        .persist_profile_store_async()
        .await
        .map_err(|e| e.to_string())?;

    let dto = QueueStateDto {
        items,
        active_item_id,
        auto_advance: enabled,
    };
    emit_queue_changed(app, state, &dto);
    crate::player::emit_prefs_changed(app, state);
    Ok(dto)
}

/// Clears `active_queue_item_id` and recent start dedupe tracking when playback is closed manually.
pub fn clear_active_item_on_close(state: &AppState) {
    if let Ok(mut ov) = state.overlay.write() {
        ov.active_queue_item_id = None;
        ov.queue_last_started = None;
    }
}

/// Clears recent start dedupe state (e.g. on EOF) so immediate manual replay is permitted.
pub fn clear_last_started(state: &AppState) {
    if let Ok(mut ov) = state.overlay.write() {
        ov.queue_last_started = None;
    }
}

const QUEUE_PLAY_DEDUPE_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);

struct QueuePlayInFlightGuard<'a> {
    state: &'a AppState,
    id: String,
}

impl Drop for QueuePlayInFlightGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut ov) = self.state.overlay.write() {
            if ov.queue_play_in_flight_id.as_deref() == Some(self.id.as_str()) {
                ov.queue_play_in_flight_id = None;
            }
        }
    }
}

/// Marks queue item `id` played and loads it into the player, rolling back `played`,
/// `last_played_at`, and `active_queue_item_id` if loading fails.
///
/// Rapid duplicate triggers for the same in-flight or just-started active item (for example
/// when the frontend Skip-to-Next countdown and backend `advance_on_eof` race) return cleanly
/// without double-reloading, while manual replay of finished/older items remains permitted.
pub async fn play_item(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    id: &str,
) -> Result<PlaybackState, String> {
    let trimmed = id.trim();
    let should_skip_duplicate = state
        .overlay
        .write()
        .map(|mut ov| {
            let is_duplicate = ov.queue_play_in_flight_id.as_deref() == Some(trimmed)
                || (ov.active_queue_item_id.as_deref() == Some(trimmed)
                    && ov
                        .queue_last_started
                        .as_ref()
                        .is_some_and(|(started_id, at)| {
                            started_id == trimmed && at.elapsed() < QUEUE_PLAY_DEDUPE_WINDOW
                        }));
            if is_duplicate {
                true
            } else {
                ov.queue_play_in_flight_id = Some(trimmed.to_string());
                false
            }
        })
        .unwrap_or(false);
    if should_skip_duplicate {
        return Ok(state.compose_playback_state().await);
    }
    let _in_flight_guard = QueuePlayInFlightGuard {
        state,
        id: trimmed.to_string(),
    };

    let (item, prev_played, prev_last_played_at, items_after_mark) = {
        let mut store = state.profile_store.lock().await;
        let Some(existing) = store.get_queue_item(trimmed).cloned() else {
            return Err(format!("queue item `{trimmed}` not found"));
        };
        let prev_played = existing.played;
        let prev_last_played_at = existing.last_played_at.clone();
        store.set_queue_item_played(trimmed, true);
        (
            existing,
            prev_played,
            prev_last_played_at,
            store.queue().to_vec(),
        )
    };
    let (prev_active, prev_last_started, auto_advance) = if let Ok(mut ov) = state.overlay.write() {
        let prev = ov.active_queue_item_id.replace(item.id.clone());
        let prev_started = ov
            .queue_last_started
            .replace((item.id.clone(), std::time::Instant::now()));
        (prev, prev_started, ov.queue_auto_advance)
    } else {
        (None, None, true)
    };

    emit_queue_changed(
        app,
        state,
        &QueueStateDto {
            items: items_after_mark,
            active_item_id: Some(item.id.clone()),
            auto_advance,
        },
    );

    let origin_hint = item.payload.url.clone();
    let resolve_ytdlp = item.resolve_with_ytdlp
        || (item.payload.playback_backend != PlaybackBackend::Webview
            && extract_youtube_video_id(&item.payload.url).is_some());
    let allow_file = item
        .payload
        .url
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("file:");

    match crate::player::open_media_unified_with_options(
        app,
        state,
        item.payload,
        resolve_ytdlp,
        allow_file,
        None,
        Vec::new(),
        Some(origin_hint),
        false,
        true,
    )
    .await
    {
        Ok(pb_state) => {
            if let Err(err) = state.persist_profile_store_async().await {
                warn!(error = %err, "failed to persist played flag for queue item");
            }
            Ok(pb_state)
        }
        Err(err) => {
            let reverted_items = {
                let mut store = state.profile_store.lock().await;
                store.restore_queue_item_played_state(trimmed, prev_played, prev_last_played_at);
                store.queue().to_vec()
            };
            if let Ok(mut ov) = state.overlay.write() {
                if ov.active_queue_item_id.as_deref() == Some(trimmed) {
                    ov.active_queue_item_id = prev_active.clone();
                }
                if ov
                    .queue_last_started
                    .as_ref()
                    .is_some_and(|(started_id, _)| started_id == trimmed)
                {
                    ov.queue_last_started = prev_last_started;
                }
            }
            emit_queue_changed(
                app,
                state,
                &QueueStateDto {
                    items: reverted_items,
                    active_item_id: prev_active,
                    auto_advance,
                },
            );
            Err(err)
        }
    }
}

/// Plays the next unplayed item in the queue, returning `Ok(None)` when the queue is exhausted.
pub async fn play_next(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
) -> Result<Option<PlaybackState>, String> {
    let next_id = {
        let store = state.profile_store.lock().await;
        store.next_unplayed().map(|q| q.id.clone())
    };
    let Some(id) = next_id else {
        return Ok(None);
    };
    play_item(app, state, &id).await.map(Some)
}

/// Invoked on clean `EngineEvent::Eof { reason_error: None }`.
/// Returns `true` when an unplayed queue item is available and auto-advance has been scheduled
/// so Stremio Next Episode does not race against the user's explicit queue.
pub async fn advance_on_eof(app: Option<&AppHandle>, state: &Arc<AppState>, is_live: bool) -> bool {
    if is_live {
        return false;
    }
    let auto_advance = state
        .overlay
        .read()
        .map(|ov| ov.queue_auto_advance)
        .unwrap_or(true);
    if !auto_advance {
        return false;
    }
    let next_id = {
        let store = state.profile_store.lock().await;
        store.next_unplayed().map(|q| q.id.clone())
    };
    let Some(next_id) = next_id else {
        return false;
    };

    let seq_at_eof = state.media_open_seq.load(Ordering::SeqCst);
    let state_clone = Arc::clone(state);
    let app_clone = app.cloned();
    tokio::spawn(async move {
        if state_clone.shutting_down.load(Ordering::SeqCst)
            || state_clone.media_open_seq.load(Ordering::SeqCst) != seq_at_eof
        {
            return;
        }
        if let Err(err) = play_item(app_clone.as_ref(), &state_clone, &next_id).await {
            warn!(error = %err, queue_item_id = %next_id, "queue auto-advance failed");
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use local_rpc::{AuthConfig, OriginAuthStore, YtDlpManager};
    use media_intel::ProfileStore;
    use mpv_bridge::MockMpvEngine;
    use overlay_win32::{MockGameHookBackend, NoopOverlayHost};

    async fn make_test_state() -> Arc<AppState> {
        let dir = std::env::temp_dir().join(format!(
            "floatplay_queue_test_{}_{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let engine = Arc::new(MockMpvEngine::new());
        let store = ProfileStore::new(dir.join("floatplay_store.json"));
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

    #[tokio::test]
    async fn enqueue_validates_security_reorders_and_clears_played() {
        let state = make_test_state().await;

        // Remote/RPC callers must not queue file:// URLs.
        let file_err = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "file:///etc/passwd".to_string(),
                ..Default::default()
            },
            None,
            false,
            None,
            None,
            false,
        )
        .await;
        assert!(file_err.is_err());

        // Ephemeral stream proxy URLs are rejected even for local IPC.
        let proxy_err = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "http://127.0.0.1:21470/v1/proxy/stream/abc".to_string(),
                ..Default::default()
            },
            None,
            false,
            None,
            None,
            true,
        )
        .await;
        assert!(proxy_err.is_err());

        let q1 = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://example.com/1.mp4".to_string(),
                title: Some("First".to_string()),
                ..Default::default()
            },
            None,
            false,
            Some(120.0),
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(q1.items.len(), 1);
        let id1 = q1.items[0].id.clone();

        let q2 = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
                title: Some("YT".to_string()),
                ..Default::default()
            },
            None,
            true,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(q2.items.len(), 2);
        assert_eq!(q2.items[0].payload.title.as_deref(), Some("YT"));
        assert!(q2.items[0].resolve_with_ytdlp);

        let moved = reorder_item(None, &state, &id1, 0).await.unwrap();
        assert_eq!(moved.items[0].id, id1);

        let auto_off = set_auto_advance(None, &state, false).await.unwrap();
        assert!(!auto_off.auto_advance);
        assert!(!advance_on_eof(None, &state, false).await);

        let cleared = clear(None, &state, false).await.unwrap();
        assert!(cleared.items.is_empty());
    }

    #[tokio::test]
    async fn play_item_and_advance_on_eof_mark_played_and_set_active() {
        let state = make_test_state().await;
        let q = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://example.com/next.mkv".to_string(),
                title: Some("Next Up".to_string()),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let id = q.items[0].id.clone();

        let scheduled = advance_on_eof(None, &state, false).await;
        assert!(scheduled);
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        let after = get_queue_state(&state).await;
        assert_eq!(after.active_item_id.as_deref(), Some(id.as_str()));
        assert!(after.items[0].played);
    }

    #[tokio::test]
    async fn queue_mutations_broadcast_rpc_queue_changed_events() {
        let state = make_test_state().await;
        let mut rx = state.rpc_events_tx.subscribe();

        let q = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://example.com/rpc-q1.mkv".to_string(),
                title: Some("RPC Q1".to_string()),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let id1 = q.items[0].id.clone();
        match rx.try_recv().unwrap() {
            local_rpc::RpcEvent::QueueChanged { queue_length } => assert_eq!(queue_length, 1),
            other => panic!("expected QueueChanged(1), got {other:?}"),
        }

        enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://example.com/rpc-q2.mkv".to_string(),
                title: Some("RPC Q2".to_string()),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        match rx.try_recv().unwrap() {
            local_rpc::RpcEvent::QueueChanged { queue_length } => assert_eq!(queue_length, 2),
            other => panic!("expected QueueChanged(2), got {other:?}"),
        }

        remove_item(None, &state, &id1).await.unwrap();
        match rx.try_recv().unwrap() {
            local_rpc::RpcEvent::QueueChanged { queue_length } => assert_eq!(queue_length, 1),
            other => panic!("expected QueueChanged(1) after remove, got {other:?}"),
        }

        clear(None, &state, false).await.unwrap();
        match rx.try_recv().unwrap() {
            local_rpc::RpcEvent::QueueChanged { queue_length } => assert_eq!(queue_length, 0),
            other => panic!("expected QueueChanged(0) after clear, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn eof_advances_to_next_unplayed_while_keeping_finished_in_history() {
        let state = make_test_state().await;
        let q1 = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://example.com/ep1.mkv".to_string(),
                title: Some("Episode 1".to_string()),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let id1 = q1.items[0].id.clone();

        let q2 = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://example.com/ep2.mkv".to_string(),
                title: Some("Episode 2".to_string()),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let id2 = q2.items[1].id.clone();

        play_item(None, &state, &id1).await.unwrap();
        let after_ep1 = get_queue_state(&state).await;
        assert_eq!(after_ep1.active_item_id.as_deref(), Some(id1.as_str()));
        assert!(after_ep1.items[0].played);
        assert!(after_ep1.items[0].last_played_at.is_some());

        // Trigger clean EOF via the handler path used by `spawn_engine_event_loop`.
        clear_last_started(&state);
        assert!(advance_on_eof(None, &state, false).await);
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        let after_eof = get_queue_state(&state).await;
        assert_eq!(after_eof.items.len(), 2, "finished item stays in history");
        assert_eq!(after_eof.active_item_id.as_deref(), Some(id2.as_str()));
        assert!(after_eof.items[0].played);
        assert!(after_eof.items[0].last_played_at.is_some());
        assert!(after_eof.items[1].played);
        assert!(after_eof.items[1].last_played_at.is_some());

        // Calling play_item immediately again for the just-started id2 is deduped cleanly,
        // while after EOF clearing last_started, manual replay of id1 succeeds.
        let deduped = play_item(None, &state, &id2).await.unwrap();
        assert_eq!(
            deduped.media.as_ref().map(|m| m.url.as_str()),
            Some("https://example.com/ep2.mkv")
        );
        clear_last_started(&state);
        let replayed = play_item(None, &state, &id1).await.unwrap();
        assert_eq!(
            replayed.media.as_ref().map(|m| m.url.as_str()),
            Some("https://example.com/ep1.mkv")
        );
    }

    #[tokio::test]
    async fn play_item_rollback_restores_previous_played_state_and_timestamp() {
        let state = make_test_state().await;
        let q = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://example.com/ok.mkv".to_string(),
                title: Some("Initially Playable".to_string()),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let id = q.items[0].id.clone();

        // Mark played with a known historical timestamp.
        let prev_ts = {
            let mut store = state.profile_store.lock().await;
            store.set_queue_item_played(&id, true);
            let ts = store.get_queue_item(&id).unwrap().last_played_at.clone();
            assert!(ts.is_some());
            ts
        };

        // Trigger a guaranteed load failure via an unreachable local endpoint.
        let bad = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "http://127.0.0.1:1/bad-ytdlp".to_string(),
                title: Some("Needs YtDlp".to_string()),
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
        let bad_id = bad.items.iter().find(|i| i.id != id).unwrap().id.clone();
        let bad_prev_ts = {
            let mut store = state.profile_store.lock().await;
            store.set_queue_item_played(&bad_id, true);
            store
                .get_queue_item(&bad_id)
                .unwrap()
                .last_played_at
                .clone()
        };
        let err = play_item(None, &state, &bad_id).await;
        assert!(err.is_err(), "yt-dlp resolution on fake URL should fail");
        let after = get_queue_state(&state).await;
        let rolled = after.items.iter().find(|i| i.id == bad_id).unwrap();
        assert!(rolled.played);
        assert_eq!(rolled.last_played_at, bad_prev_ts);
        assert!(prev_ts.is_some());
    }
}
