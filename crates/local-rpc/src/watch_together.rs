//! Lightweight Watch-Together Room relay server, wire protocol, and WebSocket client.
//!
//! Security boundary:
//! - FloatPlay's primary localhost RPC server (`127.0.0.1:21470`) stays strictly loopback.
//! - The built-in Watch-Together relay runs on a separate, opt-in on-demand Axum listener
//!   (default port `21471`, `RelayBindMode::Loopback` unless the host explicitly enables
//!   `RelayBindMode::Lan`), exposing ONLY `GET /wt/health` and `GET /wt/ws`.
//! - Rooms use 6-character Crockford codes, optional 128-bit `joinToken`s checked in
//!   constant time, and separate 128-bit `hostSecret`s for reconnect privilege continuity.
//! - Media metadata carries only canonical public IDs (`imdbId` + `season`/`episode`,
//!   YouTube `videoId`, validated non-loopback `http(s)` URLs, or local filename metadata)
//!   — never host `127.0.0.1:11470` URLs, private debrid URLs, or filesystem paths.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ws::{Message as ServerWsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch, Mutex, RwLock};
use tokio_tungstenite::tungstenite::Message as ClientWsMessage;
use tracing::{debug, warn};
use url::Url;
use uuid::Uuid;

use crate::error::LocalRpcError;

/// Protocol version spoken by both the built-in relay and external compatible relays.
pub const WATCH_TOGETHER_PROTOCOL_VERSION: u32 = 1;

/// Default TCP port for the on-demand built-in Watch-Together relay.
pub const WATCH_TOGETHER_DEFAULT_PORT: u16 = 21471;

/// Dedicated health endpoint path exposed on the relay router.
pub const WATCH_TOGETHER_HEALTH_PATH: &str = "/wt/health";

/// Dedicated WebSocket endpoint path exposed on the relay router.
pub const WATCH_TOGETHER_WS_PATH: &str = "/wt/ws";

/// Maximum participants permitted in a single room.
pub const MAX_PEERS_PER_ROOM: usize = 16;

/// Maximum serialized WebSocket frame size accepted by the relay (`32 KiB`).
pub const MAX_WS_FRAME_BYTES: usize = 32 * 1024;

/// Maximum inbound client messages processed per second per peer connection.
pub const MAX_MESSAGES_PER_SEC: usize = 30;

/// Maximum failed join attempts allowed per source IP within [`JOIN_RATE_WINDOW`].
pub const MAX_FAILED_JOINS_PER_IP: usize = 5;

/// Sliding window used for per-IP failed join throttling.
pub const JOIN_RATE_WINDOW: Duration = Duration::from_secs(60);

/// Handshake timeout requiring an initial `createRoom` or `joinRoom` message.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum duration a room will pause on behalf of a buffering peer before auto-resuming.
pub const MAX_BUFFER_HOLD: Duration = Duration::from_secs(15);

/// Grace period keeping a disconnected host's role reservable with their `hostSecret`.
pub const HOST_RECONNECT_GRACE: Duration = Duration::from_secs(30);

/// Maximum number of active rooms allowed on one relay instance.
pub const MAX_ACTIVE_ROOMS: usize = 128;

/// Crockford-like alphabet omitting ambiguous characters (`I`, `O`, `0`, `1`).
const ROOM_CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// Length of generated room codes (formatted in UI as `ABC-DEF`).
pub const ROOM_CODE_LEN: usize = 6;

const OUTBOUND_QUEUE_CAPACITY: usize = 64;

/// Bind scope for the on-demand built-in Watch-Together relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayBindMode {
    /// Binds strictly to `127.0.0.1:<port>`.
    #[default]
    Loopback,
    /// Opt-in bind to `0.0.0.0:<port>` for LAN, Tailscale, or port-forwarded friends.
    Lan,
}

impl RelayBindMode {
    /// Resolves the socket address for `port`.
    #[must_use]
    pub fn bind_addr(self, port: u16) -> SocketAddr {
        match self {
            Self::Loopback => SocketAddr::from(([127, 0, 0, 1], port)),
            Self::Lan => SocketAddr::from(([0, 0, 0, 0], port)),
        }
    }
}

/// Playback control permissions inside a room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomControlMode {
    /// Every participant can play, pause, seek, change speed, or change media.
    #[default]
    Anyone,
    /// Only the room host can mutate shared playback state.
    HostOnly,
}

/// Canonical, privacy-safe media descriptor shared between Watch-Together peers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum WatchTogetherMedia {
    #[serde(rename_all = "camelCase")]
    Stremio {
        imdb_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        season: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        episode: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        info_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_idx: Option<u32>,
    },
    #[serde(rename_all = "camelCase")]
    Youtube {
        video_id: String,
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default)]
        is_live: bool,
    },
    #[serde(rename_all = "camelCase")]
    StreamUrl {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default)]
        is_live: bool,
    },
    #[serde(rename_all = "camelCase")]
    LocalFile {
        file_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_sec: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_size_bytes: Option<u64>,
    },
}

impl WatchTogetherMedia {
    /// Returns a stable comparison key for equality/echo-suppression checks.
    #[must_use]
    pub fn identity_key(&self) -> String {
        match self {
            Self::Stremio {
                imdb_id,
                season,
                episode,
                ..
            } => format!(
                "stremio:{}:{}:{}",
                imdb_id.trim().to_ascii_lowercase(),
                season.map(|v| v.to_string()).unwrap_or_default(),
                episode.map(|v| v.to_string()).unwrap_or_default(),
            ),
            Self::Youtube { video_id, .. } => format!("youtube:{}", video_id.trim()),
            Self::StreamUrl { url, .. } => format!("stream:{}", url.trim()),
            Self::LocalFile {
                file_name,
                duration_sec,
                file_size_bytes,
            } => format!(
                "local:{}:{}:{}",
                extract_basename(file_name).to_ascii_lowercase(),
                duration_sec
                    .filter(|d| d.is_finite() && *d >= 0.0)
                    .map(|d| d.round() as u64)
                    .unwrap_or(0),
                file_size_bytes.unwrap_or(0),
            ),
        }
    }

    /// Returns a human-readable title fallback for toast messages.
    #[must_use]
    pub fn display_label(&self) -> String {
        match self {
            Self::Stremio {
                imdb_id,
                season,
                episode,
                title,
                ..
            } => {
                if let Some(t) = title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    t.to_string()
                } else if let (Some(s), Some(e)) = (season, episode) {
                    format!("{imdb_id} S{s:02}E{e:02}")
                } else {
                    imdb_id.clone()
                }
            }
            Self::Youtube {
                video_id, title, ..
            } => title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("YouTube ({video_id})")),
            Self::StreamUrl { url, title, .. } => title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| url.clone()),
            Self::LocalFile { file_name, .. } => extract_basename(file_name),
        }
    }

    /// Returns `true` if this media descriptor represents a live broadcast.
    #[must_use]
    pub fn is_live(&self) -> bool {
        match self {
            Self::Youtube { is_live, .. } | Self::StreamUrl { is_live, .. } => *is_live,
            Self::Stremio { .. } | Self::LocalFile { .. } => false,
        }
    }
}

/// Action submitted by a client to mutate shared room playback state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum RoomControlAction {
    #[serde(rename_all = "camelCase")]
    Play { position_sec: f64 },
    #[serde(rename_all = "camelCase")]
    Pause { position_sec: f64 },
    #[serde(rename_all = "camelCase")]
    Seek {
        position_sec: f64,
        #[serde(default)]
        paused: Option<bool>,
    },
    #[serde(rename_all = "camelCase")]
    SetSpeed { speed: f64, position_sec: f64 },
    #[serde(rename_all = "camelCase")]
    ChangeMedia {
        media: WatchTogetherMedia,
        #[serde(default)]
        position_sec: f64,
        #[serde(default)]
        paused: bool,
    },
}

/// Reason attached to a relay `stateSync` snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StateSyncReason {
    Snapshot,
    Play,
    Pause,
    Seek,
    Speed,
    MediaChange,
    BufferPause,
    BufferResume,
    ControlModeChanged,
    Heartbeat,
}

/// Semantic category for non-intrusive room action toasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RoomNoticeKind {
    Joined,
    Left,
    Play,
    Pause,
    Seek,
    Speed,
    MediaChange,
    BufferingPause,
    BufferingResume,
    ControlModeChanged,
    HostChanged,
}

/// Public participant summary broadcast to room members.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomParticipant {
    pub peer_id: String,
    pub display_name: String,
    pub is_host: bool,
    #[serde(default)]
    pub buffering: bool,
    #[serde(default)]
    pub media_ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u32>,
}

/// Authoritative room playback snapshot anchored to relay wall-clock time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomPlaybackSnapshot {
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<WatchTogetherMedia>,
    /// Effective pause state (`user_paused || !buffering_peers.is_empty()`).
    pub paused: bool,
    /// Explicit user pause state, kept separate from automatic buffering pauses.
    pub user_paused: bool,
    #[serde(default)]
    pub buffering_peers: Vec<String>,
    pub position_sec: f64,
    pub speed: f64,
    pub anchor_server_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by_peer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by_name: Option<String>,
}

/// Non-intrusive room activity notification rendered as a short-lived HUD toast.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomActionNotice {
    pub id: String,
    pub kind: RoomNoticeKind,
    pub actor_name: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_sec: Option<f64>,
    pub server_time_ms: i64,
}

