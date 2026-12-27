//! Scrubber hover video thumbnail service: YouTube storyboard specs, SSRF-safe local/Stremio
//! frame extraction (`ffmpeg` primary, low-priority headless `mpv` fallback), bounded LRU caching,
//! negative-failure cooldown, single-flight coalescing, and latest-wins preemptive cancellation.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{watch, Semaphore};
use url::Url;
use uuid::Uuid;

use crate::auth::is_trusted_hud_origin;
use crate::server::RpcAppState;
use crate::watch_together::constant_time_eq;
pub use crate::ytdlp::StoryboardSpec;

/// Default scrub-bucket granularity in seconds for on-demand local/Stremio extraction.
pub const DEFAULT_THUMBNAIL_BUCKET_SEC: u32 = 5;
/// Maximum output thumbnail width in pixels.
pub const THUMBNAIL_MAX_WIDTH: u32 = 240;
/// Maximum output thumbnail height in pixels.
pub const THUMBNAIL_MAX_HEIGHT: u32 = 180;
/// Maximum number of cached JPEG frames retained in memory for the active media session.
pub const THUMBNAIL_LRU_MAX_ENTRIES: usize = 96;
/// Hard byte ceiling for cached JPEG frames (4 MiB).
pub const THUMBNAIL_LRU_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Per-bucket cooldown after a failed/timed-out extraction so unbuffered pieces aren't hammered.
pub const THUMBNAIL_FAILURE_COOLDOWN: Duration = Duration::from_secs(15);
/// Hard cap on a single extracted JPEG payload (512 KiB).
pub const THUMBNAIL_MAX_IMAGE_BYTES: usize = 512 * 1024;
/// Subprocess timeout for local regular files.
pub const THUMBNAIL_LOCAL_TIMEOUT: Duration = Duration::from_millis(3500);
/// Subprocess timeout for local Stremio torrent server streams (`127.0.0.1:11470`).
pub const THUMBNAIL_STREMIO_TIMEOUT: Duration = Duration::from_millis(4500);

const STREMIO_EXCLUDED_PATH_PREFIXES: &[&str] =
    &["/stats", "/settings", "/subtitles", "/thumb", "/proxy"];
const MAX_SUBPROCESS_STDERR_BYTES: usize = 16 * 1024;
#[cfg(windows)]
const WINDOWS_CREATE_NO_WINDOW_BELOW_NORMAL: u32 = 0x0800_4000;

/// Source mode advertised to the desktop UI via `floatplay://thumbnails`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThumbnailSourceKind {
    #[default]
    None,
    Storyboard,
    OnDemand,
}

/// Metadata delivered exclusively over Tauri IPC (`floatplay://thumbnails` / `get_thumbnail_metadata`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThumbnailMetadata {
    pub kind: ThumbnailSourceKind,
    pub media_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storyboard: Option<StoryboardSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket_sec: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

impl ThumbnailMetadata {
    /// Disabled metadata payload (live streams, DRM webview, unseekable remote streams, or no extractor).
    #[must_use]
    pub fn none(media_seq: u64) -> Self {
        Self {
            kind: ThumbnailSourceKind::None,
            media_seq,
            storyboard: None,
            endpoint_url: None,
            bucket_sec: None,
            width: None,
            height: None,
        }
    }

    /// Zero-CPU YouTube storyboard sprite-sheet metadata.
    #[must_use]
    pub fn storyboard(media_seq: u64, spec: StoryboardSpec) -> Self {
        let width = spec.tile_width;
        let height = spec.tile_height;
        Self {
            kind: ThumbnailSourceKind::Storyboard,
            media_seq,
            storyboard: Some(spec),
            endpoint_url: None,
            bucket_sec: None,
            width: Some(width),
            height: Some(height),
        }
    }
}

/// Eligible on-demand extraction target verified against the strict allowlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThumbnailSourceTarget {
    /// Verified existing local regular file (only accepted when `allow_file_url == true`).
    LocalFile(PathBuf),
    /// Local Stremio streaming server endpoint (`127.0.0.1:11470` / `localhost:11470`).
    StremioLocal(String),
}

impl ThumbnailSourceTarget {
    fn timeout(&self) -> Duration {
        match self {
            Self::LocalFile(_) => THUMBNAIL_LOCAL_TIMEOUT,
            Self::StremioLocal(_) => THUMBNAIL_STREMIO_TIMEOUT,
        }
    }
}

/// Available external CLI frame extractor binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThumbnailBinary {
    Ffmpeg(PathBuf),
    Mpv(PathBuf),
}

/// Error returned by an internal thumbnail extraction attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThumbnailExtractError {
    NotFound,
    Forbidden,
    BadRequest(String),
    Cancelled,
    Timeout,
    Cooldown,
    Failed(String),
}

/// Internal pluggable extractor trait (production uses CLI `ffmpeg`/`mpv`; tests inject mocks).
trait FrameExtractor: Send + Sync {
    fn extract<'a>(
        &'a self,
        target: &'a ThumbnailSourceTarget,
        time_sec: u32,
        cancel_rx: watch::Receiver<bool>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<u8>, ThumbnailExtractError>> + Send + 'a>,
    >;
}

struct CliFrameExtractor {
    binary: ThumbnailBinary,
}

impl FrameExtractor for CliFrameExtractor {
    fn extract<'a>(
        &'a self,
        target: &'a ThumbnailSourceTarget,
        time_sec: u32,
        cancel_rx: watch::Receiver<bool>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<u8>, ThumbnailExtractError>> + Send + 'a>,
    > {
        let binary = self.binary.clone();
        let target = target.clone();
        Box::pin(async move {
            match binary {
                ThumbnailBinary::Ffmpeg(path) => {
                    extract_with_ffmpeg(&path, &target, time_sec, cancel_rx).await
                }
                ThumbnailBinary::Mpv(path) => {
                    extract_with_mpv(&path, &target, time_sec, cancel_rx).await
                }
            }
        })
    }
}

/// Platform-specific binary filename for `ffmpeg`.
#[must_use]
pub fn ffmpeg_binary_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "ffmpeg.exe"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "ffmpeg"
    }
}

/// Platform-specific binary filename for `mpv`.
#[must_use]
pub fn mpv_binary_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "mpv.exe"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "mpv"
    }
}

/// Searches `dirs` in priority order for `ffmpeg` (preferred) or `mpv` (fallback).
#[must_use]
pub fn find_thumbnail_extractor_in_dirs(dirs: &[PathBuf]) -> Option<ThumbnailBinary> {
    let ffmpeg_name = ffmpeg_binary_name();
    for dir in dirs {
        let candidate = dir.join(ffmpeg_name);
        if candidate.is_file() {
            return Some(ThumbnailBinary::Ffmpeg(candidate));
        }
    }
    let mpv_name = mpv_binary_name();
    for dir in dirs {
        let candidate = dir.join(mpv_name);
        if candidate.is_file() {
            return Some(ThumbnailBinary::Mpv(candidate));
        }
    }
    None
}

