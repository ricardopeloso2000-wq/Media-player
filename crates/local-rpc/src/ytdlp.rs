use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use mpv_bridge::types::{ChapterInfo, OpenMediaPayload, SubtitleInput, SubtitleSource};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::sync::watch;
use url::Url;
use uuid::Uuid;

use crate::error::LocalRpcError;

/// Official GitHub REST API endpoint for the latest `yt-dlp` release.
pub const YTDLP_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest";
/// YouTube InnerTube player endpoint used for fast native HTTP stream extraction.
pub const YOUTUBE_INNERTUBE_PLAYER_API: &str =
    "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";

const DEFAULT_EXTRACT_TIMEOUT_SECS: u64 = 30;
const INNERTUBE_REQUEST_TIMEOUT: Duration = Duration::from_millis(2500);
const INNERTUBE_VISITOR_TTL: Duration = Duration::from_secs(3600);
const MAX_INNERTUBE_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const VISIONOS_INNERTUBE_UA: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
const IOS_INNERTUBE_UA: &str =
    "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)";
const ANDROID_INNERTUBE_UA: &str =
    "com.google.android.youtube/19.44.38 (Linux; U; Android 14) gzip";
/// Maximum number of resolved `yt-dlp` extraction entries retained in memory.
pub const YTDLP_CACHE_MAX_ENTRIES: usize = 64;
/// Default in-memory TTL for VOD `yt-dlp` extractions (5 minutes).
pub const YTDLP_DEFAULT_CACHE_TTL: Duration = Duration::from_secs(300);
/// Short in-memory TTL for live stream `yt-dlp` extractions (5 seconds).
pub const YTDLP_LIVE_CACHE_TTL: Duration = Duration::from_secs(5);

const SUBTITLE_EXT_PRIORITY: &[&str] = &["ass", "ssa", "srt", "vtt", "lrc", "ttml"];
const SKIPPED_SUBTITLE_EXTS: &[&str] = &["json3", "srv1", "srv2", "srv3"];
const DIRECT_STREAM_SCHEMES: &[&str] =
    &["file", "rtsp", "rtmp", "rtmps", "srt", "udp", "mms", "mmsh"];
const DIRECT_MEDIA_EXTENSIONS: &[&str] = &[
    ".m3u8", ".m3u", ".mpd", ".mp4", ".m4v", ".mkv", ".webm", ".mov", ".avi", ".ts", ".m2ts",
    ".flv", ".mp3", ".flac", ".ogg", ".opus", ".aac", ".m4a", ".wav",
];
const STREMIO_EXCLUDED_PATH_PREFIXES: &[&str] = &["/stats", "/settings", "/subtitles", "/thumb"];
const TWITCH_NON_LIVE_SEGMENTS: &[&str] = &[
    "videos",
    "video",
    "clip",
    "clips",
    "directory",
    "settings",
    "u",
    "search",
    "downloads",
    "jobs",
    "turbo",
    "subscriptions",
    "inventory",
    "drops",
    "wallet",
    "login",
    "signup",
];

fn is_youtube_host(host: &str) -> bool {
    host == "youtube.com" || host.ends_with(".youtube.com") || host == "youtube-nocookie.com"
}

fn is_twitch_host(host: &str) -> bool {
    host == "twitch.tv" || host.ends_with(".twitch.tv")
}

fn parse_http_url_host(raw_url: &str) -> Option<(Url, String)> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    Some((parsed, host))
}

/// Returns `true` when `raw_url` points to a Twitch HTTP(S) page or endpoint.
pub fn is_twitch_url(raw_url: &str) -> bool {
    parse_http_url_host(raw_url)
        .map(|(_, host)| is_twitch_host(&host))
        .unwrap_or(false)
}

/// Returns `true` when `raw_url` points to a live stream page URL such as a Twitch channel
/// page (`twitch.tv/<channel>`) or a YouTube `/live` URL (`/@handle/live`, `/channel/.../live`,
/// `/c/.../live`, `/live/...`).
pub fn is_live_stream_page_url(raw_url: &str) -> bool {
    let Some((parsed, host)) = parse_http_url_host(raw_url) else {
        return false;
    };
    let segments: Vec<String> = parsed
        .path_segments()
        .map(|segs| {
            segs.filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
                .collect()
        })
        .unwrap_or_default();

    if is_twitch_host(&host) {
        if host == "clips.twitch.tv" {
            return false;
        }
        if host == "player.twitch.tv" {
            let has_channel = parsed
                .query_pairs()
                .any(|(k, v)| k == "channel" && !v.trim().is_empty());
            let has_video = parsed
                .query_pairs()
                .any(|(k, v)| k == "video" && !v.trim().is_empty());
            return has_channel && !has_video;
        }
        if segments.is_empty() {
            return false;
        }
        if segments
            .iter()
            .any(|seg| TWITCH_NON_LIVE_SEGMENTS.contains(&seg.as_str()))
        {
            return false;
        }
        return segments.len() == 1;
    }

    if is_youtube_host(&host) {
        if segments.first().map(String::as_str) == Some("live") {
            return true;
        }
        if segments.len() >= 2 && segments.last().map(String::as_str) == Some("live") {
            return true;
        }
    }

    false
}

/// Returns `true` when `raw_url` points directly to a playable stream, file, manifest, or local
/// Stremio stream endpoint and should bypass `yt-dlp` subprocess extraction completely.
pub fn is_direct_stream_url(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return false;
    }

    let Ok(parsed) = Url::parse(trimmed) else {
        return false;
    };

    let scheme = parsed.scheme().to_ascii_lowercase();
    if DIRECT_STREAM_SCHEMES.contains(&scheme.as_str()) {
        return true;
    }

    if scheme != "http" && scheme != "https" {
        return false;
    }

    let path_lower = parsed.path().to_ascii_lowercase();

    if let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) {
        if (host == "127.0.0.1" || host == "localhost") && parsed.port() == Some(11470) {
            let is_excluded_prefix = STREMIO_EXCLUDED_PATH_PREFIXES
                .iter()
                .any(|prefix| path_lower.starts_with(prefix));
            if !is_excluded_prefix && !path_lower.ends_with(".json") && path_lower.len() > 1 {
                return true;
            }
        }
    }

    DIRECT_MEDIA_EXTENSIONS
        .iter()
        .any(|ext| path_lower.ends_with(ext))
}

/// Platform-specific `yt-dlp` binary filename (`yt-dlp.exe` on Windows, `yt-dlp` elsewhere).
pub fn ytdlp_binary_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "yt-dlp.exe"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "yt-dlp"
    }
}

/// Returns the managed binary destination path `<app_data>/bin/yt-dlp(.exe)`.
pub fn managed_ytdlp_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("bin").join(ytdlp_binary_name())
}

/// Preferred GitHub release asset names for the current target OS/architecture.
pub fn preferred_release_asset_names() -> &'static [&'static str] {
    #[cfg(all(target_os = "windows", target_arch = "x86"))]
    {
        &["yt-dlp_x86.exe", "yt-dlp.exe"]
    }
    #[cfg(all(target_os = "windows", not(target_arch = "x86")))]
    {
        &["yt-dlp.exe"]
    }
    #[cfg(target_os = "macos")]
    {
        &["yt-dlp_macos", "yt-dlp"]
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        &["yt-dlp_linux_aarch64", "yt-dlp_linux", "yt-dlp"]
    }
    #[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
    {
        &["yt-dlp_linux", "yt-dlp"]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        &["yt-dlp"]
    }
}

/// Locates `yt-dlp` across an explicit override path, `<app_data>/bin`, executable dir
/// (`<exe_dir>`, `<exe_dir>/bin`, `<exe_dir>/resources`, `<exe_dir>/../Resources`), and `PATH`.
pub fn find_ytdlp_binary(
    explicit_path: Option<&Path>,
    app_data_dir: Option<&Path>,
) -> Option<PathBuf> {
    find_ytdlp_binary_with_dirs(explicit_path, app_data_dir, &[])
}

/// Locates `yt-dlp` with additional caller-provided resource directories.
pub fn find_ytdlp_binary_with_dirs(
    explicit_path: Option<&Path>,
    app_data_dir: Option<&Path>,
    extra_dirs: &[PathBuf],
) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(explicit) = explicit_path {
        if explicit.is_file() {
            return Some(explicit.to_path_buf());
        }
    }
    if let Some(app_data) = app_data_dir {
        candidates.push(app_data.join("bin"));
    }
    for dir in extra_dirs {
        candidates.push(dir.clone());
        candidates.push(dir.join("bin"));
        candidates.push(dir.join("resources"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.to_path_buf());
            candidates.push(parent.join("bin"));
            candidates.push(parent.join("resources"));
            if let Some(contents_dir) = parent.parent() {
                candidates.push(contents_dir.join("Resources"));
            }
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path_var));
    }

    find_ytdlp_in_dirs(&candidates)
}

/// Searches `dirs` in priority order for `yt-dlp(.exe)`.
pub fn find_ytdlp_in_dirs(dirs: &[PathBuf]) -> Option<PathBuf> {
    let primary_name = ytdlp_binary_name();
    for dir in dirs {
        let candidate = dir.join(primary_name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(target_os = "windows")]
        {
            let fallback = dir.join("yt-dlp.cmd");
            if fallback.is_file() {
                return Some(fallback);
            }
        }
    }
    None
}

/// Metadata describing a completed `yt-dlp` binary download/update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtDlpUpdateInfo {
    pub binary_path: PathBuf,
    pub tag_name: String,
    pub asset_name: String,
    pub download_url: String,
    pub bytes_written: u64,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubReleaseAsset {
    name: String,
    browser_download_url: String,
}

fn select_release_asset(release: &GitHubRelease) -> Option<&GitHubReleaseAsset> {
    for preferred in preferred_release_asset_names() {
        if let Some(asset) = release.assets.iter().find(|a| a.name == *preferred) {
            return Some(asset);
        }
    }
    None
}

/// Audio track option extracted from YouTube InnerTube or `yt-dlp` format metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtDlpAudioTrack {
    pub id: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    pub label: String,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub is_original: bool,
    #[serde(default)]
    pub is_auto_dubbed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate_bps: Option<u64>,
}

/// Pre-expanded YouTube storyboard sprite-sheet metadata for instant hover preview cropping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoryboardSpec {
    pub tile_width: u32,
    pub tile_height: u32,
    pub cols: u32,
    pub rows: u32,
    pub interval_sec: f64,
    pub frame_count: u32,
    pub sheet_urls: Vec<String>,
}

/// Extracted stream URLs, headers, chapters, subtitles, and metadata from `yt-dlp --dump-single-json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtDlpMediaInfo {
    pub video_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_url: Option<String>,
    #[serde(default)]
    pub audio_tracks: Vec<YtDlpAudioTrack>,
    #[serde(default)]
    pub http_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub chapters: Vec<ChapterInfo>,
    #[serde(default)]
    pub subtitles: Vec<SubtitleInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub youtube_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_sec: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webpage_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extractor_key: Option<String>,
    #[serde(default)]
    pub is_live: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storyboard: Option<StoryboardSpec>,
}

impl YtDlpMediaInfo {
    /// Converts the extracted media into an [`OpenMediaPayload`] ready for `mpv-bridge`.
    pub fn to_open_media_payload(
        &self,
        caller_headers: Option<&BTreeMap<String, String>>,
        start_time_sec: Option<f64>,
        source_origin: Option<String>,
    ) -> OpenMediaPayload {
        let mut merged_headers = self.http_headers.clone();
        if let Some(extra) = caller_headers {
            for (k, v) in extra {
                merged_headers.insert(k.clone(), v.clone());
            }
        }

        OpenMediaPayload {
            url: self.video_url.clone(),
            audio_url: self.audio_url.clone(),
            title: self.title.clone(),
            headers: if merged_headers.is_empty() {
                None
            } else {
                Some(merged_headers)
            },
            subtitles: if self.subtitles.is_empty() {
                None
            } else {
                Some(self.subtitles.clone())
            },
            imdb_id: None,
            media_type: None,
            season: None,
            episode: None,
            start_time_sec: if self.is_live { None } else { start_time_sec },
            is_live: self.is_live,
            source_origin,
            playback_backend: Default::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ExtractCacheKey {
    url: String,
    headers: BTreeMap<String, String>,
}

impl ExtractCacheKey {
    fn new(url: &str, headers: Option<&BTreeMap<String, String>>) -> Self {
        let trimmed = url.trim();
        let normalized_url = extract_youtube_id_from_url(trimmed)
            .map(|id| format!("yt:{id}"))
            .unwrap_or_else(|| trimmed.to_string());
        Self {
            url: normalized_url,
            headers: headers.cloned().unwrap_or_default(),
        }
    }
}

/// Result returned by [`YtDlpManager::prefetch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrefetchResult {
    pub ok: bool,
    pub cached: bool,
    pub direct: bool,
}

fn build_shared_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("FloatPlay/0.1.0")
        .local_address(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED))
        .pool_max_idle_per_host(8)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_keepalive(Duration::from_secs(30))
        .tcp_nodelay(true)
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

#[derive(Debug, Clone)]
struct CachedExtractEntry {
    info: YtDlpMediaInfo,
    inserted_at: Instant,
    last_accessed: Instant,
    ttl: Duration,
}

#[derive(Debug, Clone)]
enum SharedExtractError {
    NotFound(String),
    ExecutionFailed { code: Option<i32>, stderr: String },
    ParseError(String),
    Other(String),
}

impl SharedExtractError {
    fn from_rpc(err: &LocalRpcError) -> Self {
        match err {
            LocalRpcError::YtDlpNotFound(msg) => Self::NotFound(msg.clone()),
            LocalRpcError::YtDlpExecutionFailed { code, stderr } => Self::ExecutionFailed {
                code: *code,
                stderr: stderr.clone(),
            },
            LocalRpcError::YtDlpParseError(msg) => Self::ParseError(msg.clone()),
            other => Self::Other(other.to_string()),
        }
    }

    fn into_rpc(self) -> LocalRpcError {
        match self {
            Self::NotFound(msg) => LocalRpcError::YtDlpNotFound(msg),
            Self::ExecutionFailed { code, stderr } => {
                LocalRpcError::YtDlpExecutionFailed { code, stderr }
            }
            Self::ParseError(msg) => LocalRpcError::YtDlpParseError(msg),
            Self::Other(msg) => LocalRpcError::YtDlpExecutionFailed {
                code: None,
                stderr: msg,
            },
        }
    }
}

type SharedExtractOutcome = Result<YtDlpMediaInfo, SharedExtractError>;
type InFlightMap = HashMap<ExtractCacheKey, watch::Receiver<Option<SharedExtractOutcome>>>;

struct InFlightGuard {
    key: ExtractCacheKey,
    in_flight: Arc<Mutex<InFlightMap>>,
    armed: bool,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.armed {
            if let Ok(mut guard) = self.in_flight.lock() {
                guard.remove(&self.key);
            }
        }
    }
}

/// Manages `yt-dlp` discovery, GitHub updates in `<app_data>/bin`, fast native YouTube
/// InnerTube HTTP extraction with `yt-dlp` subprocess fallback, persistent HTTP pooling,
/// bounded TTL caching, background prefetching, and singleflight request deduplication.
#[derive(Debug, Clone)]
pub struct YtDlpManager {
    app_data_dir: Option<PathBuf>,
    explicit_binary_path: Option<PathBuf>,
    extra_dirs: Vec<PathBuf>,
    release_api_url: String,
    innertube_api_url: String,
    native_innertube_enabled: bool,
    extract_timeout: Duration,
    cache_ttl: Duration,
    live_cache_ttl: Duration,
    cache_max_entries: usize,
    http_client: reqwest::Client,
    cached_binary: Arc<RwLock<Option<PathBuf>>>,
    visitor_data: Arc<Mutex<Option<(String, Instant)>>>,
    extract_cache: Arc<Mutex<HashMap<ExtractCacheKey, CachedExtractEntry>>>,
    in_flight: Arc<Mutex<InFlightMap>>,
    ensure_lock: Arc<tokio::sync::Mutex<()>>,
}

impl Default for YtDlpManager {
    fn default() -> Self {
        Self {
            app_data_dir: None,
            explicit_binary_path: None,
            extra_dirs: Vec::new(),
            release_api_url: YTDLP_LATEST_RELEASE_API.to_string(),
            innertube_api_url: YOUTUBE_INNERTUBE_PLAYER_API.to_string(),
            native_innertube_enabled: true,
            extract_timeout: Duration::from_secs(DEFAULT_EXTRACT_TIMEOUT_SECS),
            cache_ttl: YTDLP_DEFAULT_CACHE_TTL,
            live_cache_ttl: YTDLP_LIVE_CACHE_TTL,
            cache_max_entries: YTDLP_CACHE_MAX_ENTRIES,
            http_client: build_shared_http_client(),
            cached_binary: Arc::new(RwLock::new(None)),
            visitor_data: Arc::new(Mutex::new(None)),
            extract_cache: Arc::new(Mutex::new(HashMap::new())),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            ensure_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }
}

impl YtDlpManager {
    /// Creates a [`YtDlpManager`] storing managed binaries under `<app_data>/bin`.
    pub fn new(app_data_dir: impl Into<PathBuf>) -> Self {
        Self {
            app_data_dir: Some(app_data_dir.into()),
            ..Self::default()
        }
    }

    /// Creates a manager without an app-data directory (searches exe dir and `PATH`).
    pub fn system_only() -> Self {
        Self::default()
    }

    /// Overrides the `yt-dlp` executable path explicitly.
    pub fn with_binary_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.explicit_binary_path = Some(path.into());
        self.cached_binary = Arc::new(RwLock::new(None));
        self
    }

    /// Adds extra bundle/resource directories to search for `yt-dlp(.exe)`.
    pub fn with_resource_dirs(mut self, dirs: Vec<PathBuf>) -> Self {
        self.extra_dirs = dirs;
        self.cached_binary = Arc::new(RwLock::new(None));
        self
    }

    /// Overrides the GitHub release API URL (useful for testing against a local mock server).
    pub fn with_release_api_url(mut self, url: impl Into<String>) -> Self {
        self.release_api_url = url.into();
        self
    }

    /// Overrides the YouTube InnerTube player endpoint URL (useful for local mock tests).
    pub fn with_innertube_api_url(mut self, url: impl Into<String>) -> Self {
        self.innertube_api_url = url.into();
        self
    }

    /// Enables or disables the fast native YouTube InnerTube HTTP extractor.
    pub fn with_native_innertube(mut self, enabled: bool) -> Self {
        self.native_innertube_enabled = enabled;
        self
    }

    /// Sets the extraction subprocess timeout.
    pub fn with_extract_timeout(mut self, timeout: Duration) -> Self {
        self.extract_timeout = timeout;
        self
    }

    /// Overrides the in-memory VOD extraction cache TTL (pass `Duration::ZERO` to disable).
    pub fn with_cache_ttl(mut self, ttl: Duration) -> Self {
        self.cache_ttl = ttl;
        self
    }