/// Wire messages sent from a FloatPlay peer client to the Watch-Together relay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum WtClientMessage {
    #[serde(rename_all = "camelCase")]
    CreateRoom {
        #[serde(default = "default_protocol_version")]
        protocol_version: u32,
        display_name: String,
        #[serde(default)]
        control_mode: RoomControlMode,
        #[serde(default = "default_true")]
        require_token: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        initial_media: Option<WatchTogetherMedia>,
        #[serde(default)]
        initial_position_sec: f64,
        #[serde(default)]
        initial_paused: bool,
        #[serde(default = "default_speed")]
        initial_speed: f64,
    },
    #[serde(rename_all = "camelCase")]
    JoinRoom {
        #[serde(default = "default_protocol_version")]
        protocol_version: u32,
        room_code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host_secret: Option<String>,
        display_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume_peer_id: Option<String>,
    },
    LeaveRoom {},
    #[serde(rename_all = "camelCase")]
    Control {
        action: RoomControlAction,
    },
    #[serde(rename_all = "camelCase")]
    SetControlMode {
        control_mode: RoomControlMode,
    },
    #[serde(rename_all = "camelCase")]
    Buffering {
        buffering: bool,
        position_sec: f64,
    },
    #[serde(rename_all = "camelCase")]
    MediaReady {
        ready: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        matched_media: Option<WatchTogetherMedia>,
    },
    #[serde(rename_all = "camelCase")]
    Heartbeat {
        client_time_ms: i64,
        position_sec: f64,
        paused: bool,
        speed: f64,
        buffering: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rtt_ms: Option<u32>,
    },
    #[serde(rename_all = "camelCase")]
    Ping {
        nonce: u64,
        client_time_ms: i64,
    },
}

/// Wire messages sent from the Watch-Together relay to FloatPlay peer clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum WtServerMessage {
    #[serde(rename_all = "camelCase")]
    RoomCreated {
        protocol_version: u32,
        room_code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        join_token: Option<String>,
        host_secret: String,
        peer_id: String,
        control_mode: RoomControlMode,
        server_time_ms: i64,
        state: RoomPlaybackSnapshot,
        participants: Vec<RoomParticipant>,
    },
    #[serde(rename_all = "camelCase")]
    RoomJoined {
        protocol_version: u32,
        room_code: String,
        peer_id: String,
        is_host: bool,
        control_mode: RoomControlMode,
        server_time_ms: i64,
        state: RoomPlaybackSnapshot,
        participants: Vec<RoomParticipant>,
    },
    #[serde(rename_all = "camelCase")]
    StateSync {
        server_time_ms: i64,
        control_mode: RoomControlMode,
        state: RoomPlaybackSnapshot,
        reason: StateSyncReason,
    },
    #[serde(rename_all = "camelCase")]
    ParticipantsChanged { participants: Vec<RoomParticipant> },
    #[serde(rename_all = "camelCase")]
    ActionNotice { notice: RoomActionNotice },
    #[serde(rename_all = "camelCase")]
    Pong {
        nonce: u64,
        client_time_ms: i64,
        server_time_ms: i64,
    },
    #[serde(rename_all = "camelCase")]
    Error { code: String, message: String },
    #[serde(rename_all = "camelCase")]
    RoomClosed { reason: String },
}

/// Parsed `floatplay://room` invite link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchTogetherInvite {
    pub room_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// Minimal health payload returned by `GET /wt/health` without leaking room state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchTogetherHealthResponse {
    pub ok: bool,
    pub protocol_version: u32,
}

/// Configuration for spawning the built-in Watch-Together relay.
#[derive(Debug, Clone)]
pub struct WatchTogetherRelayConfig {
    pub port: u16,
    pub bind_mode: RelayBindMode,
    pub fallback_to_ephemeral: bool,
    pub max_buffer_hold: Duration,
    pub host_reconnect_grace: Duration,
}

impl Default for WatchTogetherRelayConfig {
    fn default() -> Self {
        Self {
            port: WATCH_TOGETHER_DEFAULT_PORT,
            bind_mode: RelayBindMode::Loopback,
            fallback_to_ephemeral: true,
            max_buffer_hold: MAX_BUFFER_HOLD,
            host_reconnect_grace: HOST_RECONNECT_GRACE,
        }
    }
}

impl WatchTogetherRelayConfig {
    /// Ephemeral loopback config for tests (`127.0.0.1:0`).
    #[must_use]
    pub fn for_testing() -> Self {
        Self {
            port: 0,
            bind_mode: RelayBindMode::Loopback,
            fallback_to_ephemeral: false,
            ..Self::default()
        }
    }
}

fn default_protocol_version() -> u32 {
    WATCH_TOGETHER_PROTOCOL_VERSION
}

fn default_true() -> bool {
    true
}

fn default_speed() -> f64 {
    1.0
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// Generates a 6-character Crockford room code using CSPRNG bytes from `Uuid::new_v4()`.
#[must_use]
pub fn generate_room_code() -> String {
    let bytes = *Uuid::new_v4().as_bytes();
    let mut out = String::with_capacity(ROOM_CODE_LEN);
    for b in bytes.iter().take(ROOM_CODE_LEN) {
        let idx = usize::from(*b) % ROOM_CODE_ALPHABET.len();
        out.push(ROOM_CODE_ALPHABET[idx] as char);
    }
    out
}

/// Generates a 128-bit hex secret/token using CSPRNG bytes.
#[must_use]
pub fn generate_secret_token() -> String {
    Uuid::new_v4().simple().to_string()
}

/// Normalizes a user-entered room code (strips separators/whitespace and uppercases).
#[must_use]
pub fn normalize_room_code(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Formats a normalized 6-character room code as `ABC-DEF` for compact display.
#[must_use]
pub fn format_room_code_display(raw: &str) -> String {
    let norm = normalize_room_code(raw);
    if norm.len() == 6 {
        format!("{}-{}", &norm[..3], &norm[3..])
    } else {
        norm
    }
}

/// Constant-time equality comparison for tokens and secrets.
#[must_use]
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let len = ab.len().max(bb.len());
    let mut diff = ab.len() ^ bb.len();
    for i in 0..len {
        let x = ab.get(i).copied().unwrap_or(0);
        let y = bb.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

/// Sanitizes a participant display name (trimmed, control-stripped, capped at 32 chars).
#[must_use]
pub fn sanitize_display_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(32)
        .collect();
    if cleaned.is_empty() {
        "Guest".to_string()
    } else {
        cleaned
    }
}

/// Strips directory segments so local file names never leak filesystem paths.
#[must_use]
pub fn extract_basename(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

/// Formats a timestamp in seconds as `MM:SS` or `H:MM:SS` for action toasts.
#[must_use]
pub fn format_mmss(sec: f64) -> String {
    let total = if sec.is_finite() && sec >= 0.0 {
        sec.floor() as u64
    } else {
        0
    };
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Returns `true` when `host` points to a loopback, unspecified, or link-local address.
#[must_use]
pub fn is_private_loopback_or_link_local_host(host: &str) -> bool {
    let bare = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if bare == "localhost" || bare.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified() || v4.is_link_local(),
            IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6.is_unspecified()
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
                    || v6.to_ipv4_mapped().is_some_and(|v4| {
                        v4.is_loopback() || v4.is_unspecified() || v4.is_link_local()
                    })
            }
        };
    }
    false
}

/// Validates a custom Watch-Together relay WebSocket URL (`ws://` or `wss://` only).
pub fn validate_relay_url(raw: &str) -> Result<String, LocalRpcError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(LocalRpcError::InvalidUri(
            "relay URL must not be empty".to_string(),
        ));
    }
    let parsed = Url::parse(trimmed)?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "ws" && scheme != "wss" {
        return Err(LocalRpcError::UnsupportedScheme(scheme));
    }
    if parsed.host_str().filter(|h| !h.is_empty()).is_none() {
        return Err(LocalRpcError::InvalidUri(
            "relay URL must include a host".to_string(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(LocalRpcError::InvalidUri(
            "relay URL must not contain embedded credentials".to_string(),
        ));
    }
    if parsed.fragment().is_some() {
        return Err(LocalRpcError::InvalidUri(
            "relay URL must not contain a fragment".to_string(),
        ));
    }
    Ok(parsed.into())
}

/// Validates a shared [`WatchTogetherMedia`] descriptor before relaying or applying it.
pub fn validate_watch_together_media(media: &WatchTogetherMedia) -> Result<(), LocalRpcError> {
    match media {
        WatchTogetherMedia::Stremio {
            imdb_id, info_hash, ..
        } => {
            let id = imdb_id.trim();
            if id.is_empty()
                || id.len() > 64
                || !id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return Err(LocalRpcError::InvalidPayload(
                    "stremio.imdbId must be a valid short identifier".to_string(),
                ));
            }
            if let Some(hash) = info_hash {
                let h = hash.trim();
                if h.is_empty() || h.len() > 64 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(LocalRpcError::InvalidPayload(
                        "stremio.infoHash must be hex".to_string(),
                    ));
                }
            }
            Ok(())
        }
        WatchTogetherMedia::Youtube { video_id, url, .. } => {
            let vid = video_id.trim();
            if vid.is_empty()
                || vid.len() > 32
                || !vid
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Err(LocalRpcError::InvalidPayload(
                    "youtube.videoId is invalid".to_string(),
                ));
            }
            let parsed = Url::parse(url.trim())?;
            let scheme = parsed.scheme().to_ascii_lowercase();
            let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
            if (scheme != "http" && scheme != "https")
                || !(host == "youtube.com" || host.ends_with(".youtube.com") || host == "youtu.be")
            {
                return Err(LocalRpcError::InvalidPayload(
                    "youtube.url must be a canonical YouTube URL".to_string(),
                ));
            }
            Ok(())
        }
        WatchTogetherMedia::StreamUrl { url, .. } => {
            let parsed = Url::parse(url.trim())?;
            let scheme = parsed.scheme().to_ascii_lowercase();
            if scheme != "http" && scheme != "https" {
                return Err(LocalRpcError::UnsupportedScheme(scheme));
            }
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return Err(LocalRpcError::InvalidPayload(
                    "streamUrl must not contain embedded credentials".to_string(),
                ));
            }
            let Some(host) = parsed.host_str() else {
                return Err(LocalRpcError::InvalidPayload(
                    "streamUrl must contain a host".to_string(),
                ));
            };
            if is_private_loopback_or_link_local_host(host) {
                return Err(LocalRpcError::InvalidPayload(
                    "loopback or link-local stream URLs cannot be shared in Watch-Together"
                        .to_string(),
                ));
            }
            Ok(())
        }
        WatchTogetherMedia::LocalFile {
            file_name,
            duration_sec,
            ..
        } => {
            let base = extract_basename(file_name);
            if base.is_empty() || base == "." || base == ".." || base.len() > 255 {
                return Err(LocalRpcError::InvalidPayload(
                    "localFile.fileName must be a valid basename".to_string(),
                ));
            }
            if let Some(dur) = duration_sec {
                if !dur.is_finite() || *dur < 0.0 {
                    return Err(LocalRpcError::InvalidPayload(
                        "localFile.durationSec must be finite and >= 0".to_string(),
                    ));
                }
            }
            Ok(())
        }
    }
}