/// Discovers `ffmpeg` or `mpv` across `<app_data>/bin`, extra resource dirs, `<exe_dir>`, and `PATH`.
#[must_use]
pub fn locate_thumbnail_extractor(
    app_data_dir: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> Option<ThumbnailBinary> {
    let mut dirs = Vec::new();
    if let Some(app_data) = app_data_dir {
        dirs.push(app_data.join("bin"));
    }
    for dir in extra_dirs {
        dirs.push(dir.clone());
        dirs.push(dir.join("bin"));
        dirs.push(dir.join("resources"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.to_path_buf());
            dirs.push(parent.join("bin"));
            dirs.push(parent.join("resources"));
            if let Some(contents) = parent.parent() {
                dirs.push(contents.join("Resources"));
            }
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path_var));
    }
    find_thumbnail_extractor_in_dirs(&dirs)
}

fn percent_decode_once(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn normalize_stremio_path(raw_path: &str) -> Option<String> {
    let mut decoded = raw_path.to_string();
    for _ in 0..3 {
        let next = percent_decode_once(&decoded)?;
        if next == decoded {
            break;
        }
        decoded = next;
    }
    if decoded.chars().any(|c| c.is_control() || c == '\\') {
        return None;
    }
    let mut segments: Vec<&str> = Vec::new();
    for seg in decoded.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            segments.pop();
            continue;
        }
        segments.push(seg);
    }
    if segments.is_empty() {
        return None;
    }
    Some(format!("/{}", segments.join("/")).to_ascii_lowercase())
}

/// Strictly classifies whether `raw_url` is eligible for on-demand thumbnail extraction.
///
/// Only verified local regular files (no symlinks, no UNC/remote hosts, only when
/// `allow_file_url == true`) and non-metadata local Stremio torrent server endpoints
/// (`127.0.0.1:11470` / `localhost:11470`) are allowed.
/// Live streams, remote HTTP(S), RTSP, credentials, and unknown schemes are rejected.
#[must_use]
pub fn classify_thumbnail_source(
    raw_url: &str,
    allow_file_url: bool,
    is_live: bool,
    duration_sec: Option<f64>,
) -> Option<ThumbnailSourceTarget> {
    if is_live {
        return None;
    }
    if let Some(dur) = duration_sec {
        if !dur.is_finite() || dur <= 0.0 {
            return None;
        }
    }

    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }

    let parsed = Url::parse(trimmed).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }

    match parsed.scheme().to_ascii_lowercase().as_str() {
        "file" => {
            if !allow_file_url {
                return None;
            }
            // Reject remote/UNC file:// hosts (e.g. Windows file://server/share/...).
            if let Some(host) = parsed.host_str() {
                if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                    return None;
                }
            }
            let path = parsed.to_file_path().ok()?;
            let path_str = path.to_string_lossy();
            if path_str.starts_with(r"\\") || path_str.starts_with("//") {
                return None;
            }
            let meta = std::fs::symlink_metadata(&path).ok()?;
            if !meta.file_type().is_file() {
                return None;
            }
            Some(ThumbnailSourceTarget::LocalFile(path))
        }
        "http" => {
            let host = parsed.host_str()?.to_ascii_lowercase();
            if (host != "127.0.0.1" && host != "localhost") || parsed.port() != Some(11470) {
                return None;
            }
            let path_lower = normalize_stremio_path(parsed.path())?;
            if path_lower.len() <= 1 || path_lower.ends_with(".json") {
                return None;
            }
            if STREMIO_EXCLUDED_PATH_PREFIXES
                .iter()
                .any(|prefix| path_lower.starts_with(prefix))
            {
                return None;
            }
            Some(ThumbnailSourceTarget::StremioLocal(parsed.to_string()))
        }
        _ => None,
    }
}

/// Checks whether an HTTP `Origin` header is allowed to fetch local thumbnail frames.
///
/// Permits only the trusted Tauri HUD origins (and the Vite dev origin in debug builds).
#[must_use]
pub fn is_trusted_thumbnail_origin(raw_origin: Option<&str>) -> bool {
    let Some(raw) = raw_origin else {
        return true;
    };
    if is_trusted_hud_origin(Some(raw)) {
        return true;
    }
    #[cfg(debug_assertions)]
    {
        if let Ok(parsed) = Url::parse(raw) {
            let scheme = parsed.scheme().to_ascii_lowercase();
            let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
            if scheme == "http"
                && (host == "localhost" || host == "127.0.0.1")
                && parsed.port() == Some(1420)
            {
                return true;
            }
        }
    }
    false
}

/// Synchronous predicate suitable for `tower-http`'s `CorsLayer`.
#[must_use]
pub fn is_trusted_thumbnail_cors_origin(raw_origin: &str) -> bool {
    is_trusted_thumbnail_origin(Some(raw_origin))
}

fn origin_from_referer(raw_referer: &str) -> Option<String> {
    let parsed = Url::parse(raw_referer.trim()).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed.host_str()?.to_ascii_lowercase();
    match parsed.port() {
        Some(port) => Some(format!("{scheme}://{host}:{port}")),
        None => Some(format!("{scheme}://{host}")),
    }
}

/// Validates every `Origin` and `Referer` header on a `/v1/thumbnails/{token}` request.
///
/// If any header instance carries an untrusted origin (including `"null"` or foreign websites),
/// the request is rejected with `403 Forbidden`.
#[must_use]
pub fn validate_thumbnail_request_headers(headers: &HeaderMap) -> bool {
    for val in headers.get_all(header::ORIGIN) {
        let Ok(raw) = val.to_str() else {
            return false;
        };
        if !is_trusted_thumbnail_origin(Some(raw)) {
            return false;
        }
    }
    for val in headers.get_all(header::REFERER) {
        let Ok(raw) = val.to_str() else {
            return false;
        };
        let Some(ref_origin) = origin_from_referer(raw) else {
            return false;
        };
        if !is_trusted_thumbnail_origin(Some(&ref_origin)) {
            return false;
        }
    }
    true
}

