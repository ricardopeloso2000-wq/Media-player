use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{header, request::Parts, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use mpv_bridge::{
    CropSetting, EngineEvent, FrameStepDirection, MediaEngine, OpenMediaPayload,
    PartialVideoModifiers, PlaybackState, SkipSegment, SubtitleInput, TrackInfo, TrackType,
    VideoModifiers, WindowMode, OPACITY_MAX, OPACITY_MIN, SPEED_MAX, SPEED_MIN, VOLUME_MAX,
    VOLUME_MIN,
};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};
use tower_http::cors::{AllowOrigin, CorsLayer};
use tracing::{debug, warn};

use crate::auth::{
    is_trusted_hud_origin, parse_and_normalize_origin, validate_media_url, AccessDecision,
    AuthDecisionRequest, AuthDecisionResult, CallerTrust, OriginAuthStore,
};
use crate::error::LocalRpcError;
use crate::proxy::{proxy_stream_handler, StreamProxyRegistry};
use crate::uri::{
    sanitize_duration_sec, sanitize_http_thumbnail_url, validate_open_media_payload,
    FLOATPLAY_RPC_HOST, FLOATPLAY_RPC_PORT,
};
use crate::ytdlp::{is_direct_stream_url, PrefetchResult, YtDlpManager, YtDlpMediaInfo};

const RPC_BROADCAST_CAPACITY: usize = 256;