/// Validates a playback speed value relayed across peers (`0.25..=4.0`).
#[must_use]
pub fn sanitize_room_speed(raw: f64) -> f64 {
    if raw.is_finite() {
        raw.clamp(0.25, 4.0)
    } else {
        1.0
    }
}

/// Sanitizes a playback position in seconds (`>= 0.0`, finite).
#[must_use]
pub fn sanitize_room_position(raw: f64) -> f64 {
    if raw.is_finite() && raw >= 0.0 {
        raw
    } else {
        0.0
    }
}

/// Builds a `floatplay://room?...` invite deep-link URI.
pub fn build_room_invite_uri(
    room_code: &str,
    relay_url: Option<&str>,
    token: Option<&str>,
) -> Result<String, LocalRpcError> {
    let norm_code = normalize_room_code(room_code);
    if norm_code.len() < 4 || norm_code.len() > 16 {
        return Err(LocalRpcError::InvalidUri(
            "room code must be 4-16 alphanumeric characters".to_string(),
        ));
    }
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("code", &norm_code);
    if let Some(relay) = relay_url.map(str::trim).filter(|s| !s.is_empty()) {
        let valid_relay = validate_relay_url(relay)?;
        serializer.append_pair("relay", &valid_relay);
    }
    if let Some(tok) = token.map(str::trim).filter(|s| !s.is_empty()) {
        serializer.append_pair("token", tok);
    }
    Ok(format!("floatplay://room?{}", serializer.finish()))
}

/// Parses a `floatplay://room?...` or shorthand `floatplay://room/<CODE>?...` invite URI.
pub fn parse_room_invite_uri(uri: &str) -> Result<WatchTogetherInvite, LocalRpcError> {
    let trimmed = uri.trim();
    let parsed = Url::parse(trimmed)?;
    if !parsed.scheme().eq_ignore_ascii_case("floatplay") {
        return Err(LocalRpcError::UnsupportedScheme(
            parsed.scheme().to_string(),
        ));
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let path_trimmed = parsed.path().trim_matches('/');
    let action_is_room =
        host == "room" || (host.is_empty() && path_trimmed.eq_ignore_ascii_case("room"));
    if !action_is_room {
        return Err(LocalRpcError::InvalidUri(
            "expected floatplay://room invite URI".to_string(),
        ));
    }

    let mut params: HashMap<String, String> = HashMap::new();
    for (k, v) in parsed.query_pairs() {
        params
            .entry(k.into_owned())
            .or_insert_with(|| v.into_owned());
    }

    let raw_code = params
        .remove("code")
        .or_else(|| {
            if !path_trimmed.is_empty() && !path_trimmed.eq_ignore_ascii_case("room") {
                Some(path_trimmed.to_string())
            } else {
                None
            }
        })
        .ok_or(LocalRpcError::MissingQueryParam("code"))?;

    let room_code = normalize_room_code(&raw_code);
    if room_code.len() < 4 || room_code.len() > 16 {
        return Err(LocalRpcError::InvalidQueryParam {
            name: "code",
            reason: "room code must be 4-16 alphanumeric characters".to_string(),
        });
    }

    let relay_url = match params.remove("relay").map(|s| s.trim().to_string()) {
        Some(r) if !r.is_empty() => Some(validate_relay_url(&r)?),
        _ => None,
    };

    let token = params
        .remove("token")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let display_name = params.remove("name").map(|s| sanitize_display_name(&s));

    Ok(WatchTogetherInvite {
        room_code,
        relay_url,
        token,
        display_name,
    })
}

/// Best-effort LAN IPv4 address discovery using stdlib UDP route selection (sends zero packets).
#[must_use]
pub fn detect_lan_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:80").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => Some(v4),
        _ => None,
    }
}

/// Computes the shareable WebSocket relay URL for a running built-in relay.
#[must_use]
pub fn relay_ws_url_for_host(host: &str, port: u16) -> String {
    let formatted_host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    format!("ws://{formatted_host}:{port}{WATCH_TOGETHER_WS_PATH}")
}

// ---------------------------------------------------------------------------
// Built-In Multi-Room Axum WebSocket Relay Server
// ---------------------------------------------------------------------------

struct PeerConn {
    peer_id: String,
    display_name: String,
    is_host: bool,
    buffering: bool,
    media_ready: bool,
    rtt_ms: Option<u32>,
    joined_at: Instant,
    tx: mpsc::Sender<WtServerMessage>,
}

impl PeerConn {
    fn to_public(&self) -> RoomParticipant {
        RoomParticipant {
            peer_id: self.peer_id.clone(),
            display_name: self.display_name.clone(),
            is_host: self.is_host,
            buffering: self.buffering,
            media_ready: self.media_ready,
            rtt_ms: self.rtt_ms,
        }
    }
}

struct RoomRecord {
    _room_code: String,
    join_token: Option<String>,
    host_secret: String,
    host_peer_id: String,
    host_disconnected_at: Option<Instant>,
    control_mode: RoomControlMode,
    seq: u64,
    media: Option<WatchTogetherMedia>,
    user_paused: bool,
    buffering_since: HashMap<String, Instant>,
    position_sec: f64,
    speed: f64,
    anchor_server_ms: i64,
    updated_by_peer_id: Option<String>,
    updated_by_name: Option<String>,
    peers: HashMap<String, PeerConn>,
}

impl RoomRecord {
    fn effective_paused(&self) -> bool {
        self.user_paused || !self.buffering_since.is_empty()
    }

    fn projected_position_sec(&self, server_now_ms: i64) -> f64 {
        if self.effective_paused() {
            return self.position_sec;
        }
        let elapsed_sec = ((server_now_ms - self.anchor_server_ms).max(0) as f64) / 1000.0;
        (self.position_sec + elapsed_sec * self.speed).max(0.0)
    }

    fn snapshot(&self) -> RoomPlaybackSnapshot {
        let mut buffering_peers: Vec<String> = self
            .buffering_since
            .keys()
            .filter_map(|pid| self.peers.get(pid).map(|p| p.display_name.clone()))
            .collect();
        buffering_peers.sort();
        RoomPlaybackSnapshot {
            seq: self.seq,
            media: self.media.clone(),
            paused: self.effective_paused(),
            user_paused: self.user_paused,
            buffering_peers,
            position_sec: self.position_sec,
            speed: self.speed,
            anchor_server_ms: self.anchor_server_ms,
            updated_by_peer_id: self.updated_by_peer_id.clone(),
            updated_by_name: self.updated_by_name.clone(),
        }
    }

    fn participants(&self) -> Vec<RoomParticipant> {
        let mut list: Vec<(&PeerConn, RoomParticipant)> =
            self.peers.values().map(|p| (p, p.to_public())).collect();
        list.sort_by(|(a, _), (b, _)| {
            b.is_host
                .cmp(&a.is_host)
                .then_with(|| a.joined_at.cmp(&b.joined_at))
                .then_with(|| a.peer_id.cmp(&b.peer_id))
        });
        list.into_iter().map(|(_, pub_p)| pub_p).collect()
    }

    fn broadcast(&self, msg: WtServerMessage, exclude_peer_id: Option<&str>) {
        for (pid, peer) in &self.peers {
            if exclude_peer_id == Some(pid.as_str()) {
                continue;
            }
            let _ = peer.tx.try_send(msg.clone());
        }
    }

    fn broadcast_notice(
        &self,
        kind: RoomNoticeKind,
        actor_name: &str,
        message: String,
        position_sec: Option<f64>,
        server_time_ms: i64,
    ) {
        let notice = RoomActionNotice {
            id: generate_secret_token(),
            kind,
            actor_name: actor_name.to_string(),
            message,
            position_sec,
            server_time_ms,
        };
        self.broadcast(WtServerMessage::ActionNotice { notice }, None);
    }

    fn broadcast_state(&self, server_time_ms: i64, reason: StateSyncReason) {
        self.broadcast(
            WtServerMessage::StateSync {
                server_time_ms,
                control_mode: self.control_mode,
                state: self.snapshot(),
                reason,
            },
            None,
        );
    }

    fn broadcast_participants(&self) {
        self.broadcast(
            WtServerMessage::ParticipantsChanged {
                participants: self.participants(),
            },
            None,
        );
    }
}

struct RelayInner {
    rooms: RwLock<HashMap<String, RoomRecord>>,
    failed_joins_by_ip: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
    config: WatchTogetherRelayConfig,
}