    /// Overrides the short TTL used for live streams (`is_live == true`).
    pub fn with_live_cache_ttl(mut self, ttl: Duration) -> Self {
        self.live_cache_ttl = ttl;
        self
    }

    /// Overrides the maximum bounded extract cache entry count.
    pub fn with_cache_max_entries(mut self, max_entries: usize) -> Self {
        self.cache_max_entries = max_entries;
        self
    }

    /// Returns the number of currently stored entries in the extract cache.
    pub fn cache_len(&self) -> usize {
        self.extract_cache
            .lock()
            .map(|guard| guard.len())
            .unwrap_or(0)
    }

    /// Clears both the extract TTL cache and cached binary path.
    pub fn clear_cache(&self) {
        if let Ok(mut guard) = self.extract_cache.lock() {
            guard.clear();
        }
        if let Ok(mut guard) = self.cached_binary.write() {
            *guard = None;
        }
    }

    /// Resolves the active `yt-dlp` binary path using an in-memory cache with re-probe fallback.
    pub fn locate_binary(&self) -> Option<PathBuf> {
        if let Some(explicit) = self.explicit_binary_path.as_deref() {
            if explicit.is_file() {
                return Some(explicit.to_path_buf());
            }
        }

        if let Ok(guard) = self.cached_binary.read() {
            if let Some(cached) = guard.as_ref() {
                if cached.is_file() {
                    return Some(cached.clone());
                }
            }
        }

        let found = find_ytdlp_binary_with_dirs(
            self.explicit_binary_path.as_deref(),
            self.app_data_dir.as_deref(),
            &self.extra_dirs,
        );
        if let Ok(mut guard) = self.cached_binary.write() {
            *guard = found.clone();
        }
        found
    }

    /// Returns a ready `yt-dlp` binary path, auto-downloading it into `<app_data>/bin`
    /// once if missing and `app_data_dir` is configured without an explicit override.
    pub async fn ensure_binary(&self) -> Result<PathBuf, LocalRpcError> {
        if let Some(found) = self.locate_binary() {
            return Ok(found);
        }

        let _guard = self.ensure_lock.lock().await;
        if let Some(found) = self.locate_binary() {
            return Ok(found);
        }

        if self.app_data_dir.is_some() && self.explicit_binary_path.is_none() {
            match self.update_binary().await {
                Ok(info) => return Ok(info.binary_path),
                Err(err) => {
                    return Err(LocalRpcError::YtDlpNotFound(format!(
                        "yt-dlp not found and automatic download failed: {err}"
                    )));
                }
            }
        }

        Err(LocalRpcError::YtDlpNotFound(
            "install or update yt-dlp into <app_data>/bin or add it to PATH".to_string(),
        ))
    }

    /// Downloads/updates `yt-dlp` from GitHub Releases into `<app_data>/bin/yt-dlp(.exe)`.
    pub async fn update_binary(&self) -> Result<YtDlpUpdateInfo, LocalRpcError> {
        let app_data = self.app_data_dir.as_deref().ok_or_else(|| {
            LocalRpcError::YtDlpUpdateError(
                "app_data_dir is required to install yt-dlp".to_string(),
            )
        })?;
        let dest_path = managed_ytdlp_path(app_data);
        let bin_dir = dest_path
            .parent()
            .expect("managed_ytdlp_path always has a bin parent");

        let client = &self.http_client;

        let release: GitHubRelease = client
            .get(&self.release_api_url)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .timeout(Duration::from_secs(120))
            .send()
            .await?
            .error_for_status()
            .map_err(|err| {
                LocalRpcError::YtDlpUpdateError(format!("release lookup failed: {err}"))
            })?
            .json()
            .await
            .map_err(|err| {
                LocalRpcError::YtDlpUpdateError(format!("invalid release metadata JSON: {err}"))
            })?;

        let asset = select_release_asset(&release).ok_or_else(|| {
            LocalRpcError::YtDlpUpdateError(format!(
                "no matching asset in release `{}` for {:?}",
                release.tag_name,
                preferred_release_asset_names()
            ))
        })?;
        let asset_name = asset.name.clone();
        let download_url = asset.browser_download_url.clone();

        let bytes = client
            .get(&download_url)
            .timeout(Duration::from_secs(120))
            .send()
            .await?
            .error_for_status()
            .map_err(|err| {
                LocalRpcError::YtDlpUpdateError(format!("asset download failed: {err}"))
            })?
            .bytes()
            .await
            .map_err(|err| LocalRpcError::YtDlpUpdateError(format!("asset read failed: {err}")))?;

        if bytes.is_empty() {
            return Err(LocalRpcError::YtDlpUpdateError(
                "downloaded yt-dlp asset was empty".to_string(),
            ));
        }

        tokio::fs::create_dir_all(bin_dir).await?;
        let tmp_path = bin_dir.join(format!(".yt-dlp.{}.tmp", Uuid::new_v4().simple()));
        tokio::fs::write(&tmp_path, &bytes).await?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = tokio::fs::metadata(&tmp_path).await?.permissions();
            perms.set_mode(0o755);
            tokio::fs::set_permissions(&tmp_path, perms).await?;
        }

        tokio::fs::rename(&tmp_path, &dest_path).await?;
        if let Ok(mut guard) = self.cached_binary.write() {
            *guard = Some(dest_path.clone());
        }

        Ok(YtDlpUpdateInfo {
            binary_path: dest_path,
            tag_name: release.tag_name,
            asset_name,
            download_url,
            bytes_written: bytes.len() as u64,
        })
    }

    fn get_cached(&self, key: &ExtractCacheKey) -> Option<YtDlpMediaInfo> {
        let mut guard = self.extract_cache.lock().ok()?;
        let now = Instant::now();
        if let Some(entry) = guard.get_mut(key) {
            if now.saturating_duration_since(entry.inserted_at) < entry.ttl {
                entry.last_accessed = now;
                return Some(entry.info.clone());
            }
            guard.remove(key);
        }
        None
    }

    fn put_cached(&self, key: ExtractCacheKey, info: &YtDlpMediaInfo) {
        let ttl = if info.is_live {
            self.live_cache_ttl
        } else {
            self.cache_ttl
        };
        if ttl.is_zero() || self.cache_max_entries == 0 {
            return;
        }

        if let Ok(mut guard) = self.extract_cache.lock() {
            let now = Instant::now();
            guard.retain(|_, entry| now.saturating_duration_since(entry.inserted_at) < entry.ttl);

            while guard.len() >= self.cache_max_entries && !guard.contains_key(&key) {
                let oldest_key = guard
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_accessed)
                    .map(|(k, _)| k.clone());
                if let Some(k) = oldest_key {
                    guard.remove(&k);
                } else {
                    break;
                }
            }

            guard.insert(
                key,
                CachedExtractEntry {
                    info: info.clone(),
                    inserted_at: now,
                    last_accessed: now,
                    ttl,
                },
            );
        }
    }

    /// Schedules a non-blocking background extraction for `url` if it is not a direct stream
    /// and not already cached or in-flight. Subsequent `extract` calls coalesce onto the
    /// same singleflight entry or hit the warm cache in <1ms.
    pub fn prefetch(
        &self,
        url: &str,
        headers: Option<&BTreeMap<String, String>>,
    ) -> PrefetchResult {
        if is_direct_stream_url(url) {
            return PrefetchResult {
                ok: true,
                cached: true,
                direct: true,
            };
        }

        let key = ExtractCacheKey::new(url, headers);
        if self.get_cached(&key).is_some() {
            return PrefetchResult {
                ok: true,
                cached: true,
                direct: false,
            };
        }

        let already_in_flight = self
            .in_flight
            .lock()
            .map(|guard| guard.contains_key(&key))
            .unwrap_or(false);

        if !already_in_flight {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let manager = self.clone();
                let url_owned = url.trim().to_string();
                let headers_owned = headers.cloned();
                handle.spawn(async move {
                    if let Err(err) = manager.extract(&url_owned, headers_owned.as_ref()).await {
                        tracing::debug!(
                            url = %url_owned,
                            error = %err,
                            "background media prefetch failed"
                        );
                    }
                });
            }
        }

        PrefetchResult {
            ok: true,
            cached: false,
            direct: false,
        }
    }

    /// Invokes the fast native YouTube InnerTube HTTP extractor when applicable, falling back
    /// to `yt-dlp --dump-single-json --no-playlist`, with bounded TTL caching and
    /// singleflight coalescing across concurrent identical requests.
    pub async fn extract(
        &self,
        url: &str,
        headers: Option<&BTreeMap<String, String>>,
    ) -> Result<YtDlpMediaInfo, LocalRpcError> {
        let key = ExtractCacheKey::new(url, headers);
        if let Some(cached) = self.get_cached(&key) {
            return Ok(cached);
        }

        let (leader_tx, mut follower_rx) = {
            let mut guard = self
                .in_flight
                .lock()
                .expect("ytdlp in_flight mutex poisoned");
            if let Some(rx) = guard.get(&key) {
                (None, Some(rx.clone()))
            } else {
                let (tx, rx) = watch::channel(None);
                guard.insert(key.clone(), rx);
                (Some(tx), None)
            }
        };

        if let Some(mut rx) = follower_rx.take() {
            let outcome = match rx.wait_for(|v| v.is_some()).await {
                Ok(guard) => Some(guard.as_ref().expect("wait_for guarantees Some").clone()),
                Err(_) => None,
            };
            return match outcome {
                Some(res) => res.map_err(SharedExtractError::into_rpc),
                None => self.extract_uncached(url, headers).await,
            };
        }

        let tx = leader_tx.expect("leader branch guarantees Some(tx)");
        let mut cleanup = InFlightGuard {
            key: key.clone(),
            in_flight: Arc::clone(&self.in_flight),
            armed: true,
        };

        let result = self.extract_uncached(url, headers).await;
        if let Ok(ref info) = result {
            self.put_cached(key.clone(), info);
        }

        if let Ok(mut guard) = self.in_flight.lock() {
            guard.remove(&key);
        }
        cleanup.armed = false;

        let shared_outcome = match &result {
            Ok(info) => Ok(info.clone()),
            Err(err) => Err(SharedExtractError::from_rpc(err)),
        };
        let _ = tx.send(Some(shared_outcome));

        result
    }

    async fn extract_uncached(
        &self,
        url: &str,
        headers: Option<&BTreeMap<String, String>>,
    ) -> Result<YtDlpMediaInfo, LocalRpcError> {
        if self.native_innertube_enabled && !has_sensitive_auth_headers(headers) {
            if let Some(video_id) = extract_youtube_id_from_url(url) {
                let started = Instant::now();
                match self.extract_youtube_innertube(&video_id).await {
                    Ok(info) => {
                        tracing::debug!(
                            video_id = %video_id,
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            "native YouTube InnerTube extraction succeeded"
                        );
                        return Ok(info);
                    }
                    Err(err) => {
                        tracing::debug!(
                            video_id = %video_id,
                            elapsed_ms = started.elapsed().as_millis() as u64,
                            error = %err,
                            "native InnerTube extraction fell back to yt-dlp"
                        );
                    }
                }
            }
        }

        self.extract_via_ytdlp_subprocess(url, headers).await
    }

    /// Pre-warms the YouTube InnerTube TLS connection and `visitorData` session token
    /// asynchronously in the background so the first YouTube extraction has zero setup overhead.
    pub fn warm_innertube_session(&self) {
        if !self.native_innertube_enabled {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let manager = self.clone();
            handle.spawn(async move {
                let _ = manager.get_or_fetch_visitor_data(false).await;
            });
        }
    }

    fn innertube_visitor_url(&self) -> String {
        if self.innertube_api_url.contains("/youtubei/v1/player") {
            self.innertube_api_url
                .replace("/youtubei/v1/player", "/youtubei/v1/visitor_id")
        } else {
            "https://www.youtube.com/youtubei/v1/visitor_id?prettyPrint=false".to_string()
        }
    }

    async fn get_or_fetch_visitor_data(&self, force_refresh: bool) -> Option<String> {
        if !force_refresh {
            if let Ok(guard) = self.visitor_data.lock() {
                if let Some((ref id, fetched_at)) = *guard {
                    if fetched_at.elapsed() < INNERTUBE_VISITOR_TTL {
                        return Some(id.clone());
                    }
                }
            }
        }

        let visitor_url = self.innertube_visitor_url();
        let resp = self
            .http_client
            .post(&visitor_url)
            .header(reqwest::header::USER_AGENT, VISIONOS_INNERTUBE_UA)
            .timeout(INNERTUBE_REQUEST_TIMEOUT)
            .json(&serde_json::json!({
                "context": {
                    "client": {
                        "clientName": "WEB",
                        "clientVersion": "2.20260101.00.00"
                    }
                }
            }))
            .send()
            .await
            .ok()?;

        if !resp.status().is_success() {
            return None;
        }

        let json: serde_json::Value = resp.json().await.ok()?;
        let visitor_id = json
            .get("responseContext")
            .and_then(|ctx| ctx.get("visitorData"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_string();

        if let Ok(mut guard) = self.visitor_data.lock() {
            *guard = Some((visitor_id.clone(), Instant::now()));
        }
        Some(visitor_id)
    }

    async fn extract_youtube_innertube(&self, video_id: &str) -> Result<YtDlpMediaInfo, String> {
        let mut visitor_id = self.get_or_fetch_visitor_data(false).await;
        let mut info = self
            .extract_youtube_innertube_primary(video_id, &mut visitor_id)
            .await?;

        if !info.is_live && info.subtitles.is_empty() {
            let (fallback_subs, fallback_storyboard) = self
                .fetch_innertube_captions_and_storyboard(
                    video_id,
                    InnerTubeClientProfile::android(),
                    visitor_id.as_deref(),
                    info.duration_sec,
                )
                .await;
            if !fallback_subs.is_empty() {
                info.subtitles = fallback_subs;
            }
            if info.storyboard.is_none() && fallback_storyboard.is_some() {
                info.storyboard = fallback_storyboard;
            }
        }

        Ok(info)
    }

    async fn extract_youtube_innertube_primary(
        &self,
        video_id: &str,
        visitor_id: &mut Option<String>,
    ) -> Result<YtDlpMediaInfo, String> {
        let visionos = InnerTubeClientProfile::visionos();
        let first_err = match self
            .fetch_innertube_client(video_id, visionos, visitor_id.as_deref())
            .await
        {
            Ok(info) => return Ok(info),
            Err(err) if err.contains("LOGIN_REQUIRED") && visitor_id.is_some() => {
                let refreshed = self.get_or_fetch_visitor_data(true).await;
                if refreshed.as_deref() != visitor_id.as_deref() && refreshed.is_some() {
                    *visitor_id = refreshed;
                    match self
                        .fetch_innertube_client(video_id, visionos, visitor_id.as_deref())
                        .await
                    {
                        Ok(info) => return Ok(info),
                        Err(retry_err) => retry_err,
                    }
                } else {
                    err
                }
            }
            Err(err) => err,
        };

        tracing::debug!(
            video_id = %video_id,
            visionos_error = %first_err,
            "VISIONOS InnerTube extraction failed; trying IOS profile fallback"
        );

        self.fetch_innertube_client(
            video_id,
            InnerTubeClientProfile::ios(),
            visitor_id.as_deref(),
        )
        .await
        .map_err(|ios_err| format!("{first_err}; IOS fallback failed: {ios_err}"))
    }

    async fn send_innertube_player_request(
        &self,
        video_id: &str,
        profile: InnerTubeClientProfile,
        visitor_id: Option<&str>,
    ) -> Result<InnerTubePlayerResponse, String> {
        let body = profile.request_body(video_id);
        let mut req = self
            .http_client
            .post(&self.innertube_api_url)
            .header(reqwest::header::USER_AGENT, profile.user_agent)
            .header("X-YouTube-Client-Name", profile.client_id)
            .header("X-YouTube-Client-Version", profile.client_version)
            .header("Origin", "https://www.youtube.com")
            .timeout(INNERTUBE_REQUEST_TIMEOUT)
            .json(&body);

        if let Some(vid) = visitor_id {
            req = req.header("X-Goog-Visitor-Id", vid);
        }

        let fut = async {
            let mut resp = req
                .send()
                .await
                .map_err(|e| format!("{} request failed: {e}", profile.client_name))?;

            let status = resp.status();
            if !status.is_success() {
                return Err(format!("{} HTTP {status}", profile.client_name));
            }

            let mut body_bytes = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| format!("{} body read failed: {e}", profile.client_name))?
            {
                if body_bytes.len().saturating_add(chunk.len()) > MAX_INNERTUBE_RESPONSE_BYTES {
                    return Err(format!(
                        "{} response exceeded {} bytes",
                        profile.client_name, MAX_INNERTUBE_RESPONSE_BYTES
                    ));
                }
                body_bytes.extend_from_slice(&chunk);
            }

            serde_json::from_slice::<InnerTubePlayerResponse>(&body_bytes)
                .map_err(|e| format!("{} JSON parse failed: {e}", profile.client_name))
        };

        match tokio::time::timeout(INNERTUBE_REQUEST_TIMEOUT, fut).await {
            Ok(res) => res,
            Err(_) => Err(format!(
                "{} request timed out after {}ms",
                profile.client_name,
                INNERTUBE_REQUEST_TIMEOUT.as_millis()
            )),
        }
    }

    async fn fetch_innertube_client(
        &self,
        video_id: &str,
        profile: InnerTubeClientProfile,
        visitor_id: Option<&str>,
    ) -> Result<YtDlpMediaInfo, String> {
        let raw = self
            .send_innertube_player_request(video_id, profile, visitor_id)
            .await?;
        parse_innertube_player_response(video_id, raw, profile.user_agent)
    }

    /// Bounded (2.5s) caption + storyboard InnerTube probe used when the primary player client
    /// returns playable streams without `captionTracks`. Never fails video playback.
    async fn fetch_innertube_captions_and_storyboard(
        &self,
        video_id: &str,
        profile: InnerTubeClientProfile,
        visitor_id: Option<&str>,
        duration_sec: Option<f64>,
    ) -> (Vec<SubtitleInput>, Option<StoryboardSpec>) {
        match self
            .send_innertube_player_request(video_id, profile, visitor_id)
            .await
        {
            Ok(raw) => {
                let subs = parse_innertube_captions(raw.captions);
                let storyboard =
                    parse_innertube_storyboards(raw.storyboards.as_ref(), duration_sec);
                (subs, storyboard)
            }
            Err(err) => {
                tracing::debug!(
                    video_id = %video_id,
                    client = profile.client_name,
                    error = %err,
                    "InnerTube caption/storyboard probe failed; continuing without fallback metadata"
                );
                (Vec::new(), None)
            }
        }
    }

    async fn extract_via_ytdlp_subprocess(
        &self,
        url: &str,
        headers: Option<&BTreeMap<String, String>>,
    ) -> Result<YtDlpMediaInfo, LocalRpcError> {
        let bin_path = self.ensure_binary().await?;

        let format_selector = if is_twitch_url(url) {
            "best[protocol^=m3u8]/best"
        } else {
            "bv*+ba/b"
        };

        let mut cmd = Command::new(&bin_path);
        cmd.arg("--dump-single-json")
            .arg("--force-ipv4")
            .arg("--no-playlist")
            .arg("--no-warnings")
            .arg("--ignore-config")
            .arg("--no-cache-dir")
            .arg("--skip-download")
            .arg("--socket-timeout")
            .arg("10")
            .arg("--format")
            .arg(format_selector);

        if let Some(headers) = headers {
            for (k, v) in headers {
                if k.contains(['\r', '\n']) || v.contains(['\r', '\n']) {
                    continue;
                }
                cmd.arg("--add-header").arg(format!("{k}: {v}"));
            }
        }

        cmd.arg("--").arg(url);
        cmd.kill_on_drop(true);

        #[cfg(windows)]
        {
            // CREATE_NO_WINDOW prevents flashing a console window when launched from the GUI host.
            cmd.creation_flags(0x0800_0000);
        }

        let output = tokio::time::timeout(self.extract_timeout, cmd.output())
            .await
            .map_err(|_| LocalRpcError::YtDlpExecutionFailed {
                code: None,
                stderr: format!("yt-dlp timed out after {:?}", self.extract_timeout),
            })??;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(LocalRpcError::YtDlpExecutionFailed {
                code: output.status.code(),
                stderr,
            });
        }

        let stdout = String::from_utf8(output.stdout).map_err(|err| {
            LocalRpcError::YtDlpParseError(format!("yt-dlp stdout was not valid UTF-8: {err}"))
        })?;

        parse_ytdlp_json(&stdout)
    }
}