/// Quantizes `time_sec` down to the nearest `bucket_sec` boundary, clamped away from EOF.
#[must_use]
pub fn quantize_bucket_sec(time_sec: f64, duration_sec: Option<f64>, bucket_sec: u32) -> u32 {
    let safe_t = if time_sec.is_finite() && time_sec > 0.0 {
        time_sec
    } else {
        0.0
    };
    let clamped_t = match duration_sec.filter(|d| d.is_finite() && *d > 0.0) {
        Some(dur) => safe_t.min((dur - 1.0).max(0.0)),
        None => safe_t,
    };
    let step = f64::from(bucket_sec.max(1));
    let bucket = (clamped_t / step).floor() * step;
    if !bucket.is_finite() || bucket <= 0.0 {
        0
    } else {
        bucket.min(f64::from(u32::MAX)) as u32
    }
}

/// Verifies a buffer starts with JPEG SOI bytes and stays within [`THUMBNAIL_MAX_IMAGE_BYTES`].
#[must_use]
pub fn is_valid_jpeg(bytes: &[u8]) -> bool {
    bytes.len() >= 4
        && bytes.len() <= THUMBNAIL_MAX_IMAGE_BYTES
        && bytes[0] == 0xFF
        && bytes[1] == 0xD8
        && bytes[2] == 0xFF
}

struct CachedFrame {
    bytes: Vec<u8>,
    last_access: u64,
}

struct LruThumbnailCache {
    entries: HashMap<u32, CachedFrame>,
    failures: HashMap<u32, Instant>,
    total_bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    access_seq: u64,
}

impl LruThumbnailCache {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            failures: HashMap::new(),
            total_bytes: 0,
            max_entries,
            max_bytes,
            access_seq: 0,
        }
    }

    fn get(&mut self, bucket: u32) -> Option<Vec<u8>> {
        self.access_seq = self.access_seq.wrapping_add(1);
        let seq = self.access_seq;
        let entry = self.entries.get_mut(&bucket)?;
        entry.last_access = seq;
        Some(entry.bytes.clone())
    }

    fn insert(&mut self, bucket: u32, bytes: Vec<u8>) {
        if self.max_entries == 0 || bytes.len() > self.max_bytes {
            return;
        }
        self.failures.remove(&bucket);
        if let Some(prev) = self.entries.remove(&bucket) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes.len());
        }
        while (self.entries.len() >= self.max_entries
            || self.total_bytes.saturating_add(bytes.len()) > self.max_bytes)
            && !self.entries.is_empty()
        {
            let oldest_key = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_access)
                .map(|(k, _)| *k);
            if let Some(key) = oldest_key {
                if let Some(removed) = self.entries.remove(&key) {
                    self.total_bytes = self.total_bytes.saturating_sub(removed.bytes.len());
                }
            } else {
                break;
            }
        }
        self.access_seq = self.access_seq.wrapping_add(1);
        self.total_bytes = self.total_bytes.saturating_add(bytes.len());
        self.entries.insert(
            bucket,
            CachedFrame {
                bytes,
                last_access: self.access_seq,
            },
        );
    }

    fn is_in_cooldown(&mut self, bucket: u32, now: Instant) -> bool {
        if let Some(&failed_at) = self.failures.get(&bucket) {
            if now.saturating_duration_since(failed_at) < THUMBNAIL_FAILURE_COOLDOWN {
                return true;
            }
            self.failures.remove(&bucket);
        }
        false
    }

    fn record_failure(&mut self, bucket: u32, now: Instant) {
        self.failures
            .retain(|_, ts| now.saturating_duration_since(*ts) < THUMBNAIL_FAILURE_COOLDOWN);
        self.failures.insert(bucket, now);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.failures.clear();
        self.total_bytes = 0;
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn byte_len(&self) -> usize {
        self.total_bytes
    }
}

type SharedExtractResult = Result<Vec<u8>, ThumbnailExtractError>;

struct InFlightSlot {
    job_id: u64,
    rx: watch::Receiver<Option<SharedExtractResult>>,
}

struct ActiveThumbnailSession {
    token: String,
    media_seq: u64,
    target: ThumbnailSourceTarget,
    duration_sec: Option<f64>,
    bucket_sec: u32,
    cache: LruThumbnailCache,
    in_flight: HashMap<u32, InFlightSlot>,
    active_cancel: Option<(u32, u64, watch::Sender<bool>)>,
}

struct ThumbnailServiceInner {
    session: Mutex<Option<ActiveThumbnailSession>>,
    extractor_override: Option<Arc<dyn FrameExtractor>>,
    cached_binary: RwLock<Option<Option<ThumbnailBinary>>>,
    app_data_dir: RwLock<Option<PathBuf>>,
    extra_dirs: RwLock<Vec<PathBuf>>,
    semaphore: Arc<Semaphore>,
    max_entries: usize,
    max_bytes: usize,
    bucket_sec: u32,
    next_job_id: AtomicU64,
}

/// Manages single-active-session thumbnail authorization, LRU frame caching, and
/// cancellable single-concurrency extraction for local and Stremio-local media.
#[derive(Clone)]
pub struct ThumbnailService {
    inner: Arc<ThumbnailServiceInner>,
}

impl Default for ThumbnailService {
    fn default() -> Self {
        Self::new()
    }
}