impl RelayInner {
    async fn check_join_rate_limit(&self, ip: IpAddr) -> bool {
        let now = Instant::now();
        let guard = self.failed_joins_by_ip.lock().await;
        if let Some(attempts) = guard.get(&ip) {
            let recent = attempts
                .iter()
                .filter(|t| now.saturating_duration_since(**t) < JOIN_RATE_WINDOW)
                .count();
            return recent < MAX_FAILED_JOINS_PER_IP;
        }
        true
    }

    async fn record_failed_join(&self, ip: IpAddr) {
        let now = Instant::now();
        let mut guard = self.failed_joins_by_ip.lock().await;
        if guard.len() > 256 {
            guard.retain(|_, q| {
                while let Some(front) = q.front() {
                    if now.saturating_duration_since(*front) >= JOIN_RATE_WINDOW {
                        q.pop_front();
                    } else {
                        break;
                    }
                }
                !q.is_empty()
            });
        }
        let q = guard.entry(ip).or_default();
        while let Some(front) = q.front() {
            if now.saturating_duration_since(*front) >= JOIN_RATE_WINDOW {
                q.pop_front();
            } else {
                break;
            }
        }
        q.push_back(now);
    }

    async fn sweep_timers(&self) {
        let mono_now = Instant::now();
        let server_now = now_ms();
        let max_hold = self.config.max_buffer_hold;
        let host_grace = self.config.host_reconnect_grace;

        let mut rooms = self.rooms.write().await;
        let mut empty_codes = Vec::new();

        for (code, room) in rooms.iter_mut() {
            // 1. Expire stale buffering holds so one stalled client cannot freeze the room forever.
            let was_buffer_paused = !room.user_paused && !room.buffering_since.is_empty();
            let mut expired_peers = Vec::new();
            room.buffering_since.retain(|pid, since| {
                let keep = mono_now.saturating_duration_since(*since) < max_hold;
                if !keep {
                    expired_peers.push(pid.clone());
                }
                keep
            });
            if !expired_peers.is_empty() {
                for pid in &expired_peers {
                    if let Some(peer) = room.peers.get_mut(pid) {
                        peer.buffering = false;
                    }
                }
                room.broadcast_participants();
                if was_buffer_paused && !room.user_paused && room.buffering_since.is_empty() {
                    room.seq += 1;
                    room.anchor_server_ms = server_now;
                    room.broadcast_state(server_now, StateSyncReason::BufferResume);
                    room.broadcast_notice(
                        RoomNoticeKind::BufferingResume,
                        "Room",
                        "Resumed after buffering timeout".to_string(),
                        Some(room.position_sec),
                        server_now,
                    );
                }
            }

            // 2. Clean up empty rooms or promote a new host once reconnect grace expires.
            if room.peers.is_empty() {
                let grace_expired = room
                    .host_disconnected_at
                    .map(|t| mono_now.saturating_duration_since(t) >= host_grace)
                    .unwrap_or(true);
                if grace_expired {
                    empty_codes.push(code.clone());
                }
            } else if let Some(disc_at) = room.host_disconnected_at {
                if mono_now.saturating_duration_since(disc_at) >= host_grace {
                    if let Some(new_host_id) = room
                        .peers
                        .values()
                        .min_by_key(|p| p.joined_at)
                        .map(|p| p.peer_id.clone())
                    {
                        for peer in room.peers.values_mut() {
                            peer.is_host = peer.peer_id == new_host_id;
                        }
                        let new_host_name = room
                            .peers
                            .get(&new_host_id)
                            .map(|p| p.display_name.clone())
                            .unwrap_or_else(|| "Guest".to_string());
                        room.host_peer_id = new_host_id;
                        room.host_disconnected_at = None;
                        room.broadcast_participants();
                        room.broadcast_notice(
                            RoomNoticeKind::HostChanged,
                            &new_host_name,
                            format!("{new_host_name} is now the host"),
                            None,
                            server_now,
                        );
                    }
                }
            }
        }

        for code in empty_codes {
            rooms.remove(&code);
        }
    }
}

/// Running handle for the on-demand built-in Axum Watch-Together relay.
pub struct WatchTogetherRelayHandle {
    addr: SocketAddr,
    bind_mode: RelayBindMode,
    shutdown_tx: Option<watch::Sender<bool>>,
    server_task: Option<tokio::task::JoinHandle<()>>,
    sweep_task: Option<tokio::task::JoinHandle<()>>,
}

impl WatchTogetherRelayHandle {
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    #[must_use]
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    #[must_use]
    pub fn bind_mode(&self) -> RelayBindMode {
        self.bind_mode
    }

    /// Local loopback WebSocket URL used by the hosting FloatPlay instance itself.
    #[must_use]
    pub fn local_ws_url(&self) -> String {
        relay_ws_url_for_host("127.0.0.1", self.addr.port())
    }

    /// Shareable WebSocket URL for friends (uses detected LAN IPv4 when bound to `Lan`).
    #[must_use]
    pub fn shareable_ws_url(&self, override_host: Option<&str>) -> String {
        if let Some(host) = override_host.map(str::trim).filter(|s| !s.is_empty()) {
            return relay_ws_url_for_host(host, self.addr.port());
        }
        match self.bind_mode {
            RelayBindMode::Lan => {
                let ip = detect_lan_ipv4().unwrap_or(Ipv4Addr::LOCALHOST);
                relay_ws_url_for_host(&ip.to_string(), self.addr.port())
            }
            RelayBindMode::Loopback => self.local_ws_url(),
        }
    }

    /// Signals graceful shutdown without blocking.
    pub fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(sweep) = self.sweep_task.take() {
            sweep.abort();
        }
    }

    /// Signals shutdown and waits for the relay listener task to exit.
    pub async fn stop(mut self) {
        self.shutdown();
        if let Some(task) = self.server_task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for WatchTogetherRelayHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Builds the isolated Watch-Together relay Axum [`Router`].
/// Exposes ONLY `/wt/health` and `/wt/ws` (zero access to FloatPlay's `/v1/*` local RPC).
fn build_watch_together_router(state: Arc<RelayInner>) -> Router {
    Router::new()
        .route(WATCH_TOGETHER_HEALTH_PATH, get(wt_health_handler))
        .route(WATCH_TOGETHER_WS_PATH, get(wt_ws_handler))
        .with_state(state)
}

/// Spawns the isolated on-demand Watch-Together WebSocket relay server.
pub async fn spawn_watch_together_relay(
    config: WatchTogetherRelayConfig,
) -> Result<WatchTogetherRelayHandle, LocalRpcError> {
    let primary_addr = config.bind_mode.bind_addr(config.port);
    let listener = match TcpListener::bind(primary_addr).await {
        Ok(l) => l,
        Err(err) if config.fallback_to_ephemeral && config.port != 0 => {
            warn!(
                addr = %primary_addr,
                error = %err,
                "Watch-Together default port busy; falling back to ephemeral port"
            );
            TcpListener::bind(config.bind_mode.bind_addr(0)).await?
        }
        Err(err) => return Err(err.into()),
    };
    let addr = listener.local_addr()?;
    let bind_mode = config.bind_mode;

    let inner = Arc::new(RelayInner {
        rooms: RwLock::new(HashMap::new()),
        failed_joins_by_ip: Mutex::new(HashMap::new()),
        config,
    });

    let app = build_watch_together_router(Arc::clone(&inner));
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let sweep_inner = Arc::clone(&inner);
    let sweep_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            sweep_inner.sweep_timers().await;
        }
    });

    let server_task = tokio::spawn(async move {
        let svc = app.into_make_service_with_connect_info::<SocketAddr>();
        if let Err(err) = axum::serve(listener, svc)
            .with_graceful_shutdown(async move {
                while !*shutdown_rx.borrow() {
                    if shutdown_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await
        {
            warn!(error = %err, "Watch-Together relay server exited with error");
        }
    });

    Ok(WatchTogetherRelayHandle {
        addr,
        bind_mode,
        shutdown_tx: Some(shutdown_tx),
        server_task: Some(server_task),
        sweep_task: Some(sweep_task),
    })
}

async fn wt_health_handler() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(WatchTogetherHealthResponse {
            ok: true,
            protocol_version: WATCH_TOGETHER_PROTOCOL_VERSION,
        }),
    )
}

async fn wt_ws_handler(
    State(relay): State<Arc<RelayInner>>,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.max_message_size(MAX_WS_FRAME_BYTES)
        .max_frame_size(MAX_WS_FRAME_BYTES)
        .on_upgrade(move |socket| handle_relay_socket(socket, relay, peer_addr.ip()))
}

struct JoinedIdentity {
    room_code: String,
    peer_id: String,
    display_name: String,
}

async fn send_server_json(socket: &mut WebSocket, msg: &WtServerMessage) -> bool {
    let Ok(json) = serde_json::to_string(msg) else {
        return false;
    };
    socket
        .send(ServerWsMessage::Text(json.into()))
        .await
        .is_ok()
}