fn has_sensitive_auth_headers(headers: Option<&BTreeMap<String, String>>) -> bool {
    let Some(headers) = headers else {
        return false;
    };
    headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("cookie") || k.eq_ignore_ascii_case("authorization"))
}

#[derive(Debug, Clone, Copy)]
struct InnerTubeClientProfile {
    client_name: &'static str,
    client_id: &'static str,
    client_version: &'static str,
    user_agent: &'static str,
    android_sdk_version: Option<u32>,
    device_make: Option<&'static str>,
    device_model: Option<&'static str>,
    os_name: Option<&'static str>,
    os_version: Option<&'static str>,
}

impl InnerTubeClientProfile {
    const fn visionos() -> Self {
        Self {
            client_name: "VISIONOS",
            client_id: "101",
            client_version: "1.02",
            user_agent: VISIONOS_INNERTUBE_UA,
            android_sdk_version: None,
            device_make: Some("Apple"),
            device_model: Some("RealityDevice17,1"),
            os_name: Some("visionOS"),
            os_version: Some("26.5.23O471"),
        }
    }

    const fn ios() -> Self {
        Self {
            client_name: "IOS",
            client_id: "5",
            client_version: "20.10.4",
            user_agent: IOS_INNERTUBE_UA,
            android_sdk_version: None,
            device_make: Some("Apple"),
            device_model: Some("iPhone16,2"),
            os_name: Some("iPhone"),
            os_version: Some("18.3.2.22D82"),
        }
    }

    const fn android() -> Self {
        Self {
            client_name: "ANDROID",
            client_id: "3",
            client_version: "19.44.38",
            user_agent: ANDROID_INNERTUBE_UA,
            android_sdk_version: Some(34),
            device_make: Some("Google"),
            device_model: Some("Pixel 8"),
            os_name: Some("Android"),
            os_version: Some("14"),
        }
    }