impl ThumbnailService {
    /// Creates an empty [`ThumbnailService`] with production cache/concurrency limits.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ThumbnailServiceInner {
                session: Mutex::new(None),
                extractor_override: None,
                cached_binary: RwLock::new(None),
                app_data_dir: RwLock::new(None),
                extra_dirs: RwLock::new(Vec::new()),
                semaphore: Arc::new(Semaphore::new(1)),
                max_entries: THUMBNAIL_LRU_MAX_ENTRIES,
                max_bytes: THUMBNAIL_LRU_MAX_BYTES,
                bucket_sec: DEFAULT_THUMBNAIL_BUCKET_SEC,
                next_job_id: AtomicU64::new(1),
            }),
        }
    }

    /// Configures `<app_data>/bin` and bundle resource directories searched for `ffmpeg`/`mpv`.
    pub fn configure_search_dirs(&self, app_data_dir: Option<PathBuf>, extra_dirs: Vec<PathBuf>) {
        if let Ok(mut guard) = self.inner.app_data_dir.write() {
            *guard = app_data_dir;
        }
        if let Ok(mut guard) = self.inner.extra_dirs.write() {
            *guard = extra_dirs;
        }
        if let Ok(mut guard) = self.inner.cached_binary.write() {
            *guard = None;
        }
    }

    /// Overrides the discovered extractor binary (primarily for deterministic tests).
    #[must_use]
    pub fn with_binary(binary: ThumbnailBinary) -> Self {
        let svc = Self::new();
        if let Ok(mut guard) = svc.inner.cached_binary.write() {
            *guard = Some(Some(binary));
        }
        svc
    }

    #[cfg(test)]
    fn with_mock_extractor(
        extractor: Arc<dyn FrameExtractor>,
        max_entries: usize,
        max_bytes: usize,
        bucket_sec: u32,
    ) -> Self {
        Self {
            inner: Arc::new(ThumbnailServiceInner {
                session: Mutex::new(None),
                extractor_override: Some(extractor),
                cached_binary: RwLock::new(Some(None)),
                app_data_dir: RwLock::new(None),
                extra_dirs: RwLock::new(Vec::new()),
                semaphore: Arc::new(Semaphore::new(1)),
                max_entries,
                max_bytes,
                bucket_sec,
                next_job_id: AtomicU64::new(1),
            }),
        }
    }

    fn resolve_extractor(&self) -> Option<Arc<dyn FrameExtractor>> {
        if let Some(ref mock) = self.inner.extractor_override {
            return Some(Arc::clone(mock));
        }
        if let Ok(guard) = self.inner.cached_binary.read() {
            if let Some(ref cached) = *guard {
                if let Some(ref bin) = cached {
                    let path = match bin {
                        ThumbnailBinary::Ffmpeg(p) | ThumbnailBinary::Mpv(p) => p,
                    };
                    if path.is_file() {
                        return Some(Arc::new(CliFrameExtractor {
                            binary: bin.clone(),
                        }));
                    }
                } else {
                    return None;
                }
            }
        }
        let app_data = self.inner.app_data_dir.read().ok().and_then(|g| g.clone());
        let extra = self
            .inner
            .extra_dirs
            .read()
            .ok()
            .map(|g| g.clone())
            .unwrap_or_default();
        let found = locate_thumbnail_extractor(app_data.as_deref(), &extra);
        if let Ok(mut guard) = self.inner.cached_binary.write() {
            *guard = Some(found.clone());
        }
        found.map(|binary| Arc::new(CliFrameExtractor { binary }) as Arc<dyn FrameExtractor>)
    }

    /// Registers the active media source for on-demand local/Stremio-local thumbnails,
    /// revoking any prior capability token, cancelling in-flight work, and clearing the LRU cache.
    ///
    /// Returns [`ThumbnailMetadata::none`] if the source is ineligible or no extractor binary exists.
    pub fn register_active_media(
        &self,
        base_http_url: &str,
        media_seq: u64,
        raw_url: &str,
        allow_file_url: bool,
        is_live: bool,
        duration_sec: Option<f64>,
    ) -> ThumbnailMetadata {
        let Some(target) =
            classify_thumbnail_source(raw_url, allow_file_url, is_live, duration_sec)
        else {
            self.clear_active_media();
            return ThumbnailMetadata::none(media_seq);
        };

        if self.resolve_extractor().is_none() {
            self.clear_active_media();
            return ThumbnailMetadata::none(media_seq);
        }

        let token = Uuid::new_v4().simple().to_string();
        let endpoint_url = format!(
            "{}/v1/thumbnails/{token}",
            base_http_url.trim_end_matches('/')
        );
        let bucket_sec = self.inner.bucket_sec;

        if let Ok(mut guard) = self.inner.session.lock() {
            if let Some(prev) = guard.take() {
                if let Some((_, _, cancel_tx)) = prev.active_cancel {
                    let _ = cancel_tx.send(true);
                }
            }
            *guard = Some(ActiveThumbnailSession {
                token,
                media_seq,
                target,
                duration_sec: duration_sec.filter(|d| d.is_finite() && *d > 0.0),
                bucket_sec,
                cache: LruThumbnailCache::new(self.inner.max_entries, self.inner.max_bytes),
                in_flight: HashMap::new(),
                active_cancel: None,
            });
        }

        ThumbnailMetadata {
            kind: ThumbnailSourceKind::OnDemand,
            media_seq,
            storyboard: None,
            endpoint_url: Some(endpoint_url),
            bucket_sec: Some(bucket_sec),
            width: Some(THUMBNAIL_MAX_WIDTH),
            height: Some(THUMBNAIL_MAX_HEIGHT),
        }
    }

    /// Updates the known duration for the active session once `libmpv` finishes probing.
    pub fn update_duration(&self, media_seq: u64, duration_sec: f64) {
        if !duration_sec.is_finite() || duration_sec <= 0.0 {
            return;
        }
        if let Ok(mut guard) = self.inner.session.lock() {
            if let Some(ref mut sess) = *guard {
                if sess.media_seq == media_seq {
                    sess.duration_sec = Some(duration_sec);
                }
            }
        }
    }

    /// Revokes the active thumbnail token, cancels any in-flight subprocess, and purges cached frames.
    pub fn clear_active_media(&self) {
        if let Ok(mut guard) = self.inner.session.lock() {
            if let Some(mut prev) = guard.take() {
                prev.cache.clear();
                prev.in_flight.clear();
                if let Some((_, _, cancel_tx)) = prev.active_cancel.take() {
                    let _ = cancel_tx.send(true);
                }
            }
        }
    }

    /// Fetches or extracts a JPEG thumbnail for the active capability `token` at `time_sec`.
    pub async fn get_frame(
        &self,
        token: &str,
        time_sec: f64,
    ) -> Result<Vec<u8>, ThumbnailExtractError> {
        if !time_sec.is_finite() || time_sec < 0.0 {
            return Err(ThumbnailExtractError::BadRequest(
                "query parameter `t` must be a non-negative finite number".to_string(),
            ));
        }

        let Some(extractor) = self.resolve_extractor() else {
            return Err(ThumbnailExtractError::Failed(
                "no thumbnail extractor binary (ffmpeg/mpv) available".to_string(),
            ));
        };

        let (target, bucket, follower_rx, leader_setup) = {
            let mut guard = self
                .inner
                .session
                .lock()
                .map_err(|_| ThumbnailExtractError::Failed("thumbnail lock poisoned".into()))?;
            let Some(ref mut sess) = *guard else {
                return Err(ThumbnailExtractError::NotFound);
            };
            if !constant_time_eq(&sess.token, token) {
                return Err(ThumbnailExtractError::NotFound);
            }

            let bucket = quantize_bucket_sec(time_sec, sess.duration_sec, sess.bucket_sec);
            if let Some(cached) = sess.cache.get(bucket) {
                return Ok(cached);
            }
            if sess.cache.is_in_cooldown(bucket, Instant::now()) {
                return Err(ThumbnailExtractError::Cooldown);
            }
            if let Some(slot) = sess.in_flight.get(&bucket) {
                (sess.target.clone(), bucket, Some(slot.rx.clone()), None)
            } else {
                // Preemptively cancel any stale in-flight bucket so rapid scrubs never queue.
                if let Some((prev_bucket, _, prev_cancel_tx)) = sess.active_cancel.take() {
                    if prev_bucket != bucket {
                        let _ = prev_cancel_tx.send(true);
                    }
                }
                let job_id = self.inner.next_job_id.fetch_add(1, Ordering::Relaxed);
                let (cancel_tx, cancel_rx) = watch::channel(false);
                let (result_tx, result_rx) = watch::channel(None);
                sess.active_cancel = Some((bucket, job_id, cancel_tx));
                sess.in_flight.insert(
                    bucket,
                    InFlightSlot {
                        job_id,
                        rx: result_rx,
                    },
                );
                (
                    sess.target.clone(),
                    bucket,
                    None,
                    Some((job_id, cancel_rx, result_tx)),
                )
            }
        };

        if let Some(mut rx) = follower_rx {
            return match rx.wait_for(|v| v.is_some()).await {
                Ok(guard) => guard.as_ref().expect("wait_for guarantees Some").clone(),
                Err(_) => Err(ThumbnailExtractError::Cancelled),
            };
        }

        let (job_id, mut cancel_rx, result_tx) =
            leader_setup.expect("leader branch guarantees Some");
        let mut cleanup = InFlightCleanup {
            inner: Arc::clone(&self.inner),
            token: token.to_string(),
            bucket,
            job_id,
            result_tx: Some(result_tx),
            armed: true,
        };

        let result = self
            .run_extraction_with_limit(extractor, &target, bucket, &mut cancel_rx)
            .await;

        let is_token_still_active = {
            if let Ok(mut guard) = self.inner.session.lock() {
                if let Some(ref mut sess) = *guard {
                    if sess.token == token {
                        match &result {
                            Ok(bytes) => sess.cache.insert(bucket, bytes.clone()),
                            Err(ThumbnailExtractError::Cancelled)
                            | Err(ThumbnailExtractError::NotFound) => {}
                            Err(_) => sess.cache.record_failure(bucket, Instant::now()),
                        }
                        if sess
                            .in_flight
                            .get(&bucket)
                            .is_some_and(|s| s.job_id == job_id)
                        {
                            sess.in_flight.remove(&bucket);
                        }
                        if sess
                            .active_cancel
                            .as_ref()
                            .is_some_and(|(b, j, _)| *b == bucket && *j == job_id)
                        {
                            sess.active_cancel = None;
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            }
        };

        cleanup.armed = false;
        let final_result = if is_token_still_active {
            result
        } else {
            Err(ThumbnailExtractError::NotFound)
        };
        if let Some(tx) = cleanup.result_tx.take() {
            let _ = tx.send(Some(final_result.clone()));
        }
        final_result
    }

    async fn run_extraction_with_limit(
        &self,
        extractor: Arc<dyn FrameExtractor>,
        target: &ThumbnailSourceTarget,
        bucket: u32,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> SharedExtractResult {
        if *cancel_rx.borrow() {
            return Err(ThumbnailExtractError::Cancelled);
        }

        let permit = tokio::select! {
            biased;
            _ = wait_until_cancelled(cancel_rx) => {
                return Err(ThumbnailExtractError::Cancelled);
            }
            p = self.inner.semaphore.clone().acquire_owned() => {
                p.map_err(|_| ThumbnailExtractError::Failed("semaphore closed".into()))?
            }
        };

        if *cancel_rx.borrow() {
            drop(permit);
            return Err(ThumbnailExtractError::Cancelled);
        }

        let timeout = target.timeout();
        let child_cancel = cancel_rx.clone();
        let outcome = tokio::select! {
            biased;
            _ = wait_until_cancelled(cancel_rx) => Err(ThumbnailExtractError::Cancelled),
            res = tokio::time::timeout(timeout, extractor.extract(target, bucket, child_cancel)) => {
                match res {
                    Ok(inner) => inner,
                    Err(_) => Err(ThumbnailExtractError::Timeout),
                }
            }
        };
        drop(permit);

        match outcome {
            Ok(bytes) if is_valid_jpeg(&bytes) => Ok(bytes),
            Ok(_) => Err(ThumbnailExtractError::Failed(
                "extractor output was not a valid JPEG within size bounds".to_string(),
            )),
            Err(err) => Err(err),
        }
    }

    #[cfg(test)]
    fn cache_stats(&self) -> (usize, usize) {
        self.inner
            .session
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| (s.cache.len(), s.cache.byte_len())))
            .unwrap_or((0, 0))
    }
}

struct InFlightCleanup {
    inner: Arc<ThumbnailServiceInner>,
    token: String,
    bucket: u32,
    job_id: u64,
    result_tx: Option<watch::Sender<Option<SharedExtractResult>>>,
    armed: bool,
}

impl Drop for InFlightCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Ok(mut guard) = self.inner.session.lock() {
            if let Some(ref mut sess) = *guard {
                if sess.token == self.token {
                    if sess
                        .in_flight
                        .get(&self.bucket)
                        .is_some_and(|s| s.job_id == self.job_id)
                    {
                        sess.in_flight.remove(&self.bucket);
                    }
                    if sess
                        .active_cancel
                        .as_ref()
                        .is_some_and(|(b, j, _)| *b == self.bucket && *j == self.job_id)
                    {
                        sess.active_cancel = None;
                    }
                }
            }
        }
        if let Some(tx) = self.result_tx.take() {
            let _ = tx.send(Some(Err(ThumbnailExtractError::Cancelled)));
        }
    }
}