async fn handle_relay_socket(mut socket: WebSocket, relay: Arc<RelayInner>, peer_ip: IpAddr) {
    let (out_tx, mut out_rx) = mpsc::channel::<WtServerMessage>(OUTBOUND_QUEUE_CAPACITY);

    // Phase 1: Require valid `createRoom` or `joinRoom` within `HANDSHAKE_TIMEOUT`.
    let first_msg = tokio::time::timeout(HANDSHAKE_TIMEOUT, socket.recv()).await;
    let Ok(Some(Ok(ServerWsMessage::Text(text)))) = first_msg else {
        let _ = send_server_json(
            &mut socket,
            &WtServerMessage::Error {
                code: "HANDSHAKE_TIMEOUT".to_string(),
                message: "expected createRoom or joinRoom message".to_string(),
            },
        )
        .await;
        return;
    };

    if text.len() > MAX_WS_FRAME_BYTES {
        let _ = send_server_json(
            &mut socket,
            &WtServerMessage::Error {
                code: "FRAME_TOO_LARGE".to_string(),
                message: "message exceeds frame limit".to_string(),
            },
        )
        .await;
        return;
    }

    let parsed: WtClientMessage = match serde_json::from_str(text.as_str()) {
        Ok(m) => m,
        Err(err) => {
            let _ = send_server_json(
                &mut socket,
                &WtServerMessage::Error {
                    code: "INVALID_MESSAGE".to_string(),
                    message: format!("malformed handshake payload: {err}"),
                },
            )
            .await;
            return;
        }
    };

    let identity = match parsed {
        WtClientMessage::CreateRoom {
            protocol_version,
            display_name,
            control_mode,
            require_token,
            initial_media,
            initial_position_sec,
            initial_paused,
            initial_speed,
        } => {
            if protocol_version != WATCH_TOGETHER_PROTOCOL_VERSION {
                let _ = send_server_json(
                    &mut socket,
                    &WtServerMessage::Error {
                        code: "PROTOCOL_MISMATCH".to_string(),
                        message: format!("unsupported protocol version {protocol_version}"),
                    },
                )
                .await;
                return;
            }
            if let Some(ref m) = initial_media {
                if let Err(err) = validate_watch_together_media(m) {
                    let _ = send_server_json(
                        &mut socket,
                        &WtServerMessage::Error {
                            code: "INVALID_MEDIA".to_string(),
                            message: err.to_string(),
                        },
                    )
                    .await;
                    return;
                }
            }

            let mut rooms = relay.rooms.write().await;
            if rooms.len() >= MAX_ACTIVE_ROOMS {
                let _ = send_server_json(
                    &mut socket,
                    &WtServerMessage::Error {
                        code: "RELAY_FULL".to_string(),
                        message: "relay room limit reached".to_string(),
                    },
                )
                .await;
                return;
            }

            let mut room_code = generate_room_code();
            while rooms.contains_key(&room_code) {
                room_code = generate_room_code();
            }
            let join_token = require_token.then(generate_secret_token);
            let host_secret = generate_secret_token();
            let peer_id = generate_secret_token();
            let clean_name = sanitize_display_name(&display_name);
            let server_time_ms = now_ms();

            let mut peers = HashMap::new();
            peers.insert(
                peer_id.clone(),
                PeerConn {
                    peer_id: peer_id.clone(),
                    display_name: clean_name.clone(),
                    is_host: true,
                    buffering: false,
                    media_ready: initial_media.is_some(),
                    rtt_ms: None,
                    joined_at: Instant::now(),
                    tx: out_tx.clone(),
                },
            );

            let room = RoomRecord {
                _room_code: room_code.clone(),
                join_token: join_token.clone(),
                host_secret: host_secret.clone(),
                host_peer_id: peer_id.clone(),
                host_disconnected_at: None,
                control_mode,
                seq: 1,
                media: initial_media,
                user_paused: initial_paused,
                buffering_since: HashMap::new(),
                position_sec: sanitize_room_position(initial_position_sec),
                speed: sanitize_room_speed(initial_speed),
                anchor_server_ms: server_time_ms,
                updated_by_peer_id: Some(peer_id.clone()),
                updated_by_name: Some(clean_name.clone()),
                peers,
            };

            let reply = WtServerMessage::RoomCreated {
                protocol_version: WATCH_TOGETHER_PROTOCOL_VERSION,
                room_code: room_code.clone(),
                join_token,
                host_secret,
                peer_id: peer_id.clone(),
                control_mode,
                server_time_ms,
                state: room.snapshot(),
                participants: room.participants(),
            };
            rooms.insert(room_code.clone(), room);
            drop(rooms);

            if !send_server_json(&mut socket, &reply).await {
                let mut rooms = relay.rooms.write().await;
                rooms.remove(&room_code);
                return;
            }

            JoinedIdentity {
                room_code,
                peer_id,
                display_name: clean_name,
            }
        }
        WtClientMessage::JoinRoom {
            protocol_version,
            room_code,
            token,
            host_secret,
            display_name,
            resume_peer_id,
        } => {
            if protocol_version != WATCH_TOGETHER_PROTOCOL_VERSION {
                let _ = send_server_json(
                    &mut socket,
                    &WtServerMessage::Error {
                        code: "PROTOCOL_MISMATCH".to_string(),
                        message: format!("unsupported protocol version {protocol_version}"),
                    },
                )
                .await;
                return;
            }

            if !relay.check_join_rate_limit(peer_ip).await {
                let _ = send_server_json(
                    &mut socket,
                    &WtServerMessage::Error {
                        code: "RATE_LIMITED".to_string(),
                        message: "too many failed join attempts; try again later".to_string(),
                    },
                )
                .await;
                return;
            }

            let norm_code = normalize_room_code(&room_code);
            let clean_name = sanitize_display_name(&display_name);
            let server_time_ms = now_ms();

            let mut rooms = relay.rooms.write().await;
            let Some(room) = rooms.get_mut(&norm_code) else {
                drop(rooms);
                relay.record_failed_join(peer_ip).await;
                let _ = send_server_json(
                    &mut socket,
                    &WtServerMessage::Error {
                        code: "INVALID_ROOM_OR_TOKEN".to_string(),
                        message: "invalid room code or invite token".to_string(),
                    },
                )
                .await;
                return;
            };

            let valid_host_secret = host_secret
                .as_deref()
                .map(|s| constant_time_eq(s, &room.host_secret))
                .unwrap_or(false);

            if let Some(required) = room.join_token.as_deref() {
                let supplied = token.as_deref().unwrap_or("");
                if !valid_host_secret && !constant_time_eq(supplied, required) {
                    drop(rooms);
                    relay.record_failed_join(peer_ip).await;
                    let _ = send_server_json(
                        &mut socket,
                        &WtServerMessage::Error {
                            code: "INVALID_ROOM_OR_TOKEN".to_string(),
                            message: "invalid room code or invite token".to_string(),
                        },
                    )
                    .await;
                    return;
                }
            }

            // Reclaim peer ID cleanly on reconnect (avoid duplicate ghost entries).
            let peer_id = match resume_peer_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 64)
            {
                Some(prev) => prev.to_string(),
                None => generate_secret_token(),
            };
            let replacing = room.peers.remove(&peer_id).is_some();
            if !replacing && room.peers.len() >= MAX_PEERS_PER_ROOM {
                let _ = send_server_json(
                    &mut socket,
                    &WtServerMessage::Error {
                        code: "ROOM_FULL".to_string(),
                        message: "room has reached participant limit".to_string(),
                    },
                )
                .await;
                return;
            }
            room.buffering_since.remove(&peer_id);

            let is_host = valid_host_secret || room.host_peer_id == peer_id;
            if is_host {
                for existing in room.peers.values_mut() {
                    existing.is_host = false;
                }
                room.host_peer_id = peer_id.clone();
                room.host_disconnected_at = None;
            }

            room.peers.insert(
                peer_id.clone(),
                PeerConn {
                    peer_id: peer_id.clone(),
                    display_name: clean_name.clone(),
                    is_host,
                    buffering: false,
                    media_ready: false,
                    rtt_ms: None,
                    joined_at: Instant::now(),
                    tx: out_tx.clone(),
                },
            );

            let reply = WtServerMessage::RoomJoined {
                protocol_version: WATCH_TOGETHER_PROTOCOL_VERSION,
                room_code: norm_code.clone(),
                peer_id: peer_id.clone(),
                is_host,
                control_mode: room.control_mode,
                server_time_ms,
                state: room.snapshot(),
                participants: room.participants(),
            };
            room.broadcast_participants();
            if !replacing {
                room.broadcast_notice(
                    RoomNoticeKind::Joined,
                    &clean_name,
                    format!("{clean_name} joined the room"),
                    None,
                    server_time_ms,
                );
            }
            drop(rooms);

            if !send_server_json(&mut socket, &reply).await {
                remove_peer_from_room(&relay, &norm_code, &peer_id, &clean_name).await;
                return;
            }

            JoinedIdentity {
                room_code: norm_code,
                peer_id,
                display_name: clean_name,
            }
        }
        _ => {
            let _ = send_server_json(
                &mut socket,
                &WtServerMessage::Error {
                    code: "HANDSHAKE_REQUIRED".to_string(),
                    message: "send createRoom or joinRoom first".to_string(),
                },
            )
            .await;
            return;
        }
    };

    // Phase 2: Bidirectional relay loop with per-peer rate limiting.
    let mut msg_window: VecDeque<Instant> = VecDeque::with_capacity(MAX_MESSAGES_PER_SEC + 2);
    loop {
        tokio::select! {
            outgoing = out_rx.recv() => {
                let Some(msg) = outgoing else { break };
                if !send_server_json(&mut socket, &msg).await {
                    break;
                }
            }
            incoming = socket.recv() => {
                let Some(Ok(frame)) = incoming else { break };
                match frame {
                    ServerWsMessage::Text(text) => {
                        if text.len() > MAX_WS_FRAME_BYTES {
                            let _ = out_tx.try_send(WtServerMessage::Error {
                                code: "FRAME_TOO_LARGE".to_string(),
                                message: "message exceeds frame limit".to_string(),
                            });
                            continue;
                        }
                        let now = Instant::now();
                        while let Some(front) = msg_window.front() {
                            if now.saturating_duration_since(*front) >= Duration::from_secs(1) {
                                msg_window.pop_front();
                            } else {
                                break;
                            }
                        }
                        if msg_window.len() >= MAX_MESSAGES_PER_SEC {
                            let _ = out_tx.try_send(WtServerMessage::Error {
                                code: "RATE_LIMITED".to_string(),
                                message: "message rate exceeded".to_string(),
                            });
                            continue;
                        }
                        msg_window.push_back(now);

                        let msg: WtClientMessage = match serde_json::from_str(text.as_str()) {
                            Ok(m) => m,
                            Err(err) => {
                                let _ = out_tx.try_send(WtServerMessage::Error {
                                    code: "INVALID_MESSAGE".to_string(),
                                    message: format!("malformed message: {err}"),
                                });
                                continue;
                            }
                        };

                        if matches!(msg, WtClientMessage::LeaveRoom {}) {
                            break;
                        }
                        process_peer_message(&relay, &identity, msg, &out_tx).await;
                    }
                    ServerWsMessage::Close(_) => break,
                    ServerWsMessage::Ping(_) | ServerWsMessage::Pong(_) => {}
                    ServerWsMessage::Binary(_) => {
                        let _ = out_tx.try_send(WtServerMessage::Error {
                            code: "INVALID_MESSAGE".to_string(),
                            message: "binary frames are not supported".to_string(),
                        });
                    }
                }
            }
        }
    }

    remove_peer_from_room(
        &relay,
        &identity.room_code,
        &identity.peer_id,
        &identity.display_name,
    )
    .await;
}