    fn request_body(&self, video_id: &str) -> serde_json::Value {
        let mut client = serde_json::Map::new();
        client.insert(
            "clientName".to_string(),
            serde_json::Value::String(self.client_name.to_string()),
        );
        client.insert(
            "clientVersion".to_string(),
            serde_json::Value::String(self.client_version.to_string()),
        );
        client.insert(
            "userAgent".to_string(),
            serde_json::Value::String(self.user_agent.to_string()),
        );
        client.insert(
            "hl".to_string(),
            serde_json::Value::String("en".to_string()),
        );
        client.insert(
            "timeZone".to_string(),
            serde_json::Value::String("UTC".to_string()),
        );
        client.insert("utcOffsetMinutes".to_string(), serde_json::json!(0));
        if let Some(sdk) = self.android_sdk_version {
            client.insert("androidSdkVersion".to_string(), serde_json::json!(sdk));
        }
        if let Some(make) = self.device_make {
            client.insert("deviceMake".to_string(), serde_json::json!(make));
        }
        if let Some(model) = self.device_model {
            client.insert("deviceModel".to_string(), serde_json::json!(model));
        }
        if let Some(os) = self.os_name {
            client.insert("osName".to_string(), serde_json::json!(os));
        }
        if let Some(osv) = self.os_version {
            client.insert("osVersion".to_string(), serde_json::json!(osv));
        }

        serde_json::json!({
            "context": {
                "client": serde_json::Value::Object(client)
            },
            "videoId": video_id,
            "contentCheckOk": true,
            "racyCheckOk": true
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InnerTubePlayerResponse {
    #[serde(default)]
    playability_status: Option<InnerTubePlayabilityStatus>,
    #[serde(default)]
    video_details: Option<InnerTubeVideoDetails>,
    #[serde(default)]
    streaming_data: Option<InnerTubeStreamingData>,
    #[serde(default)]
    captions: Option<InnerTubeCaptions>,
    #[serde(default)]
    storyboards: Option<InnerTubeStoryboards>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InnerTubeStoryboards {
    #[serde(default)]
    player_storyboard_spec_renderer: Option<InnerTubeStoryboardSpecRenderer>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InnerTubeStoryboardSpecRenderer {
    #[serde(default)]
    spec: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InnerTubePlayabilityStatus {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InnerTubeVideoDetails {
    #[serde(default)]
    video_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    length_seconds: Option<serde_json::Value>,
    #[serde(default)]
    short_description: Option<String>,
    #[serde(default)]
    is_live: Option<bool>,
    #[serde(default)]
    is_live_content: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InnerTubeStreamingData {
    #[serde(default)]
    formats: Vec<InnerTubeFormat>,
    #[serde(default)]
    adaptive_formats: Vec<InnerTubeFormat>,
    #[serde(default)]
    hls_manifest_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InnerTubeFormat {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    mime_type: Option<String>,
    #[serde(default)]
    bitrate: Option<u64>,
    #[serde(default)]
    average_bitrate: Option<u64>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    audio_track: Option<InnerTubeAudioTrack>,
    #[serde(default)]
    is_drc: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InnerTubeAudioTrack {
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    audio_is_default: Option<bool>,
    #[serde(default)]
    is_auto_dubbed: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InnerTubeCaptions {
    #[serde(default)]
    player_captions_tracklist_renderer: Option<InnerTubeCaptionTracklist>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InnerTubeCaptionTracklist {
    #[serde(default)]
    caption_tracks: Vec<InnerTubeCaptionTrack>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InnerTubeCaptionTrack {
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    language_code: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    name: Option<InnerTubeText>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InnerTubeText {
    #[serde(default)]
    simple_text: Option<String>,
    #[serde(default)]
    runs: Vec<InnerTubeTextRun>,
}

#[derive(Debug, Deserialize)]
struct InnerTubeTextRun {
    #[serde(default)]
    text: Option<String>,
}

impl InnerTubeText {
    fn as_text(&self) -> Option<String> {
        if let Some(s) = &self.simple_text {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        let joined: String = self.runs.iter().filter_map(|r| r.text.as_deref()).collect();
        let trimmed = joined.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }
}

fn parse_innertube_duration(val: Option<&serde_json::Value>) -> Option<f64> {
    let val = val?;
    let secs = match val {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }?;
    (secs.is_finite() && secs >= 0.0).then_some(secs)
}

fn ensure_vtt_caption_url(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if let Ok(mut parsed) = Url::parse(trimmed) {
        let kept_pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("fmt"))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        {
            let mut qp = parsed.query_pairs_mut();
            qp.clear();
            for (k, v) in kept_pairs {
                qp.append_pair(&k, &v);
            }
            qp.append_pair("fmt", "vtt");
        }
        parsed.to_string()
    } else if let Some((base, query)) = trimmed.split_once('?') {
        let mut parts: Vec<String> = query
            .split('&')
            .filter(|p| !p.is_empty() && !p.to_ascii_lowercase().starts_with("fmt="))
            .map(ToString::to_string)
            .collect();
        parts.push("fmt=vtt".to_string());
        format!("{base}?{}", parts.join("&"))
    } else {
        format!("{trimmed}?fmt=vtt")
    }
}

fn format_auto_caption_label(base_label: String) -> String {
    if base_label
        .trim_end()
        .to_ascii_lowercase()
        .ends_with("(auto)")
    {
        base_label
    } else {
        format!("{base_label} (Auto)")
    }
}

fn parse_innertube_captions(captions: Option<InnerTubeCaptions>) -> Vec<SubtitleInput> {
    let Some(tracks) = captions
        .and_then(|c| c.player_captions_tracklist_renderer)
        .map(|r| r.caption_tracks)
    else {
        return Vec::new();
    };

    let mut manual_out = Vec::new();
    let mut auto_out = Vec::new();
    let mut seen_manual = HashSet::new();
    let mut seen_auto = HashSet::new();

    for track in tracks {
        let Some(base_url) = track.base_url.filter(|u| !u.trim().is_empty()) else {
            continue;
        };
        let Some(lang) = track.language_code.filter(|l| !l.trim().is_empty()) else {
            continue;
        };
        let is_auto = track.kind.as_deref() == Some("asr");
        let label = track
            .name
            .and_then(|n| n.as_text())
            .unwrap_or_else(|| lang.clone());
        let lang_lower = lang.to_ascii_lowercase();
        let url = ensure_vtt_caption_url(&base_url);

        if is_auto {
            if seen_auto.insert(lang_lower) {
                auto_out.push(SubtitleInput {
                    url,
                    lang,
                    label: format_auto_caption_label(label),
                    is_default: None,
                    source: Some(SubtitleSource::Ytdlp),
                });
            }
        } else if seen_manual.insert(lang_lower) {
            manual_out.push(SubtitleInput {
                url,
                lang,
                label,
                is_default: None,
                source: Some(SubtitleSource::Ytdlp),
            });
        }
    }

    for sub in auto_out {
        if !seen_manual.contains(&sub.lang.to_ascii_lowercase()) {
            manual_out.push(sub);
        }
    }
    manual_out
}

fn parse_innertube_player_response(
    requested_video_id: &str,
    raw: InnerTubePlayerResponse,
    user_agent: &str,
) -> Result<YtDlpMediaInfo, String> {
    let status = raw
        .playability_status
        .as_ref()
        .and_then(|s| s.status.as_deref())
        .unwrap_or("UNKNOWN");
    if !status.eq_ignore_ascii_case("OK") {
        let reason = raw
            .playability_status
            .as_ref()
            .and_then(|s| s.reason.as_deref())
            .unwrap_or("unavailable");
        return Err(format!("playabilityStatus={status}: {reason}"));
    }

    let streaming = raw
        .streaming_data
        .ok_or_else(|| "missing streamingData".to_string())?;
    let details = raw.video_details;
    let duration_sec =
        parse_innertube_duration(details.as_ref().and_then(|d| d.length_seconds.as_ref()));
    let hls_url = streaming
        .hls_manifest_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty());

    let explicit_live = details.as_ref().and_then(|d| d.is_live) == Some(true);
    let live_content_hls = details.as_ref().and_then(|d| d.is_live_content) == Some(true)
        && hls_url.is_some()
        && duration_sec.unwrap_or(0.0) <= 0.0;
    let is_live = explicit_live || live_content_hls;

    let (video_url, audio_url, audio_tracks) = if is_live {
        if let Some(hls) = hls_url {
            (hls.to_string(), None, Vec::new())
        } else {
            return Err(
                "live stream missing hlsManifestUrl in InnerTube streamingData".to_string(),
            );
        }
    } else {
        select_innertube_streams(&streaming)?
    };

    let video_id = details
        .as_ref()
        .and_then(|d| d.video_id.as_deref())
        .filter(|id| is_valid_youtube_id(id))
        .unwrap_or(requested_video_id)
        .to_string();

    let mut http_headers = BTreeMap::new();
    http_headers.insert("User-Agent".to_string(), user_agent.to_string());

    let chapters = if is_live {
        Vec::new()
    } else {
        details
            .as_ref()
            .and_then(|d| d.short_description.as_deref())
            .map(|desc| parse_description_chapters(desc, duration_sec))
            .unwrap_or_default()
    };
    let storyboard = if is_live {
        None
    } else {
        parse_innertube_storyboards(raw.storyboards.as_ref(), duration_sec)
    };

    Ok(YtDlpMediaInfo {
        video_url,
        audio_url,
        audio_tracks,
        http_headers,
        chapters,
        subtitles: parse_innertube_captions(raw.captions),
        youtube_id: Some(video_id.clone()),
        title: details.as_ref().and_then(|d| d.title.clone()),
        duration_sec,
        webpage_url: Some(format!("https://www.youtube.com/watch?v={video_id}")),
        extractor_key: Some("Youtube".to_string()),
        is_live,
        storyboard,
    })
}

fn match_known_audio_codec(lower: &str) -> Option<String> {
    if lower.contains("opus") {
        Some("opus".to_string())
    } else if lower.contains("mp4a") || lower.contains("aac") {
        Some("aac".to_string())
    } else if lower.contains("ec-3") || lower.contains("ec3") {
        Some("ec3".to_string())
    } else if lower.contains("ac-3") || lower.contains("ac3") {
        Some("ac3".to_string())
    } else {
        None
    }
}

fn extract_audio_codec(mime_type: Option<&str>, acodec: Option<&str>) -> Option<String> {
    if let Some(raw_codec) = acodec
        .map(str::trim)
        .filter(|c| !c.is_empty() && !c.eq_ignore_ascii_case("none"))
    {
        let lower = raw_codec.to_ascii_lowercase();
        return Some(match_known_audio_codec(&lower).unwrap_or(lower));
    }
    let mime = mime_type.map(str::trim).filter(|m| !m.is_empty())?;
    let lower = mime.to_ascii_lowercase();
    match_known_audio_codec(&lower).or_else(|| {
        if lower.contains("webm") {
            Some("opus".to_string())
        } else if lower.contains("mp4") {
            Some("aac".to_string())
        } else {
            None
        }
    })
}

fn is_descriptive_audio_track(track: &YtDlpAudioTrack) -> bool {
    track.label.to_ascii_lowercase().contains("descriptive")
        || track.id.to_ascii_lowercase().ends_with(".2")
}

fn sort_audio_tracks(tracks: &mut [YtDlpAudioTrack]) {
    tracks.sort_by(|a, b| {
        (
            !a.is_original,
            !a.is_default,
            a.is_auto_dubbed,
            is_descriptive_audio_track(a),
            a.label.to_ascii_lowercase(),
            &a.id,
        )
            .cmp(&(
                !b.is_original,
                !b.is_default,
                b.is_auto_dubbed,
                is_descriptive_audio_track(b),
                b.label.to_ascii_lowercase(),
                &b.id,
            ))
    });
}

fn select_innertube_streams(
    streaming: &InnerTubeStreamingData,
) -> Result<(String, Option<String>, Vec<YtDlpAudioTrack>), String> {
    let best_video = streaming
        .adaptive_formats
        .iter()
        .filter(|f| {
            f.url
                .as_deref()
                .map(|u| !u.trim().is_empty())
                .unwrap_or(false)
                && f.mime_type
                    .as_deref()
                    .map(|m| m.starts_with("video/"))
                    .unwrap_or(false)
        })
        .max_by_key(|f| {
            let h = f.height.unwrap_or(0);
            let br = f.average_bitrate.or(f.bitrate).unwrap_or(0);
            (h, br)
        });

    let mut grouped_audio: HashMap<String, (bool, u64, bool, YtDlpAudioTrack)> = HashMap::new();
    for f in streaming.adaptive_formats.iter().filter(|f| {
        f.url
            .as_deref()
            .map(|u| !u.trim().is_empty())
            .unwrap_or(false)
            && f.mime_type
                .as_deref()
                .map(|m| m.starts_with("audio/"))
                .unwrap_or(false)
    }) {
        let track_meta = f.audio_track.as_ref();
        let track_id_raw = track_meta
            .and_then(|t| t.id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let display_name_raw = track_meta
            .and_then(|t| t.display_name.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let group_key = track_id_raw
            .map(str::to_ascii_lowercase)
            .or_else(|| display_name_raw.map(str::to_ascii_lowercase))
            .unwrap_or_else(|| "default".to_string());

        let is_non_drc = f.is_drc != Some(true);
        let br = f.average_bitrate.or(f.bitrate).unwrap_or(0);
        let is_opus = f
            .mime_type
            .as_deref()
            .map(|m| m.contains("opus"))
            .unwrap_or(false);
        let candidate_rank = (is_non_drc, br, is_opus);

        let should_replace = match grouped_audio.get(&group_key) {
            Some((cur_non_drc, cur_br, cur_opus, _)) => {
                candidate_rank > (*cur_non_drc, *cur_br, *cur_opus)
            }
            None => true,
        };
        if !should_replace {
            continue;
        }

        let lang = track_id_raw
            .and_then(|id| id.split('.').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let label = display_name_raw
            .map(str::to_string)
            .or_else(|| lang.as_ref().map(|l| l.to_ascii_uppercase()))
            .unwrap_or_else(|| "Default".to_string());
        let id_lower = track_id_raw
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let label_lower = label.to_ascii_lowercase();
        let is_auto_dubbed = track_meta.and_then(|t| t.is_auto_dubbed) == Some(true)
            || label_lower.contains("auto-dubbed")
            || label_lower.contains("auto dubbed");
        let is_descriptive = id_lower.ends_with(".2") || label_lower.contains("descriptive");
        let is_original = !is_auto_dubbed
            && !is_descriptive
            && (id_lower.ends_with(".4") || label_lower.contains("original"));
        let is_default = track_meta.and_then(|t| t.audio_is_default) == Some(true);

        grouped_audio.insert(
            group_key.clone(),
            (
                is_non_drc,
                br,
                is_opus,
                YtDlpAudioTrack {
                    id: format!("yt-audio:{group_key}"),
                    url: f.url.clone().expect("checked non-empty"),
                    lang,
                    label,
                    is_default,
                    is_original,
                    is_auto_dubbed,
                    codec: extract_audio_codec(f.mime_type.as_deref(), None),
                    bitrate_bps: (br > 0).then_some(br),
                },
            ),
        );
    }

    let mut tracks: Vec<YtDlpAudioTrack> = grouped_audio
        .into_values()
        .map(|(_, _, _, track)| track)
        .collect();
    sort_audio_tracks(&mut tracks);
    let best_audio_url = tracks.first().map(|t| t.url.clone());

    if let (Some(vf), Some(audio_url)) = (best_video, best_audio_url) {
        let exposed_tracks = if tracks.len() >= 2 {
            tracks
        } else {
            Vec::new()
        };
        return Ok((
            vf.url.clone().expect("checked non-empty"),
            Some(audio_url),
            exposed_tracks,
        ));
    }

    if let Some(muxed) = streaming
        .formats
        .iter()
        .filter(|f| {
            f.url
                .as_deref()
                .map(|u| !u.trim().is_empty())
                .unwrap_or(false)
                && f.mime_type
                    .as_deref()
                    .map(|m| m.starts_with("video/"))
                    .unwrap_or(true)
        })
        .max_by_key(|f| (f.height.unwrap_or(0), f.bitrate.unwrap_or(0)))
    {
        return Ok((
            muxed.url.clone().expect("checked non-empty"),
            None,
            Vec::new(),
        ));
    }

    if let Some(hls) = streaming
        .hls_manifest_url
        .as_deref()
        .filter(|u| !u.trim().is_empty())
    {
        return Ok((hls.to_string(), None, Vec::new()));
    }

    Err("no direct playable stream URL in InnerTube streamingData".to_string())
}

#[derive(Debug, Deserialize)]
struct RawYtDlpRoot {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    webpage_url: Option<String>,
    #[serde(default)]
    original_url: Option<String>,
    #[serde(default)]
    extractor: Option<String>,
    #[serde(default)]
    extractor_key: Option<String>,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    is_live: Option<bool>,
    #[serde(default)]
    live_status: Option<String>,
    #[serde(default)]
    http_headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    requested_formats: Option<Vec<RawYtDlpFormat>>,
    #[serde(default)]
    formats: Option<Vec<RawYtDlpFormat>>,
    #[serde(default)]
    chapters: Option<Vec<RawYtDlpChapter>>,
    #[serde(default)]
    subtitles: Option<BTreeMap<String, Vec<RawYtDlpSubtitle>>>,
    #[serde(default)]
    automatic_captions: Option<BTreeMap<String, Vec<RawYtDlpSubtitle>>>,
    #[serde(default)]
    entries: Option<Vec<RawYtDlpRoot>>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawYtDlpFragment {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    duration: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawYtDlpFormat {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    vcodec: Option<String>,
    #[serde(default)]
    acodec: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    rows: Option<u32>,
    #[serde(default)]
    columns: Option<u32>,
    #[serde(default)]
    fps: Option<f64>,
    #[serde(default)]
    fragments: Option<Vec<RawYtDlpFragment>>,
    #[serde(default)]
    tbr: Option<f64>,
    #[serde(default)]
    vbr: Option<f64>,
    #[serde(default)]
    abr: Option<f64>,
    #[serde(default)]
    http_headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    format_note: Option<String>,
    #[serde(default)]
    format_id: Option<String>,
    #[serde(default)]
    language_preference: Option<i32>,
}

#[derive(Debug, Deserialize)]
struct RawYtDlpChapter {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    start_time: Option<f64>,
    #[serde(default)]
    end_time: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct RawYtDlpSubtitle {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    ext: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

/// Parses `yt-dlp --dump-single-json --no-playlist` stdout into [`YtDlpMediaInfo`].
pub fn parse_ytdlp_json(raw_json: &str) -> Result<YtDlpMediaInfo, LocalRpcError> {
    let mut root: RawYtDlpRoot = serde_json::from_str(raw_json)
        .map_err(|err| LocalRpcError::YtDlpParseError(format!("invalid JSON: {err}")))?;

    // If `--dump-single-json` returned a single-entry wrapper without top-level stream URLs,
    // unwrap the first entry cleanly.
    if root.url.is_none()
        && root.requested_formats.is_none()
        && root.formats.is_none()
        && root
            .entries
            .as_ref()
            .map(|e| !e.is_empty())
            .unwrap_or(false)
    {
        if let Some(mut entries) = root.entries.take() {
            if !entries.is_empty() {
                root = entries.remove(0);
            }
        }
    }

    let mut http_headers = root.http_headers.unwrap_or_default();
    let (video_url, mut audio_url) = select_streams(
        root.requested_formats.as_deref(),
        root.url.as_deref(),
        root.formats.as_deref(),
        &mut http_headers,
    )?;

    let audio_tracks = extract_ytdlp_audio_tracks(root.formats.as_deref());
    if audio_tracks.len() >= 2 {
        if let Some(ref current) = audio_url {
            if audio_tracks[0].is_original
                && audio_tracks.iter().any(|t| t.url == *current)
                && audio_tracks[0].url != *current
            {
                audio_url = Some(audio_tracks[0].url.clone());
            }
        }
    }

    let duration_sec = root.duration.filter(|d| d.is_finite() && *d >= 0.0);
    let is_live = root.is_live.unwrap_or(false)
        || root
            .live_status
            .as_deref()
            .map(|s| s.eq_ignore_ascii_case("is_live"))
            .unwrap_or(false);

    let mut chapters = parse_chapters(root.chapters.unwrap_or_default());
    if !is_live && chapters.is_empty() {
        if let Some(ref desc) = root.description {
            chapters = parse_description_chapters(desc, duration_sec);
        }
    }
    let storyboard = if is_live {
        None
    } else {
        parse_ytdlp_storyboard(root.formats.as_deref(), duration_sec)
    };

    let subtitles = parse_subtitles(
        root.subtitles.unwrap_or_default(),
        root.automatic_captions.unwrap_or_default(),
    );

    let extractor_key = root.extractor_key.or(root.extractor);
    let youtube_id = resolve_youtube_id(
        extractor_key.as_deref(),
        root.id.as_deref(),
        root.webpage_url.as_deref(),
        root.original_url.as_deref(),
    );

    Ok(YtDlpMediaInfo {
        video_url,
        audio_url,
        audio_tracks,
        http_headers,
        chapters,
        subtitles,
        youtube_id,
        title: root.title,
        duration_sec,
        webpage_url: root.webpage_url.or(root.original_url),
        extractor_key,
        is_live,
        storyboard,
    })
}

#[derive(PartialEq, Eq, Hash)]
struct YtDlpAudioGroupKey {
    lang_key: String,
    is_original: bool,
    is_auto_dubbed: bool,
    is_descriptive: bool,
}

struct RankedAudioTrack {
    bitrate_bps: u64,
    is_opus: bool,
    track: YtDlpAudioTrack,
}

fn extract_ytdlp_audio_tracks(formats: Option<&[RawYtDlpFormat]>) -> Vec<YtDlpAudioTrack> {
    let Some(formats) = formats else {
        return Vec::new();
    };
    let mut grouped: HashMap<YtDlpAudioGroupKey, RankedAudioTrack> = HashMap::new();

    for f in formats
        .iter()
        .filter(|f| is_usable_format(f) && !format_has_video(f) && format_has_audio(f))
    {
        let lang = f
            .language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let note = f.format_note.as_deref().map(str::trim).unwrap_or("");
        let note_lower = note.to_ascii_lowercase();
        let has_track_meta = lang.is_some()
            || note_lower.contains("original")
            || note_lower.contains("dubbed")
            || note_lower.contains("descriptive");
        if !has_track_meta {
            continue;
        }

        let is_auto_dubbed = note_lower.contains("auto-dubbed")
            || note_lower.contains("auto dubbed")
            || note_lower.contains("dubbed");
        let is_descriptive = note_lower.contains("descriptive")
            || f.format_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|fid| fid.ends_with(".2"));
        let is_original = !is_auto_dubbed
            && !is_descriptive
            && (note_lower.contains("original") || f.language_preference.unwrap_or(0) > 0);
        let is_default = note_lower.contains("default") || is_original;

        let lang_key = lang
            .as_deref()
            .map(str::to_ascii_lowercase)
            .unwrap_or_else(|| "default".to_string());
        let key = YtDlpAudioGroupKey {
            lang_key: lang_key.clone(),
            is_original,
            is_auto_dubbed,
            is_descriptive,
        };

        let br_kbps = f.abr.or(f.tbr).filter(|b| b.is_finite() && *b > 0.0);
        let br_bps = br_kbps.map(|b| (b * 1000.0).round() as u64).unwrap_or(0);
        let codec = extract_audio_codec(None, f.acodec.as_deref());
        let is_opus = codec.as_deref() == Some("opus");

        let should_replace = match grouped.get(&key) {
            Some(cur) => (br_bps, is_opus) > (cur.bitrate_bps, cur.is_opus),
            None => true,
        };
        if !should_replace {
            continue;
        }

        let is_generic_quality_note = matches!(
            note_lower.as_str(),
            "" | "low" | "medium" | "high" | "tiny" | "ultralow"
        );
        let label = if !is_generic_quality_note {
            match lang.as_deref() {
                Some(l) if !note_lower.contains(&l.to_ascii_lowercase()) => format!("{l} ({note})"),
                _ => note.to_string(),
            }
        } else if let Some(ref l) = lang {
            l.to_ascii_uppercase()
        } else {
            "Default".to_string()
        };

        let id = format!(
            "ytdlp-audio:{lang_key}:{}{}{}",
            if is_original { "orig" } else { "std" },
            if is_auto_dubbed { ":dub" } else { "" },
            if is_descriptive { ":desc" } else { "" },
        );

        grouped.insert(
            key,
            RankedAudioTrack {
                bitrate_bps: br_bps,
                is_opus,
                track: YtDlpAudioTrack {
                    id,
                    url: f.url.clone().expect("usable format has url"),
                    lang,
                    label,
                    is_default,
                    is_original,
                    is_auto_dubbed,
                    codec,
                    bitrate_bps: (br_bps > 0).then_some(br_bps),
                },
            },
        );
    }

    let mut tracks: Vec<YtDlpAudioTrack> = grouped.into_values().map(|r| r.track).collect();
    sort_audio_tracks(&mut tracks);
    if tracks.len() >= 2 {
        tracks
    } else {
        Vec::new()
    }
}

fn format_has_video(fmt: &RawYtDlpFormat) -> bool {
    fmt.vcodec
        .as_deref()
        .map(|v| !v.eq_ignore_ascii_case("none"))
        .unwrap_or(true)
}

fn is_hls_protocol(protocol: Option<&str>) -> bool {
    let Some(proto) = protocol.map(str::trim) else {
        return false;
    };
    let lower = proto.to_ascii_lowercase();
    lower.starts_with("m3u8") || lower.starts_with("hls")
}

fn format_has_audio(fmt: &RawYtDlpFormat) -> bool {
    match fmt.acodec.as_deref().map(str::trim) {
        Some(a) if a.eq_ignore_ascii_case("none") => false,
        Some(a) if !a.is_empty() => true,
        _ => is_hls_protocol(fmt.protocol.as_deref()) && format_has_video(fmt),
    }
}

fn is_usable_format(fmt: &RawYtDlpFormat) -> bool {
    let Some(url) = fmt.url.as_deref() else {
        return false;
    };
    if url.trim().is_empty() {
        return false;
    }
    !matches!(fmt.protocol.as_deref(), Some("mhtml"))
}

fn merge_headers(dst: &mut BTreeMap<String, String>, src: Option<&BTreeMap<String, String>>) {
    if let Some(src) = src {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
}

fn select_streams(
    requested_formats: Option<&[RawYtDlpFormat]>,
    top_level_url: Option<&str>,
    formats: Option<&[RawYtDlpFormat]>,
    http_headers: &mut BTreeMap<String, String>,
) -> Result<(String, Option<String>), LocalRpcError> {
    if let Some(req) = requested_formats {
        let usable: Vec<&RawYtDlpFormat> = req.iter().filter(|f| is_usable_format(f)).collect();
        if !usable.is_empty() {
            let video_fmt = usable
                .iter()
                .copied()
                .find(|f| format_has_video(f))
                .or_else(|| usable.first().copied());

            if let Some(vf) = video_fmt {
                merge_headers(http_headers, vf.http_headers.as_ref());
                let video_url = vf.url.clone().expect("usable format has url");

                let audio_url = if !format_has_audio(vf) {
                    usable
                        .iter()
                        .copied()
                        .find(|f| format_has_audio(f) && !std::ptr::eq(*f, vf))
                        .and_then(|af| {
                            if let Some(ah) = &af.http_headers {
                                for (k, v) in ah {
                                    http_headers.entry(k.clone()).or_insert_with(|| v.clone());
                                }
                            }
                            af.url.clone()
                        })
                } else {
                    None
                };

                return Ok((video_url, audio_url));
            }
        }
    }

    if let Some(url) = top_level_url.filter(|u| !u.trim().is_empty()) {
        return Ok((url.to_string(), None));
    }

    if let Some(all_formats) = formats {
        let usable: Vec<&RawYtDlpFormat> =
            all_formats.iter().filter(|f| is_usable_format(f)).collect();
        let best_video = usable
            .iter()
            .copied()
            .filter(|f| format_has_video(f))
            .max_by(|a, b| {
                a.height
                    .unwrap_or(0)
                    .cmp(&b.height.unwrap_or(0))
                    .then_with(|| {
                        a.tbr
                            .or(a.vbr)
                            .unwrap_or(0.0)
                            .total_cmp(&b.tbr.or(b.vbr).unwrap_or(0.0))
                    })
            });

        if let Some(vf) = best_video {
            merge_headers(http_headers, vf.http_headers.as_ref());
            let video_url = vf.url.clone().expect("usable format has url");
            let audio_url = if !format_has_audio(vf) {
                usable
                    .iter()
                    .copied()
                    .filter(|f| format_has_audio(f) && !format_has_video(f))
                    .max_by(|a, b| {
                        a.abr
                            .or(a.tbr)
                            .unwrap_or(0.0)
                            .total_cmp(&b.abr.or(b.tbr).unwrap_or(0.0))
                    })
                    .or_else(|| usable.iter().copied().find(|f| format_has_audio(f)))
                    .and_then(|af| af.url.clone())
            } else {
                None
            };
            return Ok((video_url, audio_url));
        }

        // Audio-only stream fallback (e.g., podcasts/music).
        if let Some(af) = usable
            .iter()
            .copied()
            .filter(|f| format_has_audio(f))
            .max_by(|a, b| {
                a.abr
                    .or(a.tbr)
                    .unwrap_or(0.0)
                    .total_cmp(&b.abr.or(b.tbr).unwrap_or(0.0))
            })
        {
            merge_headers(http_headers, af.http_headers.as_ref());
            return Ok((af.url.clone().expect("usable format has url"), None));
        }
    }

    Err(LocalRpcError::YtDlpParseError(
        "yt-dlp JSON contained no playable stream URL".to_string(),
    ))
}

const MAX_CHAPTERS: usize = 200;
const MAX_CHAPTER_TITLE_CHARS: usize = 200;

fn truncate_chapter_title(raw: &str) -> String {
    raw.chars().take(MAX_CHAPTER_TITLE_CHARS).collect()
}

fn parse_chapters(raw_chapters: Vec<RawYtDlpChapter>) -> Vec<ChapterInfo> {
    raw_chapters
        .into_iter()
        .filter_map(|ch| {
            let start = ch.start_time?;
            if !start.is_finite() || start < 0.0 {
                return None;
            }
            let end_sec = ch.end_time.filter(|e| e.is_finite() && *e >= start);
            Some((ch.title, start, end_sec))
        })
        .take(MAX_CHAPTERS)
        .enumerate()
        .map(|(idx, (title, start_sec, end_sec))| ChapterInfo {
            index: idx as u32,
            title: title
                .filter(|t| !t.trim().is_empty())
                .map(|t| truncate_chapter_title(&t))
                .unwrap_or_else(|| format!("Chapter {}", idx + 1)),
            start_sec,
            end_sec,
        })
        .collect()
}

const MAX_STORYBOARD_SHEETS: usize = 500;
const MAX_STORYBOARD_LEVELS: usize = 16;
const MAX_STORYBOARD_FORMATS: usize = 16;
const MAX_STORYBOARD_TILE_WIDTH: u32 = 1920;
const MAX_STORYBOARD_TILE_HEIGHT: u32 = 1080;
const MAX_STORYBOARD_GRID_DIM: u32 = 100;
const MIN_STORYBOARD_INTERVAL_SEC: f64 = 0.1;

const YOUTUBE_STORYBOARD_HOSTS: &[&str] = &["ytimg.com", "ggpht.com", "googleusercontent.com"];

fn is_youtube_storyboard_host(host: &str) -> bool {
    let bare = host.trim().trim_end_matches('.').to_ascii_lowercase();
    YOUTUBE_STORYBOARD_HOSTS
        .iter()
        .any(|domain| bare == *domain || bare.ends_with(&format!(".{domain}")))
}

fn normalize_and_validate_storyboard_url(raw: &str, innertube_only: bool) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let normalized = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else {
        trimmed.to_string()
    };
    let parsed = Url::parse(&normalized).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str().filter(|h| !h.is_empty())?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if innertube_only {
        if scheme != "https" || !is_youtube_storyboard_host(host) {
            return None;
        }
    } else if (scheme != "http" && scheme != "https")
        || crate::watch_together::is_private_loopback_or_link_local_host(host)
    {
        return None;
    }
    Some(parsed.to_string())
}

fn encode_sigh_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'$') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn select_best_storyboard_tier(candidates: Vec<StoryboardSpec>) -> Option<StoryboardSpec> {
    candidates.into_iter().max_by_key(|spec| {
        let w = spec.tile_width;
        let tier = if (120..=240).contains(&w) {
            3u8
        } else if w <= 320 {
            2u8
        } else {
            1u8
        };
        // Prefer 120..=240 highest width; then <=320 highest width; then >320 smallest width.
        let secondary: u32 = if tier == 1 { u32::MAX - w } else { w };
        (tier, secondary, spec.frame_count)
    })
}

fn append_sigh_param(url: &str, sigh: &str) -> String {
    let trimmed_sigh = sigh.trim();
    if trimmed_sigh.is_empty() {
        return url.to_string();
    }
    let query_part = url.split_once('?').map(|(_, q)| q).unwrap_or("");
    if query_part
        .split('&')
        .any(|p| p.to_ascii_lowercase().starts_with("sigh="))
    {
        return url.to_string();
    }
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}sigh={}", encode_sigh_value(trimmed_sigh))
}

fn parse_innertube_storyboards(
    storyboards: Option<&InnerTubeStoryboards>,
    duration_sec: Option<f64>,
) -> Option<StoryboardSpec> {
    let spec_str = storyboards?
        .player_storyboard_spec_renderer
        .as_ref()?
        .spec
        .as_deref()?;
    parse_innertube_storyboard_spec(spec_str, duration_sec)
}

/// Parses YouTube's `playerStoryboardSpecRenderer.spec` pipe-delimited string into a
/// pre-expanded [`StoryboardSpec`], picking the optimal resolution tier (`120..=240px` preferred).
#[must_use]
pub fn parse_innertube_storyboard_spec(
    raw_spec: &str,
    duration_sec: Option<f64>,
) -> Option<StoryboardSpec> {
    let mut parts = raw_spec.split('|');
    let base_url = parts.next()?.trim();
    if base_url.is_empty() {
        return None;
    }

    let mut candidates = Vec::new();
    for (level_idx, level_raw) in parts.enumerate().take(MAX_STORYBOARD_LEVELS) {
        let fields: Vec<&str> = level_raw.split('#').collect();
        if fields.len() < 7 {
            continue;
        }
        let Ok(tile_width) = fields[0].trim().parse::<u32>() else {
            continue;
        };
        let Ok(tile_height) = fields[1].trim().parse::<u32>() else {
            continue;
        };
        let Ok(raw_count) = fields[2].trim().parse::<u32>() else {
            continue;
        };
        let Ok(cols) = fields[3].trim().parse::<u32>() else {
            continue;
        };
        let Ok(rows) = fields[4].trim().parse::<u32>() else {
            continue;
        };
        let Ok(interval_ms) = fields[5].trim().parse::<f64>() else {
            continue;
        };
        if tile_width == 0
            || tile_height == 0
            || tile_width > MAX_STORYBOARD_TILE_WIDTH
            || tile_height > MAX_STORYBOARD_TILE_HEIGHT
            || raw_count == 0
            || cols == 0
            || rows == 0
            || cols > MAX_STORYBOARD_GRID_DIM
            || rows > MAX_STORYBOARD_GRID_DIM
        {
            continue;
        }
        let interval_sec = if interval_ms.is_finite() && interval_ms > 0.0 {
            interval_ms / 1000.0
        } else if let Some(dur) = duration_sec.filter(|d| d.is_finite() && *d > 0.0) {
            dur / f64::from(raw_count)
        } else {
            continue;
        };
        if !interval_sec.is_finite() || interval_sec < MIN_STORYBOARD_INTERVAL_SEC {
            continue;
        }

        let name = {
            let trimmed = fields[6].trim();
            if trimmed.is_empty() {
                "default"
            } else {
                trimmed
            }
        };
        let sigh = fields.get(7).copied().unwrap_or("");
        let per_sheet = cols.saturating_mul(rows);
        if per_sheet == 0 {
            continue;
        }
        let raw_sheet_count = raw_count.div_ceil(per_sheet) as usize;
        let sheet_count = raw_sheet_count.min(MAX_STORYBOARD_SHEETS);
        if sheet_count == 0 {
            continue;
        }

        let mut sheet_urls = Vec::with_capacity(sheet_count);
        let mut all_valid = true;
        for sheet_idx in 0..sheet_count {
            let expanded = base_url
                .replace("$L", &level_idx.to_string())
                .replace("$N", name)
                .replace("$M", &sheet_idx.to_string());
            let with_sigh = append_sigh_param(&expanded, sigh);
            if let Some(valid_url) = normalize_and_validate_storyboard_url(&with_sigh, true) {
                sheet_urls.push(valid_url);
            } else {
                all_valid = false;
                break;
            }
        }
        if !all_valid || sheet_urls.is_empty() {
            continue;
        }

        let max_frames = (sheet_urls.len() as u32).saturating_mul(per_sheet);
        let frame_count = raw_count.min(max_frames);
        candidates.push(StoryboardSpec {
            tile_width,
            tile_height,
            cols,
            rows,
            interval_sec,
            frame_count,
            sheet_urls,
        });
    }

    select_best_storyboard_tier(candidates)
}

fn parse_ytdlp_storyboard(
    formats: Option<&[RawYtDlpFormat]>,
    duration_sec: Option<f64>,
) -> Option<StoryboardSpec> {
    let formats = formats?;
    let mut candidates = Vec::new();
    let mut mhtml_seen = 0usize;
    for fmt in formats {
        let is_mhtml = fmt
            .protocol
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case("mhtml"));
        if !is_mhtml {
            continue;
        }
        if mhtml_seen >= MAX_STORYBOARD_FORMATS {
            break;
        }
        mhtml_seen += 1;
        let (Some(tile_width), Some(tile_height), Some(cols), Some(rows)) = (
            fmt.width
                .filter(|&w| w > 0 && w <= MAX_STORYBOARD_TILE_WIDTH),
            fmt.height
                .filter(|&h| h > 0 && h <= MAX_STORYBOARD_TILE_HEIGHT),
            fmt.columns
                .filter(|&c| c > 0 && c <= MAX_STORYBOARD_GRID_DIM),
            fmt.rows.filter(|&r| r > 0 && r <= MAX_STORYBOARD_GRID_DIM),
        ) else {
            continue;
        };
        let Some(ref fragments) = fmt.fragments else {
            continue;
        };
        let mut sheet_urls = Vec::new();
        let mut total_frag_dur = 0.0f64;
        for frag in fragments.iter().take(MAX_STORYBOARD_SHEETS) {
            if let Some(ref raw_url) = frag.url {
                if let Some(valid) = normalize_and_validate_storyboard_url(raw_url, false) {
                    sheet_urls.push(valid);
                    if let Some(d) = frag.duration.filter(|d| d.is_finite() && *d > 0.0) {
                        total_frag_dur += d;
                    }
                }
            }
        }
        if sheet_urls.is_empty() {
            continue;
        }

        let per_sheet = cols.saturating_mul(rows);
        let max_frames = (sheet_urls.len() as u32).saturating_mul(per_sheet);
        if max_frames == 0 {
            continue;
        }

        let effective_duration = duration_sec
            .filter(|d| d.is_finite() && *d > 0.0)
            .or_else(|| (total_frag_dur > 0.0).then_some(total_frag_dur));
        let interval_sec = fmt
            .fps
            .filter(|fps| fps.is_finite() && *fps > 0.0)
            .map(|fps| 1.0 / fps)
            .or_else(|| effective_duration.map(|d| d / f64::from(max_frames)));
        let Some(interval_sec) =
            interval_sec.filter(|i| i.is_finite() && *i >= MIN_STORYBOARD_INTERVAL_SEC)
        else {
            continue;
        };

        let frame_count = effective_duration
            .map(|d| ((d / interval_sec).ceil().max(1.0) as u32).min(max_frames))
            .unwrap_or(max_frames);

        candidates.push(StoryboardSpec {
            tile_width,
            tile_height,
            cols,
            rows,
            interval_sec,
            frame_count,
            sheet_urls,
        });
    }

    select_best_storyboard_tier(candidates)
}

fn parse_leading_timestamp_and_title(line: &str) -> Option<(f64, String)> {
    let mut trimmed = line.trim();
    if let Some(after_dash) = trimmed.strip_prefix('-') {
        if !after_dash.starts_with(|c: char| c.is_whitespace()) {
            return None;
        }
        trimmed = after_dash;
    }
    let trimmed = trimmed
        .trim_start_matches(['•', '*', '|', '[', '('])
        .trim_start();
    if trimmed.is_empty() {
        return None;
    }

    // Read leading `[0-9:]+` token.
    let ts_end = trimmed
        .bytes()
        .take_while(|b| b.is_ascii_digit() || *b == b':')
        .count();
    if ts_end < 4 {
        return None;
    }
    let ts_str = &trimmed[..ts_end];
    let parts: Vec<&str> = ts_str.split(':').collect();
    let start_sec = match parts.as_slice() {
        [mm, ss] if (1..=3).contains(&mm.len()) && ss.len() == 2 => {
            let m: u64 = mm.parse().ok()?;
            let s: u64 = ss.parse().ok()?;
            if s >= 60 {
                return None;
            }
            (m * 60 + s) as f64
        }
        [hh, mm, ss] if (1..=3).contains(&hh.len()) && mm.len() == 2 && ss.len() == 2 => {
            let h: u64 = hh.parse().ok()?;
            let m: u64 = mm.parse().ok()?;
            let s: u64 = ss.parse().ok()?;
            if m >= 60 || s >= 60 {
                return None;
            }
            (h * 3600 + m * 60 + s) as f64
        }
        _ => return None,
    };

    let rest = &trimmed[ts_end..];
    // Require a delimiter (whitespace or punctuation) immediately after the timestamp so
    // tokens like "1:23abc" are not mistaken for chapters.
    let first_ch = rest.chars().next()?;
    if !matches!(
        first_ch,
        ' ' | '\t' | '-' | '–' | '—' | ':' | '|' | ']' | ')'
    ) {
        return None;
    }
    let title = rest
        .trim_start_matches(|c: char| {
            c.is_whitespace() || matches!(c, '-' | '–' | '—' | ':' | '|' | ']' | ')')
        })
        .trim()
        .to_string();
    if title.is_empty() {
        return None;
    }
    Some((start_sec, truncate_chapter_title(&title)))
}

/// Parses standard YouTube timestamp chapters from a video description.
/// Enforces YouTube's official chapter rules: >= 3 entries, first entry at `0:00`,
/// strictly increasing timestamps, within `duration_sec` when known, and capped at `MAX_CHAPTERS`.
#[must_use]
pub fn parse_description_chapters(
    description: &str,
    duration_sec: Option<f64>,
) -> Vec<ChapterInfo> {
    let mut raw: Vec<(f64, String)> = Vec::new();
    let max_dur = duration_sec.filter(|d| d.is_finite() && *d > 0.0);

    for line in description.lines() {
        if raw.len() >= MAX_CHAPTERS {
            break;
        }
        let Some((start_sec, title)) = parse_leading_timestamp_and_title(line) else {
            continue;
        };
        if let Some(dur) = max_dur {
            if start_sec >= dur {
                continue;
            }
        }
        if raw.is_empty() {
            if start_sec == 0.0 {
                raw.push((start_sec, title));
            }
            continue;
        }
        if start_sec > raw.last().expect("non-empty checked").0 {
            raw.push((start_sec, title));
        }
    }

    if raw.len() < 3 {
        return Vec::new();
    }

    raw.iter()
        .enumerate()
        .map(|(idx, (start_sec, title))| {
            let end_sec = if idx + 1 < raw.len() {
                Some(raw[idx + 1].0)
            } else {
                max_dur.filter(|&d| d > *start_sec)
            };
            ChapterInfo {
                index: idx as u32,
                title: title.clone(),
                start_sec: *start_sec,
                end_sec,
            }
        })
        .collect()
}

fn subtitle_rank(ext: Option<&str>) -> Option<usize> {
    let ext = ext?.to_ascii_lowercase();
    if SKIPPED_SUBTITLE_EXTS.contains(&ext.as_str()) {
        return None;
    }
    Some(
        SUBTITLE_EXT_PRIORITY
            .iter()
            .position(|p| *p == ext)
            .unwrap_or(SUBTITLE_EXT_PRIORITY.len()),
    )
}

fn pick_best_subtitle(entries: &[RawYtDlpSubtitle]) -> Option<&RawYtDlpSubtitle> {
    entries
        .iter()
        .filter(|s| {
            s.url
                .as_deref()
                .map(|u| !u.trim().is_empty())
                .unwrap_or(false)
        })
        .filter_map(|s| subtitle_rank(s.ext.as_deref()).map(|rank| (rank, s)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, s)| s)
}

fn parse_subtitles(
    manual: BTreeMap<String, Vec<RawYtDlpSubtitle>>,
    auto_captions: BTreeMap<String, Vec<RawYtDlpSubtitle>>,
) -> Vec<SubtitleInput> {
    let mut out = Vec::new();
    let mut seen_langs = HashSet::new();

    for (lang, entries) in manual {
        if let Some(best) = pick_best_subtitle(&entries) {
            let label = best
                .name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| lang.clone());
            seen_langs.insert(lang.to_ascii_lowercase());
            out.push(SubtitleInput {
                url: best.url.clone().expect("checked non-empty"),
                lang,
                label,
                is_default: None,
                source: Some(SubtitleSource::Ytdlp),
            });
        }
    }

    for (lang, entries) in auto_captions {
        if seen_langs.contains(&lang.to_ascii_lowercase()) {
            continue;
        }
        if let Some(best) = pick_best_subtitle(&entries) {
            let base_label = best
                .name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| lang.clone());
            out.push(SubtitleInput {
                url: best.url.clone().expect("checked non-empty"),
                lang,
                label: format_auto_caption_label(base_label),
                is_default: None,
                source: Some(SubtitleSource::Ytdlp),
            });
        }
    }

    out
}

fn is_valid_youtube_id(candidate: &str) -> bool {
    candidate.len() == 11
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Extracts an 11-character YouTube video ID from common YouTube URL shapes.
pub fn extract_youtube_id_from_url(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();

    if host == "youtu.be" {
        let seg = parsed.path_segments()?.next()?;
        return is_valid_youtube_id(seg).then(|| seg.to_string());
    }

    if is_youtube_host(&host) {
        if let Some((_, v)) = parsed.query_pairs().find(|(k, _)| k == "v") {
            let id = v.into_owned();
            if is_valid_youtube_id(&id) {
                return Some(id);
            }
        }
        let segments: Vec<&str> = parsed.path_segments()?.collect();
        if segments.len() >= 2
            && matches!(segments[0], "shorts" | "embed" | "live" | "v")
            && is_valid_youtube_id(segments[1])
        {
            return Some(segments[1].to_string());
        }
    }

    None
}

fn resolve_youtube_id(
    extractor_key: Option<&str>,
    id: Option<&str>,
    webpage_url: Option<&str>,
    original_url: Option<&str>,
) -> Option<String> {
    if let Some(key) = extractor_key {
        if key.to_ascii_lowercase().contains("youtube") {
            if let Some(id) = id.filter(|id| is_valid_youtube_id(id)) {
                return Some(id.to_string());
            }
        }
    }

    webpage_url
        .and_then(extract_youtube_id_from_url)
        .or_else(|| original_url.and_then(extract_youtube_id_from_url))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Json, Router};

    #[test]
    fn locates_managed_ytdlp_binary_in_app_data_bin() {
        let root =
            std::env::temp_dir().join(format!("floatplay_ytdlp_{}", Uuid::new_v4().simple()));
        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let bin_path = managed_ytdlp_path(&root);
        std::fs::write(&bin_path, b"stub-binary").unwrap();

        let located = find_ytdlp_binary(None, Some(&root));
        assert_eq!(located.as_deref(), Some(bin_path.as_path()));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_youtube_requested_formats_headers_chapters_subs_and_id() {
        let fixture = r#"{
            "id": "dQw4w9WgXcQ",
            "title": "Sample Video Title",
            "webpage_url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "extractor_key": "Youtube",
            "duration": 212.4,
            "is_live": false,
            "http_headers": {
                "User-Agent": "Mozilla/5.0",
                "Accept-Language": "en-US,en;q=0.9"
            },
            "requested_formats": [
                {
                    "format_id": "248",
                    "url": "https://rr1---sn.googlevideo.com/videoplayback?itag=248",
                    "vcodec": "vp9",
                    "acodec": "none",
                    "height": 1080,
                    "http_headers": {
                        "Referer": "https://www.youtube.com/"
                    }
                },
                {
                    "format_id": "251",
                    "url": "https://rr1---sn.googlevideo.com/videoplayback?itag=251",
                    "vcodec": "none",
                    "acodec": "opus"
                }
            ],
            "chapters": [
                { "title": "Intro", "start_time": 0.0, "end_time": 18.5 },
                { "title": "Main Segment", "start_time": 18.5, "end_time": 212.4 }
            ],
            "subtitles": {
                "en": [
                    { "ext": "json3", "url": "https://www.youtube.com/api/timedtext?fmt=json3", "name": "English" },
                    { "ext": "vtt", "url": "https://www.youtube.com/api/timedtext?fmt=vtt", "name": "English" }
                ]
            },
            "automatic_captions": {
                "en": [
                    { "ext": "vtt", "url": "https://www.youtube.com/api/timedtext?kind=asr", "name": "English (auto)" }
                ],
                "ja": [
                    { "ext": "srt", "url": "https://www.youtube.com/api/timedtext?lang=ja&fmt=srt", "name": "Japanese" }
                ]
            }
        }"#;

        let parsed = parse_ytdlp_json(fixture).unwrap();
        assert_eq!(
            parsed.video_url,
            "https://rr1---sn.googlevideo.com/videoplayback?itag=248"
        );
        assert_eq!(
            parsed.audio_url.as_deref(),
            Some("https://rr1---sn.googlevideo.com/videoplayback?itag=251")
        );
        assert_eq!(parsed.youtube_id.as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(parsed.title.as_deref(), Some("Sample Video Title"));
        assert_eq!(parsed.duration_sec, Some(212.4));
        assert_eq!(
            parsed.http_headers.get("User-Agent").map(String::as_str),
            Some("Mozilla/5.0")
        );
        assert_eq!(
            parsed.http_headers.get("Referer").map(String::as_str),
            Some("https://www.youtube.com/")
        );
        assert_eq!(parsed.chapters.len(), 2);
        assert_eq!(parsed.chapters[0].title, "Intro");
        assert_eq!(parsed.chapters[0].end_sec, Some(18.5));

        // Manual `en` picks `.vtt` over skipped `json3`, and auto `ja` is included while auto `en` is deduplicated.
        assert_eq!(parsed.subtitles.len(), 2);
        assert_eq!(parsed.subtitles[0].lang, "en");
        assert!(parsed.subtitles[0].url.ends_with("fmt=vtt"));
        assert_eq!(parsed.subtitles[0].source, Some(SubtitleSource::Ytdlp));
        assert_eq!(parsed.subtitles[1].lang, "ja");
        assert_eq!(parsed.subtitles[1].label, "Japanese (Auto)");
    }

    #[test]
    fn parses_top_level_single_url_and_formats_fallback() {
        let direct = r#"{
            "id": "998877",
            "title": "Direct Stream",
            "extractor_key": "Vimeo",
            "webpage_url": "https://vimeo.com/998877",
            "url": "https://cdn.vimeo.example/video.mp4",
            "http_headers": { "Referer": "https://vimeo.com/" }
        }"#;
        let parsed = parse_ytdlp_json(direct).unwrap();
        assert_eq!(parsed.video_url, "https://cdn.vimeo.example/video.mp4");
        assert_eq!(parsed.audio_url, None);
        assert_eq!(parsed.youtube_id, None);

        let formats_only = r#"{
            "id": "abc",
            "extractor_key": "Generic",
            "formats": [
                { "url": "https://cdn.example/story.mhtml", "protocol": "mhtml", "vcodec": "none", "acodec": "none" },
                { "url": "https://cdn.example/720p.mp4", "vcodec": "avc1", "acodec": "none", "height": 720, "tbr": 1500.0 },
                { "url": "https://cdn.example/1080p.mp4", "vcodec": "avc1", "acodec": "none", "height": 1080, "tbr": 3200.0 },
                { "url": "https://cdn.example/audio.m4a", "vcodec": "none", "acodec": "mp4a", "abr": 128.0 }
            ]
        }"#;
        let fallback = parse_ytdlp_json(formats_only).unwrap();
        assert_eq!(fallback.video_url, "https://cdn.example/1080p.mp4");
        assert_eq!(
            fallback.audio_url.as_deref(),
            Some("https://cdn.example/audio.m4a")
        );

        let payload = fallback.to_open_media_payload(None, Some(12.0), None);
        assert_eq!(payload.url, "https://cdn.example/1080p.mp4");
        assert_eq!(
            payload.audio_url.as_deref(),
            Some("https://cdn.example/audio.m4a")
        );
        assert_eq!(payload.start_time_sec, Some(12.0));
    }

    #[test]
    fn finds_ytdlp_binary_inside_extra_resource_dir() {
        let dir = std::env::temp_dir().join(format!("floatplay_ytdlp_res_{}", std::process::id()));
        let resources_dir = dir.join("resources");
        std::fs::create_dir_all(&resources_dir).expect("create temp resources dir");

        let binary_name = if cfg!(windows) {
            "yt-dlp.exe"
        } else {
            "yt-dlp"
        };
        let fake_bin = resources_dir.join(binary_name);
        std::fs::write(&fake_bin, b"dummy").expect("write dummy binary");

        let found = find_ytdlp_binary_with_dirs(None, None, std::slice::from_ref(&resources_dir));
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(found.as_deref(), Some(fake_bin.as_path()));
    }

    #[test]
    fn extracts_youtube_ids_from_various_url_shapes() {
        assert_eq!(
            extract_youtube_id_from_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42")
                .as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_youtube_id_from_url("https://youtu.be/dQw4w9WgXcQ?si=test").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_youtube_id_from_url("https://www.youtube.com/shorts/dQw4w9WgXcQ").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_youtube_id_from_url("https://vimeo.com/123456"),
            None
        );
    }

    #[tokio::test]
    async fn updates_ytdlp_from_github_release_api_into_app_data_bin() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let asset_name = preferred_release_asset_names()[0].to_string();
        let asset_url = format!("http://{addr}/download/{asset_name}");

        let app = Router::new()
            .route(
                "/repos/yt-dlp/yt-dlp/releases/latest",
                get({
                    let asset_name = asset_name.clone();
                    let asset_url = asset_url.clone();
                    move || async move {
                        Json(serde_json::json!({
                            "tag_name": "2026.11.30",
                            "assets": [
                                {
                                    "name": asset_name,
                                    "browser_download_url": asset_url
                                }
                            ]
                        }))
                    }
                }),
            )
            .route(
                &format!("/download/{asset_name}"),
                get(|| async { b"MZ-MOCK-YTDLP-BINARY".to_vec() }),
            );

        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let app_data =
            std::env::temp_dir().join(format!("floatplay_ytdlp_upd_{}", Uuid::new_v4().simple()));
        let manager = YtDlpManager::new(&app_data)
            .with_release_api_url(format!("http://{addr}/repos/yt-dlp/yt-dlp/releases/latest"));

        let info = manager.update_binary().await.unwrap();
        assert_eq!(info.tag_name, "2026.11.30");
        assert_eq!(info.asset_name, asset_name);
        assert_eq!(info.binary_path, managed_ytdlp_path(&app_data));
        assert_eq!(
            std::fs::read(&info.binary_path).unwrap(),
            b"MZ-MOCK-YTDLP-BINARY"
        );
        assert_eq!(manager.locate_binary(), Some(info.binary_path));

        server_task.abort();
        let _ = std::fs::remove_dir_all(&app_data);
    }

    #[test]
    fn classifies_direct_stream_urls_and_measures_latency() {
        let direct_cases = [
            "file:///C:/Movies/sample.mkv",
            "rtsp://cam.example.com/live",
            "rtmp://ingest.example.com/app/stream",
            "rtmps://ingest.example.com/app/stream",
            "srt://relay.example.com:9000",
            "udp://@239.0.0.1:1234",
            "mms://legacy.example.com/feed",
            "mmsh://legacy.example.com/feed",
            "http://127.0.0.1:11470/0123456789abcdef/0",
            "http://localhost:11470/abcdef/1?tr=udp://tracker",
            "https://cdn.example.com/master.m3u8?token=abc#t=10",
            "https://cdn.example.com/list.M3U",
            "https://cdn.example.com/manifest.mpd",
            "https://cdn.example.com/movie.mp4",
            "https://cdn.example.com/clip.m4v",
            "https://cdn.example.com/episode.mkv",
            "https://cdn.example.com/video.webm",
            "https://cdn.example.com/trailer.mov",
            "https://cdn.example.com/archive.avi",
            "https://cdn.example.com/segment.ts",
            "https://cdn.example.com/bluray.m2ts",
            "https://cdn.example.com/legacy.flv",
            "https://cdn.example.com/track.mp3",
            "https://cdn.example.com/lossless.flac",
            "https://cdn.example.com/audio.ogg",
            "https://cdn.example.com/voice.opus",
            "https://cdn.example.com/music.aac",
            "https://cdn.example.com/podcast.m4a",
            "https://cdn.example.com/sound.wav",
        ];
        for url in direct_cases {
            assert!(is_direct_stream_url(url), "expected direct stream: {url}");
        }

        let non_direct_cases = [
            "",
            "not a url",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtu.be/dQw4w9WgXcQ",
            "https://vimeo.com/123456789",
            "https://www.twitch.tv/somechannel",
            "http://127.0.0.1:11470/stats.json",
            "http://127.0.0.1:11470/stats",
            "http://localhost:11470/settings",
            "http://127.0.0.1:11470/subtitles.vtt?from=1",
            "http://127.0.0.1:11470/thumb/abc",
            "http://127.0.0.1:11470/info.json",
            "https://example.com/folder.mp4/",
        ];
        for url in non_direct_cases {
            assert!(
                !is_direct_stream_url(url),
                "expected non-direct page/metadata URL: {url}"
            );
        }

        let start = Instant::now();
        let mut hits = 0usize;
        for _ in 0..1000 {
            if is_direct_stream_url("https://cdn.example.com/live/master.m3u8?token=xyz") {
                hits += 1;
            }
        }
        let elapsed = start.elapsed();
        assert_eq!(hits, 1000);
        assert!(
            elapsed < Duration::from_millis(500),
            "1000x is_direct_stream_url took {elapsed:?}"
        );
        eprintln!(
            "[bench][local-rpc] is_direct_stream_url 1000x total={:.3}ms (avg={:.3}us/url)",
            elapsed.as_secs_f64() * 1000.0,
            elapsed.as_secs_f64() * 1_000.0,
        );
    }

    #[tokio::test]
    async fn ytdlp_ttl_cache_singleflight_and_binary_cache_work() {
        let dir =
            std::env::temp_dir().join(format!("floatplay_ytdlp_opt_{}", Uuid::new_v4().simple()));
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();

        let fixture_path = dir.join("fixture.json");
        let args_log_path = dir.join("invocations.log");
        std::fs::write(
            &fixture_path,
            r#"{
                "id": "dQw4w9WgXcQ",
                "title": "Cached Extraction Video",
                "extractor_key": "Youtube",
                "webpage_url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "is_live": false,
                "url": "https://rr1.googlevideo.com/cached.mp4",
                "chapters": [
                    { "title": "Intro", "start_time": 0.0, "end_time": 12.0 }
                ],
                "subtitles": {
                    "en": [{ "ext": "vtt", "url": "https://subs.example/en.vtt", "name": "English" }]
                }
            }"#,
        )
        .unwrap();

        #[cfg(windows)]
        let script_path = {
            let p = bin_dir.join("yt-dlp.cmd");
            let body = format!(
                "@echo off\r\necho %*>>\"{}\"\r\ntype \"{}\"\r\n",
                args_log_path.display(),
                fixture_path.display()
            );
            std::fs::write(&p, body).unwrap();
            p
        };
        #[cfg(not(windows))]
        let script_path = {
            use std::os::unix::fs::PermissionsExt;
            let p = bin_dir.join("yt-dlp");
            let body = format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\nsleep 0.03\ncat \"{}\"\n",
                args_log_path.display(),
                fixture_path.display()
            );
            std::fs::write(&p, body).unwrap();
            let mut perms = std::fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap();
            p
        };

        let manager = YtDlpManager::new(&dir).with_native_innertube(false);
        assert_eq!(
            manager.locate_binary().as_deref(),
            Some(script_path.as_path())
        );
        // Cached binary path remains valid on repeated calls.
        assert_eq!(
            manager.locate_binary().as_deref(),
            Some(script_path.as_path())
        );

        // 1. Cold extract spawns yt-dlp once with fast CLI flags and preserves chapters/subs.
        let t_cold = Instant::now();
        let cold = manager
            .extract("https://www.youtube.com/watch?v=dQw4w9WgXcQ", None)
            .await
            .unwrap();
        let cold_elapsed = t_cold.elapsed();
        assert_eq!(cold.video_url, "https://rr1.googlevideo.com/cached.mp4");
        assert_eq!(cold.chapters.len(), 1);
        assert_eq!(cold.subtitles.len(), 1);
        assert_eq!(manager.cache_len(), 1);

        let args_log = std::fs::read_to_string(&args_log_path).unwrap();
        let first_invocations = args_log.lines().count();
        assert_eq!(first_invocations, 1);
        assert!(args_log.contains("--ignore-config"));
        assert!(args_log.contains("--no-cache-dir"));
        assert!(args_log.contains("--skip-download"));
        assert!(args_log.contains("--socket-timeout 10"));

        // 2. Warm TTL cache hit completes in < 5ms (typically < 1ms) with 0 subprocess spawns.
        let t_warm = Instant::now();
        let warm = manager
            .extract("https://www.youtube.com/watch?v=dQw4w9WgXcQ", None)
            .await
            .unwrap();
        let warm_elapsed = t_warm.elapsed();
        assert_eq!(warm, cold);
        assert!(
            warm_elapsed < Duration::from_millis(5),
            "warm cache hit took {warm_elapsed:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&args_log_path)
                .unwrap()
                .lines()
                .count(),
            1
        );

        // 3. 4x concurrent identical extractions coalesce via singleflight to 1 subprocess.
        let sf_url = "https://www.youtube.com/watch?v=singleflight";
        let (r1, r2, r3, r4) = tokio::join!(
            manager.extract(sf_url, None),
            manager.extract(sf_url, None),
            manager.extract(sf_url, None),
            manager.extract(sf_url, None),
        );
        let r1 = r1.unwrap();
        assert_eq!(r1, r2.unwrap());
        assert_eq!(r1, r3.unwrap());
        assert_eq!(r1, r4.unwrap());
        assert_eq!(
            std::fs::read_to_string(&args_log_path)
                .unwrap()
                .lines()
                .count(),
            2
        );

        // 4. Live stream short TTL expires promptly.
        std::fs::write(
            &fixture_path,
            r#"{
                "id": "liveStream1",
                "title": "Live Feed",
                "is_live": true,
                "url": "https://cdn.example/live.m3u8"
            }"#,
        )
        .unwrap();
        let live_mgr = YtDlpManager::new(&dir).with_live_cache_ttl(Duration::from_millis(20));
        let _ = live_mgr
            .extract("https://www.youtube.com/watch?v=liveStream1", None)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(35)).await;
        let _ = live_mgr
            .extract("https://www.youtube.com/watch?v=liveStream1", None)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&args_log_path)
                .unwrap()
                .lines()
                .count(),
            4
        );

        // 5. Bounded cache eviction respects cache_max_entries.
        let bounded = YtDlpManager::new(&dir).with_cache_max_entries(2);
        bounded.put_cached(ExtractCacheKey::new("https://a", None), &cold);
        bounded.put_cached(ExtractCacheKey::new("https://b", None), &cold);
        bounded.put_cached(ExtractCacheKey::new("https://c", None), &cold);
        assert_eq!(bounded.cache_len(), 2);

        eprintln!(
            "[bench][local-rpc] ytdlp mock extract: cold={:.3}ms, warm_ttl_hit={:.3}ms",
            cold_elapsed.as_secs_f64() * 1000.0,
            warm_elapsed.as_secs_f64() * 1000.0,
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn native_innertube_extracts_dash_captions_and_normalizes_cache_key() {
        use axum::routing::post;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let app = Router::new().route(
            "/youtubei/v1/player",
            post(move |Json(req): Json<serde_json::Value>| {
                let hits = Arc::clone(&hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(req["videoId"], "dQw4w9WgXcQ");
                    Json(serde_json::json!({
                        "playabilityStatus": { "status": "OK" },
                        "videoDetails": {
                            "videoId": "dQw4w9WgXcQ",
                            "title": "InnerTube Fast Video",
                            "lengthSeconds": "212",
                            "isLive": false
                        },
                        "streamingData": {
                            "adaptiveFormats": [
                                {
                                    "url": "https://rr1.googlevideo.com/videoplayback?itag=248",
                                    "mimeType": "video/webm; codecs=\"vp9\"",
                                    "height": 1080,
                                    "bitrate": 2400000
                                },
                                {
                                    "url": "https://rr1.googlevideo.com/videoplayback?itag=251",
                                    "mimeType": "audio/webm; codecs=\"opus\"",
                                    "averageBitrate": 160000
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
                                    },
                                    {
                                        "baseUrl": "https://www.youtube.com/api/timedtext?v=dQw4w9WgXcQ&lang=en&kind=asr",
                                        "languageCode": "en",
                                        "kind": "asr",
                                        "name": { "runs": [{ "text": "English" }] }
                                    },
                                    {
                                        "baseUrl": "https://www.youtube.com/api/timedtext?v=dQw4w9WgXcQ&lang=es&kind=asr",
                                        "languageCode": "es",
                                        "kind": "asr",
                                        "name": { "simpleText": "Spanish" }
                                    }
                                ]
                            }
                        }
                    }))
                }
            }),
        );

        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let missing_bin =
            std::env::temp_dir().join(format!("floatplay_no_ytdlp_{}", Uuid::new_v4().simple()));
        let manager = YtDlpManager::system_only()
            .with_binary_path(&missing_bin)
            .with_innertube_api_url(format!("http://{addr}/youtubei/v1/player"));

        let t_cold = Instant::now();
        let info = manager
            .extract("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=12", None)
            .await
            .unwrap();
        let cold_elapsed = t_cold.elapsed();

        assert_eq!(
            info.video_url,
            "https://rr1.googlevideo.com/videoplayback?itag=248"
        );
        assert_eq!(
            info.audio_url.as_deref(),
            Some("https://rr1.googlevideo.com/videoplayback?itag=251")
        );
        assert_eq!(info.youtube_id.as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(info.title.as_deref(), Some("InnerTube Fast Video"));
        assert_eq!(info.duration_sec, Some(212.0));
        assert_eq!(
            info.http_headers.get("User-Agent").map(String::as_str),
            Some(VISIONOS_INNERTUBE_UA)
        );
        assert_eq!(info.subtitles.len(), 2);
        assert_eq!(info.subtitles[0].lang, "en");
        assert!(info.subtitles[0].url.contains("fmt=vtt"));
        assert_eq!(info.subtitles[1].lang, "es");
        assert_eq!(info.subtitles[1].label, "Spanish (Auto)");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Variant YouTube URL with different timestamp hits normalized cache key in <5ms.
        let t_warm = Instant::now();
        let cached = manager
            .extract("https://youtu.be/dQw4w9WgXcQ?t=99", None)
            .await
            .unwrap();
        let warm_elapsed = t_warm.elapsed();
        assert_eq!(cached, info);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(
            warm_elapsed < Duration::from_millis(5),
            "normalized cache hit took {warm_elapsed:?}"
        );

        eprintln!(
            "[bench][local-rpc] native innertube mock: cold={:.3}ms, normalized_cache_hit={:.3}ms",
            cold_elapsed.as_secs_f64() * 1000.0,
            warm_elapsed.as_secs_f64() * 1000.0,
        );

        server_task.abort();
    }

    #[tokio::test]
    async fn native_innertube_falls_back_to_ytdlp_on_unplayable_status() {
        use axum::routing::post;

        let dir = std::env::temp_dir().join(format!(
            "floatplay_innertube_fb_{}",
            Uuid::new_v4().simple()
        ));
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let fixture_path = dir.join("fixture.json");
        std::fs::write(
            &fixture_path,
            r#"{
                "id": "dQw4w9WgXcQ",
                "title": "Fallback Video",
                "extractor_key": "Youtube",
                "url": "https://rr2.googlevideo.com/fallback.mp4"
            }"#,
        )
        .unwrap();

        #[cfg(windows)]
        {
            let p = bin_dir.join("yt-dlp.cmd");
            std::fs::write(
                &p,
                format!("@echo off\r\ntype \"{}\"\r\n", fixture_path.display()),
            )
            .unwrap();
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let p = bin_dir.join("yt-dlp");
            std::fs::write(
                &p,
                format!("#!/bin/sh\ncat \"{}\"\n", fixture_path.display()),
            )
            .unwrap();
            let mut perms = std::fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap();
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/youtubei/v1/player",
            post(|| async {
                Json(serde_json::json!({
                    "playabilityStatus": {
                        "status": "LOGIN_REQUIRED",
                        "reason": "Sign in to confirm your age"
                    }
                }))
            }),
        );
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let manager = YtDlpManager::new(&dir)
            .with_innertube_api_url(format!("http://{addr}/youtubei/v1/player"));

        let info = manager
            .extract("https://www.youtube.com/watch?v=dQw4w9WgXcQ", None)
            .await
            .unwrap();
        assert_eq!(info.video_url, "https://rr2.googlevideo.com/fallback.mp4");
        assert_eq!(info.title.as_deref(), Some("Fallback Video"));

        server_task.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_twitch_muxed_hls_and_strips_start_time_when_live() {
        assert_eq!(YTDLP_LIVE_CACHE_TTL, Duration::from_secs(5));

        let twitch_fixture = r#"{
            "id": "41234567890",
            "title": "Live Ranked Grind!",
            "extractor_key": "TwitchStream",
            "webpage_url": "https://www.twitch.tv/shroud",
            "live_status": "is_live",
            "formats": [
                {
                    "format_id": "audio_only",
                    "url": "https://video-weaver.jfk01.hls.ttvnw.net/v1/playlist/audio_only.m3u8",
                    "protocol": "m3u8_native",
                    "vcodec": "none",
                    "acodec": "mp4a.40.2",
                    "abr": 160.0
                },
                {
                    "format_id": "720p60",
                    "url": "https://video-weaver.jfk01.hls.ttvnw.net/v1/playlist/720p60.m3u8",
                    "protocol": "m3u8_native",
                    "vcodec": "avc1.4D4020",
                    "height": 720,
                    "tbr": 3500.0
                },
                {
                    "format_id": "1080p60__source_",
                    "url": "https://video-weaver.jfk01.hls.ttvnw.net/v1/playlist/chunked.m3u8",
                    "protocol": "m3u8_native",
                    "vcodec": "avc1.64002A",
                    "height": 1080,
                    "tbr": 6200.0
                }
            ]
        }"#;

        let parsed = parse_ytdlp_json(twitch_fixture).unwrap();
        assert!(parsed.is_live);
        assert_eq!(
            parsed.video_url,
            "https://video-weaver.jfk01.hls.ttvnw.net/v1/playlist/chunked.m3u8"
        );
        assert_eq!(
            parsed.audio_url, None,
            "muxed Twitch HLS must NOT attach audio_only as external audio_url"
        );

        let payload = parsed.to_open_media_payload(
            None,
            Some(95.0),
            Some("https://www.twitch.tv".to_string()),
        );
        assert!(payload.is_live);
        assert_eq!(payload.start_time_sec, None);
        assert_eq!(payload.audio_url, None);

        // Also test live_status: "is_live" even when is_live is explicitly false or absent,
        // and verify explicit acodec: "none" on HLS video-only tracks STILL pairs audio.
        let explicit_video_only_hls = r#"{
            "id": "hls-split-1",
            "live_status": "was_live",
            "formats": [
                {
                    "format_id": "video-hls",
                    "url": "https://cdn.example/video.m3u8",
                    "protocol": "hls",
                    "vcodec": "avc1",
                    "acodec": "none",
                    "height": 1080
                },
                {
                    "format_id": "audio-hls",
                    "url": "https://cdn.example/audio.m3u8",
                    "protocol": "hls",
                    "vcodec": "none",
                    "acodec": "mp4a",
                    "abr": 128.0
                }
            ]
        }"#;
        let split = parse_ytdlp_json(explicit_video_only_hls).unwrap();
        assert!(!split.is_live);
        assert_eq!(split.video_url, "https://cdn.example/video.m3u8");
        assert_eq!(
            split.audio_url.as_deref(),
            Some("https://cdn.example/audio.m3u8")
        );
    }

    #[test]
    fn classifies_twitch_and_live_stream_page_urls() {
        assert!(is_twitch_url("https://www.twitch.tv/shroud"));
        assert!(is_twitch_url("https://twitch.tv/videos/123456"));
        assert!(is_twitch_url("https://m.twitch.tv/shroud"));
        assert!(!is_twitch_url("https://notatwitch.tv/shroud"));
        assert!(!is_twitch_url(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        ));

        assert!(is_live_stream_page_url("https://www.twitch.tv/shroud"));
        assert!(is_live_stream_page_url("https://twitch.tv/shroud/"));
        assert!(is_live_stream_page_url(
            "https://player.twitch.tv/?channel=shroud"
        ));
        assert!(!is_live_stream_page_url("https://www.twitch.tv/"));
        assert!(!is_live_stream_page_url(
            "https://www.twitch.tv/videos/123456"
        ));
        assert!(!is_live_stream_page_url(
            "https://www.twitch.tv/shroud/clip/AmazingClip"
        ));
        assert!(!is_live_stream_page_url(
            "https://clips.twitch.tv/AmazingClip"
        ));
        assert!(!is_live_stream_page_url(
            "https://www.twitch.tv/directory/game/Valorant"
        ));
        assert!(!is_live_stream_page_url(
            "https://www.twitch.tv/settings/profile"
        ));
        assert!(!is_live_stream_page_url("https://www.twitch.tv/u/shroud"));
        assert!(!is_live_stream_page_url(
            "https://www.twitch.tv/search?term=shroud"
        ));

        assert!(is_live_stream_page_url(
            "https://www.youtube.com/@LofiGirl/live"
        ));
        assert!(is_live_stream_page_url(
            "https://www.youtube.com/channel/UCSJ4gkVC6NrvII8umztf0Ow/live"
        ));
        assert!(is_live_stream_page_url(
            "https://www.youtube.com/c/SomeChannel/live"
        ));
        assert!(is_live_stream_page_url(
            "https://www.youtube.com/live/jfKfPfyJRdk?si=abc"
        ));
        assert!(!is_live_stream_page_url(
            "https://www.youtube.com/watch?v=jfKfPfyJRdk"
        ));
        assert!(!is_live_stream_page_url(
            "https://www.youtube.com/@LofiGirl/videos"
        ));

        assert_eq!(
            extract_youtube_id_from_url("https://www.youtube.com/live/jfKfPfyJRdk?si=abc")
                .as_deref(),
            Some("jfKfPfyJRdk")
        );
        assert_eq!(
            extract_youtube_id_from_url("https://www.youtube.com/@LofiGirl/live"),
            None
        );
    }

    #[tokio::test]
    async fn twitch_subprocess_passes_m3u8_format_selector() {
        let dir =
            std::env::temp_dir().join(format!("floatplay_twitch_fmt_{}", Uuid::new_v4().simple()));
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let fixture_path = dir.join("fixture.json");
        let args_log_path = dir.join("args.log");
        std::fs::write(
            &fixture_path,
            r#"{
                "id": "999",
                "title": "Twitch Live",
                "extractor_key": "TwitchStream",
                "live_status": "is_live",
                "url": "https://video-weaver.example/chunked.m3u8"
            }"#,
        )
        .unwrap();

        #[cfg(windows)]
        {
            let p = bin_dir.join("yt-dlp.cmd");
            std::fs::write(
                &p,
                format!(
                    "@echo off\r\necho %*>>\"{}\"\r\ntype \"{}\"\r\n",
                    args_log_path.display(),
                    fixture_path.display()
                ),
            )
            .unwrap();
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let p = bin_dir.join("yt-dlp");
            std::fs::write(
                &p,
                format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\ncat \"{}\"\n",
                    args_log_path.display(),
                    fixture_path.display()
                ),
            )
            .unwrap();
            let mut perms = std::fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap();
        }

        let manager = YtDlpManager::new(&dir);
        let info = manager
            .extract("https://www.twitch.tv/shroud", None)
            .await
            .unwrap();
        assert!(info.is_live);
        assert_eq!(info.video_url, "https://video-weaver.example/chunked.m3u8");

        let logged_args = std::fs::read_to_string(&args_log_path).unwrap();
        assert!(
            logged_args.contains("best[protocol^=m3u8]/best"),
            "expected Twitch m3u8 format selector in args: {logged_args}"
        );
        assert!(!logged_args.contains("bv*+ba/b"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn native_innertube_live_uses_ios_fallback_for_hls_and_rejects_dash_live() {
        use axum::routing::post;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. Direct VISIONOS live response with isLive=true selects hlsManifestUrl.
        let direct_parsed = parse_innertube_player_response(
            "jfKfPfyJRdk",
            serde_json::from_value(serde_json::json!({
                "playabilityStatus": { "status": "OK" },
                "videoDetails": {
                    "videoId": "jfKfPfyJRdk",
                    "title": "lofi hip hop radio",
                    "lengthSeconds": "0",
                    "isLive": true
                },
                "streamingData": {
                    "hlsManifestUrl": "https://manifest.googlevideo.com/api/manifest/hls_variant/live.m3u8",
                    "adaptiveFormats": [
                        {
                            "url": "https://rr1.googlevideo.com/dash_should_not_be_picked",
                            "mimeType": "video/mp4",
                            "height": 1080
                        }
                    ]
                }
            }))
            .unwrap(),
            VISIONOS_INNERTUBE_UA,
        )
        .unwrap();
        assert!(direct_parsed.is_live);
        assert_eq!(
            direct_parsed.video_url,
            "https://manifest.googlevideo.com/api/manifest/hls_variant/live.m3u8"
        );
        assert_eq!(direct_parsed.audio_url, None);

        // 2. isLiveContent=true + hlsManifestUrl + lengthSeconds="0" is treated as live,
        // while isLiveContent=true + lengthSeconds="3600" (archived VOD) is NOT live.
        let live_content_parsed = parse_innertube_player_response(
            "jfKfPfyJRdk",
            serde_json::from_value(serde_json::json!({
                "playabilityStatus": { "status": "OK" },
                "videoDetails": {
                    "videoId": "jfKfPfyJRdk",
                    "title": "Live Content Stream",
                    "lengthSeconds": "0",
                    "isLiveContent": true
                },
                "streamingData": {
                    "hlsManifestUrl": "https://manifest.googlevideo.com/live_content.m3u8"
                }
            }))
            .unwrap(),
            VISIONOS_INNERTUBE_UA,
        )
        .unwrap();
        assert!(live_content_parsed.is_live);

        let archived_vod = parse_innertube_player_response(
            "jfKfPfyJRdk",
            serde_json::from_value(serde_json::json!({
                "playabilityStatus": { "status": "OK" },
                "videoDetails": {
                    "videoId": "jfKfPfyJRdk",
                    "title": "Past Stream VOD",
                    "lengthSeconds": "3600",
                    "isLiveContent": true
                },
                "streamingData": {
                    "hlsManifestUrl": "https://manifest.googlevideo.com/vod.m3u8",
                    "adaptiveFormats": [
                        {
                            "url": "https://rr1.googlevideo.com/vod_v.mp4",
                            "mimeType": "video/mp4",
                            "height": 1080
                        },
                        {
                            "url": "https://rr1.googlevideo.com/vod_a.m4a",
                            "mimeType": "audio/mp4",
                            "averageBitrate": 128000
                        }
                    ]
                }
            }))
            .unwrap(),
            VISIONOS_INNERTUBE_UA,
        )
        .unwrap();
        assert!(!archived_vod.is_live);
        assert_eq!(
            archived_vod.video_url,
            "https://rr1.googlevideo.com/vod_v.mp4"
        );

        // 3. When VISIONOS returns isLive=true WITHOUT hlsManifestUrl (only DASH adaptiveFormats),
        // it must NOT fall back to DASH and instead must retry with IOS profile!
        let clients_seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let hits = Arc::new(AtomicUsize::new(0));
        let clients_seen_clone = Arc::clone(&clients_seen);
        let hits_clone = Arc::clone(&hits);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/youtubei/v1/player",
            post(move |Json(req): Json<serde_json::Value>| {
                let clients_seen = Arc::clone(&clients_seen_clone);
                let hits = Arc::clone(&hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let client_name = req["context"]["client"]["clientName"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    clients_seen.lock().unwrap().push(client_name.clone());

                    if client_name == "VISIONOS" {
                        Json(serde_json::json!({
                            "playabilityStatus": { "status": "OK" },
                            "videoDetails": {
                                "videoId": "jfKfPfyJRdk",
                                "title": "Live No HLS on VisionOS",
                                "lengthSeconds": "0",
                                "isLive": true
                            },
                            "streamingData": {
                                "adaptiveFormats": [
                                    {
                                        "url": "https://rr1.googlevideo.com/dash_only",
                                        "mimeType": "video/mp4",
                                        "height": 1080
                                    }
                                ]
                            }
                        }))
                    } else {
                        Json(serde_json::json!({
                            "playabilityStatus": { "status": "OK" },
                            "videoDetails": {
                                "videoId": "jfKfPfyJRdk",
                                "title": "Live HLS on IOS",
                                "lengthSeconds": "0",
                                "isLive": true
                            },
                            "streamingData": {
                                "hlsManifestUrl": "https://manifest.googlevideo.com/ios_live.m3u8"
                            }
                        }))
                    }
                }
            }),
        );
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let missing_bin =
            std::env::temp_dir().join(format!("floatplay_no_ytdlp_{}", Uuid::new_v4().simple()));
        let manager = YtDlpManager::system_only()
            .with_binary_path(&missing_bin)
            .with_innertube_api_url(format!("http://{addr}/youtubei/v1/player"));

        let live_info = manager
            .extract("https://www.youtube.com/live/jfKfPfyJRdk", None)
            .await
            .unwrap();
        assert!(live_info.is_live);
        assert_eq!(
            live_info.video_url,
            "https://manifest.googlevideo.com/ios_live.m3u8"
        );
        assert_eq!(live_info.audio_url, None);
        assert_eq!(
            live_info.http_headers.get("User-Agent").map(String::as_str),
            Some(IOS_INNERTUBE_UA)
        );
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(
            *clients_seen.lock().unwrap(),
            vec!["VISIONOS".to_string(), "IOS".to_string()]
        );

        server_task.abort();
    }

    #[test]
    fn ensure_vtt_caption_url_replaces_existing_fmt_params_with_vtt() {
        assert_eq!(
            ensure_vtt_caption_url("https://www.youtube.com/api/timedtext?v=abc&lang=en&fmt=srv3"),
            "https://www.youtube.com/api/timedtext?v=abc&lang=en&fmt=vtt"
        );
        assert_eq!(
            ensure_vtt_caption_url("https://www.youtube.com/api/timedtext?fmt=json3&v=abc"),
            "https://www.youtube.com/api/timedtext?v=abc&fmt=vtt"
        );
        assert_eq!(
            ensure_vtt_caption_url("https://www.youtube.com/api/timedtext?v=abc&FMT=srv1"),
            "https://www.youtube.com/api/timedtext?v=abc&fmt=vtt"
        );
        assert_eq!(
            ensure_vtt_caption_url("https://www.youtube.com/api/timedtext?v=abc&lang=pt-BR"),
            "https://www.youtube.com/api/timedtext?v=abc&lang=pt-BR&fmt=vtt"
        );
        assert_eq!(
            ensure_vtt_caption_url("/relative/timedtext?fmt=srv2&lang=es"),
            "/relative/timedtext?lang=es&fmt=vtt"
        );
    }

    #[tokio::test]
    async fn native_innertube_probes_android_captions_when_primary_omits_them() {
        use axum::routing::post;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let clients_seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let clients_seen_clone = Arc::clone(&clients_seen);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/youtubei/v1/player",
            post(move |Json(req): Json<serde_json::Value>| {
                let clients_seen = Arc::clone(&clients_seen_clone);
                async move {
                    let client_name = req["context"]["client"]["clientName"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    clients_seen.lock().unwrap().push(client_name.clone());

                    if client_name == "VISIONOS" {
                        Json(serde_json::json!({
                            "playabilityStatus": { "status": "OK" },
                            "videoDetails": {
                                "videoId": "dQw4w9WgXcQ",
                                "title": "Video Without VisionOS Captions",
                                "lengthSeconds": "212",
                                "isLive": false
                            },
                            "streamingData": {
                                "adaptiveFormats": [
                                    {
                                        "url": "https://rr1.googlevideo.com/v.mp4",
                                        "mimeType": "video/mp4",
                                        "height": 1080
                                    },
                                    {
                                        "url": "https://rr1.googlevideo.com/a.m4a",
                                        "mimeType": "audio/mp4",
                                        "averageBitrate": 128000
                                    }
                                ]
                            }
                        }))
                    } else {
                        assert_eq!(client_name, "ANDROID");
                        Json(serde_json::json!({
                            "playabilityStatus": { "status": "OK" },
                            "captions": {
                                "playerCaptionsTracklistRenderer": {
                                    "captionTracks": [
                                        {
                                            "baseUrl": "https://www.youtube.com/api/timedtext?v=dQw4w9WgXcQ&lang=en&fmt=srv3",
                                            "languageCode": "en",
                                            "name": { "simpleText": "English" }
                                        },
                                        {
                                            "baseUrl": "https://www.youtube.com/api/timedtext?v=dQw4w9WgXcQ&lang=pt&kind=asr&fmt=json3",
                                            "languageCode": "pt",
                                            "kind": "asr",
                                            "name": { "simpleText": "Portuguese" }
                                        }
                                    ]
                                }
                            }
                        }))
                    }
                }
            }),
        );
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let missing_bin =
            std::env::temp_dir().join(format!("floatplay_no_ytdlp_{}", Uuid::new_v4().simple()));
        let manager = YtDlpManager::system_only()
            .with_binary_path(&missing_bin)
            .with_innertube_api_url(format!("http://{addr}/youtubei/v1/player"));

        let info = manager
            .extract("https://www.youtube.com/watch?v=dQw4w9WgXcQ", None)
            .await
            .unwrap();
        assert_eq!(info.video_url, "https://rr1.googlevideo.com/v.mp4");
        assert_eq!(info.subtitles.len(), 2);
        assert_eq!(info.subtitles[0].lang, "en");
        assert_eq!(info.subtitles[0].is_default, None);
        assert!(info.subtitles[0].url.ends_with("fmt=vtt"));
        assert!(!info.subtitles[0].url.contains("srv3"));
        assert_eq!(info.subtitles[1].lang, "pt");
        assert_eq!(info.subtitles[1].label, "Portuguese (Auto)");
        assert_eq!(info.subtitles[1].is_default, None);
        assert!(info.subtitles[1].url.ends_with("fmt=vtt"));
        assert!(!info.subtitles[1].url.contains("json3"));
        assert_eq!(
            *clients_seen.lock().unwrap(),
            vec!["VISIONOS".to_string(), "ANDROID".to_string()]
        );

        server_task.abort();

        // When ANDROID caption probe errors out, video playback still succeeds cleanly.
        let fail_hits = Arc::new(AtomicUsize::new(0));
        let fail_hits_clone = Arc::clone(&fail_hits);
        let fail_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fail_addr = fail_listener.local_addr().unwrap();
        let fail_app = Router::new().route(
            "/youtubei/v1/player",
            post(move |Json(req): Json<serde_json::Value>| {
                let fail_hits = Arc::clone(&fail_hits_clone);
                async move {
                    fail_hits.fetch_add(1, Ordering::SeqCst);
                    let client_name = req["context"]["client"]["clientName"]
                        .as_str()
                        .unwrap_or_default();
                    if client_name == "VISIONOS" {
                        (
                            axum::http::StatusCode::OK,
                            Json(serde_json::json!({
                                "playabilityStatus": { "status": "OK" },
                                "videoDetails": {
                                    "videoId": "dQw4w9WgXcQ",
                                    "title": "No Captions Fallback",
                                    "lengthSeconds": "60",
                                    "isLive": false
                                },
                                "streamingData": {
                                    "adaptiveFormats": [
                                        {
                                            "url": "https://rr1.googlevideo.com/v2.mp4",
                                            "mimeType": "video/mp4",
                                            "height": 720
                                        },
                                        {
                                            "url": "https://rr1.googlevideo.com/a2.m4a",
                                            "mimeType": "audio/mp4",
                                            "averageBitrate": 128000
                                        }
                                    ]
                                }
                            })),
                        )
                    } else {
                        (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({ "error": "probe failed" })),
                        )
                    }
                }
            }),
        );
        let fail_server = tokio::spawn(async move {
            let _ = axum::serve(fail_listener, fail_app).await;
        });

        let fail_mgr = YtDlpManager::system_only()
            .with_binary_path(&missing_bin)
            .with_innertube_api_url(format!("http://{fail_addr}/youtubei/v1/player"));
        let info_no_subs = fail_mgr
            .extract("https://www.youtube.com/watch?v=dQw4w9WgXcQ", None)
            .await
            .unwrap();
        assert_eq!(info_no_subs.video_url, "https://rr1.googlevideo.com/v2.mp4");
        assert!(info_no_subs.subtitles.is_empty());
        assert_eq!(fail_hits.load(Ordering::SeqCst), 2);

        fail_server.abort();
    }

    #[test]
    fn innertube_and_ytdlp_multi_language_audio_tracks_prefer_original_and_deduplicate() {
        // 1. Multi-language InnerTube: higher-bitrate auto-dubbed Portuguese + English original (opus & aac)
        let raw_multi: InnerTubePlayerResponse = serde_json::from_value(serde_json::json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": {
                "videoId": "dQw4w9WgXcQ",
                "title": "Multi Audio Video",
                "lengthSeconds": "212",
                "isLive": false
            },
            "streamingData": {
                "adaptiveFormats": [
                    {
                        "url": "https://rr1.googlevideo.com/v1080.mp4",
                        "mimeType": "video/mp4",
                        "height": 1080
                    },
                    {
                        "url": "https://rr1.googlevideo.com/a-pt-dub.webm",
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "averageBitrate": 160000,
                        "audioTrack": {
                            "displayName": "Portuguese (Brazil)",
                            "id": "pt-BR.3",
                            "audioIsDefault": true,
                            "isAutoDubbed": true
                        }
                    },
                    {
                        "url": "https://rr1.googlevideo.com/a-en-aac.m4a",
                        "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                        "averageBitrate": 96000,
                        "audioTrack": {
                            "displayName": "English original",
                            "id": "en.4",
                            "audioIsDefault": false
                        }
                    },
                    {
                        "url": "https://rr1.googlevideo.com/a-en-opus.webm",
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "averageBitrate": 128000,
                        "audioTrack": {
                            "displayName": "English original",
                            "id": "en.4",
                            "audioIsDefault": false
                        }
                    },
                    {
                        "url": "https://rr1.googlevideo.com/a-en-drc.webm",
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "averageBitrate": 135000,
                        "isDrc": true,
                        "audioTrack": {
                            "displayName": "English original",
                            "id": "en.4",
                            "audioIsDefault": false
                        }
                    }
                ]
            }
        }))
        .unwrap();

        let multi =
            parse_innertube_player_response("dQw4w9WgXcQ", raw_multi, VISIONOS_INNERTUBE_UA)
                .unwrap();
        // Original non-DRC opus stream must win default audio_url over higher-bitrate auto-dubbed track.
        assert_eq!(
            multi.audio_url.as_deref(),
            Some("https://rr1.googlevideo.com/a-en-opus.webm")
        );
        assert_eq!(multi.audio_tracks.len(), 2);
        assert_eq!(multi.audio_tracks[0].lang.as_deref(), Some("en"));
        assert_eq!(multi.audio_tracks[0].label, "English original");
        assert!(multi.audio_tracks[0].is_original);
        assert!(!multi.audio_tracks[0].is_auto_dubbed);
        assert_eq!(multi.audio_tracks[0].codec.as_deref(), Some("opus"));
        assert_eq!(multi.audio_tracks[0].bitrate_bps, Some(128000));
        assert_eq!(multi.audio_tracks[1].lang.as_deref(), Some("pt-BR"));
        assert!(multi.audio_tracks[1].is_auto_dubbed);
        assert!(!multi.audio_tracks[1].is_original);
        assert!(multi.audio_tracks[1].is_default);

        // 2. Single-language InnerTube keeps audio_tracks empty and picks best bitrate/opus.
        let raw_single: InnerTubePlayerResponse = serde_json::from_value(serde_json::json!({
            "playabilityStatus": { "status": "OK" },
            "streamingData": {
                "adaptiveFormats": [
                    {
                        "url": "https://rr1.googlevideo.com/v.mp4",
                        "mimeType": "video/mp4",
                        "height": 720
                    },
                    {
                        "url": "https://rr1.googlevideo.com/a.m4a",
                        "mimeType": "audio/mp4",
                        "bitrate": 128000
                    },
                    {
                        "url": "https://rr1.googlevideo.com/a.webm",
                        "mimeType": "audio/webm; codecs=\"opus\"",
                        "bitrate": 128000
                    }
                ]
            }
        }))
        .unwrap();
        let single =
            parse_innertube_player_response("dQw4w9WgXcQ", raw_single, VISIONOS_INNERTUBE_UA)
                .unwrap();
        assert_eq!(
            single.audio_url.as_deref(),
            Some("https://rr1.googlevideo.com/a.webm")
        );
        assert!(single.audio_tracks.is_empty());

        // 3. yt-dlp subprocess JSON with multi-language formats upgrades audio_url to original.
        let ytdlp_json = serde_json::json!({
            "id": "dQw4w9WgXcQ",
            "title": "Subprocess Multi Audio",
            "webpage_url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "extractor_key": "Youtube",
            "requested_formats": [
                { "url": "https://rr2.googlevideo.com/v.mp4", "vcodec": "avc1", "acodec": "none" },
                { "url": "https://rr2.googlevideo.com/a-dub.m4a", "vcodec": "none", "acodec": "mp4a.40.2", "language": "pt", "format_note": "Portuguese (auto-dubbed)" }
            ],
            "formats": [
                { "url": "https://rr2.googlevideo.com/v.mp4", "vcodec": "avc1", "acodec": "none" },
                {
                    "url": "https://rr2.googlevideo.com/a-dub.m4a",
                    "vcodec": "none",
                    "acodec": "mp4a.40.2",
                    "abr": 160.0,
                    "language": "pt",
                    "format_note": "Portuguese (auto-dubbed)",
                    "language_preference": 10
                },
                {
                    "url": "https://rr2.googlevideo.com/a-orig.webm",
                    "vcodec": "none",
                    "acodec": "opus",
                    "abr": 128.0,
                    "language": "en",
                    "format_note": "English original",
                    "language_preference": 0
                }
            ]
        })
        .to_string();
        let parsed = parse_ytdlp_json(&ytdlp_json).unwrap();
        assert_eq!(
            parsed.audio_url.as_deref(),
            Some("https://rr2.googlevideo.com/a-orig.webm")
        );
        assert_eq!(parsed.audio_tracks.len(), 2);
        assert_eq!(parsed.audio_tracks[0].lang.as_deref(), Some("en"));
        assert!(parsed.audio_tracks[0].is_original);
        assert_eq!(parsed.audio_tracks[0].codec.as_deref(), Some("opus"));
        assert_eq!(parsed.audio_tracks[1].lang.as_deref(), Some("pt"));
        assert!(parsed.audio_tracks[1].is_auto_dubbed);
        assert_eq!(parsed.audio_tracks[1].codec.as_deref(), Some("aac"));
    }

    #[test]
    fn parses_innertube_storyboard_specs_and_prefers_120_to_240px_tier() {
        let raw_spec = "https://i.ytimg.com/sb/dQw4w9WgXcQ/storyboard3_L$L/$N.jpg?sqp=abc|48#27#100#10#10#0#default#rs$S0|80#45#30#10#10#5000#M$M#rs$S1|160#90#30#5#5#5000#M$M#rs$S2|320#180#30#3#3#5000#M$M#rs$S3";
        let spec = parse_innertube_storyboard_spec(raw_spec, Some(150.0)).expect("storyboard");
        assert_eq!(spec.tile_width, 160);
        assert_eq!(spec.tile_height, 90);
        assert_eq!(spec.cols, 5);
        assert_eq!(spec.rows, 5);
        assert!((spec.interval_sec - 5.0).abs() < 1e-6);
        assert_eq!(spec.frame_count, 30);
        assert_eq!(spec.sheet_urls.len(), 2);
        assert_eq!(
            spec.sheet_urls[0],
            "https://i.ytimg.com/sb/dQw4w9WgXcQ/storyboard3_L2/M0.jpg?sqp=abc&sigh=rs$S2"
        );
        assert_eq!(
            spec.sheet_urls[1],
            "https://i.ytimg.com/sb/dQw4w9WgXcQ/storyboard3_L2/M1.jpg?sqp=abc&sigh=rs$S2"
        );

        // interval_ms == 0 falls back to duration_sec / count, and protocol-relative URLs normalize to https.
        let zero_interval = "//i.ytimg.com/sb/abc/storyboard3_L$L/$N.jpg|120#68#10#5#2#0#M$M#rs$Z";
        let derived =
            parse_innertube_storyboard_spec(zero_interval, Some(100.0)).expect("derived interval");
        assert!((derived.interval_sec - 10.0).abs() < 1e-6);
        assert_eq!(
            derived.sheet_urls[0],
            "https://i.ytimg.com/sb/abc/storyboard3_L0/M0.jpg?sigh=rs$Z"
        );

        // Non-http(s) base URL is rejected.
        assert!(parse_innertube_storyboard_spec(
            "file:///etc/passwd|160#90#5#5#1#5000#M$M#sig",
            Some(25.0)
        )
        .is_none());
        // InnerTube storyboards require https + YouTube image hosts (no SSRF/plain HTTP).
        assert!(parse_innertube_storyboard_spec(
            "http://i.ytimg.com/sb/abc/storyboard3_L$L/$N.jpg|160#90#5#5#1#5000#M$M#rs$A",
            Some(25.0)
        )
        .is_none());
        assert!(parse_innertube_storyboard_spec(
            "https://evil.example/sb/abc/storyboard3_L$L/$N.jpg|160#90#5#5#1#5000#M$M#rs$A",
            Some(25.0)
        )
        .is_none());
        assert!(parse_innertube_storyboard_spec(
            "https://127.0.0.1:21470/v1/state|160#90#5#5#1#5000#M$M#rs$A",
            Some(25.0)
        )
        .is_none());
        // sigh value injection characters are percent-encoded while `$` is preserved.
        let encoded_sigh = parse_innertube_storyboard_spec(
            "https://i.ytimg.com/sb/abc/storyboard3_L$L/$N.jpg|160#90#1#1#1#5000#M$M#rs$A&x=1?z=2",
            Some(5.0),
        )
        .expect("encoded sigh");
        assert!(encoded_sigh.sheet_urls[0].ends_with("sigh=rs$A%26x%3D1%3Fz%3D2"));
        // Oversized tile dimensions and sub-0.1s intervals are skipped.
        assert!(parse_innertube_storyboard_spec(
            "https://i.ytimg.com/sb/abc/storyboard3_L$L/$N.jpg|9999#9999#5#5#1#5000#M$M#rs$A",
            Some(25.0)
        )
        .is_none());
        assert!(parse_innertube_storyboard_spec(
            "https://i.ytimg.com/sb/abc/storyboard3_L$L/$N.jpg|160#90#5#5#1#10#M$M#rs$A",
            Some(25.0)
        )
        .is_none());
        // mhtml storyboard rejects loopback/private/link-local hosts.
        assert!(parse_ytdlp_storyboard(
            Some(&[RawYtDlpFormat {
                url: None,
                protocol: Some("mhtml".to_string()),
                vcodec: None,
                acodec: None,
                width: Some(160),
                height: Some(90),
                rows: Some(5),
                columns: Some(5),
                fps: Some(0.2),
                fragments: Some(vec![
                    RawYtDlpFragment {
                        url: Some("http://127.0.0.1:21470/v1/state".to_string()),
                        duration: Some(10.0),
                    },
                    RawYtDlpFragment {
                        url: Some("http://169.254.169.254/latest/meta-data/".to_string()),
                        duration: Some(10.0),
                    },
                    RawYtDlpFragment {
                        url: Some("http://192.168.1.5/sb.jpg".to_string()),
                        duration: Some(10.0),
                    },
                ]),
                tbr: None,
                vbr: None,
                abr: None,
                http_headers: None,
                language: None,
                format_note: None,
                format_id: None,
                language_preference: None,
            }]),
            Some(30.0)
        )
        .is_none());
    }

    #[test]
    fn caps_chapter_count_truncates_titles_and_ignores_negative_dash() {
        let mut desc = String::new();
        for i in 0..(MAX_CHAPTERS + 50) {
            let mm = i / 60;
            let ss = i % 60;
            desc.push_str(&format!("{mm}:{ss:02} {}\n", "T".repeat(250)));
        }
        let chapters = parse_description_chapters(&desc, None);
        assert_eq!(chapters.len(), MAX_CHAPTERS);
        assert!(chapters
            .iter()
            .all(|c| c.title.chars().count() == MAX_CHAPTER_TITLE_CHARS));

        // `-0:05` without space after `-` must not be parsed as positive 0:05.
        let neg_desc = "0:00 Start\n-0:05 Negative\n1:00 Mid\n2:00 End";
        let neg_chapters = parse_description_chapters(neg_desc, Some(200.0));
        assert_eq!(neg_chapters.len(), 3);
        assert!(neg_chapters.iter().all(|c| c.title != "Negative"));

        // parse_chapters drops invalid entries, re-indexes sequentially, truncates titles, and caps count.
        let mut raw = vec![RawYtDlpChapter {
            title: Some("Bad".to_string()),
            start_time: Some(-1.0),
            end_time: None,
        }];
        for i in 0..(MAX_CHAPTERS + 20) {
            raw.push(RawYtDlpChapter {
                title: Some("X".repeat(300)),
                start_time: Some(i as f64),
                end_time: Some((i + 1) as f64),
            });
        }
        let parsed = parse_chapters(raw);
        assert_eq!(parsed.len(), MAX_CHAPTERS);
        assert_eq!(parsed[0].index, 0);
        assert_eq!(parsed[1].index, 1);
        assert_eq!(parsed[0].title.chars().count(), MAX_CHAPTER_TITLE_CHARS);
    }

    #[test]
    fn parses_ytdlp_mhtml_storyboards_and_description_chapters_fallback() {
        let json = serde_json::json!({
            "id": "dQw4w9WgXcQ",
            "title": "Demo Video",
            "extractor_key": "Youtube",
            "duration": 300.0,
            "description": "Watch this!\n0:00 - Intro\n01:00 Deep Dive\n[03:30] Wrap Up\n99:00 Out of bounds",
            "formats": [
                {
                    "format_id": "sb1",
                    "protocol": "mhtml",
                    "vcodec": "none",
                    "acodec": "none",
                    "width": 160,
                    "height": 90,
                    "rows": 5,
                    "columns": 5,
                    "fps": 0.2,
                    "fragments": [
                        { "url": "https://i.ytimg.com/sb/x/M0.jpg", "duration": 125.0 },
                        { "url": "https://i.ytimg.com/sb/x/M1.jpg", "duration": 175.0 }
                    ]
                },
                {
                    "format_id": "sb0",
                    "protocol": "mhtml",
                    "vcodec": "none",
                    "acodec": "none",
                    "width": 48,
                    "height": 27,
                    "rows": 10,
                    "columns": 10,
                    "fps": 0.2,
                    "fragments": [
                        { "url": "https://i.ytimg.com/sb/x/small.jpg", "duration": 300.0 }
                    ]
                },
                {
                    "format_id": "22",
                    "url": "https://rr1.googlevideo.com/v.mp4",
                    "vcodec": "avc1",
                    "acodec": "mp4a",
                    "height": 720
                }
            ]
        })
        .to_string();

        let parsed = parse_ytdlp_json(&json).unwrap();
        let sb = parsed.storyboard.expect("mhtml storyboard");
        assert_eq!(sb.tile_width, 160);
        assert_eq!(sb.tile_height, 90);
        assert_eq!(sb.cols, 5);
        assert_eq!(sb.rows, 5);
        assert!((sb.interval_sec - 5.0).abs() < 1e-6);
        assert_eq!(sb.sheet_urls.len(), 2);
        assert_eq!(sb.frame_count, 50);

        assert_eq!(parsed.chapters.len(), 3);
        assert_eq!(parsed.chapters[0].title, "Intro");
        assert_eq!(parsed.chapters[0].start_sec, 0.0);
        assert_eq!(parsed.chapters[0].end_sec, Some(60.0));
        assert_eq!(parsed.chapters[1].title, "Deep Dive");
        assert_eq!(parsed.chapters[1].start_sec, 60.0);
        assert_eq!(parsed.chapters[1].end_sec, Some(210.0));
        assert_eq!(parsed.chapters[2].title, "Wrap Up");
        assert_eq!(parsed.chapters[2].start_sec, 210.0);
        assert_eq!(parsed.chapters[2].end_sec, Some(300.0));
    }

    #[test]
    fn enforces_youtube_description_chapter_rules() {
        // Fewer than 3 chapters -> ignored.
        assert!(parse_description_chapters("0:00 Intro\n1:00 End", Some(120.0)).is_empty());
        // Does not start at 0:00 -> ignored.
        assert!(
            parse_description_chapters("0:15 One\n1:00 Two\n2:00 Three", Some(180.0)).is_empty()
        );
        // Handles HH:MM:SS, bullets, and ignores non-increasing lines & trailing noise.
        let long_desc = "- 00:00 Opening\n• 0:10:00 Part 2\n0:05:00 Ignored out-of-order\n1:02:30 Finale\n1:23abc not a chapter";
        let chapters = parse_description_chapters(long_desc, Some(4000.0));
        assert_eq!(chapters.len(), 3);
        assert_eq!(chapters[0].start_sec, 0.0);
        assert_eq!(chapters[1].start_sec, 600.0);
        assert_eq!(chapters[2].start_sec, 3750.0);
        assert_eq!(chapters[2].end_sec, Some(4000.0));
    }

    #[tokio::test]
    async fn native_innertube_harvests_storyboard_from_android_fallback() {
        use axum::routing::post;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/youtubei/v1/player",
            post(|Json(req): Json<serde_json::Value>| async move {
                let client_name = req["context"]["client"]["clientName"]
                    .as_str()
                    .unwrap_or_default();
                if client_name == "VISIONOS" {
                    Json(serde_json::json!({
                        "playabilityStatus": { "status": "OK" },
                        "videoDetails": {
                            "videoId": "dQw4w9WgXcQ",
                            "title": "Chapters + Fallback Storyboard",
                            "lengthSeconds": "200",
                            "shortDescription": "0:00 Start\n0:45 Middle\n1:30 End",
                            "isLive": false
                        },
                        "streamingData": {
                            "adaptiveFormats": [
                                { "url": "https://rr1.googlevideo.com/v.mp4", "mimeType": "video/mp4", "height": 1080 },
                                { "url": "https://rr1.googlevideo.com/a.m4a", "mimeType": "audio/mp4", "averageBitrate": 128000 }
                            ]
                        }
                    }))
                } else {
                    Json(serde_json::json!({
                        "playabilityStatus": { "status": "OK" },
                        "storyboards": {
                            "playerStoryboardSpecRenderer": {
                                "spec": "https://i.ytimg.com/sb/dQw4w9WgXcQ/storyboard3_L$L/$N.jpg|160#90#20#5#4#10000#M$M#rs$A"
                            }
                        }
                    }))
                }
            }),
        );
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let missing_bin =
            std::env::temp_dir().join(format!("floatplay_no_ytdlp_{}", Uuid::new_v4().simple()));
        let manager = YtDlpManager::system_only()
            .with_binary_path(&missing_bin)
            .with_innertube_api_url(format!("http://{addr}/youtubei/v1/player"));

        let info = manager
            .extract("https://www.youtube.com/watch?v=dQw4w9WgXcQ", None)
            .await
            .unwrap();
        assert_eq!(info.chapters.len(), 3);
        assert_eq!(info.chapters[1].title, "Middle");
        let sb = info.storyboard.expect("storyboard from ANDROID fallback");
        assert_eq!(sb.tile_width, 160);
        assert_eq!(sb.sheet_urls.len(), 1);
        assert!(sb.sheet_urls[0].ends_with("sigh=rs$A"));

        server_task.abort();
    }
}