async fn wait_until_cancelled(rx: &mut watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            return;
        }
    }
}

fn target_cli_arg(target: &ThumbnailSourceTarget) -> String {
    match target {
        ThumbnailSourceTarget::LocalFile(path) => path.to_string_lossy().to_string(),
        ThumbnailSourceTarget::StremioLocal(url) => url.clone(),
    }
}

async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(
    reader: R,
    max_bytes: usize,
) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    reader.take(max_bytes as u64).read_to_end(&mut buf).await?;
    Ok(buf)
}

async fn terminate_child(child: &mut tokio::process::Child) {
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
}

async fn extract_with_ffmpeg(
    ffmpeg_path: &Path,
    target: &ThumbnailSourceTarget,
    time_sec: u32,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<Vec<u8>, ThumbnailExtractError> {
    let mut cmd = Command::new(ffmpeg_path);
    cmd.arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-nostdin")
        .arg("-threads")
        .arg("1");

    match target {
        ThumbnailSourceTarget::LocalFile(_) => {
            cmd.arg("-protocol_whitelist").arg("file");
        }
        ThumbnailSourceTarget::StremioLocal(_) => {
            cmd.arg("-protocol_whitelist")
                .arg("http,tcp")
                .arg("-rw_timeout")
                .arg("3000000");
        }
    }

    let filter = format!(
        "scale='min({THUMBNAIL_MAX_WIDTH},iw)':'min({THUMBNAIL_MAX_HEIGHT},ih)':force_original_aspect_ratio=decrease:force_divisible_by=2:flags=fast_bilinear"
    );
    cmd.arg("-noaccurate_seek")
        .arg("-ss")
        .arg(time_sec.to_string())
        .arg("-i")
        .arg(target_cli_arg(target))
        .arg("-an")
        .arg("-sn")
        .arg("-dn")
        .arg("-frames:v")
        .arg("1")
        .arg("-vf")
        .arg(filter)
        .arg("-f")
        .arg("image2pipe")
        .arg("-vcodec")
        .arg("mjpeg")
        .arg("-q:v")
        .arg("6")
        .arg("pipe:1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    #[cfg(windows)]
    {
        cmd.creation_flags(WINDOWS_CREATE_NO_WINDOW_BELOW_NORMAL);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| ThumbnailExtractError::Failed(format!("ffmpeg spawn failed: {e}")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ThumbnailExtractError::Failed("ffmpeg stdout unavailable".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| ThumbnailExtractError::Failed("ffmpeg stderr unavailable".into()))?;

    let read_fut = async {
        let (out_res, err_res) = tokio::join!(
            read_bounded(stdout, THUMBNAIL_MAX_IMAGE_BYTES + 1),
            read_bounded(stderr, MAX_SUBPROCESS_STDERR_BYTES)
        );
        let status = child.wait().await;
        (out_res, err_res, status)
    };

    let (out_res, err_res, status_res) = tokio::select! {
        biased;
        _ = wait_until_cancelled(&mut cancel_rx) => {
            terminate_child(&mut child).await;
            return Err(ThumbnailExtractError::Cancelled);
        }
        res = read_fut => res,
    };

    let status = status_res
        .map_err(|e| ThumbnailExtractError::Failed(format!("ffmpeg wait failed: {e}")))?;
    if !status.success() {
        let stderr_bytes = err_res.unwrap_or_default();
        let stderr_text = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
        return Err(ThumbnailExtractError::Failed(format!(
            "ffmpeg exited with {:?}: {stderr_text}",
            status.code()
        )));
    }
    let out = out_res
        .map_err(|e| ThumbnailExtractError::Failed(format!("ffmpeg stdout read failed: {e}")))?;
    if out.len() > THUMBNAIL_MAX_IMAGE_BYTES {
        return Err(ThumbnailExtractError::Failed(
            "ffmpeg output exceeded thumbnail size limit".to_string(),
        ));
    }
    Ok(out)
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn create_private_temp_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(not(unix))]
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

async fn extract_with_mpv(
    mpv_path: &Path,
    target: &ThumbnailSourceTarget,
    time_sec: u32,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<Vec<u8>, ThumbnailExtractError> {
    let temp_dir =
        std::env::temp_dir().join(format!("floatplay_thumb_{}", Uuid::new_v4().simple()));
    create_private_temp_dir(&temp_dir)
        .map_err(|e| ThumbnailExtractError::Failed(format!("temp dir failed: {e}")))?;
    let _cleanup = TempDirGuard(temp_dir.clone());

    let mut cmd = Command::new(mpv_path);
    cmd.arg("--no-config")
        .arg("--load-scripts=no")
        .arg("--ytdl=no")
        .arg("--network-timeout=3")
        .arg("--no-audio")
        .arg("--no-sub")
        .arg("--no-terminal")
        .arg("--vo=image")
        .arg("--vo-image-format=jpg")
        .arg("--vo-image-jpeg-quality=75")
        .arg(format!("--vo-image-outdir={}", temp_dir.display()))
        .arg(format!("--start={time_sec}"))
        .arg("--frames=1")
        .arg("--hr-seek=no")
        .arg("--vd-lavc-threads=1")
        .arg(format!(
            "--vf=lavfi=[scale='min({THUMBNAIL_MAX_WIDTH},iw)':'min({THUMBNAIL_MAX_HEIGHT},ih)':force_original_aspect_ratio=decrease:force_divisible_by=2]"
        ))
        .arg("--")
        .arg(target_cli_arg(target))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);

    #[cfg(windows)]
    {
        cmd.creation_flags(WINDOWS_CREATE_NO_WINDOW_BELOW_NORMAL);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| ThumbnailExtractError::Failed(format!("mpv spawn failed: {e}")))?;

    let status = tokio::select! {
        biased;
        _ = wait_until_cancelled(&mut cancel_rx) => {
            terminate_child(&mut child).await;
            return Err(ThumbnailExtractError::Cancelled);
        }
        res = child.wait() => {
            res.map_err(|e| ThumbnailExtractError::Failed(format!("mpv wait failed: {e}")))?
        }
    };

    if !status.success() {
        return Err(ThumbnailExtractError::Failed(format!(
            "mpv exited with {:?}",
            status.code()
        )));
    }

    let mut entries = std::fs::read_dir(&temp_dir)
        .map_err(|e| ThumbnailExtractError::Failed(format!("read temp dir failed: {e}")))?;
    while let Some(Ok(entry)) = entries.next() {
        let path = entry.path();
        let is_jpg = path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg"));
        if !is_jpg {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        if meta.len() > THUMBNAIL_MAX_IMAGE_BYTES as u64 {
            return Err(ThumbnailExtractError::Failed(
                "mpv frame exceeded thumbnail size limit".to_string(),
            ));
        }
        return std::fs::read(&path)
            .map_err(|e| ThumbnailExtractError::Failed(format!("read mpv frame failed: {e}")));
    }

    Err(ThumbnailExtractError::Failed(
        "mpv produced no JPEG thumbnail frame".to_string(),
    ))
}

/// Query string for `GET /v1/thumbnails/{token}?t=<seconds>`.
#[derive(Debug, Default, Deserialize)]
pub struct ThumbnailQuery {
    #[serde(default)]
    pub t: Option<f64>,
}

/// Core HTTP request handler decoupled from `RpcAppState` for direct unit testing.
pub async fn serve_thumbnail_request(
    service: &ThumbnailService,
    token: &str,
    time_sec: Option<f64>,
    headers: &HeaderMap,
) -> Response {
    if !validate_thumbnail_request_headers(headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(t) = time_sec else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match service.get_frame(token, t).await {
        Ok(jpeg) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg")),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, max-age=300"),
                ),
                (
                    header::X_CONTENT_TYPE_OPTIONS,
                    HeaderValue::from_static("nosniff"),
                ),
            ],
            jpeg,
        )
            .into_response(),
        Err(ThumbnailExtractError::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(ThumbnailExtractError::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(ThumbnailExtractError::BadRequest(_)) => StatusCode::BAD_REQUEST.into_response(),
        Err(ThumbnailExtractError::Timeout) => StatusCode::GATEWAY_TIMEOUT.into_response(),
        Err(ThumbnailExtractError::Cancelled)
        | Err(ThumbnailExtractError::Cooldown)
        | Err(ThumbnailExtractError::Failed(_)) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

/// Axum route handler for `GET /v1/thumbnails/{token}?t=<seconds>`.
pub async fn get_thumbnail_handler(
    State(state): State<RpcAppState>,
    AxumPath(token): AxumPath<String>,
    Query(query): Query<ThumbnailQuery>,
    headers: HeaderMap,
) -> Response {
    serve_thumbnail_request(&state.thumbnails, &token, query.t, &headers).await
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    fn fake_jpeg(tag: u8, total_len: usize) -> Vec<u8> {
        let mut buf = vec![tag; total_len.max(4)];
        buf[0] = 0xFF;
        buf[1] = 0xD8;
        buf[2] = 0xFF;
        buf[3] = 0xE0;
        buf
    }

    struct StubExtractor {
        calls: Arc<AtomicUsize>,
        delay: Duration,
        in_flight: Arc<AtomicUsize>,
        max_concurrent: Arc<AtomicUsize>,
        fail_buckets: Vec<u32>,
    }

    impl FrameExtractor for StubExtractor {
        fn extract<'a>(
            &'a self,
            _target: &'a ThumbnailSourceTarget,
            time_sec: u32,
            mut cancel_rx: watch::Receiver<bool>,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<Vec<u8>, ThumbnailExtractError>>
                    + Send
                    + 'a,
            >,
        > {
            let calls = Arc::clone(&self.calls);
            let delay = self.delay;
            let in_flight = Arc::clone(&self.in_flight);
            let max_concurrent = Arc::clone(&self.max_concurrent);
            let should_fail = self.fail_buckets.contains(&time_sec);
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                let active = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                max_concurrent.fetch_max(active, Ordering::SeqCst);

                struct ActiveGuard(Arc<AtomicUsize>);
                impl Drop for ActiveGuard {
                    fn drop(&mut self) {
                        self.0.fetch_sub(1, Ordering::SeqCst);
                    }
                }
                let _guard = ActiveGuard(in_flight);

                if !delay.is_zero() {
                    tokio::select! {
                        biased;
                        _ = wait_until_cancelled(&mut cancel_rx) => {
                            return Err(ThumbnailExtractError::Cancelled);
                        }
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
                if should_fail {
                    return Err(ThumbnailExtractError::Failed("mock decode failure".into()));
                }
                Ok(fake_jpeg((time_sec % 250) as u8, 64))
            })
        }
    }

    fn temp_video_file() -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("fp_thumb_test_{}.mp4", Uuid::new_v4().simple()));
        std::fs::write(&path, b"stub-video").unwrap();
        path
    }

    #[test]
    fn allowlist_and_ssrf_checks_block_remote_live_and_untrusted_origins() {
        let file = temp_video_file();
        let file_url = Url::from_file_path(&file).unwrap().to_string();

        assert!(classify_thumbnail_source(&file_url, true, false, Some(120.0)).is_some());
        assert!(classify_thumbnail_source(&file_url, false, false, Some(120.0)).is_none());
        assert!(classify_thumbnail_source(&file_url, true, true, Some(120.0)).is_none());
        assert!(classify_thumbnail_source(&file_url, true, false, Some(0.0)).is_none());
        assert!(classify_thumbnail_source(
            "http://127.0.0.1:11470/abcdef/0",
            false,
            false,
            Some(100.0)
        )
        .is_some());
        assert!(
            classify_thumbnail_source("http://localhost:11470/hash/1", false, false, None)
                .is_some()
        );
        assert!(
            classify_thumbnail_source("http://127.0.0.1:11470/stats.json", false, false, None)
                .is_none()
        );
        assert!(classify_thumbnail_source(
            "http://127.0.0.1:11470/subtitles.vtt",
            false,
            false,
            None
        )
        .is_none());
        assert!(classify_thumbnail_source(
            "https://example.com/movie.mp4",
            false,
            false,
            Some(120.0)
        )
        .is_none());
        assert!(classify_thumbnail_source(
            "https://rr1.googlevideo.com/videoplayback",
            false,
            false,
            Some(120.0)
        )
        .is_none());
        assert!(
            classify_thumbnail_source("http://127.0.0.1:21470/v1/state", false, false, None)
                .is_none()
        );
        assert!(classify_thumbnail_source(
            "http://user:pass@127.0.0.1:11470/abc/0",
            false,
            false,
            None
        )
        .is_none());
        assert!(classify_thumbnail_source("rtsp://cam.local/live", true, false, None).is_none());
        // Bypass attempts for Stremio excluded paths and /proxy must be blocked.
        assert!(
            classify_thumbnail_source("http://127.0.0.1:11470//stats", false, false, None)
                .is_none()
        );
        assert!(
            classify_thumbnail_source("http://127.0.0.1:11470/%73tats", false, false, None)
                .is_none()
        );
        assert!(classify_thumbnail_source(
            "http://127.0.0.1:11470/%2573ettings",
            false,
            false,
            None
        )
        .is_none());
        assert!(
            classify_thumbnail_source("http://127.0.0.1:11470/foo%2ejson", false, false, None)
                .is_none()
        );
        assert!(classify_thumbnail_source(
            "http://127.0.0.1:11470/proxy?d=https://example.com/v.mp4",
            false,
            false,
            None
        )
        .is_none());
        // Remote/UNC file:// hosts must be rejected even when allow_file_url == true.
        assert!(classify_thumbnail_source(
            "file://attacker.example/share/video.mp4",
            true,
            false,
            Some(120.0)
        )
        .is_none());

        #[cfg(unix)]
        {
            let link_path = std::env::temp_dir()
                .join(format!("fp_thumb_symlink_{}.mp4", Uuid::new_v4().simple()));
            if std::os::unix::fs::symlink(&file, &link_path).is_ok() {
                let link_url = Url::from_file_path(&link_path).unwrap().to_string();
                assert!(classify_thumbnail_source(&link_url, true, false, Some(120.0)).is_none());
                let _ = std::fs::remove_file(&link_path);
            }
        }

        let _ = std::fs::remove_file(&file);

        // Origin + Referer checks (including duplicate headers)
        let mut h = HeaderMap::new();
        assert!(validate_thumbnail_request_headers(&h));
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("tauri://localhost"),
        );
        assert!(validate_thumbnail_request_headers(&h));
        h.append(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        assert!(!validate_thumbnail_request_headers(&h));
        h.remove(header::ORIGIN);
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        assert!(!validate_thumbnail_request_headers(&h));
        h.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(!validate_thumbnail_request_headers(&h));
        h.remove(header::ORIGIN);
        h.insert(
            header::REFERER,
            HeaderValue::from_static("https://evil.example/probe"),
        );
        assert!(!validate_thumbnail_request_headers(&h));
        h.insert(
            header::REFERER,
            HeaderValue::from_static("http://tauri.localhost/index.html"),
        );
        assert!(validate_thumbnail_request_headers(&h));
        h.append(
            header::REFERER,
            HeaderValue::from_static("https://evil.example/probe"),
        );
        assert!(!validate_thumbnail_request_headers(&h));
    }

    #[test]
    fn quantizes_buckets_and_clamps_away_from_eof() {
        assert_eq!(quantize_bucket_sec(-5.0, Some(100.0), 5), 0);
        assert_eq!(quantize_bucket_sec(0.0, Some(100.0), 5), 0);
        assert_eq!(quantize_bucket_sec(4.99, Some(100.0), 5), 0);
        assert_eq!(quantize_bucket_sec(5.0, Some(100.0), 5), 5);
        assert_eq!(quantize_bucket_sec(14.3, Some(100.0), 5), 10);
        assert_eq!(quantize_bucket_sec(100.0, Some(100.0), 5), 95);
        assert_eq!(quantize_bucket_sec(200.0, Some(100.0), 5), 95);
        assert_eq!(quantize_bucket_sec(f64::NAN, Some(100.0), 5), 0);
    }

    #[test]
    fn lru_cache_evicts_by_count_and_byte_budget() {
        let mut cache = LruThumbnailCache::new(3, 150);
        cache.insert(0, fake_jpeg(1, 50));
        cache.insert(5, fake_jpeg(2, 50));
        cache.insert(10, fake_jpeg(3, 50));
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.byte_len(), 150);

        // Touch bucket 0 so bucket 5 becomes LRU.
        assert!(cache.get(0).is_some());
        cache.insert(15, fake_jpeg(4, 50));
        assert_eq!(cache.len(), 3);
        assert!(cache.get(5).is_none());
        assert!(cache.get(0).is_some());

        // Inserting a 90-byte frame must evict two 50-byte frames to respect 150-byte cap.
        cache.insert(20, fake_jpeg(5, 90));
        assert!(cache.byte_len() <= 150);
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn finds_ffmpeg_before_mpv_in_dirs() {
        let dir = std::env::temp_dir().join(format!("fp_thumb_bins_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let mpv_p = dir.join(mpv_binary_name());
        std::fs::write(&mpv_p, b"mpv").unwrap();
        assert_eq!(
            find_thumbnail_extractor_in_dirs(std::slice::from_ref(&dir)),
            Some(ThumbnailBinary::Mpv(mpv_p.clone()))
        );
        let ffmpeg_p = dir.join(ffmpeg_binary_name());
        std::fs::write(&ffmpeg_p, b"ffmpeg").unwrap();
        assert_eq!(
            find_thumbnail_extractor_in_dirs(std::slice::from_ref(&dir)),
            Some(ThumbnailBinary::Ffmpeg(ffmpeg_p))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn singleflight_lru_cooldown_token_revocation_and_cancel_work() {
        let calls = Arc::new(AtomicUsize::new(0));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let svc = ThumbnailService::with_mock_extractor(
            Arc::new(StubExtractor {
                calls: Arc::clone(&calls),
                delay: Duration::from_millis(60),
                in_flight: Arc::clone(&in_flight),
                max_concurrent: Arc::clone(&max_concurrent),
                fail_buckets: vec![30],
            }),
            96,
            4 * 1024 * 1024,
            5,
        );

        let meta = svc.register_active_media(
            "http://127.0.0.1:21470",
            7,
            "http://127.0.0.1:11470/abcdef/0",
            false,
            false,
            Some(120.0),
        );
        assert_eq!(meta.kind, ThumbnailSourceKind::OnDemand);
        assert_eq!(meta.media_seq, 7);
        let endpoint = meta.endpoint_url.unwrap();
        let token = endpoint.rsplit('/').next().unwrap().to_string();

        // Untrusted Origin is rejected with 403 before touching extractor.
        let mut evil = HeaderMap::new();
        evil.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        let resp_403 = serve_thumbnail_request(&svc, &token, Some(10.0), &evil).await;
        assert_eq!(resp_403.status(), StatusCode::FORBIDDEN);
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Concurrent requests for the SAME bucket coalesce into 1 extraction.
        let (r1, r2) = tokio::join!(svc.get_frame(&token, 10.2), svc.get_frame(&token, 13.8));
        assert_eq!(r1.unwrap()[0..3], [0xFF, 0xD8, 0xFF]);
        assert_eq!(r2.unwrap()[0..3], [0xFF, 0xD8, 0xFF]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Subsequent request hits LRU cache immediately with 0 extra extractions.
        let resp_200 = serve_thumbnail_request(&svc, &token, Some(11.0), &HeaderMap::new()).await;
        assert_eq!(resp_200.status(), StatusCode::OK);
        assert_eq!(
            resp_200.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/jpeg"
        );
        assert_eq!(
            resp_200
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Newer bucket preemptively cancels older in-flight bucket; max concurrency stays 1.
        let svc_a = svc.clone();
        let tok_a = token.clone();
        let first = tokio::spawn(async move { svc_a.get_frame(&tok_a, 20.0).await });
        tokio::time::sleep(Duration::from_millis(15)).await;
        let second = svc.get_frame(&token, 40.0).await;
        assert!(second.is_ok());
        assert_eq!(first.await.unwrap(), Err(ThumbnailExtractError::Cancelled));
        assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);

        // Failed bucket enters 15s cooldown (no repeated subprocess thrash).
        let calls_before_fail = calls.load(Ordering::SeqCst);
        assert!(matches!(
            svc.get_frame(&token, 30.0).await,
            Err(ThumbnailExtractError::Failed(_))
        ));
        assert_eq!(
            svc.get_frame(&token, 31.0).await,
            Err(ThumbnailExtractError::Cooldown)
        );
        assert_eq!(calls.load(Ordering::SeqCst), calls_before_fail + 1);

        // Clearing active media revokes token and purges cache.
        svc.clear_active_media();
        assert_eq!(svc.cache_stats(), (0, 0));
        let resp_404 = serve_thumbnail_request(&svc, &token, Some(10.0), &HeaderMap::new()).await;
        assert_eq!(resp_404.status(), StatusCode::NOT_FOUND);
    }
}