async fn process_peer_message(
    relay: &Arc<RelayInner>,
    id: &JoinedIdentity,
    msg: WtClientMessage,
    out_tx: &mpsc::Sender<WtServerMessage>,
) {
    let server_now = now_ms();
    match msg {
        WtClientMessage::Ping {
            nonce,
            client_time_ms,
        } => {
            let _ = out_tx.try_send(WtServerMessage::Pong {
                nonce,
                client_time_ms,
                server_time_ms: server_now,
            });
        }
        WtClientMessage::Heartbeat {
            position_sec,
            rtt_ms,
            ..
        } => {
            let mut rooms = relay.rooms.write().await;
            let Some(room) = rooms.get_mut(&id.room_code) else {
                return;
            };
            let Some(peer) = room.peers.get_mut(&id.peer_id) else {
                return;
            };
            let rtt_changed = rtt_ms.is_some() && peer.rtt_ms != rtt_ms;
            if let Some(rtt) = rtt_ms {
                peer.rtt_ms = Some(rtt.min(60_000));
            }
            let is_host = peer.is_host;
            // Host heartbeat softly keeps anchor fresh when no explicit control happened.
            if is_host
                && !room.effective_paused()
                && position_sec.is_finite()
                && position_sec >= 0.0
            {
                let projected = room.projected_position_sec(server_now);
                if (position_sec - projected).abs() <= 2.5 {
                    room.position_sec = position_sec;
                    room.anchor_server_ms = server_now;
                }
            }
            if rtt_changed {
                room.broadcast_participants();
            }
        }
        WtClientMessage::MediaReady {
            ready,
            matched_media: _,
        } => {
            let mut rooms = relay.rooms.write().await;
            let Some(room) = rooms.get_mut(&id.room_code) else {
                return;
            };
            if let Some(peer) = room.peers.get_mut(&id.peer_id) {
                if peer.media_ready != ready {
                    peer.media_ready = ready;
                    room.broadcast_participants();
                }
            }
        }
        WtClientMessage::SetControlMode { control_mode } => {
            let mut rooms = relay.rooms.write().await;
            let Some(room) = rooms.get_mut(&id.room_code) else {
                return;
            };
            let is_host = room
                .peers
                .get(&id.peer_id)
                .map(|p| p.is_host)
                .unwrap_or(false);
            if !is_host {
                let _ = out_tx.try_send(WtServerMessage::Error {
                    code: "HOST_ONLY".to_string(),
                    message: "only the host can change control permissions".to_string(),
                });
                return;
            }
            room.control_mode = control_mode;
            room.seq += 1;
            room.broadcast_state(server_now, StateSyncReason::ControlModeChanged);
            let label = match control_mode {
                RoomControlMode::Anyone => "Anyone can control playback",
                RoomControlMode::HostOnly => "Host-only controls enabled",
            };
            room.broadcast_notice(
                RoomNoticeKind::ControlModeChanged,
                &id.display_name,
                label.to_string(),
                None,
                server_now,
            );
        }
        WtClientMessage::Buffering {
            buffering,
            position_sec,
        } => {
            let mut rooms = relay.rooms.write().await;
            let Some(room) = rooms.get_mut(&id.room_code) else {
                return;
            };
            let Some(peer) = room.peers.get_mut(&id.peer_id) else {
                return;
            };
            if peer.buffering == buffering {
                return;
            }
            peer.buffering = buffering;
            let prev_effective_paused = room.effective_paused();
            if buffering {
                room.buffering_since
                    .insert(id.peer_id.clone(), Instant::now());
            } else {
                room.buffering_since.remove(&id.peer_id);
            }
            let next_effective_paused = room.effective_paused();
            room.broadcast_participants();

            if !prev_effective_paused && next_effective_paused {
                let anchor_pos = if position_sec.is_finite() && position_sec >= 0.0 {
                    position_sec
                } else {
                    room.projected_position_sec(server_now)
                };
                room.position_sec = anchor_pos;
                room.anchor_server_ms = server_now;
                room.seq += 1;
                room.updated_by_peer_id = Some(id.peer_id.clone());
                room.updated_by_name = Some(id.display_name.clone());
                room.broadcast_state(server_now, StateSyncReason::BufferPause);
                room.broadcast_notice(
                    RoomNoticeKind::BufferingPause,
                    &id.display_name,
                    format!("Waiting for {} (buffering)…", id.display_name),
                    Some(anchor_pos),
                    server_now,
                );
            } else if prev_effective_paused && !next_effective_paused {
                // Only reaches here when `user_paused == false` and last buffering peer cleared.
                room.anchor_server_ms = server_now;
                room.seq += 1;
                room.updated_by_peer_id = Some(id.peer_id.clone());
                room.updated_by_name = Some(id.display_name.clone());
                room.broadcast_state(server_now, StateSyncReason::BufferResume);
                room.broadcast_notice(
                    RoomNoticeKind::BufferingResume,
                    &id.display_name,
                    format!("{} caught up — resuming", id.display_name),
                    Some(room.position_sec),
                    server_now,
                );
            }
        }
        WtClientMessage::Control { action } => {
            if let RoomControlAction::ChangeMedia { ref media, .. } = action {
                if let Err(err) = validate_watch_together_media(media) {
                    let _ = out_tx.try_send(WtServerMessage::Error {
                        code: "INVALID_MEDIA".to_string(),
                        message: err.to_string(),
                    });
                    return;
                }
            }

            let mut rooms = relay.rooms.write().await;
            let Some(room) = rooms.get_mut(&id.room_code) else {
                return;
            };
            let is_host = room
                .peers
                .get(&id.peer_id)
                .map(|p| p.is_host)
                .unwrap_or(false);
            if room.control_mode == RoomControlMode::HostOnly && !is_host {
                let _ = out_tx.try_send(WtServerMessage::Error {
                    code: "HOST_ONLY".to_string(),
                    message: "host-only controls are enabled".to_string(),
                });
                return;
            }

            room.seq += 1;
            room.updated_by_peer_id = Some(id.peer_id.clone());
            room.updated_by_name = Some(id.display_name.clone());
            room.anchor_server_ms = server_now;

            match action {
                RoomControlAction::Play { position_sec } => {
                    let pos = sanitize_room_position(position_sec);
                    room.user_paused = false;
                    if !room.buffering_since.is_empty() {
                        room.buffering_since.clear();
                        for peer in room.peers.values_mut() {
                            peer.buffering = false;
                        }
                        room.broadcast_participants();
                    }
                    room.position_sec = pos;
                    room.broadcast_state(server_now, StateSyncReason::Play);
                    room.broadcast_notice(
                        RoomNoticeKind::Play,
                        &id.display_name,
                        format!("{} resumed at {}", id.display_name, format_mmss(pos)),
                        Some(pos),
                        server_now,
                    );
                }
                RoomControlAction::Pause { position_sec } => {
                    let pos = sanitize_room_position(position_sec);
                    room.user_paused = true;
                    room.position_sec = pos;
                    room.broadcast_state(server_now, StateSyncReason::Pause);
                    room.broadcast_notice(
                        RoomNoticeKind::Pause,
                        &id.display_name,
                        format!("{} paused at {}", id.display_name, format_mmss(pos)),
                        Some(pos),
                        server_now,
                    );
                }
                RoomControlAction::Seek {
                    position_sec,
                    paused,
                } => {
                    let pos = sanitize_room_position(position_sec);
                    room.position_sec = pos;
                    if let Some(p) = paused {
                        room.user_paused = p;
                    }
                    room.broadcast_state(server_now, StateSyncReason::Seek);
                    room.broadcast_notice(
                        RoomNoticeKind::Seek,
                        &id.display_name,
                        format!("{} seeked to {}", id.display_name, format_mmss(pos)),
                        Some(pos),
                        server_now,
                    );
                }
                RoomControlAction::SetSpeed {
                    speed,
                    position_sec,
                } => {
                    let spd = sanitize_room_speed(speed);
                    let pos = sanitize_room_position(position_sec);
                    room.speed = spd;
                    room.position_sec = pos;
                    room.broadcast_state(server_now, StateSyncReason::Speed);
                    room.broadcast_notice(
                        RoomNoticeKind::Speed,
                        &id.display_name,
                        format!("{} set speed to {:.2}×", id.display_name, spd),
                        Some(pos),
                        server_now,
                    );
                }
                RoomControlAction::ChangeMedia {
                    media,
                    position_sec,
                    paused,
                } => {
                    let label = media.display_label();
                    room.media = Some(media);
                    room.position_sec = sanitize_room_position(position_sec);
                    room.user_paused = paused;
                    room.buffering_since.clear();
                    for peer in room.peers.values_mut() {
                        peer.buffering = false;
                        peer.media_ready = peer.peer_id == id.peer_id;
                    }
                    room.broadcast_participants();
                    room.broadcast_state(server_now, StateSyncReason::MediaChange);
                    room.broadcast_notice(
                        RoomNoticeKind::MediaChange,
                        &id.display_name,
                        format!("{} loaded {label}", id.display_name),
                        Some(room.position_sec),
                        server_now,
                    );
                }
            }
        }
        WtClientMessage::CreateRoom { .. }
        | WtClientMessage::JoinRoom { .. }
        | WtClientMessage::LeaveRoom {} => {}
    }
}