/// Inbound WebSocket RPC commands matching `@floatplay/protocol` `RpcRequest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum RpcRequest {
    #[serde(rename_all = "camelCase")]
    Hello {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        client_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_version: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Ping {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    GetState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    OpenMedia {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        payload: OpenMediaPayload,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolve_with_ytdlp: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    SetPaused {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        paused: bool,
    },
    #[serde(rename_all = "camelCase")]
    TogglePause {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Seek {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        time_sec: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relative: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    FrameStep {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        direction: FrameStepDirection,
    },
    #[serde(rename_all = "camelCase")]
    SetModifiers {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        modifiers: PartialVideoModifiers,
    },
    #[serde(rename_all = "camelCase")]
    ResetModifiers {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    SetWindowMode {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        mode: WindowMode,
    },
    #[serde(rename_all = "camelCase")]
    SetOpacity {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        opacity: f64,
    },
    #[serde(rename_all = "camelCase")]
    SelectTrack {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        track_type: TrackType,
        track_id: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    AddSubtitle {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        subtitle: SubtitleInput,
    },
    #[serde(rename_all = "camelCase")]
    CloseMedia {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        #[serde(default)]
        exit_app: bool,
    },
    #[serde(rename_all = "camelCase")]
    AddToQueue {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        payload: OpenMediaPayload,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolve_with_ytdlp: Option<bool>,
        #[serde(default)]
        play_next: bool,
        #[serde(
            default,
            alias = "thumbnail_url",
            skip_serializing_if = "Option::is_none"
        )]
        thumbnail_url: Option<String>,
        #[serde(
            default,
            alias = "duration_sec",
            skip_serializing_if = "Option::is_none"
        )]
        duration_sec: Option<f64>,
    },
}

/// Outbound WebSocket RPC events matching `@floatplay/protocol` `RpcEvent`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum RpcEvent {
    #[serde(rename_all = "camelCase")]
    Ready {
        version: String,
        rpc_port: u16,
        authenticated: bool,
    },
    #[serde(rename_all = "camelCase")]
    Pong {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        timestamp_ms: i64,
    },
    #[serde(rename_all = "camelCase")]
    Ack { request_id: String, ok: bool },
    #[serde(rename_all = "camelCase")]
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        code: String,
        message: String,
    },
    #[serde(rename_all = "camelCase")]
    AuthRequired { origin: String, message: String },
    #[serde(rename_all = "camelCase")]
    AuthResult {
        origin: String,
        approved: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    State { state: PlaybackState },
    #[serde(rename_all = "camelCase")]
    TimePos {
        time_pos_sec: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_sec: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        buffered_sec: Option<f64>,
    },
    #[serde(rename_all = "camelCase")]
    Paused { paused: bool },
    #[serde(rename_all = "camelCase")]
    Speed {
        speed: f64,
        effective_speed: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        silence_active: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hold_boost_active: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    TracksChanged { tracks: Vec<TrackInfo> },
    #[serde(rename_all = "camelCase")]
    SkipSegments { segments: Vec<SkipSegment> },
    #[serde(rename_all = "camelCase")]
    WindowModeChanged { mode: WindowMode },
    #[serde(rename_all = "camelCase")]
    QueueChanged { queue_length: usize },
    #[serde(rename_all = "camelCase")]
    Closed {
        last_time_pos_sec: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
}

/// Abstract bridge between the local RPC server and the desktop host (`apps/desktop/src-tauri`)
/// or a standalone [`MediaEngine`] in tests.
#[async_trait]
pub trait PlayerControlBridge: Send + Sync {
    async fn state(&self) -> Result<PlaybackState, LocalRpcError>;
    async fn open_media(&self, payload: OpenMediaPayload) -> Result<(), LocalRpcError>;

    /// Enqueues media onto the host Up-Next queue without interrupting active playback.
    #[allow(clippy::too_many_arguments)]
    async fn add_to_queue(
        &self,
        _payload: OpenMediaPayload,
        _resolve_with_ytdlp: Option<bool>,
        _play_next: bool,
        _thumbnail_url: Option<String>,
        _duration_sec: Option<f64>,
    ) -> Result<usize, LocalRpcError> {
        Err(LocalRpcError::InvalidRequest(
            "queue operations are not supported by this host".to_string(),
        ))
    }

    /// Returns the number of unplayed items in the host Up-Next queue.
    async fn queue_length(&self) -> Result<usize, LocalRpcError> {
        Ok(0)
    }

    /// Hook invoked when `resolveWithYtdlp` extracted full stream metadata (including optional
    /// separate `audio_url`, `chapters`, and `youtube_id` for SponsorBlock).
    async fn open_ytdlp_media(
        &self,
        original: OpenMediaPayload,
        resolved: YtDlpMediaInfo,
    ) -> Result<(), LocalRpcError> {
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
        self.open_media(merged).await
    }

    async fn set_paused(&self, paused: bool) -> Result<(), LocalRpcError>;
    async fn toggle_pause(&self) -> Result<bool, LocalRpcError>;
    async fn seek(&self, time_sec: f64, relative: bool) -> Result<(), LocalRpcError>;
    async fn frame_step(&self, direction: FrameStepDirection) -> Result<(), LocalRpcError>;
    async fn apply_modifiers(
        &self,
        patch: PartialVideoModifiers,
    ) -> Result<VideoModifiers, LocalRpcError>;
    async fn reset_modifiers(&self) -> Result<VideoModifiers, LocalRpcError>;
    async fn set_window_mode(&self, mode: WindowMode) -> Result<(), LocalRpcError>;
    async fn set_opacity(&self, opacity: f64) -> Result<(), LocalRpcError>;
    async fn select_track(
        &self,
        track_type: TrackType,
        track_id: Option<u64>,
    ) -> Result<(), LocalRpcError>;
    async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), LocalRpcError>;
    async fn close_media(&self) -> Result<(), LocalRpcError>;
    async fn exit_app(&self) -> Result<(), LocalRpcError> {
        self.close_media().await
    }
    fn subscribe_events(&self) -> broadcast::Receiver<RpcEvent>;
}

struct AbortOnDrop(Option<tokio::task::AbortHandle>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// Default [`PlayerControlBridge`] implementation backed directly by any [`MediaEngine`]
/// (such as [`mpv_bridge::MockMpvEngine`] or [`mpv_bridge::LibMpvEngine`]).
pub struct EngineBridgeAdapter {
    engine: Arc<dyn MediaEngine>,
    window_overlay: Arc<RwLock<(WindowMode, f64)>>,
    rpc_events_tx: broadcast::Sender<RpcEvent>,
    _forwarder_abort: AbortOnDrop,
}

impl EngineBridgeAdapter {
    /// Wraps an `Arc<dyn MediaEngine>` and spawns an event forwarder when a Tokio runtime is active.
    pub fn new(engine: Arc<dyn MediaEngine>) -> Self {
        let window_overlay = Arc::new(RwLock::new((WindowMode::Overlay, 1.0)));
        let (rpc_events_tx, _) = broadcast::channel(RPC_BROADCAST_CAPACITY);

        let abort_handle = if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let mut engine_rx = engine.subscribe_events();
            let engine_ref = Arc::clone(&engine);
            let overlay_ref = Arc::clone(&window_overlay);
            let tx = rpc_events_tx.clone();

            let task = handle.spawn(async move {
                loop {
                    match engine_rx.recv().await {
                        Ok(event) => {
                            if let Some(rpc_ev) =
                                convert_engine_event(event, &engine_ref, &overlay_ref).await
                            {
                                let _ = tx.send(rpc_ev);
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(skipped, "EngineBridgeAdapter event forwarder lagged");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
            Some(task.abort_handle())
        } else {
            None
        };

        Self {
            engine,
            window_overlay,
            rpc_events_tx,
            _forwarder_abort: AbortOnDrop(abort_handle),
        }
    }

    fn apply_overlay_fields(&self, mut state: PlaybackState) -> PlaybackState {
        if let Ok(guard) = self.window_overlay.read() {
            state.window_mode = guard.0;
            state.opacity = guard.1;
        }
        state
    }
}

async fn convert_engine_event(
    event: EngineEvent,
    engine: &Arc<dyn MediaEngine>,
    overlay: &Arc<RwLock<(WindowMode, f64)>>,
) -> Option<RpcEvent> {
    match event {
        EngineEvent::TimePos {
            time_pos_sec,
            duration_sec,
            buffered_sec,
        } => Some(RpcEvent::TimePos {
            time_pos_sec,
            duration_sec,
            buffered_sec,
        }),
        EngineEvent::Paused { paused } => Some(RpcEvent::Paused { paused }),
        EngineEvent::Speed {
            speed,
            effective_speed,
        } => {
            let st = engine.state().await;
            Some(RpcEvent::Speed {
                speed,
                effective_speed,
                silence_active: Some(st.silence_active),
                hold_boost_active: Some(st.hold_boost_active),
            })
        }
        EngineEvent::TracksChanged { tracks } => Some(RpcEvent::TracksChanged { tracks }),
        EngineEvent::Closed {
            last_time_pos_sec,
            url,
        } => Some(RpcEvent::Closed {
            last_time_pos_sec,
            url,
        }),
        EngineEvent::StateChanged { mut state } => {
            if let Ok(guard) = overlay.read() {
                state.window_mode = guard.0;
                state.opacity = guard.1;
            }
            Some(RpcEvent::State { state })
        }
        EngineEvent::ChaptersChanged { .. }
        | EngineEvent::SilenceLog { .. }
        | EngineEvent::CropDetected { .. }
        | EngineEvent::Eof { .. } => None,
    }
}

#[async_trait]
impl PlayerControlBridge for EngineBridgeAdapter {
    async fn state(&self) -> Result<PlaybackState, LocalRpcError> {
        Ok(self.apply_overlay_fields(self.engine.state().await))
    }

    async fn open_media(&self, payload: OpenMediaPayload) -> Result<(), LocalRpcError> {
        self.engine.load_media(payload).await?;
        Ok(())
    }

    async fn set_paused(&self, paused: bool) -> Result<(), LocalRpcError> {
        self.engine.set_paused(paused).await?;
        Ok(())
    }

    async fn toggle_pause(&self) -> Result<bool, LocalRpcError> {
        Ok(self.engine.toggle_pause().await?)
    }

    async fn seek(&self, time_sec: f64, relative: bool) -> Result<(), LocalRpcError> {
        self.engine.seek(time_sec, relative).await?;
        Ok(())
    }

    async fn frame_step(&self, direction: FrameStepDirection) -> Result<(), LocalRpcError> {
        self.engine.frame_step(direction).await?;
        Ok(())
    }

    async fn apply_modifiers(
        &self,
        patch: PartialVideoModifiers,
    ) -> Result<VideoModifiers, LocalRpcError> {
        Ok(self.engine.apply_modifiers(patch).await?)
    }

    async fn reset_modifiers(&self) -> Result<VideoModifiers, LocalRpcError> {
        Ok(self.engine.reset_modifiers().await?)
    }

    async fn set_window_mode(&self, mode: WindowMode) -> Result<(), LocalRpcError> {
        {
            let mut guard = self
                .window_overlay
                .write()
                .map_err(|_| LocalRpcError::PlayerControl("overlay lock poisoned".to_string()))?;
            guard.0 = mode;
        }
        let _ = self
            .rpc_events_tx
            .send(RpcEvent::WindowModeChanged { mode });
        let state = self.state().await?;
        let _ = self.rpc_events_tx.send(RpcEvent::State { state });
        Ok(())
    }

    async fn set_opacity(&self, opacity: f64) -> Result<(), LocalRpcError> {
        if !opacity.is_finite() || !(OPACITY_MIN..=OPACITY_MAX).contains(&opacity) {
            return Err(LocalRpcError::InvalidRequest(format!(
                "opacity must be between {OPACITY_MIN} and {OPACITY_MAX}"
            )));
        }
        {
            let mut guard = self
                .window_overlay
                .write()
                .map_err(|_| LocalRpcError::PlayerControl("overlay lock poisoned".to_string()))?;
            guard.1 = opacity;
        }
        let state = self.state().await?;
        let _ = self.rpc_events_tx.send(RpcEvent::State { state });
        Ok(())
    }

    async fn select_track(
        &self,
        track_type: TrackType,
        track_id: Option<u64>,
    ) -> Result<(), LocalRpcError> {
        self.engine.select_track(track_type, track_id).await?;
        Ok(())
    }

    async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), LocalRpcError> {
        self.engine.add_subtitle(subtitle).await?;
        Ok(())
    }

    async fn close_media(&self) -> Result<(), LocalRpcError> {
        self.engine.close_media().await?;
        Ok(())
    }

    fn subscribe_events(&self) -> broadcast::Receiver<RpcEvent> {
        self.rpc_events_tx.subscribe()
    }
}

/// Configuration for the local Axum HTTP + WebSocket RPC server.
#[derive(Debug, Clone)]
pub struct RpcServerConfig {
    /// TCP port to bind on `127.0.0.1` (`21470` in production, `0` in tests).
    pub port: u16,
    /// Server version reported by `/v1/health` and `RpcEvent::Ready`.
    pub app_version: String,
    /// Timeout when an HTTP caller uses `/v1/open?wait=true` while awaiting user approval.
    pub prompt_timeout: Duration,
}

impl Default for RpcServerConfig {
    fn default() -> Self {
        Self {
            port: FLOATPLAY_RPC_PORT,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            prompt_timeout: Duration::from_secs(120),
        }
    }
}

impl RpcServerConfig {
    /// Always binds strictly to `127.0.0.1:<port>` (never `0.0.0.0`).
    pub fn bind_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.port))
    }

    /// Convenience constructor for ephemeral-port tests (`127.0.0.1:0`).
    pub fn for_testing() -> Self {
        Self {
            port: 0,
            ..Self::default()
        }
    }
}

/// Shared application state inside the Axum router.
#[derive(Clone)]
pub struct RpcAppState {
    pub bound_port: u16,
    pub config: RpcServerConfig,
    pub bridge: Arc<dyn PlayerControlBridge>,
    pub auth_store: OriginAuthStore,
    pub ytdlp: Arc<YtDlpManager>,
    pub stream_proxy: StreamProxyRegistry,
}

/// Running RPC server handle exposing the bound loopback address and graceful shutdown.
pub struct RpcServerHandle {
    addr: SocketAddr,
    stream_proxy: StreamProxyRegistry,
    shutdown_tx: Option<watch::Sender<bool>>,
    join_handle: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
}

impl RpcServerHandle {
    /// Bound `127.0.0.1:<port>` socket address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the shared chunked-range stream proxy registry for this RPC server.
    pub fn stream_proxy(&self) -> StreamProxyRegistry {
        self.stream_proxy.clone()
    }

    /// Creates an unbound handle for downstream host unit tests without opening a TCP socket.
    #[doc(hidden)]
    pub fn new_unbound_for_testing(port: u16) -> Self {
        Self {
            addr: SocketAddr::from(([127, 0, 0, 1], port)),
            stream_proxy: StreamProxyRegistry::new(),
            shutdown_tx: None,
            join_handle: None,
        }
    }

    /// Bound TCP port.
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Base HTTP URL (`http://127.0.0.1:<port>`).
    pub fn http_url(&self) -> String {
        format!("http://{FLOATPLAY_RPC_HOST}:{}", self.port())
    }

    /// WebSocket endpoint URL (`ws://127.0.0.1:<port>/v1/ws`).
    pub fn ws_url(&self) -> String {
        format!("ws://{FLOATPLAY_RPC_HOST}:{}/v1/ws", self.port())
    }

    /// Signals the Axum server to stop accepting new connections and shut down gracefully.
    pub fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
    }

    /// Signals shutdown and awaits server task termination.
    pub async fn stop(mut self) {
        self.shutdown();
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for RpcServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Builds the Axum [`Router`] with strict loopback CORS and all `/v1/*` routes.
pub fn build_rpc_router(state: RpcAppState) -> Router {
    let cors_auth = state.auth_store.clone();
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(
            move |origin: &HeaderValue, parts: &Parts| {
                let Ok(origin_str) = origin.to_str() else {
                    return false;
                };
                match parts.uri.path() {
                    "/v1/health" => {
                        is_trusted_hud_origin(Some(origin_str))
                            || parse_and_normalize_origin(origin_str).is_ok()
                    }
                    "/v1/auth/decision" => is_trusted_hud_origin(Some(origin_str)),
                    _ => cors_auth.is_origin_cors_allowed(origin_str),
                }
            },
        ))
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            HeaderName::from_static("x-floatplay-token"),
        ]);

    Router::new()
        .route("/v1/health", get(health_handler))
        .route("/v1/state", get(state_handler))
        .route("/v1/open", post(open_handler))
        .route("/v1/queue", get(queue_get_handler).post(queue_post_handler))
        .route("/v1/close", post(close_handler))
        .route("/v1/prefetch", post(prefetch_handler))
        .route("/v1/auth/decision", post(auth_decision_handler))
        .route("/v1/proxy/stream/{token}", get(proxy_stream_handler))
        .route("/v1/ws", get(ws_handler))
        .with_state(state)
        .layer(cors)
}

/// Binds strictly to `127.0.0.1:<port>` and spawns the Axum HTTP + WebSocket RPC server.
pub async fn spawn_rpc_server(
    config: RpcServerConfig,
    bridge: Arc<dyn PlayerControlBridge>,
    auth_store: OriginAuthStore,
    ytdlp: Arc<YtDlpManager>,
) -> Result<RpcServerHandle, LocalRpcError> {
    let listener = TcpListener::bind(config.bind_addr()).await?;
    let addr = listener.local_addr()?;
    let stream_proxy = StreamProxyRegistry::new();
    let state = RpcAppState {
        bound_port: addr.port(),
        config,
        bridge,
        auth_store,
        ytdlp,
        stream_proxy: stream_proxy.clone(),
    };

    let app = build_rpc_router(state);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let join_handle = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                while !*shutdown_rx.borrow() {
                    if shutdown_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await
    });

    Ok(RpcServerHandle {
        addr,
        stream_proxy,
        shutdown_tx: Some(shutdown_tx),
        join_handle: Some(join_handle),
    })
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    pub ok: bool,
    pub service: String,
    pub version: String,
    pub port: u16,
    pub idle: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateResponse {
    pub state: PlaybackState,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct HttpOkResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct HttpErrorBody {
    ok: bool,
    code: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_id: Option<String>,
}

struct ApiError {
    status: StatusCode,
    body: HttpErrorBody,
}

impl ApiError {
    fn from_rpc(err: LocalRpcError) -> Self {
        let (status, origin, prompt_id) = match &err {
            LocalRpcError::FileUrlForbidden(_)
            | LocalRpcError::InvalidOrigin(_)
            | LocalRpcError::OriginRejected { .. }
            | LocalRpcError::AuthDenied(_) => (StatusCode::FORBIDDEN, None, None),
            LocalRpcError::OriginPendingApproval { origin, prompt_id } => (
                StatusCode::FORBIDDEN,
                Some(origin.clone()),
                Some(prompt_id.clone()),
            ),
            LocalRpcError::PromptNotFound(_) => (StatusCode::NOT_FOUND, None, None),
            LocalRpcError::AuthTimeout(_) => (StatusCode::REQUEST_TIMEOUT, None, None),
            LocalRpcError::InvalidPayload(_)
            | LocalRpcError::InvalidUri(_)
            | LocalRpcError::UnsupportedScheme(_)
            | LocalRpcError::MissingQueryParam(_)
            | LocalRpcError::InvalidQueryParam { .. }
            | LocalRpcError::InvalidRequest(_)
            | LocalRpcError::Json(_)
            | LocalRpcError::Url(_) => (StatusCode::BAD_REQUEST, None, None),
            LocalRpcError::YtDlpNotFound(_)
            | LocalRpcError::YtDlpExecutionFailed { .. }
            | LocalRpcError::YtDlpParseError(_)
            | LocalRpcError::YtDlpUpdateError(_)
            | LocalRpcError::Http(_) => (StatusCode::BAD_GATEWAY, None, None),
            LocalRpcError::PlayerControl(_) | LocalRpcError::Engine(_) | LocalRpcError::Io(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, None, None)
            }
        };

        Self {
            status,
            body: HttpErrorBody {
                ok: false,
                code: err.error_code().to_string(),
                message: err.to_string(),
                origin,
                prompt_id,
            },
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.body)).into_response()
    }
}

#[derive(Debug, Default, Deserialize)]
struct TokenQuery {
    #[serde(default)]
    token: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct OpenQuery {
    #[serde(default)]
    wait: Option<bool>,
    #[serde(default)]
    token: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct WsQuery {
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    origin: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum HttpOpenBody {
    Wrapped {
        payload: OpenMediaPayload,
        #[serde(default, rename = "resolveWithYtdlp")]
        resolve_with_ytdlp: Option<bool>,
    },
    Direct {
        #[serde(flatten)]
        payload: OpenMediaPayload,
        #[serde(default, rename = "resolveWithYtdlp")]
        resolve_with_ytdlp: Option<bool>,
    },
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HttpCloseBody {
    #[serde(default)]
    exit_app: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrefetchPayload {
    url: String,
    #[serde(default)]
    headers: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum HttpPrefetchBody {
    Wrapped { payload: PrefetchPayload },
    Direct(PrefetchPayload),
}

fn extract_origin_header(headers: &HeaderMap) -> Result<Option<&str>, LocalRpcError> {
    match headers.get(header::ORIGIN) {
        Some(val) => val
            .to_str()
            .map(Some)
            .map_err(|_| LocalRpcError::InvalidOrigin("<non-ascii>".to_string())),
        None => Ok(None),
    }
}

fn extract_token(headers: &HeaderMap, query_token: Option<&str>) -> Option<String> {
    if let Some(val) = headers
        .get("x-floatplay-token")
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(auth_val) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = auth_val.trim();
        if trimmed.len() > 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
            let tok = trimmed[7..].trim();
            if !tok.is_empty() {
                return Some(tok.to_string());
            }
        }
    }
    query_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

async fn health_handler(State(state): State<RpcAppState>) -> impl IntoResponse {
    let idle = state.bridge.state().await.map(|s| s.idle).unwrap_or(true);
    (
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(HealthResponse {
            ok: true,
            service: "floatplay-local-rpc".to_string(),
            version: state.config.app_version.clone(),
            port: state.bound_port,
            idle,
        }),
    )
}

async fn state_handler(
    State(state): State<RpcAppState>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
) -> Result<Json<StateResponse>, ApiError> {
    let http_origin = extract_origin_header(&headers).map_err(ApiError::from_rpc)?;
    let token = extract_token(&headers, query.token.as_deref());

    if !(http_origin.is_some() && is_trusted_hud_origin(http_origin)) {
        match state
            .auth_store
            .evaluate_access(http_origin, None, token.as_deref(), None, false)
            .map_err(ApiError::from_rpc)?
        {
            AccessDecision::Allowed { .. } => {}
            AccessDecision::Denied { origin, reason } => {
                return Err(ApiError::from_rpc(LocalRpcError::OriginRejected {
                    origin,
                    reason,
                }));
            }
            AccessDecision::NeedsApproval { prompt } => {
                return Err(ApiError::from_rpc(LocalRpcError::OriginPendingApproval {
                    origin: prompt.origin,
                    prompt_id: prompt.prompt_id,
                }));
            }
        }
    }

    let playback = state.bridge.state().await.map_err(ApiError::from_rpc)?;
    Ok(Json(StateResponse { state: playback }))
}

async fn open_handler(
    State(state): State<RpcAppState>,
    headers: HeaderMap,
    Query(query): Query<OpenQuery>,
    Json(body): Json<HttpOpenBody>,
) -> Result<Json<HttpOkResponse>, ApiError> {
    let http_origin = extract_origin_header(&headers).map_err(ApiError::from_rpc)?;
    let token = extract_token(&headers, query.token.as_deref());

    let (payload, resolve_with_ytdlp) = match body {
        HttpOpenBody::Wrapped {
            payload,
            resolve_with_ytdlp,
        } => (payload, resolve_with_ytdlp.unwrap_or(false)),
        HttpOpenBody::Direct {
            payload,
            resolve_with_ytdlp,
        } => (payload, resolve_with_ytdlp.unwrap_or(false)),
    };

    // Enforce file:// restriction immediately even before auth prompt so malicious web callers
    // never prompt for local file:// probing.
    validate_open_media_payload(&payload, false).map_err(ApiError::from_rpc)?;

    let mut issued_token = None;
    if !(http_origin.is_some() && is_trusted_hud_origin(http_origin)) {
        let decision = state
            .auth_store
            .evaluate_access(http_origin, None, token.as_deref(), None, true)
            .map_err(ApiError::from_rpc)?;

        match decision {
            AccessDecision::Allowed { .. } => {}
            AccessDecision::Denied { origin, reason } => {
                return Err(ApiError::from_rpc(LocalRpcError::OriginRejected {
                    origin,
                    reason,
                }));
            }
            AccessDecision::NeedsApproval { prompt } => {
                if query.wait.unwrap_or(false) {
                    let result = state
                        .auth_store
                        .await_prompt_decision(
                            &prompt.prompt_id,
                            &prompt.origin,
                            Some(state.config.prompt_timeout),
                        )
                        .await
                        .map_err(ApiError::from_rpc)?;
                    if !result.approved {
                        return Err(ApiError::from_rpc(LocalRpcError::AuthDenied(result.origin)));
                    }
                    issued_token = result.token;
                } else {
                    return Err(ApiError::from_rpc(LocalRpcError::OriginPendingApproval {
                        origin: prompt.origin,
                        prompt_id: prompt.prompt_id,
                    }));
                }
            }
        }
    }

    dispatch_open_media(&state, payload, resolve_with_ytdlp)
        .await
        .map_err(ApiError::from_rpc)?;

    Ok(Json(HttpOkResponse {
        ok: true,
        token: issued_token,
    }))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum HttpQueueBody {
    Wrapped {
        payload: OpenMediaPayload,
        #[serde(default, rename = "resolveWithYtdlp")]
        resolve_with_ytdlp: Option<bool>,
        #[serde(default, rename = "playNext")]
        play_next: bool,
        #[serde(default, rename = "thumbnailUrl", alias = "thumbnail_url")]
        thumbnail_url: Option<String>,
        #[serde(default, rename = "durationSec", alias = "duration_sec")]
        duration_sec: Option<f64>,
    },
    Direct {
        #[serde(flatten)]
        payload: OpenMediaPayload,
        #[serde(default, rename = "resolveWithYtdlp")]
        resolve_with_ytdlp: Option<bool>,
        #[serde(default, rename = "playNext")]
        play_next: bool,
        #[serde(default, rename = "thumbnailUrl", alias = "thumbnail_url")]
        thumbnail_url: Option<String>,
        #[serde(default, rename = "durationSec", alias = "duration_sec")]
        duration_sec: Option<f64>,
    },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct HttpQueueResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    queue_length: usize,
}

async fn queue_get_handler(
    State(state): State<RpcAppState>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
) -> Result<Json<HttpQueueResponse>, ApiError> {
    let http_origin = extract_origin_header(&headers).map_err(ApiError::from_rpc)?;
    let token = extract_token(&headers, query.token.as_deref());

    if !(http_origin.is_some() && is_trusted_hud_origin(http_origin)) {
        match state
            .auth_store
            .evaluate_access(http_origin, None, token.as_deref(), None, false)
            .map_err(ApiError::from_rpc)?
        {
            AccessDecision::Allowed { .. } => {}
            AccessDecision::Denied { origin, reason } => {
                return Err(ApiError::from_rpc(LocalRpcError::OriginRejected {
                    origin,
                    reason,
                }));
            }
            AccessDecision::NeedsApproval { prompt } => {
                return Err(ApiError::from_rpc(LocalRpcError::OriginPendingApproval {
                    origin: prompt.origin,
                    prompt_id: prompt.prompt_id,
                }));
            }
        }
    }

    let queue_length = state
        .bridge
        .queue_length()
        .await
        .map_err(ApiError::from_rpc)?;
    Ok(Json(HttpQueueResponse {
        ok: true,
        token: None,
        queue_length,
    }))
}

async fn queue_post_handler(
    State(state): State<RpcAppState>,
    headers: HeaderMap,
    Query(query): Query<OpenQuery>,
    Json(body): Json<HttpQueueBody>,
) -> Result<Json<HttpQueueResponse>, ApiError> {
    let http_origin = extract_origin_header(&headers).map_err(ApiError::from_rpc)?;
    let token = extract_token(&headers, query.token.as_deref());

    let (payload, resolve_with_ytdlp, play_next, thumbnail_url, duration_sec) = match body {
        HttpQueueBody::Wrapped {
            payload,
            resolve_with_ytdlp,
            play_next,
            thumbnail_url,
            duration_sec,
        }
        | HttpQueueBody::Direct {
            payload,
            resolve_with_ytdlp,
            play_next,
            thumbnail_url,
            duration_sec,
        } => (
            payload,
            resolve_with_ytdlp,
            play_next,
            thumbnail_url
                .as_deref()
                .and_then(sanitize_http_thumbnail_url),
            duration_sec.and_then(sanitize_duration_sec),
        ),
    };

    // Enforce file:// restriction immediately before auth prompt.
    validate_open_media_payload(&payload, false).map_err(ApiError::from_rpc)?;

    let mut issued_token = None;
    if !(http_origin.is_some() && is_trusted_hud_origin(http_origin)) {
        let decision = state
            .auth_store
            .evaluate_access(http_origin, None, token.as_deref(), None, true)
            .map_err(ApiError::from_rpc)?;

        match decision {
            AccessDecision::Allowed { .. } => {}
            AccessDecision::Denied { origin, reason } => {
                return Err(ApiError::from_rpc(LocalRpcError::OriginRejected {
                    origin,
                    reason,
                }));
            }
            AccessDecision::NeedsApproval { prompt } => {
                if query.wait.unwrap_or(false) {
                    let result = state
                        .auth_store
                        .await_prompt_decision(
                            &prompt.prompt_id,
                            &prompt.origin,
                            Some(state.config.prompt_timeout),
                        )
                        .await
                        .map_err(ApiError::from_rpc)?;
                    if !result.approved {
                        return Err(ApiError::from_rpc(LocalRpcError::AuthDenied(result.origin)));
                    }
                    issued_token = result.token;
                } else {
                    return Err(ApiError::from_rpc(LocalRpcError::OriginPendingApproval {
                        origin: prompt.origin,
                        prompt_id: prompt.prompt_id,
                    }));
                }
            }
        }
    }

    let queue_length = state
        .bridge
        .add_to_queue(
            payload,
            resolve_with_ytdlp,
            play_next,
            thumbnail_url,
            duration_sec,
        )
        .await
        .map_err(ApiError::from_rpc)?;

    Ok(Json(HttpQueueResponse {
        ok: true,
        token: issued_token,
        queue_length,
    }))
}

async fn close_handler(
    State(state): State<RpcAppState>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    body: Option<Json<HttpCloseBody>>,
) -> Result<Json<HttpOkResponse>, ApiError> {
    let http_origin = extract_origin_header(&headers).map_err(ApiError::from_rpc)?;
    let token = extract_token(&headers, query.token.as_deref());

    if !(http_origin.is_some() && is_trusted_hud_origin(http_origin)) {
        match state
            .auth_store
            .evaluate_access(http_origin, None, token.as_deref(), None, false)
            .map_err(ApiError::from_rpc)?
        {
            AccessDecision::Allowed { .. } => {}
            AccessDecision::Denied { origin, reason } => {
                return Err(ApiError::from_rpc(LocalRpcError::OriginRejected {
                    origin,
                    reason,
                }));
            }
            AccessDecision::NeedsApproval { prompt } => {
                return Err(ApiError::from_rpc(LocalRpcError::OriginPendingApproval {
                    origin: prompt.origin,
                    prompt_id: prompt.prompt_id,
                }));
            }
        }
    }

    let exit_app = body.map(|Json(b)| b.exit_app).unwrap_or(false);
    if exit_app {
        state.bridge.exit_app().await.map_err(ApiError::from_rpc)?;
    } else {
        state
            .bridge
            .close_media()
            .await
            .map_err(ApiError::from_rpc)?;
    }

    Ok(Json(HttpOkResponse {
        ok: true,
        token: None,
    }))
}

async fn prefetch_handler(
    State(state): State<RpcAppState>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    Json(body): Json<HttpPrefetchBody>,
) -> Result<Json<PrefetchResult>, ApiError> {
    let http_origin = extract_origin_header(&headers).map_err(ApiError::from_rpc)?;
    let token = extract_token(&headers, query.token.as_deref());

    let payload = match body {
        HttpPrefetchBody::Wrapped { payload } => payload,
        HttpPrefetchBody::Direct(payload) => payload,
    };

    validate_media_url(&payload.url, "url", false).map_err(ApiError::from_rpc)?;
    if let Some(hdrs) = &payload.headers {
        for (k, v) in hdrs {
            if k.contains(['\r', '\n']) || v.contains(['\r', '\n']) {
                return Err(ApiError::from_rpc(LocalRpcError::InvalidPayload(
                    "headers must not contain CR/LF characters".to_string(),
                )));
            }
        }
    }

    if !(http_origin.is_some() && is_trusted_hud_origin(http_origin)) {
        match state
            .auth_store
            .evaluate_access(http_origin, None, token.as_deref(), None, false)
            .map_err(ApiError::from_rpc)?
        {
            AccessDecision::Allowed { .. } => {}
            AccessDecision::Denied { origin, reason } => {
                return Err(ApiError::from_rpc(LocalRpcError::OriginRejected {
                    origin,
                    reason,
                }));
            }
            AccessDecision::NeedsApproval { prompt } => {
                return Err(ApiError::from_rpc(LocalRpcError::OriginPendingApproval {
                    origin: prompt.origin,
                    prompt_id: prompt.prompt_id,
                }));
            }
        }
    }

    let result = state.ytdlp.prefetch(&payload.url, payload.headers.as_ref());
    Ok(Json(result))
}

async fn auth_decision_handler(
    State(state): State<RpcAppState>,
    headers: HeaderMap,
    Json(decision): Json<AuthDecisionRequest>,
) -> Result<Json<AuthDecisionResult>, ApiError> {
    let http_origin = extract_origin_header(&headers).map_err(ApiError::from_rpc)?;
    if !is_trusted_hud_origin(http_origin) {
        return Err(ApiError::from_rpc(LocalRpcError::OriginRejected {
            origin: http_origin.unwrap_or("<unknown>").to_string(),
            reason: "external web origins cannot submit authorization decisions".to_string(),
        }));
    }

    let result = state
        .auth_store
        .resolve_decision(decision)
        .map_err(ApiError::from_rpc)?;
    Ok(Json(result))
}

struct WsUpgradeContext {
    http_origin: Option<String>,
    query_origin: Option<String>,
    upgrade_token: Option<String>,
    initial_trust: Option<CallerTrust>,
    initial_origin: Option<String>,
}

async fn ws_handler(
    State(state): State<RpcAppState>,
    headers: HeaderMap,
    Query(query): Query<WsQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let http_origin = extract_origin_header(&headers)
        .map_err(ApiError::from_rpc)?
        .map(ToOwned::to_owned);
    let upgrade_token = extract_token(&headers, query.token.as_deref());

    let mut initial_trust = None;
    let mut initial_origin = None;

    if let Some(orig) = http_origin.as_deref() {
        if is_trusted_hud_origin(Some(orig)) {
            initial_trust = Some(CallerTrust::ApprovedWebOrigin {
                origin: orig.to_string(),
            });
            initial_origin = Some(orig.to_string());
        } else {
            // Validate origin syntax immediately (rejects "null", file://, malformed origins).
            let _ = parse_and_normalize_origin(orig).map_err(ApiError::from_rpc)?;
            if let Ok(decision) = state.auth_store.evaluate_access(
                Some(orig),
                query.origin.as_deref(),
                upgrade_token.as_deref(),
                None,
                false,
            ) {
                match decision {
                    AccessDecision::Allowed { trust, origin, .. } => {
                        initial_trust = Some(trust);
                        initial_origin = origin;
                    }
                    AccessDecision::Denied { origin, reason } => {
                        return Err(ApiError::from_rpc(LocalRpcError::OriginRejected {
                            origin,
                            reason,
                        }));
                    }
                    AccessDecision::NeedsApproval { .. } => {}
                }
            }
        }
    } else if let Some(tok) = upgrade_token.as_deref() {
        if let Ok(AccessDecision::Allowed { trust, origin, .. }) =
            state
                .auth_store
                .evaluate_access(None, query.origin.as_deref(), Some(tok), None, false)
        {
            initial_trust = Some(trust);
            initial_origin = origin;
        }
    }

    let ctx = WsUpgradeContext {
        http_origin,
        query_origin: query.origin,
        upgrade_token,
        initial_trust,
        initial_origin,
    };

    Ok(ws.on_upgrade(move |socket| handle_ws_connection(socket, state, ctx)))
}

async fn handle_ws_connection(mut socket: WebSocket, state: RpcAppState, ctx: WsUpgradeContext) {
    let mut authenticated = ctx.initial_trust.is_some();
    let mut _caller_trust = ctx.initial_trust;
    let mut _session_origin = ctx.initial_origin;
    let mut pending_hello_req_id: Option<String> = None;
    let mut prompt_waiter: Option<watch::Receiver<Option<AuthDecisionResult>>> = None;

    let mut event_rx = state.bridge.subscribe_events();
    let (reply_tx, mut reply_rx) = tokio::sync::mpsc::unbounded_channel::<RpcEvent>();

    let ready = RpcEvent::Ready {
        version: state.config.app_version.clone(),
        rpc_port: state.bound_port,
        authenticated,
    };
    if send_ws_event(&mut socket, &ready).await.is_err() {
        return;
    }

    loop {
        tokio::select! {
            incoming = socket.recv() => {
                let Some(Ok(msg)) = incoming else {
                    break;
                };
                match msg {
                    Message::Text(text) => {
                        let req: RpcRequest = match serde_json::from_str(text.as_str()) {
                            Ok(r) => r,
                            Err(err) => {
                                let _ = send_ws_event(&mut socket, &RpcEvent::Error {
                                    request_id: None,
                                    code: "INVALID_REQUEST".to_string(),
                                    message: format!("malformed RPC request: {err}"),
                                }).await;
                                continue;
                            }
                        };

                        match req {
                            RpcRequest::Ping { request_id } => {
                                let pong = RpcEvent::Pong {
                                    request_id,
                                    timestamp_ms: Utc::now().timestamp_millis(),
                                };
                                if send_ws_event(&mut socket, &pong).await.is_err() {
                                    break;
                                }
                            }
                            RpcRequest::Hello {
                                request_id,
                                client_name,
                                client_version: _,
                                origin,
                                token,
                            } => {
                                if client_name.trim().is_empty() {
                                    let _ = send_ws_event(&mut socket, &RpcEvent::Error {
                                        request_id,
                                        code: "INVALID_REQUEST".to_string(),
                                        message: "hello.clientName must be non-empty".to_string(),
                                    }).await;
                                    continue;
                                }

                                if authenticated {
                                    if let Some(req_id) = request_id {
                                        let _ = send_ws_event(&mut socket, &RpcEvent::Ack {
                                            request_id: req_id,
                                            ok: true,
                                        }).await;
                                    }
                                    continue;
                                }

                                let claimed = origin.or_else(|| ctx.query_origin.clone());
                                let tok = token.or_else(|| ctx.upgrade_token.clone());

                                match state.auth_store.evaluate_access(
                                    ctx.http_origin.as_deref(),
                                    claimed.as_deref(),
                                    tok.as_deref(),
                                    Some(&client_name),
                                    true,
                                ) {
                                    Ok(AccessDecision::Allowed { trust, origin, token }) => {
                                        authenticated = true;
                                        _caller_trust = Some(trust);
                                        _session_origin = origin.clone();
                                        if let Some(orig) = origin {
                                            if send_ws_event(&mut socket, &RpcEvent::AuthResult {
                                                origin: orig,
                                                approved: true,
                                                token,
                                            }).await.is_err() {
                                                break;
                                            }
                                        }
                                        if let Some(req_id) = request_id {
                                            if send_ws_event(&mut socket, &RpcEvent::Ack {
                                                request_id: req_id,
                                                ok: true,
                                            }).await.is_err() {
                                                break;
                                            }
                                        }
                                    }
                                    Ok(AccessDecision::NeedsApproval { prompt }) => {
                                        pending_hello_req_id = request_id;
                                        prompt_waiter = state.auth_store.watch_prompt(&prompt.prompt_id);
                                        if send_ws_event(&mut socket, &RpcEvent::AuthRequired {
                                            origin: prompt.origin,
                                            message: prompt.message,
                                        }).await.is_err() {
                                            break;
                                        }
                                    }
                                    Ok(AccessDecision::Denied { origin, reason }) => {
                                        let _ = send_ws_event(&mut socket, &RpcEvent::AuthResult {
                                            origin,
                                            approved: false,
                                            token: None,
                                        }).await;
                                        let _ = send_ws_event(&mut socket, &RpcEvent::Error {
                                            request_id,
                                            code: "ORIGIN_REJECTED".to_string(),
                                            message: reason,
                                        }).await;
                                    }
                                    Err(err) => {
                                        let _ = send_ws_event(&mut socket, &RpcEvent::Error {
                                            request_id,
                                            code: err.error_code().to_string(),
                                            message: err.to_string(),
                                        }).await;
                                    }
                                }
                            }
                            other => {
                                let req_id = request_id_of(&other).map(ToOwned::to_owned);
                                if !authenticated {
                                    // If a browser caller skipped `hello` and sent a command directly,
                                    // trigger an approval toast once for its HTTP Origin if unknown.
                                    if prompt_waiter.is_none() {
                                        if let Some(http_orig) = ctx.http_origin.as_deref() {
                                            if let Ok(AccessDecision::NeedsApproval { prompt }) =
                                                state.auth_store.evaluate_access(
                                                    Some(http_orig),
                                                    ctx.query_origin.as_deref(),
                                                    ctx.upgrade_token.as_deref(),
                                                    None,
                                                    true,
                                                )
                                            {
                                                prompt_waiter =
                                                    state.auth_store.watch_prompt(&prompt.prompt_id);
                                                let _ = send_ws_event(&mut socket, &RpcEvent::AuthRequired {
                                                    origin: prompt.origin,
                                                    message: prompt.message,
                                                }).await;
                                            }
                                        }
                                    }

                                    let _ = send_ws_event(&mut socket, &RpcEvent::Error {
                                        request_id: req_id,
                                        code: "UNAUTHORIZED".to_string(),
                                        message: "origin is not authorized for playback control".to_string(),
                                    }).await;
                                    continue;
                                }

                                if let RpcRequest::OpenMedia {
                                    request_id,
                                    payload,
                                    resolve_with_ytdlp,
                                } = other
                                {
                                    if let Err(err) = validate_open_media_payload(&payload, false) {
                                        let _ = send_ws_event(
                                            &mut socket,
                                            &RpcEvent::Error {
                                                request_id,
                                                code: err.error_code().to_string(),
                                                message: err.to_string(),
                                            },
                                        )
                                        .await;
                                        continue;
                                    }
                                    let state_clone = state.clone();
                                    let reply_tx = reply_tx.clone();
                                    tokio::spawn(async move {
                                        match dispatch_open_media(
                                            &state_clone,
                                            payload,
                                            resolve_with_ytdlp.unwrap_or(false),
                                        )
                                        .await
                                        {
                                            Ok(()) => {
                                                if let Some(req_id) = request_id {
                                                    let _ = reply_tx.send(RpcEvent::Ack {
                                                        request_id: req_id,
                                                        ok: true,
                                                    });
                                                }
                                            }
                                            Err(err) => {
                                                let _ = reply_tx.send(RpcEvent::Error {
                                                    request_id,
                                                    code: err.error_code().to_string(),
                                                    message: err.to_string(),
                                                });
                                            }
                                        }
                                    });
                                    continue;
                                }

                                if let Err(err) = handle_authenticated_ws_request(&mut socket, &state, other).await {
                                    if matches!(err, LocalRpcError::Io(_)) {
                                        debug!(error = %err, "WebSocket write closed");
                                    } else {
                                        let _ = send_ws_event(&mut socket, &RpcEvent::Error {
                                            request_id: req_id,
                                            code: err.error_code().to_string(),
                                            message: err.to_string(),
                                        }).await;
                                    }
                                }
                            }
                        }
                    }
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) => {}
                    Message::Binary(_) => {
                        let _ = send_ws_event(&mut socket, &RpcEvent::Error {
                            request_id: None,
                            code: "INVALID_REQUEST".to_string(),
                            message: "binary WebSocket frames are not supported".to_string(),
                        }).await;
                    }
                }
            }
            decision = wait_prompt_change(&mut prompt_waiter) => {
                prompt_waiter = None;
                let Some(decision) = decision else {
                    continue;
                };
                let auth_ev = RpcEvent::AuthResult {
                    origin: decision.origin.clone(),
                    approved: decision.approved,
                    token: decision.token.clone(),
                };
                if send_ws_event(&mut socket, &auth_ev).await.is_err() {
                    break;
                }
                if decision.approved {
                    authenticated = true;
                    _caller_trust = Some(CallerTrust::ApprovedWebOrigin {
                        origin: decision.origin.clone(),
                    });
                    _session_origin = Some(decision.origin);
                    if let Some(req_id) = pending_hello_req_id.take() {
                        if send_ws_event(&mut socket, &RpcEvent::Ack {
                            request_id: req_id,
                            ok: true,
                        }).await.is_err() {
                            break;
                        }
                    }
                } else if let Some(req_id) = pending_hello_req_id.take() {
                    let _ = send_ws_event(&mut socket, &RpcEvent::Error {
                        request_id: Some(req_id),
                        code: "AUTH_DENIED".to_string(),
                        message: "user denied origin authorization".to_string(),
                    }).await;
                }
            }
            Some(reply_ev) = reply_rx.recv() => {
                if send_ws_event(&mut socket, &reply_ev).await.is_err() {
                    break;
                }
            }
            ev = event_rx.recv() => {
                match ev {
                    Ok(rpc_ev) => {
                        if authenticated && send_ws_event(&mut socket, &rpc_ev).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "WebSocket client lagged behind RPC event broadcast");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

async fn wait_prompt_change(
    waiter: &mut Option<watch::Receiver<Option<AuthDecisionResult>>>,
) -> Option<AuthDecisionResult> {
    let Some(rx) = waiter.as_mut() else {
        return std::future::pending().await;
    };
    loop {
        if let Some(res) = rx.borrow_and_update().clone() {
            return Some(res);
        }
        if rx.changed().await.is_err() {
            return None;
        }
    }
}

async fn send_ws_event(socket: &mut WebSocket, event: &RpcEvent) -> Result<(), LocalRpcError> {
    let json = serde_json::to_string(event)?;
    socket
        .send(Message::Text(json.into()))
        .await
        .map_err(|err| LocalRpcError::Io(std::io::Error::new(std::io::ErrorKind::BrokenPipe, err)))
}

async fn send_optional_ack(
    socket: &mut WebSocket,
    request_id: Option<String>,
) -> Result<(), LocalRpcError> {
    if let Some(request_id) = request_id {
        send_ws_event(
            socket,
            &RpcEvent::Ack {
                request_id,
                ok: true,
            },
        )
        .await?;
    }
    Ok(())
}

fn request_id_of(req: &RpcRequest) -> Option<&str> {
    match req {
        RpcRequest::Hello { request_id, .. }
        | RpcRequest::Ping { request_id }
        | RpcRequest::GetState { request_id }
        | RpcRequest::OpenMedia { request_id, .. }
        | RpcRequest::SetPaused { request_id, .. }
        | RpcRequest::TogglePause { request_id }
        | RpcRequest::Seek { request_id, .. }
        | RpcRequest::FrameStep { request_id, .. }
        | RpcRequest::SetModifiers { request_id, .. }
        | RpcRequest::ResetModifiers { request_id }
        | RpcRequest::SetWindowMode { request_id, .. }
        | RpcRequest::SetOpacity { request_id, .. }
        | RpcRequest::SelectTrack { request_id, .. }
        | RpcRequest::AddSubtitle { request_id, .. }
        | RpcRequest::AddToQueue { request_id, .. }
        | RpcRequest::CloseMedia { request_id, .. } => request_id.as_deref(),
    }
}

async fn handle_authenticated_ws_request(
    socket: &mut WebSocket,
    state: &RpcAppState,
    req: RpcRequest,
) -> Result<(), LocalRpcError> {
    match req {
        RpcRequest::Hello { .. } | RpcRequest::Ping { .. } => Ok(()),
        RpcRequest::GetState { .. } => {
            let playback = state.bridge.state().await?;
            send_ws_event(socket, &RpcEvent::State { state: playback }).await
        }
        RpcRequest::OpenMedia {
            request_id,
            payload,
            resolve_with_ytdlp,
        } => {
            dispatch_open_media(state, payload, resolve_with_ytdlp.unwrap_or(false)).await?;
            send_optional_ack(socket, request_id).await
        }
        RpcRequest::AddToQueue {
            request_id,
            payload,
            resolve_with_ytdlp,
            play_next,
            thumbnail_url,
            duration_sec,
        } => {
            validate_open_media_payload(&payload, false)?;
            let clean_thumb = thumbnail_url
                .as_deref()
                .and_then(sanitize_http_thumbnail_url);
            let clean_dur = duration_sec.and_then(sanitize_duration_sec);
            let _ = state
                .bridge
                .add_to_queue(
                    payload,
                    resolve_with_ytdlp,
                    play_next,
                    clean_thumb,
                    clean_dur,
                )
                .await?;
            send_optional_ack(socket, request_id).await
        }
        RpcRequest::SetPaused { request_id, paused } => {
            state.bridge.set_paused(paused).await?;
            send_optional_ack(socket, request_id).await
        }
        RpcRequest::TogglePause { request_id } => {
            let _ = state.bridge.toggle_pause().await?;
            send_optional_ack(socket, request_id).await
        }
        RpcRequest::Seek {
            request_id,
            time_sec,
            relative,
        } => {
            let rel = relative.unwrap_or(false);
            if !time_sec.is_finite() {
                return Err(LocalRpcError::InvalidRequest(
                    "seek.timeSec must be a finite number".to_string(),
                ));
            }
            if !rel && time_sec < 0.0 {
                return Err(LocalRpcError::InvalidRequest(
                    "seek.timeSec must be >= 0 for absolute seeks".to_string(),
                ));
            }
            state.bridge.seek(time_sec, rel).await?;
            send_optional_ack(socket, request_id).await
        }
        RpcRequest::FrameStep {
            request_id,
            direction,
        } => {
            state.bridge.frame_step(direction).await?;
            send_optional_ack(socket, request_id).await
        }
        RpcRequest::SetModifiers {
            request_id,
            modifiers,
        } => {
            validate_partial_modifiers(&modifiers)?;
            let _ = state.bridge.apply_modifiers(modifiers).await?;
            send_optional_ack(socket, request_id).await
        }
        RpcRequest::ResetModifiers { request_id } => {
            let _ = state.bridge.reset_modifiers().await?;
            send_optional_ack(socket, request_id).await
        }
        RpcRequest::SetWindowMode { request_id, mode } => {
            state.bridge.set_window_mode(mode).await?;
            send_optional_ack(socket, request_id).await
        }
        RpcRequest::SetOpacity {
            request_id,
            opacity,
        } => {
            state.bridge.set_opacity(opacity).await?;
            send_optional_ack(socket, request_id).await
        }
        RpcRequest::SelectTrack {
            request_id,
            track_type,
            track_id,
        } => {
            state.bridge.select_track(track_type, track_id).await?;
            send_optional_ack(socket, request_id).await
        }
        RpcRequest::AddSubtitle {
            request_id,
            subtitle,
        } => {
            validate_subtitle_for_rpc(&subtitle)?;
            state.bridge.add_subtitle(subtitle).await?;
            send_optional_ack(socket, request_id).await
        }
        RpcRequest::CloseMedia {
            request_id,
            exit_app,
        } => {
            if exit_app {
                state.bridge.exit_app().await?;
            } else {
                state.bridge.close_media().await?;
            }
            send_optional_ack(socket, request_id).await
        }
    }
}

async fn dispatch_open_media(
    state: &RpcAppState,
    payload: OpenMediaPayload,
    resolve_with_ytdlp: bool,
) -> Result<(), LocalRpcError> {
    validate_open_media_payload(&payload, false)?;

    if resolve_with_ytdlp && !is_direct_stream_url(&payload.url) {
        let resolved = state
            .ytdlp
            .extract(&payload.url, payload.headers.as_ref())
            .await?;
        validate_media_url(&resolved.video_url, "ytdlp.videoUrl", false)?;
        if let Some(audio) = &resolved.audio_url {
            validate_media_url(audio, "ytdlp.audioUrl", false)?;
        }
        state.bridge.open_ytdlp_media(payload, resolved).await
    } else {
        state.bridge.open_media(payload).await
    }
}

fn validate_subtitle_for_rpc(sub: &SubtitleInput) -> Result<(), LocalRpcError> {
    validate_media_url(&sub.url, "subtitle.url", false)?;
    if sub.lang.trim().is_empty() {
        return Err(LocalRpcError::InvalidPayload(
            "subtitle.lang must be non-empty".to_string(),
        ));
    }
    if sub.label.trim().is_empty() {
        return Err(LocalRpcError::InvalidPayload(
            "subtitle.label must be non-empty".to_string(),
        ));
    }
    Ok(())
}

fn check_range(val: f64, min: f64, max: f64, name: &str) -> Result<(), LocalRpcError> {
    if !val.is_finite() || !(min..=max).contains(&val) {
        return Err(LocalRpcError::InvalidRequest(format!(
            "{name} must be between {min} and {max}"
        )));
    }
    Ok(())
}

fn validate_partial_modifiers(patch: &PartialVideoModifiers) -> Result<(), LocalRpcError> {
    if let Some(speed) = patch.speed {
        check_range(speed, SPEED_MIN, SPEED_MAX, "speed")?;
    }
    if let Some(ss) = &patch.silence_skip {
        if let Some(db) = ss.threshold_db {
            check_range(db, -90.0, 0.0, "silenceSkip.thresholdDb")?;
        }
        if let Some(min_sec) = ss.min_silence_sec {
            if !min_sec.is_finite() || min_sec <= 0.0 || min_sec > 30.0 {
                return Err(LocalRpcError::InvalidRequest(
                    "silenceSkip.minSilenceSec must be > 0 and <= 30".to_string(),
                ));
            }
        }
        if let Some(skip_speed) = ss.skip_speed {
            check_range(skip_speed, 0.5, 16.0, "silenceSkip.skipSpeed")?;
        }
    }
    if let Some(zoom) = patch.zoom {
        check_range(zoom, -5.0, 5.0, "zoom")?;
    }
    if let Some(pan_x) = patch.pan_x {
        check_range(pan_x, -5.0, 5.0, "panX")?;
    }
    if let Some(pan_y) = patch.pan_y {
        check_range(pan_y, -5.0, 5.0, "panY")?;
    }
    if let Some(CropSetting::Rect(rect)) = patch.crop {
        if rect.w == 0 || rect.h == 0 {
            return Err(LocalRpcError::InvalidRequest(
                "crop.w and crop.h must be > 0".to_string(),
            ));
        }
    }
    if let Some(aspect) = &patch.aspect_override {
        if aspect.trim().is_empty() {
            return Err(LocalRpcError::InvalidRequest(
                "aspectOverride must be non-empty".to_string(),
            ));
        }
    }
    if let Some(deg) = patch.rotate_deg {
        if !deg.is_finite() || !(0.0..360.0).contains(&deg) {
            return Err(LocalRpcError::InvalidRequest(
                "rotateDeg must be >= 0 and < 360".to_string(),
            ));
        }
    }
    if let Some(c) = &patch.color {
        if let Some(v) = c.brightness {
            check_range(v, -100.0, 100.0, "color.brightness")?;
        }
        if let Some(v) = c.contrast {
            check_range(v, -100.0, 100.0, "color.contrast")?;
        }
        if let Some(v) = c.saturation {
            check_range(v, -100.0, 100.0, "color.saturation")?;
        }
        if let Some(v) = c.gamma {
            check_range(v, -100.0, 100.0, "color.gamma")?;
        }
        if let Some(v) = c.hue {
            check_range(v, -100.0, 100.0, "color.hue")?;
        }
    }
    if let Some(sharpen) = patch.sharpen {
        check_range(sharpen, 0.0, 5.0, "sharpen")?;
    }
    if let Some(audio) = &patch.audio {
        if let Some(vol) = audio.volume {
            check_range(vol, VOLUME_MIN, VOLUME_MAX, "audio.volume")?;
        }
        if let Some(bands) = audio.eq_bands_db {
            for (idx, db) in bands.into_iter().enumerate() {
                check_range(db, -24.0, 24.0, &format!("audio.eqBandsDb[{idx}]"))?;
            }
        }
        if let Some(delay) = audio.delay_ms {
            check_range(delay, -10_000.0, 10_000.0, "audio.delayMs")?;
        }
    }
    if let Some(sub_delay) = patch.sub_delay_ms {
        check_range(sub_delay, -60_000.0, 60_000.0, "subDelayMs")?;
    }
    if let Some(sub) = &patch.subtitle {
        if let Some(scale) = sub.scale {
            check_range(
                scale,
                mpv_bridge::SUB_SCALE_MIN,
                mpv_bridge::SUB_SCALE_MAX,
                "subtitle.scale",
            )?;
        }
        if let Some(pos) = sub.pos {
            check_range(pos, 0.0, 150.0, "subtitle.pos")?;
        }
        if let Some(bg_opacity) = sub.bg_opacity {
            check_range(bg_opacity, 0.0, 1.0, "subtitle.bgOpacity")?;
        }
        if let Some(outline_size) = sub.outline_size {
            check_range(outline_size, 0.0, 10.0, "subtitle.outlineSize")?;
        }
        if let Some(secondary_pos) = sub.secondary_pos {
            check_range(secondary_pos, 0.0, 150.0, "subtitle.secondaryPos")?;
        }
        for (field, raw) in [
            ("subtitle.color", sub.color.as_deref()),
            ("subtitle.outlineColor", sub.outline_color.as_deref()),
        ] {
            if let Some(color) = raw {
                let hex = color.trim().strip_prefix('#').unwrap_or(color.trim());
                if !((hex.len() == 6 || hex.len() == 8)
                    && hex.chars().all(|c| c.is_ascii_hexdigit()))
                {
                    return Err(LocalRpcError::InvalidRequest(format!(
                        "{field} must be a valid #RRGGBB or #AARRGGBB hex color"
                    )));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AuthConfig;
    use mpv_bridge::MockMpvEngine;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    /// Minimal RFC 6455 test client over `tokio::net::TcpStream` using the standard
    /// `dGhlIHNhbXBsZSBub25jZQ==` -> `s3pPLMBiTxaQ9kYGzzhZRbK+xOo=` handshake vector.
    struct WsTestClient {
        stream: TcpStream,
        buf: Vec<u8>,
    }

    impl WsTestClient {
        async fn connect(
            addr: SocketAddr,
            origin: Option<&str>,
            token: Option<&str>,
        ) -> Result<Self, (u16, String)> {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            let mut req = format!(
                "GET /v1/ws HTTP/1.1\r\n\
                 Host: 127.0.0.1:{}\r\n\
                 Upgrade: websocket\r\n\
                 Connection: Upgrade\r\n\
                 Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
                 Sec-WebSocket-Version: 13\r\n",
                addr.port()
            );
            if let Some(orig) = origin {
                req.push_str(&format!("Origin: {orig}\r\n"));
            }
            if let Some(tok) = token {
                req.push_str(&format!("X-FloatPlay-Token: {tok}\r\n"));
            }
            req.push_str("\r\n");

            stream.write_all(req.as_bytes()).await.unwrap();

            let mut buf = Vec::new();
            let header_end = loop {
                let mut tmp = [0u8; 1024];
                let n = stream.read(&mut tmp).await.unwrap();
                assert!(n > 0, "unexpected EOF reading WS upgrade headers");
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };

            let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
            let remainder = buf.split_off(header_end);
            let status_line = header_text.lines().next().unwrap_or_default();
            let status_code: u16 = status_line
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);

            if status_code != 101 {
                return Err((status_code, header_text));
            }

            assert!(
                header_text.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
                "missing expected Sec-WebSocket-Accept header: {header_text}"
            );

            Ok(Self {
                stream,
                buf: remainder,
            })
        }

        async fn send_request(&mut self, req: &RpcRequest) {
            let payload = serde_json::to_vec(req).unwrap();
            let mut frame = Vec::with_capacity(payload.len() + 14);
            frame.push(0x81); // FIN + text frame
            if payload.len() <= 125 {
                frame.push(0x80 | (payload.len() as u8));
            } else if payload.len() <= 65_535 {
                frame.push(0x80 | 126);
                frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            } else {
                frame.push(0x80 | 127);
                frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
            }
            let mask = [0x37, 0xfa, 0x21, 0x3d];
            frame.extend_from_slice(&mask);
            for (i, byte) in payload.iter().enumerate() {
                frame.push(byte ^ mask[i % 4]);
            }
            self.stream.write_all(&frame).await.unwrap();
        }

        async fn read_exact_bytes(&mut self, n: usize) -> Vec<u8> {
            while self.buf.len() < n {
                let mut tmp = [0u8; 2048];
                let read = self.stream.read(&mut tmp).await.unwrap();
                assert!(read > 0, "unexpected WebSocket EOF");
                self.buf.extend_from_slice(&tmp[..read]);
            }
            let out = self.buf[..n].to_vec();
            self.buf.drain(..n);
            out
        }

        async fn recv_event(&mut self) -> RpcEvent {
            tokio::time::timeout(Duration::from_secs(5), self.recv_event_inner())
                .await
                .expect("timed out waiting for WebSocket RpcEvent")
        }

        async fn recv_event_inner(&mut self) -> RpcEvent {
            loop {
                let hdr = self.read_exact_bytes(2).await;
                let opcode = hdr[0] & 0x0F;
                let masked = (hdr[1] & 0x80) != 0;
                let len7 = hdr[1] & 0x7F;
                let len: usize = match len7 {
                    126 => {
                        let b = self.read_exact_bytes(2).await;
                        u16::from_be_bytes([b[0], b[1]]) as usize
                    }
                    127 => {
                        let b = self.read_exact_bytes(8).await;
                        u64::from_be_bytes(b.try_into().unwrap()) as usize
                    }
                    n => n as usize,
                };
                let mask = if masked {
                    Some(self.read_exact_bytes(4).await)
                } else {
                    None
                };
                let mut payload = self.read_exact_bytes(len).await;
                if let Some(m) = mask {
                    for (i, byte) in payload.iter_mut().enumerate() {
                        *byte ^= m[i % 4];
                    }
                }

                match opcode {
                    0x1 => {
                        let text = String::from_utf8(payload).unwrap();
                        return serde_json::from_str(&text).unwrap();
                    }
                    0x9 => {
                        // Ping -> send masked Pong
                        let mut pong = vec![0x8A, 0x80 | (payload.len() as u8), 1, 2, 3, 4];
                        for (i, b) in payload.iter().enumerate() {
                            pong.push(b ^ [1, 2, 3, 4][i % 4]);
                        }
                        self.stream.write_all(&pong).await.unwrap();
                    }
                    other => panic!("unexpected WS opcode {other:#x}"),
                }
            }
        }
    }

    async fn spawn_test_server(
        auth_config: AuthConfig,
    ) -> (RpcServerHandle, Arc<MockMpvEngine>, OriginAuthStore) {
        let engine = Arc::new(MockMpvEngine::new());
        let bridge: Arc<dyn PlayerControlBridge> =
            Arc::new(EngineBridgeAdapter::new(engine.clone()));
        let auth_store = OriginAuthStore::in_memory(auth_config);
        let ytdlp = Arc::new(YtDlpManager::system_only());
        let handle = spawn_rpc_server(
            RpcServerConfig::for_testing(),
            bridge,
            auth_store.clone(),
            ytdlp,
        )
        .await
        .unwrap();
        (handle, engine, auth_store)
    }

    #[tokio::test]
    async fn http_health_cors_origin_prompt_decision_and_file_blocking() {
        let auth_cfg = AuthConfig::default()
            .with_paired_extension_id("pairedextid123")
            .with_paired_extension_token("ext-shared-secret");
        let (handle, engine, auth_store) = spawn_test_server(auth_cfg).await;
        let mut prompt_rx = auth_store.subscribe_prompts();
        let client = reqwest::Client::new();

        // 1. Health endpoint succeeds and returns bound loopback port.
        let health: HealthResponse = client
            .get(format!("{}/v1/health", handle.http_url()))
            .header(header::ORIGIN, "https://unapproved.example")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(health.ok);
        assert_eq!(health.port, handle.port());
        assert!(health.idle);

        // 2. Paired extension auto-trusts and opens HTTPS stream via POST /v1/open.
        let open_ext = client
            .post(format!("{}/v1/open", handle.http_url()))
            .header(header::ORIGIN, "chrome-extension://pairedextid123")
            .json(&serde_json::json!({
                "url": "https://cdn.example.com/master.m3u8",
                "title": "Paired Ext Video",
                "startTimeSec": 12.0
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(open_ext.status(), StatusCode::OK);
        assert_eq!(
            engine.state().await.media.as_ref().unwrap().url,
            "https://cdn.example.com/master.m3u8"
        );

        // 3. Even a paired extension is strictly forbidden from opening file:// URLs over RPC.
        let file_resp = client
            .post(format!("{}/v1/open", handle.http_url()))
            .header(header::ORIGIN, "chrome-extension://pairedextid123")
            .json(&serde_json::json!({
                "url": "file:///C:/Windows/System32/drivers/etc/hosts"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(file_resp.status(), StatusCode::FORBIDDEN);
        let file_err: serde_json::Value = file_resp.json().await.unwrap();
        assert_eq!(file_err["code"], "FILE_URL_FORBIDDEN");

        // 4. Unknown web origin triggers a 1-time HUD AuthPrompt and blocks until approved.
        let unknown_resp = client
            .post(format!("{}/v1/open", handle.http_url()))
            .header(header::ORIGIN, "https://partner.example.org")
            .json(&serde_json::json!({
                "url": "https://partner.example.org/video.mp4"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(unknown_resp.status(), StatusCode::FORBIDDEN);
        let err_json: serde_json::Value = unknown_resp.json().await.unwrap();
        assert_eq!(err_json["code"], "AUTH_REQUIRED");

        let prompt = prompt_rx.recv().await.unwrap();
        assert_eq!(prompt.domain, "partner.example.org");

        // 5. External web origin CANNOT self-approve on /v1/auth/decision.
        let forged_decision = client
            .post(format!("{}/v1/auth/decision", handle.http_url()))
            .header(header::ORIGIN, "https://partner.example.org")
            .json(&serde_json::json!({
                "promptId": prompt.prompt_id,
                "approved": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(forged_decision.status(), StatusCode::FORBIDDEN);

        // 6. Local desktop HUD approves prompt -> persisted token issued -> /v1/state & /v1/open succeed.
        let hud_decision: AuthDecisionResult = client
            .post(format!("{}/v1/auth/decision", handle.http_url()))
            .json(&serde_json::json!({
                "promptId": prompt.prompt_id,
                "approved": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(hud_decision.approved);
        let issued_tok = hud_decision.token.unwrap();

        let state_resp = client
            .get(format!("{}/v1/state", handle.http_url()))
            .header(header::ORIGIN, "https://partner.example.org")
            .header("x-floatplay-token", &issued_tok)
            .send()
            .await
            .unwrap();
        assert_eq!(state_resp.status(), StatusCode::OK);
        assert!(state_resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_some());

        handle.stop().await;
    }

    #[tokio::test]
    async fn websocket_handshake_approval_commands_and_live_event_broadcast() {
        let (handle, engine, auth_store) = spawn_test_server(AuthConfig::default()).await;
        let mut prompt_rx = auth_store.subscribe_prompts();

        // 1. Null origin must be rejected before WS upgrade.
        let rejected = WsTestClient::connect(handle.addr(), Some("null"), None).await;
        assert!(matches!(rejected, Err((403, _))));

        // 2. Unknown https:// origin upgrades unauthenticated, sends hello -> authRequired -> approved -> authResult.
        let mut ws = WsTestClient::connect(handle.addr(), Some("https://cinema.example"), None)
            .await
            .unwrap();

        let ready = ws.recv_event().await;
        assert!(matches!(
            ready,
            RpcEvent::Ready {
                authenticated: false,
                ..
            }
        ));

        ws.send_request(&RpcRequest::Hello {
            request_id: Some("hello-1".to_string()),
            client_name: "Cinema Web".to_string(),
            client_version: Some("1.0.0".to_string()),
            origin: Some("https://cinema.example".to_string()),
            token: None,
        })
        .await;

        let auth_req = ws.recv_event().await;
        assert!(matches!(
            auth_req,
            RpcEvent::AuthRequired { ref origin, .. } if origin == "https://cinema.example"
        ));

        // Unauthenticated playback command must be rejected with UNAUTHORIZED.
        ws.send_request(&RpcRequest::SetPaused {
            request_id: Some("premature-1".to_string()),
            paused: true,
        })
        .await;
        let unauth_err = ws.recv_event().await;
        assert!(matches!(
            unauth_err,
            RpcEvent::Error { ref code, .. } if code == "UNAUTHORIZED"
        ));

        let prompt = prompt_rx.recv().await.unwrap();
        auth_store
            .resolve_decision(AuthDecisionRequest {
                prompt_id: Some(prompt.prompt_id),
                origin: None,
                approved: true,
                remember: false,
            })
            .unwrap();

        let auth_res = ws.recv_event().await;
        assert!(matches!(
            auth_res,
            RpcEvent::AuthResult {
                approved: true,
                token: Some(_),
                ..
            }
        ));
        let hello_ack = ws.recv_event().await;
        assert_eq!(
            hello_ack,
            RpcEvent::Ack {
                request_id: "hello-1".to_string(),
                ok: true
            }
        );

        // 3. Ping / Pong works.
        ws.send_request(&RpcRequest::Ping {
            request_id: Some("ping-1".to_string()),
        })
        .await;
        assert!(matches!(
            ws.recv_event().await,
            RpcEvent::Pong {
                request_id: Some(ref id),
                ..
            } if id == "ping-1"
        ));

        // 4. file:// over WS openMedia is rejected even after origin approval.
        ws.send_request(&RpcRequest::OpenMedia {
            request_id: Some("open-file".to_string()),
            payload: OpenMediaPayload {
                url: "file:///C:/secret.mkv".to_string(),
                ..Default::default()
            },
            resolve_with_ytdlp: Some(false),
        })
        .await;
        assert!(matches!(
            ws.recv_event().await,
            RpcEvent::Error {
                request_id: Some(ref id),
                ref code,
                ..
            } if id == "open-file" && code == "FILE_URL_FORBIDDEN"
        ));

        // 5. Open HTTPS stream, modify speed/opacity/mode, simulate timePos, and closeMedia.
        ws.send_request(&RpcRequest::OpenMedia {
            request_id: Some("open-1".to_string()),
            payload: OpenMediaPayload {
                url: "https://cdn.cinema.example/movie.m3u8".to_string(),
                title: Some("Movie Night".to_string()),
                start_time_sec: Some(15.0),
                ..Default::default()
            },
            resolve_with_ytdlp: Some(false),
        })
        .await;

        let mut saw_open_ack = false;
        let mut saw_state = false;
        for _ in 0..4 {
            match ws.recv_event().await {
                RpcEvent::Ack {
                    request_id,
                    ok: true,
                } if request_id == "open-1" => {
                    saw_open_ack = true;
                }
                RpcEvent::State { state } if !state.idle => {
                    saw_state = true;
                }
                RpcEvent::TracksChanged { .. } => {}
                other => panic!("unexpected event during open: {other:?}"),
            }
            if saw_open_ack && saw_state {
                break;
            }
        }
        assert!(saw_open_ack && saw_state);

        ws.send_request(&RpcRequest::SetModifiers {
            request_id: Some("mod-1".to_string()),
            modifiers: PartialVideoModifiers {
                speed: Some(1.75),
                ..Default::default()
            },
        })
        .await;
        ws.send_request(&RpcRequest::SetWindowMode {
            request_id: Some("mode-1".to_string()),
            mode: WindowMode::Standard,
        })
        .await;
        ws.send_request(&RpcRequest::SetOpacity {
            request_id: Some("op-1".to_string()),
            opacity: 0.75,
        })
        .await;
        engine.simulate_time_pos(42.5, Some(300.0));
        ws.send_request(&RpcRequest::CloseMedia {
            request_id: Some("close-1".to_string()),
            exit_app: false,
        })
        .await;

        let mut saw_speed = false;
        let mut saw_mode = false;
        let mut saw_time = false;
        let mut saw_closed = false;
        for _ in 0..32 {
            match ws.recv_event().await {
                RpcEvent::Speed { speed, .. } if (speed - 1.75).abs() < f64::EPSILON => {
                    saw_speed = true;
                }
                RpcEvent::WindowModeChanged {
                    mode: WindowMode::Standard,
                } => {
                    saw_mode = true;
                }
                RpcEvent::TimePos { time_pos_sec, .. }
                    if (time_pos_sec - 42.5).abs() < f64::EPSILON =>
                {
                    saw_time = true;
                }
                RpcEvent::Closed {
                    last_time_pos_sec, ..
                } if (last_time_pos_sec - 42.5).abs() < f64::EPSILON => {
                    saw_closed = true;
                }
                _ => {}
            }
            if saw_speed && saw_mode && saw_time && saw_closed {
                break;
            }
        }
        assert!(saw_speed && saw_mode && saw_time && saw_closed);

        handle.stop().await;
    }

    #[tokio::test]
    async fn ws_covers_all_playback_commands_and_ytdlp_resolution() {
        let dir = std::env::temp_dir().join(format!(
            "floatplay_rpc_ytdlp_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let fixture_path = dir.join("fixture.json");
        std::fs::write(
            &fixture_path,
            r#"{
                "id": "dQw4w9WgXcQ",
                "title": "Resolved Web Page Video",
                "extractor_key": "Youtube",
                "webpage_url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "http_headers": { "User-Agent": "YtDlpTest/1.0" },
                "requested_formats": [
                    { "url": "https://rr1.googlevideo.com/v.webm", "vcodec": "vp9", "acodec": "none" },
                    { "url": "https://rr1.googlevideo.com/a.webm", "vcodec": "none", "acodec": "opus" }
                ],
                "subtitles": {
                    "en": [{ "ext": "vtt", "url": "https://subs.example/yt.vtt", "name": "English" }]
                }
            }"#,
        )
        .unwrap();

        #[cfg(windows)]
        let script_path = {
            let p = dir.join("yt-dlp.cmd");
            let body = format!("@echo off\r\ntype \"{}\"\r\n", fixture_path.display());
            std::fs::write(&p, body).unwrap();
            p
        };
        #[cfg(not(windows))]
        let script_path = {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.join("yt-dlp");
            let body = format!("#!/bin/sh\ncat \"{}\"\n", fixture_path.display());
            std::fs::write(&p, body).unwrap();
            let mut perms = std::fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap();
            p
        };

        let engine = Arc::new(MockMpvEngine::new());
        let bridge: Arc<dyn PlayerControlBridge> =
            Arc::new(EngineBridgeAdapter::new(engine.clone()));
        let auth_store =
            OriginAuthStore::in_memory(AuthConfig::default().with_paired_extension_token("tok-1"));
        let ytdlp = Arc::new(
            YtDlpManager::system_only()
                .with_binary_path(&script_path)
                .with_native_innertube(false),
        );

        let handle = spawn_rpc_server(RpcServerConfig::for_testing(), bridge, auth_store, ytdlp)
            .await
            .unwrap();

        let mut ws = WsTestClient::connect(handle.addr(), None, Some("tok-1"))
            .await
            .unwrap();
        let ready = ws.recv_event().await;
        assert!(matches!(
            ready,
            RpcEvent::Ready {
                authenticated: true,
                ..
            }
        ));

        // Open with resolveWithYtdlp = true
        ws.send_request(&RpcRequest::OpenMedia {
            request_id: Some("yt-1".to_string()),
            payload: OpenMediaPayload {
                url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
                start_time_sec: Some(25.0),
                source_origin: Some("youtube.com".to_string()),
                ..Default::default()
            },
            resolve_with_ytdlp: Some(true),
        })
        .await;

        let mut ack_yt = false;
        for _ in 0..8 {
            if let RpcEvent::Ack {
                request_id,
                ok: true,
            } = ws.recv_event().await
            {
                if request_id == "yt-1" {
                    ack_yt = true;
                    break;
                }
            }
        }
        assert!(ack_yt);

        let st = engine.state().await;
        assert_eq!(
            st.media.as_ref().unwrap().url,
            "https://rr1.googlevideo.com/v.webm"
        );
        assert_eq!(st.time_pos_sec, 25.0);
        assert_eq!(
            st.media
                .as_ref()
                .unwrap()
                .headers
                .as_ref()
                .and_then(|h| h.get("User-Agent"))
                .map(String::as_str),
            Some("YtDlpTest/1.0")
        );

        // Exercise remaining RPC commands: setPaused, togglePause, seek, frameStep, selectTrack,
        // addSubtitle (plus file:// rejection), resetModifiers, getState.
        ws.send_request(&RpcRequest::SetPaused {
            request_id: Some("p1".to_string()),
            paused: true,
        })
        .await;
        ws.send_request(&RpcRequest::TogglePause {
            request_id: Some("p2".to_string()),
        })
        .await;
        ws.send_request(&RpcRequest::Seek {
            request_id: Some("s1".to_string()),
            time_sec: 10.0,
            relative: Some(true),
        })
        .await;
        ws.send_request(&RpcRequest::FrameStep {
            request_id: Some("fs1".to_string()),
            direction: FrameStepDirection::Forward,
        })
        .await;
        ws.send_request(&RpcRequest::SelectTrack {
            request_id: Some("tr1".to_string()),
            track_type: TrackType::Audio,
            track_id: Some(1),
        })
        .await;
        ws.send_request(&RpcRequest::AddSubtitle {
            request_id: Some("sub-bad".to_string()),
            subtitle: SubtitleInput {
                url: "file:///C:/evil.srt".to_string(),
                lang: "eng".to_string(),
                label: "Evil".to_string(),
                is_default: None,
                source: None,
            },
        })
        .await;
        ws.send_request(&RpcRequest::AddSubtitle {
            request_id: Some("sub-ok".to_string()),
            subtitle: SubtitleInput {
                url: "https://subs.example/extra.srt".to_string(),
                lang: "spa".to_string(),
                label: "Spanish".to_string(),
                is_default: Some(true),
                source: None,
            },
        })
        .await;
        ws.send_request(&RpcRequest::ResetModifiers {
            request_id: Some("rst1".to_string()),
        })
        .await;
        ws.send_request(&RpcRequest::GetState {
            request_id: Some("gs1".to_string()),
        })
        .await;

        let mut saw_sub_err = false;
        let mut saw_sub_ok = false;
        let mut saw_final_state = false;
        for _ in 0..40 {
            match ws.recv_event().await {
                RpcEvent::Error {
                    request_id: Some(id),
                    code,
                    ..
                } if id == "sub-bad" && code == "FILE_URL_FORBIDDEN" => {
                    saw_sub_err = true;
                }
                RpcEvent::Ack {
                    request_id,
                    ok: true,
                } if request_id == "sub-ok" => {
                    saw_sub_ok = true;
                }
                RpcEvent::State { state }
                    if state
                        .tracks
                        .iter()
                        .any(|t| t.title.as_deref() == Some("Spanish")) =>
                {
                    saw_final_state = true;
                }
                _ => {}
            }
            if saw_sub_err && saw_sub_ok && saw_final_state {
                break;
            }
        }
        assert!(saw_sub_err && saw_sub_ok && saw_final_state);

        handle.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_open_body_accepts_both_direct_and_wrapped_json() {
        let direct: HttpOpenBody = serde_json::from_str(
            r#"{"url":"https://example.com/a.mp4","title":"Direct","resolveWithYtdlp":true}"#,
        )
        .unwrap();
        match direct {
            HttpOpenBody::Direct {
                payload,
                resolve_with_ytdlp,
            } => {
                assert_eq!(payload.url, "https://example.com/a.mp4");
                assert_eq!(payload.title.as_deref(), Some("Direct"));
                assert_eq!(resolve_with_ytdlp, Some(true));
            }
            other => panic!("expected Direct, got {other:?}"),
        }

        let wrapped: HttpOpenBody = serde_json::from_str(
            r#"{"payload":{"url":"https://example.com/b.m3u8","startTimeSec":42},"resolveWithYtdlp":false}"#,
        )
        .unwrap();
        match wrapped {
            HttpOpenBody::Wrapped {
                payload,
                resolve_with_ytdlp,
            } => {
                assert_eq!(payload.url, "https://example.com/b.m3u8");
                assert_eq!(payload.start_time_sec, Some(42.0));
                assert_eq!(resolve_with_ytdlp, Some(false));
            }
            other => panic!("expected Wrapped, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn direct_stream_urls_bypass_ytdlp_in_http_and_ws_with_fast_dispatch() {
        let missing_bin = std::env::temp_dir().join(format!(
            "floatplay_nonexistent_ytdlp_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let engine = Arc::new(MockMpvEngine::new());
        let bridge: Arc<dyn PlayerControlBridge> =
            Arc::new(EngineBridgeAdapter::new(engine.clone()));
        let auth_store = OriginAuthStore::in_memory(
            AuthConfig::default().with_paired_extension_token("fast-tok"),
        );
        // Point YtDlpManager at a nonexistent binary so any yt-dlp invocation would fail.
        let ytdlp = Arc::new(YtDlpManager::system_only().with_binary_path(&missing_bin));

        let handle = spawn_rpc_server(RpcServerConfig::for_testing(), bridge, auth_store, ytdlp)
            .await
            .unwrap();

        let client = reqwest::Client::new();
        let t_http = std::time::Instant::now();
        let http_resp = client
            .post(format!("{}/v1/open", handle.http_url()))
            .header("x-floatplay-token", "fast-tok")
            .json(&serde_json::json!({
                "url": "https://cdn.example.com/live/master.m3u8?token=abc",
                "title": "HLS Direct Stream",
                "resolveWithYtdlp": true
            }))
            .send()
            .await
            .unwrap();
        let http_elapsed = t_http.elapsed();
        assert_eq!(http_resp.status(), StatusCode::OK);
        assert_eq!(
            engine.state().await.media.as_ref().unwrap().url,
            "https://cdn.example.com/live/master.m3u8?token=abc"
        );
        assert!(
            http_elapsed < Duration::from_millis(500),
            "HTTP direct stream dispatch took {http_elapsed:?}"
        );

        let mut ws = WsTestClient::connect(handle.addr(), None, Some("fast-tok"))
            .await
            .unwrap();
        assert!(matches!(
            ws.recv_event().await,
            RpcEvent::Ready {
                authenticated: true,
                ..
            }
        ));

        let t_ws = std::time::Instant::now();
        ws.send_request(&RpcRequest::OpenMedia {
            request_id: Some("stremio-direct".to_string()),
            payload: OpenMediaPayload {
                url: "http://127.0.0.1:11470/0123456789abcdef0123456789abcdef01234567/0"
                    .to_string(),
                title: Some("Stremio Stream".to_string()),
                ..Default::default()
            },
            resolve_with_ytdlp: Some(true),
        })
        .await;

        let mut acked = false;
        for _ in 0..8 {
            if let RpcEvent::Ack {
                request_id,
                ok: true,
            } = ws.recv_event().await
            {
                if request_id == "stremio-direct" {
                    acked = true;
                    break;
                }
            }
        }
        let ws_elapsed = t_ws.elapsed();
        assert!(acked);
        assert_eq!(
            engine.state().await.media.as_ref().unwrap().url,
            "http://127.0.0.1:11470/0123456789abcdef0123456789abcdef01234567/0"
        );
        assert!(
            ws_elapsed < Duration::from_millis(500),
            "WS direct stream dispatch took {ws_elapsed:?}"
        );

        eprintln!(
            "[bench][local-rpc] direct-stream bypass dispatch: http={:.3}ms, ws={:.3}ms",
            http_elapsed.as_secs_f64() * 1000.0,
            ws_elapsed.as_secs_f64() * 1000.0,
        );

        handle.stop().await;
    }

    #[tokio::test]
    async fn http_prefetch_warms_youtube_cache_and_enforces_auth_boundary() {
        use axum::routing::post;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = listener.local_addr().unwrap();
        let mock_app = Router::new().route(
            "/youtubei/v1/player",
            post(move || {
                let hits = Arc::clone(&hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Json(serde_json::json!({
                        "playabilityStatus": { "status": "OK" },
                        "videoDetails": {
                            "videoId": "dQw4w9WgXcQ",
                            "title": "Prefetched Video",
                            "lengthSeconds": "120",
                            "isLive": false
                        },
                        "streamingData": {
                            "adaptiveFormats": [
                                {
                                    "url": "https://rr1.googlevideo.com/prefetched_v.mp4",
                                    "mimeType": "video/mp4",
                                    "height": 1080,
                                    "bitrate": 2000000
                                },
                                {
                                    "url": "https://rr1.googlevideo.com/prefetched_a.m4a",
                                    "mimeType": "audio/mp4",
                                    "averageBitrate": 128000
                                }
                            ]
                        },
                        "captions": {
                            "playerCaptionsTracklistRenderer": {
                                "captionTracks": [
                                    {
                                        "baseUrl": "https://www.youtube.com/api/timedtext?v=dQw4w9WgXcQ&lang=en",
                                        "languageCode": "en",
                                        "name": { "simpleText": "English" }
                                    }
                                ]
                            }
                        }
                    }))
                }
            }),
        );
        let mock_task = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let engine = Arc::new(MockMpvEngine::new());
        let bridge: Arc<dyn PlayerControlBridge> =
            Arc::new(EngineBridgeAdapter::new(engine.clone()));
        let auth_store = OriginAuthStore::in_memory(
            AuthConfig::default().with_paired_extension_token("prefetch-tok"),
        );
        let ytdlp = Arc::new(
            YtDlpManager::system_only()
                .with_innertube_api_url(format!("http://{mock_addr}/youtubei/v1/player")),
        );

        let handle = spawn_rpc_server(
            RpcServerConfig::for_testing(),
            bridge,
            auth_store,
            ytdlp.clone(),
        )
        .await
        .unwrap();

        let client = reqwest::Client::new();

        // 1. file:// URL is blocked even on prefetch.
        let file_resp = client
            .post(format!("{}/v1/prefetch", handle.http_url()))
            .header("x-floatplay-token", "prefetch-tok")
            .json(&serde_json::json!({ "url": "file:///C:/secret.mp4" }))
            .send()
            .await
            .unwrap();
        assert_eq!(file_resp.status(), StatusCode::FORBIDDEN);

        // 2. Unapproved origin gets 403 without prompting.
        let unauth_resp = client
            .post(format!("{}/v1/prefetch", handle.http_url()))
            .header(header::ORIGIN, "https://unknown.example")
            .json(&serde_json::json!({ "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ" }))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_resp.status(), StatusCode::FORBIDDEN);

        // 3. Authorized prefetch returns immediately and warms cache in background.
        let pf_resp = client
            .post(format!("{}/v1/prefetch", handle.http_url()))
            .header("x-floatplay-token", "prefetch-tok")
            .json(&serde_json::json!({ "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ" }))
            .send()
            .await
            .unwrap();
        assert_eq!(pf_resp.status(), StatusCode::OK);
        let pf_json: serde_json::Value = pf_resp.json().await.unwrap();
        assert_eq!(pf_json["ok"], true);
        assert_eq!(pf_json["direct"], false);

        // Open immediately (coalesces or hits warm cache) with a different timestamp param.
        let t_open = std::time::Instant::now();
        let open_resp = client
            .post(format!("{}/v1/open", handle.http_url()))
            .header("x-floatplay-token", "prefetch-tok")
            .json(&serde_json::json!({
                "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=55",
                "resolveWithYtdlp": true
            }))
            .send()
            .await
            .unwrap();
        let open_elapsed = t_open.elapsed();
        assert_eq!(open_resp.status(), StatusCode::OK);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            engine.state().await.media.as_ref().unwrap().url,
            "https://rr1.googlevideo.com/prefetched_v.mp4"
        );
        assert_eq!(
            engine
                .state()
                .await
                .media
                .as_ref()
                .unwrap()
                .audio_url
                .as_deref(),
            Some("https://rr1.googlevideo.com/prefetched_a.m4a")
        );

        // Subsequent prefetch reports cached=true.
        let pf_cached = client
            .post(format!("{}/v1/prefetch", handle.http_url()))
            .header("x-floatplay-token", "prefetch-tok")
            .json(&serde_json::json!({ "url": "https://youtu.be/dQw4w9WgXcQ" }))
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        assert_eq!(pf_cached["cached"], true);

        // Direct stream prefetch reports direct=true, cached=true.
        let pf_direct = client
            .post(format!("{}/v1/prefetch", handle.http_url()))
            .header("x-floatplay-token", "prefetch-tok")
            .json(&serde_json::json!({ "url": "https://cdn.example.com/movie.mp4" }))
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        assert_eq!(pf_direct["direct"], true);
        assert_eq!(pf_direct["cached"], true);

        eprintln!(
            "[bench][local-rpc] prefetched youtube /v1/open: elapsed={:.3}ms",
            open_elapsed.as_secs_f64() * 1000.0
        );

        handle.stop().await;
        mock_task.abort();
    }

    #[tokio::test]
    async fn forwards_buffered_sec_on_time_pos_and_preserves_is_live_in_open_ytdlp_media() {
        let engine = Arc::new(MockMpvEngine::new());
        let bridge = EngineBridgeAdapter::new(engine.clone());
        let mut rx = bridge.subscribe_events();

        engine
            .load_media(OpenMediaPayload {
                url: "https://cdn.example.com/vod.mp4".to_string(),
                ..Default::default()
            })
            .await
            .unwrap();
        engine.simulate_time_pos(12.0, Some(120.0));

        let mut saw_buffered = false;
        for _ in 0..8 {
            if let Ok(RpcEvent::TimePos {
                time_pos_sec,
                duration_sec,
                buffered_sec,
            }) = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
            {
                assert_eq!(time_pos_sec, 12.0);
                assert_eq!(duration_sec, Some(120.0));
                assert!(buffered_sec.is_some());
                let serialized = serde_json::to_value(RpcEvent::TimePos {
                    time_pos_sec,
                    duration_sec,
                    buffered_sec,
                })
                .unwrap();
                assert_eq!(serialized["bufferedSec"], buffered_sec.unwrap());
                saw_buffered = true;
                break;
            }
        }
        assert!(saw_buffered, "expected RpcEvent::TimePos with bufferedSec");

        // When original.is_live is true (even if resolved.is_live was false), start_time_sec is cleared.
        bridge
            .open_ytdlp_media(
                OpenMediaPayload {
                    url: "https://www.twitch.tv/shroud".to_string(),
                    start_time_sec: Some(45.0),
                    is_live: true,
                    ..Default::default()
                },
                YtDlpMediaInfo {
                    video_url: "https://video-weaver.example/chunked.m3u8".to_string(),
                    audio_url: None,
                    audio_tracks: Vec::new(),
                    http_headers: BTreeMap::new(),
                    chapters: Vec::new(),
                    subtitles: Vec::new(),
                    youtube_id: None,
                    title: Some("Live Channel".to_string()),
                    duration_sec: None,
                    webpage_url: Some("https://www.twitch.tv/shroud".to_string()),
                    extractor_key: Some("TwitchStream".to_string()),
                    thumbnail: None,
                    is_live: false,
                },
            )
            .await
            .unwrap();

        let state = engine.state().await;
        let media = state.media.unwrap();
        assert!(media.is_live);
        assert!(state.is_live);
        assert_eq!(media.start_time_sec, None);
    }

    #[tokio::test]
    async fn close_media_with_exit_app_invokes_bridge_exit_app() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct ExitAppSpyBridge {
            inner: EngineBridgeAdapter,
            exit_called: Arc<AtomicBool>,
            close_called: Arc<AtomicBool>,
        }

        #[async_trait]
        impl PlayerControlBridge for ExitAppSpyBridge {
            async fn state(&self) -> Result<PlaybackState, LocalRpcError> {
                self.inner.state().await
            }
            async fn open_media(&self, payload: OpenMediaPayload) -> Result<(), LocalRpcError> {
                self.inner.open_media(payload).await
            }
            async fn set_paused(&self, paused: bool) -> Result<(), LocalRpcError> {
                self.inner.set_paused(paused).await
            }
            async fn toggle_pause(&self) -> Result<bool, LocalRpcError> {
                self.inner.toggle_pause().await
            }
            async fn seek(&self, time_sec: f64, relative: bool) -> Result<(), LocalRpcError> {
                self.inner.seek(time_sec, relative).await
            }
            async fn frame_step(&self, direction: FrameStepDirection) -> Result<(), LocalRpcError> {
                self.inner.frame_step(direction).await
            }
            async fn apply_modifiers(
                &self,
                patch: PartialVideoModifiers,
            ) -> Result<VideoModifiers, LocalRpcError> {
                self.inner.apply_modifiers(patch).await
            }
            async fn reset_modifiers(&self) -> Result<VideoModifiers, LocalRpcError> {
                self.inner.reset_modifiers().await
            }
            async fn set_window_mode(&self, mode: WindowMode) -> Result<(), LocalRpcError> {
                self.inner.set_window_mode(mode).await
            }
            async fn set_opacity(&self, opacity: f64) -> Result<(), LocalRpcError> {
                self.inner.set_opacity(opacity).await
            }
            async fn select_track(
                &self,
                track_type: TrackType,
                track_id: Option<u64>,
            ) -> Result<(), LocalRpcError> {
                self.inner.select_track(track_type, track_id).await
            }
            async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), LocalRpcError> {
                self.inner.add_subtitle(subtitle).await
            }
            async fn close_media(&self) -> Result<(), LocalRpcError> {
                self.close_called.store(true, Ordering::SeqCst);
                self.inner.close_media().await
            }
            async fn exit_app(&self) -> Result<(), LocalRpcError> {
                self.exit_called.store(true, Ordering::SeqCst);
                self.inner.close_media().await
            }
            fn subscribe_events(&self) -> broadcast::Receiver<RpcEvent> {
                self.inner.subscribe_events()
            }
        }

        let engine = Arc::new(MockMpvEngine::new());
        let exit_called = Arc::new(AtomicBool::new(false));
        let close_called = Arc::new(AtomicBool::new(false));
        let bridge = Arc::new(ExitAppSpyBridge {
            inner: EngineBridgeAdapter::new(engine),
            exit_called: Arc::clone(&exit_called),
            close_called: Arc::clone(&close_called),
        });
        let auth_store =
            OriginAuthStore::in_memory(AuthConfig::default().with_trust_any_extension_scheme(true));
        let handle = spawn_rpc_server(
            RpcServerConfig {
                port: 0,
                ..RpcServerConfig::default()
            },
            bridge,
            auth_store,
            Arc::new(YtDlpManager::system_only()),
        )
        .await
        .unwrap();

        let mut ws =
            WsTestClient::connect(handle.addr(), Some("moz-extension://test-exit-app"), None)
                .await
                .unwrap();
        let ready = ws.recv_event().await;
        assert!(matches!(
            ready,
            RpcEvent::Ready {
                authenticated: true,
                ..
            }
        ));

        let req: RpcRequest =
            serde_json::from_str(r#"{"type":"closeMedia","requestId":"exit-1","exitApp":true}"#)
                .unwrap();
        ws.send_request(&req).await;

        let mut saw_ack = false;
        for _ in 0..8 {
            if matches!(
                ws.recv_event().await,
                RpcEvent::Ack { ref request_id, ok: true } if request_id == "exit-1"
            ) {
                saw_ack = true;
                break;
            }
        }
        assert!(saw_ack, "expected Ack for closeMedia exitApp: true");
        assert!(exit_called.load(Ordering::SeqCst));
        assert!(!close_called.load(Ordering::SeqCst));

        handle.stop().await;
    }

    #[tokio::test]
    async fn open_media_does_not_block_ws_ping_or_get_state_and_health_is_no_store() {
        use tokio::sync::Notify;

        struct BlockingOpenBridge {
            inner: EngineBridgeAdapter,
            gate: Arc<Notify>,
            started: Arc<Notify>,
        }

        #[async_trait]
        impl PlayerControlBridge for BlockingOpenBridge {
            async fn state(&self) -> Result<PlaybackState, LocalRpcError> {
                self.inner.state().await
            }
            async fn open_media(&self, payload: OpenMediaPayload) -> Result<(), LocalRpcError> {
                self.started.notify_one();
                self.gate.notified().await;
                self.inner.open_media(payload).await
            }
            async fn set_paused(&self, paused: bool) -> Result<(), LocalRpcError> {
                self.inner.set_paused(paused).await
            }
            async fn toggle_pause(&self) -> Result<bool, LocalRpcError> {
                self.inner.toggle_pause().await
            }
            async fn seek(&self, time_sec: f64, relative: bool) -> Result<(), LocalRpcError> {
                self.inner.seek(time_sec, relative).await
            }
            async fn frame_step(&self, direction: FrameStepDirection) -> Result<(), LocalRpcError> {
                self.inner.frame_step(direction).await
            }
            async fn apply_modifiers(
                &self,
                patch: PartialVideoModifiers,
            ) -> Result<VideoModifiers, LocalRpcError> {
                self.inner.apply_modifiers(patch).await
            }
            async fn reset_modifiers(&self) -> Result<VideoModifiers, LocalRpcError> {
                self.inner.reset_modifiers().await
            }
            async fn set_window_mode(&self, mode: WindowMode) -> Result<(), LocalRpcError> {
                self.inner.set_window_mode(mode).await
            }
            async fn set_opacity(&self, opacity: f64) -> Result<(), LocalRpcError> {
                self.inner.set_opacity(opacity).await
            }
            async fn select_track(
                &self,
                track_type: TrackType,
                track_id: Option<u64>,
            ) -> Result<(), LocalRpcError> {
                self.inner.select_track(track_type, track_id).await
            }
            async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), LocalRpcError> {
                self.inner.add_subtitle(subtitle).await
            }
            async fn close_media(&self) -> Result<(), LocalRpcError> {
                self.inner.close_media().await
            }
            fn subscribe_events(&self) -> broadcast::Receiver<RpcEvent> {
                self.inner.subscribe_events()
            }
        }

        let engine = Arc::new(MockMpvEngine::new());
        let gate = Arc::new(Notify::new());
        let started = Arc::new(Notify::new());
        let bridge = Arc::new(BlockingOpenBridge {
            inner: EngineBridgeAdapter::new(engine),
            gate: Arc::clone(&gate),
            started: Arc::clone(&started),
        });
        let auth_store =
            OriginAuthStore::in_memory(AuthConfig::default().with_trust_any_extension_scheme(true));
        let handle = spawn_rpc_server(
            RpcServerConfig {
                port: 0,
                ..RpcServerConfig::default()
            },
            bridge,
            auth_store,
            Arc::new(YtDlpManager::system_only()),
        )
        .await
        .unwrap();

        let health_resp = reqwest::Client::new()
            .get(format!("{}/v1/health", handle.http_url()))
            .send()
            .await
            .unwrap();
        assert!(health_resp.status().is_success());
        assert_eq!(
            health_resp
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );

        let mut ws = WsTestClient::connect(
            handle.addr(),
            Some("moz-extension://test-nonblocking-open"),
            None,
        )
        .await
        .unwrap();
        assert!(matches!(
            ws.recv_event().await,
            RpcEvent::Ready {
                authenticated: true,
                ..
            }
        ));

        ws.send_request(&RpcRequest::OpenMedia {
            request_id: Some("open-slow".to_string()),
            payload: OpenMediaPayload {
                url: "https://cdn.example.com/slow.mp4".to_string(),
                ..Default::default()
            },
            resolve_with_ytdlp: Some(false),
        })
        .await;
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .expect("open_media must start");

        ws.send_request(&RpcRequest::Ping {
            request_id: Some("ping-while-open".to_string()),
        })
        .await;
        ws.send_request(&RpcRequest::GetState {
            request_id: Some("state-while-open".to_string()),
        })
        .await;

        let mut saw_pong = false;
        let mut saw_state = false;
        for _ in 0..4 {
            match tokio::time::timeout(Duration::from_secs(1), ws.recv_event())
                .await
                .expect("ping/getState must not block on in-flight openMedia")
            {
                RpcEvent::Pong {
                    request_id: Some(ref id),
                    ..
                } if id == "ping-while-open" => saw_pong = true,
                RpcEvent::State { .. } => saw_state = true,
                other => panic!("unexpected event while openMedia blocked: {other:?}"),
            }
            if saw_pong && saw_state {
                break;
            }
        }
        assert!(saw_pong && saw_state);

        gate.notify_one();
        let mut saw_open_ack = false;
        for _ in 0..6 {
            if matches!(
                tokio::time::timeout(Duration::from_secs(2), ws.recv_event())
                    .await
                    .expect("openMedia Ack must arrive once unblocked"),
                RpcEvent::Ack { ref request_id, ok: true } if request_id == "open-slow"
            ) {
                saw_open_ack = true;
                break;
            }
        }
        assert!(saw_open_ack);

        handle.stop().await;
    }

    #[tokio::test]
    async fn http_close_endpoint_invokes_close_media_and_exit_app_and_rejects_unapproved_origins() {
        struct RecordingCloseBridge {
            inner: EngineBridgeAdapter,
            close_calls: Arc<std::sync::atomic::AtomicUsize>,
            exit_calls: Arc<std::sync::atomic::AtomicUsize>,
        }

        #[async_trait]
        impl PlayerControlBridge for RecordingCloseBridge {
            async fn state(&self) -> Result<PlaybackState, LocalRpcError> {
                self.inner.state().await
            }
            async fn open_media(&self, payload: OpenMediaPayload) -> Result<(), LocalRpcError> {
                self.inner.open_media(payload).await
            }
            async fn open_ytdlp_media(
                &self,
                original: OpenMediaPayload,
                resolved: YtDlpMediaInfo,
            ) -> Result<(), LocalRpcError> {
                self.inner.open_ytdlp_media(original, resolved).await
            }
            async fn set_paused(&self, paused: bool) -> Result<(), LocalRpcError> {
                self.inner.set_paused(paused).await
            }
            async fn toggle_pause(&self) -> Result<bool, LocalRpcError> {
                self.inner.toggle_pause().await
            }
            async fn seek(&self, time_sec: f64, relative: bool) -> Result<(), LocalRpcError> {
                self.inner.seek(time_sec, relative).await
            }
            async fn frame_step(&self, direction: FrameStepDirection) -> Result<(), LocalRpcError> {
                self.inner.frame_step(direction).await
            }
            async fn apply_modifiers(
                &self,
                patch: PartialVideoModifiers,
            ) -> Result<VideoModifiers, LocalRpcError> {
                self.inner.apply_modifiers(patch).await
            }
            async fn reset_modifiers(&self) -> Result<VideoModifiers, LocalRpcError> {
                self.inner.reset_modifiers().await
            }
            async fn set_window_mode(&self, mode: WindowMode) -> Result<(), LocalRpcError> {
                self.inner.set_window_mode(mode).await
            }
            async fn set_opacity(&self, opacity: f64) -> Result<(), LocalRpcError> {
                self.inner.set_opacity(opacity).await
            }
            async fn select_track(
                &self,
                track_type: TrackType,
                track_id: Option<u64>,
            ) -> Result<(), LocalRpcError> {
                self.inner.select_track(track_type, track_id).await
            }
            async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), LocalRpcError> {
                self.inner.add_subtitle(subtitle).await
            }
            async fn close_media(&self) -> Result<(), LocalRpcError> {
                self.close_calls
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.inner.close_media().await
            }
            async fn exit_app(&self) -> Result<(), LocalRpcError> {
                self.exit_calls
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.inner.close_media().await
            }
            fn subscribe_events(&self) -> broadcast::Receiver<RpcEvent> {
                self.inner.subscribe_events()
            }
        }

        let engine = Arc::new(MockMpvEngine::new());
        let close_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let exit_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let bridge = Arc::new(RecordingCloseBridge {
            inner: EngineBridgeAdapter::new(engine),
            close_calls: Arc::clone(&close_calls),
            exit_calls: Arc::clone(&exit_calls),
        });
        let auth_store =
            OriginAuthStore::in_memory(AuthConfig::default().with_trust_any_extension_scheme(true));
        let handle = spawn_rpc_server(
            RpcServerConfig {
                port: 0,
                ..RpcServerConfig::default()
            },
            bridge,
            auth_store,
            Arc::new(YtDlpManager::system_only()),
        )
        .await
        .unwrap();

        let client = reqwest::Client::new();
        let url = format!("{}/v1/close", handle.http_url());

        // Paired extension origin with empty JSON invokes close_media.
        let res_close = client
            .post(&url)
            .header(header::ORIGIN, "moz-extension://test-ext")
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(res_close.status(), StatusCode::OK);
        assert_eq!(close_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(exit_calls.load(std::sync::atomic::Ordering::SeqCst), 0);

        // Paired extension origin with { exitApp: true } invokes exit_app.
        let res_exit = client
            .post(&url)
            .header(header::ORIGIN, "moz-extension://test-ext")
            .json(&serde_json::json!({ "exitApp": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(res_exit.status(), StatusCode::OK);
        assert_eq!(close_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(exit_calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Unapproved web origin is rejected with 403 Forbidden.
        let res_unapproved = client
            .post(&url)
            .header(header::ORIGIN, "https://untrusted.example.com")
            .json(&serde_json::json!({ "exitApp": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(res_unapproved.status(), StatusCode::FORBIDDEN);
        assert_eq!(exit_calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        handle.stop().await;
    }

    #[tokio::test]
    async fn http_and_ws_add_to_queue_forward_and_sanitize_metadata() {
        use futures_util::{SinkExt, StreamExt};
        use tokio::sync::Mutex as TokioMutex;
        use tokio_tungstenite::tungstenite::Message as WsMessage;

        type QueueCall = (
            OpenMediaPayload,
            Option<bool>,
            bool,
            Option<String>,
            Option<f64>,
        );

        struct RecordingQueueBridge {
            inner: EngineBridgeAdapter,
            calls: Arc<TokioMutex<Vec<QueueCall>>>,
        }

        #[async_trait]
        impl PlayerControlBridge for RecordingQueueBridge {
            async fn state(&self) -> Result<PlaybackState, LocalRpcError> {
                self.inner.state().await
            }
            async fn open_media(&self, payload: OpenMediaPayload) -> Result<(), LocalRpcError> {
                self.inner.open_media(payload).await
            }
            async fn add_to_queue(
                &self,
                payload: OpenMediaPayload,
                resolve_with_ytdlp: Option<bool>,
                play_next: bool,
                thumbnail_url: Option<String>,
                duration_sec: Option<f64>,
            ) -> Result<usize, LocalRpcError> {
                let mut calls = self.calls.lock().await;
                calls.push((
                    payload,
                    resolve_with_ytdlp,
                    play_next,
                    thumbnail_url,
                    duration_sec,
                ));
                Ok(calls.len())
            }
            async fn set_paused(&self, paused: bool) -> Result<(), LocalRpcError> {
                self.inner.set_paused(paused).await
            }
            async fn toggle_pause(&self) -> Result<bool, LocalRpcError> {
                self.inner.toggle_pause().await
            }
            async fn seek(&self, time_sec: f64, relative: bool) -> Result<(), LocalRpcError> {
                self.inner.seek(time_sec, relative).await
            }
            async fn frame_step(&self, direction: FrameStepDirection) -> Result<(), LocalRpcError> {
                self.inner.frame_step(direction).await
            }
            async fn apply_modifiers(
                &self,
                patch: PartialVideoModifiers,
            ) -> Result<VideoModifiers, LocalRpcError> {
                self.inner.apply_modifiers(patch).await
            }
            async fn reset_modifiers(&self) -> Result<VideoModifiers, LocalRpcError> {
                self.inner.reset_modifiers().await
            }
            async fn set_window_mode(&self, mode: WindowMode) -> Result<(), LocalRpcError> {
                self.inner.set_window_mode(mode).await
            }
            async fn set_opacity(&self, opacity: f64) -> Result<(), LocalRpcError> {
                self.inner.set_opacity(opacity).await
            }
            async fn select_track(
                &self,
                track_type: TrackType,
                track_id: Option<u64>,
            ) -> Result<(), LocalRpcError> {
                self.inner.select_track(track_type, track_id).await
            }
            async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), LocalRpcError> {
                self.inner.add_subtitle(subtitle).await
            }
            async fn close_media(&self) -> Result<(), LocalRpcError> {
                self.inner.close_media().await
            }
            fn subscribe_events(&self) -> broadcast::Receiver<RpcEvent> {
                self.inner.subscribe_events()
            }
        }

        let calls = Arc::new(TokioMutex::new(Vec::new()));
        let bridge = Arc::new(RecordingQueueBridge {
            inner: EngineBridgeAdapter::new(Arc::new(MockMpvEngine::new())),
            calls: Arc::clone(&calls),
        });
        let auth_store =
            OriginAuthStore::in_memory(AuthConfig::default().with_trust_any_extension_scheme(true));
        let handle = spawn_rpc_server(
            RpcServerConfig::for_testing(),
            bridge,
            auth_store,
            Arc::new(YtDlpManager::system_only()),
        )
        .await
        .unwrap();

        let client = reqwest::Client::new();
        let queue_url = format!("{}/v1/queue", handle.http_url());

        // 1. Wrapped HTTP body with camelCase thumbnailUrl + durationSec.
        let r1 = client
            .post(&queue_url)
            .header(header::ORIGIN, "chrome-extension://test-ext")
            .json(&serde_json::json!({
                "payload": {
                    "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                    "title": "Never Gonna Give You Up"
                },
                "resolveWithYtdlp": true,
                "playNext": true,
                "thumbnailUrl": "https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg",
                "durationSec": 212.5
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r1.status(), StatusCode::OK);
        assert_eq!(
            r1.json::<serde_json::Value>().await.unwrap()["queueLength"],
            1
        );

        // 2. Direct HTTP body without metadata (backwards-compatible).
        let r2 = client
            .post(&queue_url)
            .header(header::ORIGIN, "chrome-extension://test-ext")
            .json(&serde_json::json!({
                "url": "https://example.com/legacy.mp4",
                "title": "Legacy Item"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r2.status(), StatusCode::OK);
        assert_eq!(
            r2.json::<serde_json::Value>().await.unwrap()["queueLength"],
            2
        );

        // 3. Direct HTTP body with snake_case aliases and invalid values sanitized to None.
        let r3 = client
            .post(&queue_url)
            .header(header::ORIGIN, "chrome-extension://test-ext")
            .json(&serde_json::json!({
                "url": "https://example.com/sanitized.mp4",
                "thumbnail_url": "javascript:alert(1)",
                "duration_sec": 0.0
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r3.status(), StatusCode::OK);
        assert_eq!(
            r3.json::<serde_json::Value>().await.unwrap()["queueLength"],
            3
        );

        // 4. WebSocket AddToQueue forwards thumbnailUrl and durationSec.
        let (mut ws, _) = tokio_tungstenite::connect_async(handle.ws_url())
            .await
            .unwrap();
        let _ready = ws.next().await.unwrap().unwrap();
        ws.send(WsMessage::Text(
            serde_json::json!({
                "type": "hello",
                "requestId": "h-1",
                "clientName": "ext",
                "origin": "chrome-extension://test-ext"
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let _hello_ack = ws.next().await.unwrap().unwrap();

        ws.send(WsMessage::Text(
            serde_json::json!({
                "type": "addToQueue",
                "requestId": "q-1",
                "payload": {
                    "url": "https://vimeo.com/123456",
                    "title": "Vimeo Clip"
                },
                "playNext": false,
                "thumbnailUrl": "https://i.vimeocdn.com/video/123456.jpg",
                "durationSec": 95.0
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let ack = loop {
            let text = ws.next().await.unwrap().unwrap().into_text().unwrap();
            let ev: serde_json::Value = serde_json::from_str(&text).unwrap();
            if ev["type"] == "ack" && ev["requestId"] == "q-1" {
                break ev;
            }
        };
        assert_eq!(ack["type"], "ack");
        assert_eq!(ack["requestId"], "q-1");
        let _ = ws.close(None).await;

        let recorded = calls.lock().await;
        assert_eq!(recorded.len(), 4);
        assert_eq!(recorded[0].1, Some(true));
        assert!(recorded[0].2);
        assert_eq!(
            recorded[0].3.as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg")
        );
        assert_eq!(recorded[0].4, Some(212.5));

        assert_eq!(recorded[1].0.url, "https://example.com/legacy.mp4");
        assert_eq!(recorded[1].3, None);
        assert_eq!(recorded[1].4, None);

        assert_eq!(recorded[2].0.url, "https://example.com/sanitized.mp4");
        assert_eq!(recorded[2].3, None);
        assert_eq!(recorded[2].4, None);

        assert_eq!(recorded[3].0.url, "https://vimeo.com/123456");
        assert_eq!(
            recorded[3].3.as_deref(),
            Some("https://i.vimeocdn.com/video/123456.jpg")
        );
        assert_eq!(recorded[3].4, Some(95.0));

        handle.stop().await;
    }
}