async fn remove_peer_from_room(
    relay: &Arc<RelayInner>,
    room_code: &str,
    peer_id: &str,
    display_name: &str,
) {
    let server_now = now_ms();
    let mut rooms = relay.rooms.write().await;
    let Some(room) = rooms.get_mut(room_code) else {
        return;
    };
    let Some(removed) = room.peers.remove(peer_id) else {
        return;
    };
    let was_buffer_paused = !room.user_paused && !room.buffering_since.is_empty();
    room.buffering_since.remove(peer_id);

    if removed.is_host {
        room.host_disconnected_at = Some(Instant::now());
    }

    if !room.peers.is_empty() {
        room.broadcast_participants();
        room.broadcast_notice(
            RoomNoticeKind::Left,
            display_name,
            format!("{display_name} left the room"),
            None,
            server_now,
        );
        if was_buffer_paused && !room.user_paused && room.buffering_since.is_empty() {
            room.seq += 1;
            room.anchor_server_ms = server_now;
            room.broadcast_state(server_now, StateSyncReason::BufferResume);
            room.broadcast_notice(
                RoomNoticeKind::BufferingResume,
                display_name,
                format!("Resumed after {display_name} left"),
                Some(room.position_sec),
                server_now,
            );
        }
    } else if !removed.is_host {
        rooms.remove(room_code);
    }
}

// ---------------------------------------------------------------------------
// Reusable WebSocket Client (Works with Built-In & External ws/wss Relays)
// ---------------------------------------------------------------------------

/// Events emitted from a connected [`WatchTogetherClient`] background task.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum WatchTogetherClientEvent {
    Message(WtServerMessage),
    Disconnected(String),
}

/// Asynchronous handle for sending Watch-Together wire messages to any `ws://` or `wss://` relay.
#[derive(Clone)]
pub struct WatchTogetherClient {
    tx: mpsc::Sender<WtClientMessage>,
    abort: Arc<Mutex<Option<tokio::task::AbortHandle>>>,
}

impl WatchTogetherClient {
    /// Connects to `relay_url`, sends `handshake`, and forwards server frames over `events_rx`.
    pub async fn connect(
        relay_url: &str,
        handshake: WtClientMessage,
    ) -> Result<(Self, mpsc::Receiver<WatchTogetherClientEvent>), LocalRpcError> {
        let valid_url = validate_relay_url(relay_url)?;
        let (ws_stream, _) = tokio_tungstenite::connect_async(valid_url.as_str())
            .await
            .map_err(|err| {
                LocalRpcError::Io(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    err.to_string(),
                ))
            })?;
        let (mut sink, mut stream) = ws_stream.split();

        let handshake_json = serde_json::to_string(&handshake)?;
        sink.send(ClientWsMessage::Text(handshake_json.into()))
            .await
            .map_err(|err| {
                LocalRpcError::Io(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    err.to_string(),
                ))
            })?;

        let (tx, mut rx) = mpsc::channel::<WtClientMessage>(OUTBOUND_QUEUE_CAPACITY);
        let (ev_tx, ev_rx) = mpsc::channel::<WatchTogetherClientEvent>(128);

        let task = tokio::spawn(async move {
            let reason = loop {
                tokio::select! {
                    outgoing = rx.recv() => {
                        let Some(msg) = outgoing else {
                            let _ = sink.send(ClientWsMessage::Close(None)).await;
                            break "closed by client".to_string();
                        };
                        let Ok(json) = serde_json::to_string(&msg) else {
                            continue;
                        };
                        if let Err(err) = sink.send(ClientWsMessage::Text(json.into())).await {
                            break format!("send failed: {err}");
                        }
                    }
                    incoming = stream.next() => {
                        match incoming {
                            Some(Ok(ClientWsMessage::Text(text))) => {
                                match serde_json::from_str::<WtServerMessage>(text.as_str()) {
                                    Ok(parsed) => {
                                        if ev_tx.send(WatchTogetherClientEvent::Message(parsed)).await.is_err() {
                                            break "receiver dropped".to_string();
                                        }
                                    }
                                    Err(err) => {
                                        debug!(error = %err, "ignoring unknown Watch-Together server frame");
                                    }
                                }
                            }
                            Some(Ok(ClientWsMessage::Ping(data))) => {
                                let _ = sink.send(ClientWsMessage::Pong(data)).await;
                            }
                            Some(Ok(ClientWsMessage::Close(frame))) => {
                                break frame
                                    .map(|f| f.reason.to_string())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or_else(|| "server closed connection".to_string());
                            }
                            Some(Ok(ClientWsMessage::Pong(_))) | Some(Ok(ClientWsMessage::Binary(_))) | Some(Ok(ClientWsMessage::Frame(_))) => {}
                            Some(Err(err)) => {
                                break format!("connection error: {err}");
                            }
                            None => break "disconnected".to_string(),
                        }
                    }
                }
            };
            let _ = ev_tx
                .send(WatchTogetherClientEvent::Disconnected(reason))
                .await;
        });

        Ok((
            Self {
                tx,
                abort: Arc::new(Mutex::new(Some(task.abort_handle()))),
            },
            ev_rx,
        ))
    }

    /// Sends a protocol message asynchronously (returns error if the socket closed).
    pub async fn send(&self, msg: WtClientMessage) -> Result<(), LocalRpcError> {
        self.tx.send(msg).await.map_err(|_| {
            LocalRpcError::Io(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "watch-together socket closed",
            ))
        })
    }

    /// Attempts to enqueue a message without blocking.
    pub fn try_send(&self, msg: WtClientMessage) -> Result<(), LocalRpcError> {
        self.tx.try_send(msg).map_err(|_| {
            LocalRpcError::Io(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "watch-together outbound queue closed or full",
            ))
        })
    }

    /// Aborts the background WebSocket loop immediately.
    pub async fn close(&self) {
        let _ = self.tx.try_send(WtClientMessage::LeaveRoom {});
        if let Some(handle) = self.abort.lock().await.take() {
            handle.abort();
        }
    }
}

/// Checks whether a room code string looks plausibly formatted.
#[must_use]
pub fn is_valid_room_code(raw: &str) -> bool {
    let norm = normalize_room_code(raw);
    norm.len() >= 4 && norm.len() <= 16 && norm.chars().all(|c| c.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn recv_msg(rx: &mut mpsc::Receiver<WatchTogetherClientEvent>) -> WtServerMessage {
        tokio::time::timeout(Duration::from_secs(3), async {
            match rx.recv().await {
                Some(WatchTogetherClientEvent::Message(msg)) => msg,
                Some(WatchTogetherClientEvent::Disconnected(r)) => {
                    panic!("unexpected disconnect: {r}")
                }
                None => panic!("event channel closed"),
            }
        })
        .await
        .expect("timed out waiting for Watch-Together message")
    }

    #[test]
    fn validates_invite_uri_and_media_security() {
        let uri = build_room_invite_uri(
            "k7m-9p2",
            Some("ws://192.168.1.42:21471/wt/ws"),
            Some("secret123"),
        )
        .unwrap();
        let invite = parse_room_invite_uri(&uri).unwrap();
        assert_eq!(invite.room_code, "K7M9P2");
        assert_eq!(
            invite.relay_url.as_deref(),
            Some("ws://192.168.1.42:21471/wt/ws")
        );
        assert_eq!(invite.token.as_deref(), Some("secret123"));

        let short = parse_room_invite_uri(
            "floatplay://room/AB3CD4?relay=wss%3A%2F%2Frelay.example%2Fwt%2Fws",
        )
        .unwrap();
        assert_eq!(short.room_code, "AB3CD4");

        // Reject unsafe schemes or credentials in relay URL.
        assert!(validate_relay_url("http://192.168.1.42:21471/wt/ws").is_err());
        assert!(validate_relay_url("ws://user:pass@relay.example/wt/ws").is_err());
        assert!(validate_relay_url("wss://relay.example/wt/ws#frag").is_err());

        // Reject loopback / file:// stream URLs.
        assert!(
            validate_watch_together_media(&WatchTogetherMedia::StreamUrl {
                url: "http://127.0.0.1:11470/abc/0".to_string(),
                title: None,
                is_live: false,
            })
            .is_err()
        );
        assert!(
            validate_watch_together_media(&WatchTogetherMedia::StreamUrl {
                url: "file:///etc/passwd".to_string(),
                title: None,
                is_live: false,
            })
            .is_err()
        );
        assert!(validate_watch_together_media(&WatchTogetherMedia::Stremio {
            imdb_id: "tt0944947".to_string(),
            season: Some(1),
            episode: Some(2),
            title: Some("Winter Is Coming".to_string()),
            info_hash: Some("deadbeef01234567".to_string()),
            file_idx: Some(0),
        })
        .is_ok());
        assert!(constant_time_eq("abc123", "abc123"));
        assert!(!constant_time_eq("abc123", "abc124"));
        assert!(!constant_time_eq("abc", "abcd"));
    }

    #[test]
    fn room_code_generation_and_display_formatting() {
        let code = generate_room_code();
        assert_eq!(code.len(), ROOM_CODE_LEN);
        assert!(code.bytes().all(|b| ROOM_CODE_ALPHABET.contains(&b)));
        assert_eq!(format_room_code_display("k7m9p2"), "K7M-9P2");
        assert_eq!(extract_basename(r"C:\Movies\Dune.mkv"), "Dune.mkv");
        assert_eq!(extract_basename("/home/alex/Dune.mkv"), "Dune.mkv");
        assert_eq!(format_mmss(1450.0), "24:10");
        assert_eq!(format_mmss(3665.0), "1:01:05");
    }

    #[tokio::test]
    async fn relay_health_room_flow_buffering_and_host_only_enforcement() {
        let relay = spawn_watch_together_relay(WatchTogetherRelayConfig::for_testing())
            .await
            .unwrap();
        let ws_url = relay.local_ws_url();

        let health: WatchTogetherHealthResponse = reqwest::get(format!(
            "http://{}{}",
            relay.addr(),
            WATCH_TOGETHER_HEALTH_PATH
        ))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert!(health.ok);
        assert_eq!(health.protocol_version, WATCH_TOGETHER_PROTOCOL_VERSION);

        // Host creates a token-protected room.
        let (host, mut host_rx) = WatchTogetherClient::connect(
            &ws_url,
            WtClientMessage::CreateRoom {
                protocol_version: WATCH_TOGETHER_PROTOCOL_VERSION,
                display_name: "Alex".to_string(),
                control_mode: RoomControlMode::Anyone,
                require_token: true,
                initial_media: Some(WatchTogetherMedia::Youtube {
                    video_id: "dQw4w9WgXcQ".to_string(),
                    url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
                    title: Some("Sample".to_string()),
                    is_live: false,
                }),
                initial_position_sec: 12.0,
                initial_paused: false,
                initial_speed: 1.0,
            },
        )
        .await
        .unwrap();

        let (room_code, join_token, host_secret) = match recv_msg(&mut host_rx).await {
            WtServerMessage::RoomCreated {
                room_code,
                join_token,
                host_secret,
                ..
            } => (room_code, join_token.unwrap(), host_secret),
            other => panic!("expected RoomCreated, got {other:?}"),
        };

        // Wrong token rejected with generic error.
        let (_bad, mut bad_rx) = WatchTogetherClient::connect(
            &ws_url,
            WtClientMessage::JoinRoom {
                protocol_version: WATCH_TOGETHER_PROTOCOL_VERSION,
                room_code: room_code.clone(),
                token: Some("wrong-token".to_string()),
                host_secret: None,
                display_name: "Mallory".to_string(),
                resume_peer_id: None,
            },
        )
        .await
        .unwrap();
        match recv_msg(&mut bad_rx).await {
            WtServerMessage::Error { code, .. } => assert_eq!(code, "INVALID_ROOM_OR_TOKEN"),
            other => panic!("expected INVALID_ROOM_OR_TOKEN, got {other:?}"),
        }

        // Guest joins with valid token.
        let (guest, mut guest_rx) = WatchTogetherClient::connect(
            &ws_url,
            WtClientMessage::JoinRoom {
                protocol_version: WATCH_TOGETHER_PROTOCOL_VERSION,
                room_code: room_code.clone(),
                token: Some(join_token.clone()),
                host_secret: None,
                display_name: "Sam".to_string(),
                resume_peer_id: None,
            },
        )
        .await
        .unwrap();
        match recv_msg(&mut guest_rx).await {
            WtServerMessage::RoomJoined { is_host, state, .. } => {
                assert!(!is_host);
                assert!((state.position_sec - 12.0).abs() < 0.01);
            }
            other => panic!("expected RoomJoined, got {other:?}"),
        }

        // Host enables host-only controls -> guest pause is rejected.
        host.send(WtClientMessage::SetControlMode {
            control_mode: RoomControlMode::HostOnly,
        })
        .await
        .unwrap();
        loop {
            if let WtServerMessage::StateSync {
                reason: StateSyncReason::ControlModeChanged,
                control_mode,
                ..
            } = recv_msg(&mut guest_rx).await
            {
                assert_eq!(control_mode, RoomControlMode::HostOnly);
                break;
            }
        }
        guest
            .send(WtClientMessage::Control {
                action: RoomControlAction::Pause { position_sec: 20.0 },
            })
            .await
            .unwrap();
        loop {
            if let WtServerMessage::Error { code, .. } = recv_msg(&mut guest_rx).await {
                assert_eq!(code, "HOST_ONLY");
                break;
            }
        }

        // Buffering auto-pauses and resumes cleanly without clobbering user_paused.
        guest
            .send(WtClientMessage::Buffering {
                buffering: true,
                position_sec: 15.0,
            })
            .await
            .unwrap();
        loop {
            if let WtServerMessage::StateSync {
                reason: StateSyncReason::BufferPause,
                state,
                ..
            } = recv_msg(&mut host_rx).await
            {
                assert!(state.paused);
                assert!(!state.user_paused);
                assert_eq!(state.buffering_peers, vec!["Sam".to_string()]);
                break;
            }
        }
        guest
            .send(WtClientMessage::Buffering {
                buffering: false,
                position_sec: 15.0,
            })
            .await
            .unwrap();
        loop {
            if let WtServerMessage::StateSync {
                reason: StateSyncReason::BufferResume,
                state,
                ..
            } = recv_msg(&mut host_rx).await
            {
                assert!(!state.paused);
                assert!(!state.user_paused);
                assert!(state.buffering_peers.is_empty());
                break;
            }
        }

        // Explicit user pause is NOT overwritten when a buffering peer later clears.
        host.send(WtClientMessage::Control {
            action: RoomControlAction::Pause { position_sec: 18.0 },
        })
        .await
        .unwrap();
        loop {
            if let WtServerMessage::StateSync {
                reason: StateSyncReason::Pause,
                state,
                ..
            } = recv_msg(&mut host_rx).await
            {
                assert!(state.paused && state.user_paused);
                break;
            }
        }

        // Unpause -> guest buffers -> guest disconnects -> room auto-resumes.
        host.send(WtClientMessage::Control {
            action: RoomControlAction::Play { position_sec: 18.0 },
        })
        .await
        .unwrap();
        loop {
            if let WtServerMessage::StateSync {
                reason: StateSyncReason::Play,
                state,
                ..
            } = recv_msg(&mut host_rx).await
            {
                assert!(!state.paused && !state.user_paused);
                break;
            }
        }
        guest
            .send(WtClientMessage::Buffering {
                buffering: true,
                position_sec: 19.0,
            })
            .await
            .unwrap();
        loop {
            if let WtServerMessage::StateSync {
                reason: StateSyncReason::BufferPause,
                state,
                ..
            } = recv_msg(&mut host_rx).await
            {
                assert!(state.paused && !state.user_paused);
                break;
            }
        }
        guest.close().await;
        loop {
            if let WtServerMessage::StateSync {
                reason: StateSyncReason::BufferResume,
                state,
                ..
            } = recv_msg(&mut host_rx).await
            {
                assert!(!state.paused && state.buffering_peers.is_empty());
                break;
            }
        }

        // Host reconnect with valid hostSecret reclaims host role.
        let (rejoined_host, mut rejoined_rx) = WatchTogetherClient::connect(
            &ws_url,
            WtClientMessage::JoinRoom {
                protocol_version: WATCH_TOGETHER_PROTOCOL_VERSION,
                room_code,
                token: None,
                host_secret: Some(host_secret),
                display_name: "Alex".to_string(),
                resume_peer_id: None,
            },
        )
        .await
        .unwrap();
        match recv_msg(&mut rejoined_rx).await {
            WtServerMessage::RoomJoined { is_host, .. } => assert!(is_host),
            other => panic!("expected RoomJoined as host, got {other:?}"),
        }

        rejoined_host.close().await;
        host.close().await;
        relay.stop().await;
    }

    #[tokio::test]
    async fn relay_enforces_join_rate_limit() {
        let relay = spawn_watch_together_relay(WatchTogetherRelayConfig::for_testing())
            .await
            .unwrap();
        let ws_url = relay.local_ws_url();

        for _ in 0..MAX_FAILED_JOINS_PER_IP {
            let (_c, mut rx) = WatchTogetherClient::connect(
                &ws_url,
                WtClientMessage::JoinRoom {
                    protocol_version: WATCH_TOGETHER_PROTOCOL_VERSION,
                    room_code: "ZZZZZZ".to_string(),
                    token: None,
                    host_secret: None,
                    display_name: "Attacker".to_string(),
                    resume_peer_id: None,
                },
            )
            .await
            .unwrap();
            match recv_msg(&mut rx).await {
                WtServerMessage::Error { code, .. } => assert_eq!(code, "INVALID_ROOM_OR_TOKEN"),
                other => panic!("expected INVALID_ROOM_OR_TOKEN, got {other:?}"),
            }
        }

        let (_c, mut rx) = WatchTogetherClient::connect(
            &ws_url,
            WtClientMessage::JoinRoom {
                protocol_version: WATCH_TOGETHER_PROTOCOL_VERSION,
                room_code: "ZZZZZZ".to_string(),
                token: None,
                host_secret: None,
                display_name: "Attacker".to_string(),
                resume_peer_id: None,
            },
        )
        .await
        .unwrap();
        match recv_msg(&mut rx).await {
            WtServerMessage::Error { code, .. } => assert_eq!(code, "RATE_LIMITED"),
            other => panic!("expected RATE_LIMITED, got {other:?}"),
        }

        relay.stop().await;
    }
}
