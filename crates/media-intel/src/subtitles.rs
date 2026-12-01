//! OpenSubtitles 64KB MovieHash computation (local file + HTTP Range),
//! Stremio OpenSubtitles v3 addon client, OpenSubtitles REST API v1 client,
//! and unified subtitle candidate ranking/selection.

use std::collections::{HashMap, HashSet};
use std::io::SeekFrom;
use std::path::Path;
use std::time::Duration;

use mpv_bridge::{SubtitleInput, SubtitleSource};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, RANGE,
    USER_AGENT,
};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::{MediaIntelError, Result};

/// Chunk size (64 KiB) read from both the start and end of a media file for OpenSubtitles hashing.
pub const OPENSUBTITLES_HASH_CHUNK_BYTES: usize = 65_536;

/// Maximum fallback download size when a server ignores `Range` and responds with `200 OK`.
const MAX_UNRANGED_FALLBACK_BYTES: u64 = 16 * 1024 * 1024;

/// Default Stremio OpenSubtitles v3 addon base URL.
pub const STREMIO_OPENSUBTITLES_V3_BASE_URL: &str = "https://opensubtitles-v3.strem.io";

/// Default OpenSubtitles REST API v1 base URL.
pub const OPENSUBTITLES_REST_BASE_URL: &str = "https://api.opensubtitles.com/api/v1";

/// Computes the exact OpenSubtitles 64KB MovieHash (`16`-char lowercase hex string).
///
/// Algorithm:
/// 1. Initialize `hash: u64 = file_size`.
/// 2. Add every 64-bit little-endian unsigned integer in `head_64k` (wrapping).
/// 3. Add every 64-bit little-endian unsigned integer in `tail_64k` (wrapping).
/// 4. Format as zero-padded 16-character lowercase hex.
pub fn compute_opensubtitles_hash(
    file_size: u64,
    head_64k: &[u8],
    tail_64k: &[u8],
) -> Result<String> {
    if file_size < OPENSUBTITLES_HASH_CHUNK_BYTES as u64 {
        return Err(MediaIntelError::InvalidHashInput(format!(
            "media size {file_size} bytes is smaller than required {OPENSUBTITLES_HASH_CHUNK_BYTES} bytes"
        )));
    }
    if head_64k.len() != OPENSUBTITLES_HASH_CHUNK_BYTES {
        return Err(MediaIntelError::InvalidHashInput(format!(
            "head slice length {} != {OPENSUBTITLES_HASH_CHUNK_BYTES}",
            head_64k.len()
        )));
    }
    if tail_64k.len() != OPENSUBTITLES_HASH_CHUNK_BYTES {
        return Err(MediaIntelError::InvalidHashInput(format!(
            "tail slice length {} != {OPENSUBTITLES_HASH_CHUNK_BYTES}",
            tail_64k.len()
        )));
    }

    let mut hash = file_size;
    let (head_chunks, _) = head_64k.as_chunks::<8>();
    for chunk in head_chunks {
        hash = hash.wrapping_add(u64::from_le_bytes(*chunk));
    }
    let (tail_chunks, _) = tail_64k.as_chunks::<8>();
    for chunk in tail_chunks {
        hash = hash.wrapping_add(u64::from_le_bytes(*chunk));
    }

    Ok(format!("{hash:016x}"))
}

/// Computes the OpenSubtitles 64KB MovieHash and file byte size for a local file asynchronously.
pub async fn compute_opensubtitles_hash_file(path: &Path) -> Result<(String, u64)> {
    let mut file = tokio::fs::File::open(path).await?;
    let file_size = file.metadata().await?.len();
    if file_size < OPENSUBTITLES_HASH_CHUNK_BYTES as u64 {
        return Err(MediaIntelError::InvalidHashInput(format!(
            "file {} is {} bytes; minimum {} bytes required",
            path.display(),
            file_size,
            OPENSUBTITLES_HASH_CHUNK_BYTES
        )));
    }

    let mut head = vec![0u8; OPENSUBTITLES_HASH_CHUNK_BYTES];
    file.read_exact(&mut head).await?;

    let tail_offset = file_size - OPENSUBTITLES_HASH_CHUNK_BYTES as u64;
    file.seek(SeekFrom::Start(tail_offset)).await?;
    let mut tail = vec![0u8; OPENSUBTITLES_HASH_CHUNK_BYTES];
    file.read_exact(&mut tail).await?;

    let hash = compute_opensubtitles_hash(file_size, &head, &tail)?;
    Ok((hash, file_size))
}

/// Synchronous local file variant of [`compute_opensubtitles_hash_file`].
pub fn compute_opensubtitles_hash_file_sync(path: &Path) -> Result<(String, u64)> {
    use std::io::{Read, Seek};

    let mut file = std::fs::File::open(path)?;
    let file_size = file.metadata()?.len();
    if file_size < OPENSUBTITLES_HASH_CHUNK_BYTES as u64 {
        return Err(MediaIntelError::InvalidHashInput(format!(
            "file {} is {} bytes; minimum {} bytes required",
            path.display(),
            file_size,
            OPENSUBTITLES_HASH_CHUNK_BYTES
        )));
    }

    let mut head = vec![0u8; OPENSUBTITLES_HASH_CHUNK_BYTES];
    file.read_exact(&mut head)?;

    let tail_offset = file_size - OPENSUBTITLES_HASH_CHUNK_BYTES as u64;
    file.seek(SeekFrom::Start(tail_offset))?;
    let mut tail = vec![0u8; OPENSUBTITLES_HASH_CHUNK_BYTES];
    file.read_exact(&mut tail)?;

    let hash = compute_opensubtitles_hash(file_size, &head, &tail)?;
    Ok((hash, file_size))
}

/// Computes the OpenSubtitles 64KB MovieHash over an HTTP(S) stream using
/// `Range: bytes=0-65535` and `Range: bytes=<size-65536>-<size-1>`.
pub async fn compute_opensubtitles_hash_http(
    client: &reqwest::Client,
    url: &str,
    custom_headers: Option<&HashMap<String, String>>,
) -> Result<(String, u64)> {
    let base_headers = build_custom_header_map(custom_headers)?;

    let mut head_headers = base_headers.clone();
    head_headers.insert(RANGE, HeaderValue::from_static("bytes=0-65535"));

    let head_resp = client.get(url).headers(head_headers).send().await?;
    let head_status = head_resp.status();

    if head_status == StatusCode::OK {
        // Server ignored Range header; only read if bounded and reasonably sized (e.g. small fixtures).
        let declared_len = head_resp
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());

        if let Some(len) = declared_len {
            if len > MAX_UNRANGED_FALLBACK_BYTES {
                return Err(MediaIntelError::InvalidHashInput(format!(
                    "server at {url} ignored Range header for {len}-byte stream"
                )));
            }
        } else {
            return Err(MediaIntelError::InvalidHashInput(format!(
                "server at {url} returned 200 OK without Content-Length for Range request"
            )));
        }

        let body = head_resp.bytes().await?;
        let total_size = body.len() as u64;
        if total_size < OPENSUBTITLES_HASH_CHUNK_BYTES as u64 {
            return Err(MediaIntelError::InvalidHashInput(format!(
                "remote media size {total_size} is smaller than {OPENSUBTITLES_HASH_CHUNK_BYTES}"
            )));
        }
        let head = &body[..OPENSUBTITLES_HASH_CHUNK_BYTES];
        let tail = &body[body.len() - OPENSUBTITLES_HASH_CHUNK_BYTES..];
        let hash = compute_opensubtitles_hash(total_size, head, tail)?;
        return Ok((hash, total_size));
    }

    if head_status != StatusCode::PARTIAL_CONTENT {
        let body = head_resp.text().await.unwrap_or_default();
        return Err(MediaIntelError::HttpStatus {
            status: head_status.as_u16(),
            url: url.to_string(),
            body,
        });
    }

    let mut total_size = head_resp
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range_total);

    let head_bytes = head_resp.bytes().await?;
    if head_bytes.len() != OPENSUBTITLES_HASH_CHUNK_BYTES {
        return Err(MediaIntelError::InvalidHashInput(format!(
            "expected {OPENSUBTITLES_HASH_CHUNK_BYTES} head bytes from {url}, got {}",
            head_bytes.len()
        )));
    }

    if total_size.is_none() {
        let probe = client
            .head(url)
            .headers(base_headers.clone())
            .send()
            .await?;
        if probe.status().is_success() {
            total_size = probe
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok());
        }
    }

    let total_size = total_size.ok_or_else(|| {
        MediaIntelError::InvalidHashInput(format!(
            "unable to determine total byte size from Content-Range or HEAD for {url}"
        ))
    })?;

    if total_size < OPENSUBTITLES_HASH_CHUNK_BYTES as u64 {
        return Err(MediaIntelError::InvalidHashInput(format!(
            "remote media size {total_size} is smaller than {OPENSUBTITLES_HASH_CHUNK_BYTES}"
        )));
    }

    let tail_start = total_size - OPENSUBTITLES_HASH_CHUNK_BYTES as u64;
    let tail_end = total_size - 1;
    let tail_range = format!("bytes={tail_start}-{tail_end}");

    let mut tail_headers = base_headers;
    let tail_range_val = HeaderValue::from_str(&tail_range)
        .map_err(|err| MediaIntelError::InvalidInput(format!("invalid Range header: {err}")))?;
    tail_headers.insert(RANGE, tail_range_val);

    let tail_resp = client.get(url).headers(tail_headers).send().await?;
    let tail_status = tail_resp.status();
    if tail_status != StatusCode::PARTIAL_CONTENT && !tail_status.is_success() {
        let body = tail_resp.text().await.unwrap_or_default();
        return Err(MediaIntelError::HttpStatus {
            status: tail_status.as_u16(),
            url: url.to_string(),
            body,
        });
    }

    let tail_bytes = tail_resp.bytes().await?;
    if tail_bytes.len() != OPENSUBTITLES_HASH_CHUNK_BYTES {
        return Err(MediaIntelError::InvalidHashInput(format!(
            "expected {OPENSUBTITLES_HASH_CHUNK_BYTES} tail bytes from {url}, got {}",
            tail_bytes.len()
        )));
    }

    let hash = compute_opensubtitles_hash(total_size, &head_bytes, &tail_bytes)?;
    Ok((hash, total_size))
}

fn parse_content_range_total(header_value: &str) -> Option<u64> {
    let (_, total_part) = header_value.rsplit_once('/')?;
    let trimmed = total_part.trim();
    if trimmed == "*" {
        return None;
    }
    trimmed.parse::<u64>().ok()
}

fn build_custom_header_map(custom: Option<&HashMap<String, String>>) -> Result<HeaderMap> {
    let mut map = HeaderMap::new();
    if let Some(headers) = custom {
        for (name, value) in headers {
            let h_name = HeaderName::from_bytes(name.trim().as_bytes()).map_err(|err| {
                MediaIntelError::InvalidInput(format!("invalid header name '{name}': {err}"))
            })?;
            let h_val = HeaderValue::from_str(value).map_err(|err| {
                MediaIntelError::InvalidInput(format!("invalid header value for '{name}': {err}"))
            })?;
            map.insert(h_name, h_val);
        }
    }
    Ok(map)
}

/// Origin of a discovered external subtitle candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SubtitleSourceKind {
    StremioOpenSubtitles,
    OpenSubtitlesRest,
    External,
}

/// Unified external subtitle candidate produced by Stremio addons or OpenSubtitles REST API.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleCandidate {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<u64>,
    pub lang: String,
    pub label: String,
    pub source: SubtitleSourceKind,
    pub moviehash_match: bool,
    pub hearing_impaired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_name: Option<String>,
    pub download_count: u64,
    pub rating: f64,
    pub score: f64,
}

impl SubtitleCandidate {
    /// Converts a candidate that already has a resolved download URL into an `mpv_bridge::SubtitleInput`.
    pub fn to_subtitle_input(&self, is_default: Option<bool>) -> Option<SubtitleInput> {
        let url = self.url.as_ref()?.trim();
        if url.is_empty() {
            return None;
        }
        let source = match self.source {
            SubtitleSourceKind::StremioOpenSubtitles => SubtitleSource::Stremio,
            SubtitleSourceKind::OpenSubtitlesRest => SubtitleSource::Opensubtitles,
            SubtitleSourceKind::External => SubtitleSource::External,
        };
        Some(SubtitleInput {
            url: url.to_string(),
            lang: self.lang.clone(),
            label: self.label.clone(),
            is_default,
            source: Some(source),
        })
    }
}

/// Query parameters for the Stremio OpenSubtitles v3 addon.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StremioSubtitleQuery {
    pub imdb_id: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub video_hash: Option<String>,
    pub video_size: Option<u64>,
    pub filename: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StremioSubtitlesResponse {
    #[serde(default)]
    subtitles: Vec<StremioSubtitleEntry>,
}

#[derive(Debug, Deserialize)]
struct StremioSubtitleEntry {
    id: String,
    url: String,
    lang: String,
    #[serde(default, rename = "SubEncoding")]
    sub_encoding: Option<String>,
    #[serde(default)]
    m: Option<serde_json::Value>,
    #[serde(default)]
    hearing_impaired: Option<bool>,
}

/// Async client for the Stremio OpenSubtitles v3 addon (`https://opensubtitles-v3.strem.io`).
#[derive(Debug, Clone)]
pub struct StremioOpenSubtitlesClient {
    base_url: String,
    http: reqwest::Client,
}

impl StremioOpenSubtitlesClient {
    /// Creates a client targeting `https://opensubtitles-v3.strem.io`.
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(format!("FloatPlay/{}", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self::with_client(http))
    }

    /// Creates a client reusing a shared `reqwest::Client`.
    pub fn with_client(client: reqwest::Client) -> Self {
        Self {
            base_url: STREMIO_OPENSUBTITLES_V3_BASE_URL.to_string(),
            http: client,
        }
    }

    /// Creates a client with a custom base URL (for mirrors or unit tests).
    pub fn with_base_url(base_url: impl Into<String>) -> Result<Self> {
        let mut client = Self::new()?;
        client.base_url = base_url.into().trim_end_matches('/').to_string();
        Ok(client)
    }

    /// Creates a client with a custom base URL and shared `reqwest::Client`.
    pub fn with_base_url_and_client(base_url: impl Into<String>, client: reqwest::Client) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            http: client,
        }
    }

    /// Fetches subtitle candidates from the Stremio OpenSubtitles v3 addon.
    pub async fn fetch_subtitles(
        &self,
        query: &StremioSubtitleQuery,
    ) -> Result<Vec<SubtitleCandidate>> {
        let imdb = query.imdb_id.trim();
        if imdb.is_empty() {
            return Err(MediaIntelError::InvalidInput(
                "imdb_id must not be empty".to_string(),
            ));
        }

        let (media_type, item_id) = match (query.season, query.episode) {
            (Some(s), Some(e)) => ("series", format!("{imdb}:{s}:{e}")),
            _ => ("movie", imdb.to_string()),
        };

        let mut extras = Vec::new();
        if let Some(hash) = &query.video_hash {
            if !hash.trim().is_empty() {
                extras.push(format!(
                    "videoHash={}",
                    url::form_urlencoded::byte_serialize(hash.trim().as_bytes())
                        .collect::<String>()
                ));
            }
        }
        if let Some(size) = query.video_size {
            extras.push(format!("videoSize={size}"));
        }
        if let Some(filename) = &query.filename {
            if !filename.trim().is_empty() {
                let enc: String =
                    url::form_urlencoded::byte_serialize(filename.trim().as_bytes()).collect();
                extras.push(format!("filename={enc}"));
            }
        }

        let encoded_id: String = url::form_urlencoded::byte_serialize(item_id.as_bytes()).collect();
        let url = if extras.is_empty() {
            format!("{}/subtitles/{media_type}/{encoded_id}.json", self.base_url)
        } else {
            format!(
                "{}/subtitles/{media_type}/{encoded_id}/{}.json",
                self.base_url,
                extras.join("&")
            )
        };

        let resp = self.http.get(&url).send().await?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(MediaIntelError::HttpStatus {
                status: status.as_u16(),
                url,
                body,
            });
        }

        let payload = resp.json::<StremioSubtitlesResponse>().await?;
        let has_hash_query = query.video_hash.is_some();

        Ok(payload
            .subtitles
            .into_iter()
            .map(|entry| {
                let hash_matched = match entry.m {
                    Some(serde_json::Value::Bool(b)) => b,
                    Some(serde_json::Value::String(ref s)) => {
                        s == "1" || s.eq_ignore_ascii_case("true")
                    }
                    Some(serde_json::Value::Number(ref n)) => n.as_u64() == Some(1),
                    _ => has_hash_query && entry.id.contains("hash"),
                };
                let norm_lang = normalize_lang_code(&entry.lang);
                let encoding_suffix = entry
                    .sub_encoding
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|e| format!(" ({e})"))
                    .unwrap_or_default();
                let label = format!("Stremio {} [{}]{}", entry.lang, norm_lang, encoding_suffix);

                SubtitleCandidate {
                    id: entry.id,
                    url: Some(entry.url),
                    file_id: None,
                    lang: norm_lang,
                    label,
                    source: SubtitleSourceKind::StremioOpenSubtitles,
                    moviehash_match: hash_matched,
                    hearing_impaired: entry.hearing_impaired.unwrap_or(false),
                    release_name: None,
                    download_count: 0,
                    rating: 0.0,
                    score: 0.0,
                }
            })
            .collect())
    }
}

/// Configuration for [`OpenSubtitlesRestClient`].
#[derive(Debug, Clone)]
pub struct OpenSubtitlesRestConfig {
    pub base_url: String,
    pub api_key: Option<String>,
    pub bearer_token: Option<String>,
    pub user_agent: String,
    pub request_timeout: Duration,
}

impl Default for OpenSubtitlesRestConfig {
    fn default() -> Self {
        Self {
            base_url: OPENSUBTITLES_REST_BASE_URL.to_string(),
            api_key: None,
            bearer_token: None,
            user_agent: format!("FloatPlay v{}", env!("CARGO_PKG_VERSION")),
            request_timeout: Duration::from_secs(15),
        }
    }
}

impl OpenSubtitlesRestConfig {
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.bearer_token = Some(token.into());
        self
    }
}

/// Search query parameters for OpenSubtitles REST API v1 (`GET /subtitles`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenSubtitlesSearchQuery {
    pub moviehash: Option<String>,
    pub moviebytesize: Option<u64>,
    pub imdb_id: Option<String>,
    pub season_number: Option<u32>,
    pub episode_number: Option<u32>,
    pub query: Option<String>,
    pub languages: Vec<String>,
}

/// Download URL response returned by `POST /download`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenSubtitlesDownloadResponse {
    pub link: String,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub requests: Option<u64>,
    #[serde(default)]
    pub remaining: Option<u64>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OsRestSearchResponse {
    #[serde(default)]
    data: Vec<OsRestSubtitleItem>,
}

#[derive(Debug, Deserialize)]
struct OsRestSubtitleItem {
    id: String,
    attributes: OsRestSubtitleAttributes,
}

#[derive(Debug, Deserialize)]
struct OsRestSubtitleAttributes {
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    download_count: Option<u64>,
    #[serde(default)]
    hearing_impaired: Option<bool>,
    #[serde(default)]
    ratings: Option<f64>,
    #[serde(default)]
    release: Option<String>,
    #[serde(default)]
    moviehash_match: Option<bool>,
    #[serde(default)]
    files: Vec<OsRestFileRef>,
}

#[derive(Debug, Deserialize)]
struct OsRestFileRef {
    file_id: u64,
    #[serde(default)]
    file_name: Option<String>,
}

#[derive(Serialize)]
struct OsRestDownloadRequest {
    file_id: u64,
}

/// Async client for the OpenSubtitles REST API v1 (`https://api.opensubtitles.com/api/v1`).
#[derive(Debug, Clone)]
pub struct OpenSubtitlesRestClient {
    config: OpenSubtitlesRestConfig,
    http: reqwest::Client,
}

impl OpenSubtitlesRestClient {
    /// Creates a new OpenSubtitles REST API client.
    pub fn new(config: OpenSubtitlesRestConfig) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(config.request_timeout)
            .build()?;
        Ok(Self::with_client(http, config))
    }

    /// Creates an OpenSubtitles REST API client reusing a shared `reqwest::Client`.
    pub fn with_client(client: reqwest::Client, config: OpenSubtitlesRestConfig) -> Self {
        Self {
            config,
            http: client,
        }
    }

    fn build_headers(&self) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        let ua = HeaderValue::from_str(&self.config.user_agent)
            .map_err(|err| MediaIntelError::InvalidInput(format!("invalid User-Agent: {err}")))?;
        headers.insert(USER_AGENT, ua);

        if let Some(key) = self
            .config
            .api_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
        {
            let val = HeaderValue::from_str(key.trim())
                .map_err(|err| MediaIntelError::InvalidInput(format!("invalid Api-Key: {err}")))?;
            headers.insert(HeaderName::from_static("api-key"), val);
        }
        if let Some(tok) = self
            .config
            .bearer_token
            .as_deref()
            .filter(|t| !t.trim().is_empty())
        {
            let val = HeaderValue::from_str(&format!("Bearer {}", tok.trim()))
                .map_err(|err| MediaIntelError::Auth(format!("invalid bearer token: {err}")))?;
            headers.insert(AUTHORIZATION, val);
        }
        Ok(headers)
    }

    /// Searches for subtitles via `GET /subtitles`.
    pub async fn search(&self, query: &OpenSubtitlesSearchQuery) -> Result<Vec<SubtitleCandidate>> {
        let mut parsed = url::Url::parse(&format!("{}/subtitles", self.config.base_url))?;
        {
            let mut pairs = parsed.query_pairs_mut();
            if let Some(hash) = query.moviehash.as_deref().filter(|s| !s.trim().is_empty()) {
                pairs.append_pair("moviehash", hash.trim());
            }
            if let Some(size) = query.moviebytesize {
                pairs.append_pair("moviebytesize", &size.to_string());
            }
            if let Some(imdb) = query.imdb_id.as_deref().filter(|s| !s.trim().is_empty()) {
                let numeric = imdb.trim().trim_start_matches("tt");
                pairs.append_pair("imdb_id", numeric);
            }
            if let Some(season) = query.season_number {
                pairs.append_pair("season_number", &season.to_string());
            }
            if let Some(ep) = query.episode_number {
                pairs.append_pair("episode_number", &ep.to_string());
            }
            if let Some(q) = query.query.as_deref().filter(|s| !s.trim().is_empty()) {
                pairs.append_pair("query", q.trim());
            }
            if !query.languages.is_empty() {
                let langs: Vec<String> = query
                    .languages
                    .iter()
                    .map(|l| normalize_lang_code(l))
                    .collect();
                pairs.append_pair("languages", &langs.join(","));
            }
        }

        let url = parsed.to_string();
        let resp = self
            .http
            .get(&url)
            .headers(self.build_headers()?)
            .send()
            .await?;

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(MediaIntelError::HttpStatus {
                status: status.as_u16(),
                url,
                body,
            });
        }

        let payload = resp.json::<OsRestSearchResponse>().await?;
        Ok(payload
            .data
            .into_iter()
            .map(|item| {
                let attr = item.attributes;
                let primary_file = attr.files.first();
                let lang = attr
                    .language
                    .as_deref()
                    .map(normalize_lang_code)
                    .unwrap_or_else(|| "und".to_string());
                let release_name = attr
                    .release
                    .clone()
                    .or_else(|| primary_file.and_then(|f| f.file_name.clone()));
                let label = match &release_name {
                    Some(rel) if !rel.is_empty() => format!("[{lang}] {rel}"),
                    _ => format!("OpenSubtitles [{lang}]"),
                };
                SubtitleCandidate {
                    id: item.id,
                    url: None,
                    file_id: primary_file.map(|f| f.file_id),
                    lang,
                    label,
                    source: SubtitleSourceKind::OpenSubtitlesRest,
                    moviehash_match: attr.moviehash_match.unwrap_or(false),
                    hearing_impaired: attr.hearing_impaired.unwrap_or(false),
                    release_name,
                    download_count: attr.download_count.unwrap_or(0),
                    rating: attr.ratings.unwrap_or(0.0),
                    score: 0.0,
                }
            })
            .collect())
    }

    /// Requests a temporary subtitle download URL via `POST /download`.
    pub async fn fetch_download_link(&self, file_id: u64) -> Result<OpenSubtitlesDownloadResponse> {
        let url = format!("{}/download", self.config.base_url);
        let resp = self
            .http
            .post(&url)
            .headers(self.build_headers()?)
            .json(&OsRestDownloadRequest { file_id })
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(MediaIntelError::HttpStatus {
                status: status.as_u16(),
                url,
                body,
            });
        }

        Ok(resp.json::<OpenSubtitlesDownloadResponse>().await?)
    }
}

/// Normalizes common ISO-639-2/B/T language codes into lowercase ISO-639-1 where known.
pub fn normalize_lang_code(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase().replace('_', "-");
    match lower.as_str() {
        "eng" | "en" | "en-us" | "en-gb" => "en".to_string(),
        "spa" | "es" | "es-la" | "es-es" => "es".to_string(),
        "pob" | "pt-br" => "pt-br".to_string(),
        "por" | "pt" | "pt-pt" => "pt".to_string(),
        "fre" | "fra" | "fr" => "fr".to_string(),
        "ger" | "deu" | "de" => "de".to_string(),
        "jpn" | "ja" => "ja".to_string(),
        "kor" | "ko" => "ko".to_string(),
        "chi" | "zho" | "zh" => "zh".to_string(),
        "ita" | "it" => "it".to_string(),
        "rus" | "ru" => "ru".to_string(),
        "ara" | "ar" => "ar".to_string(),
        "dut" | "nld" | "nl" => "nl".to_string(),
        "pol" | "pl" => "pl".to_string(),
        "tur" | "tr" => "tr".to_string(),
        _ => lower,
    }
}

/// Scores and sorts subtitle candidates in-place (highest score first).
pub fn rank_subtitles(
    candidates: &mut [SubtitleCandidate],
    preferred_langs: &[String],
    release_hint: Option<&str>,
) {
    let norm_prefs: Vec<String> = preferred_langs
        .iter()
        .map(|l| normalize_lang_code(l))
        .collect();
    let hint_tokens = tokenize_release(release_hint.unwrap_or_default());

    for candidate in candidates.iter_mut() {
        let mut score = 0.0;

        // 1. Language priority (earlier preferred language gets higher score).
        if let Some(pos) = norm_prefs.iter().position(|p| p == &candidate.lang) {
            score += 1000.0 - (pos as f64 * 50.0);
        } else if norm_prefs.is_empty() {
            score += 100.0;
        }

        // 2. Exact 64KB moviehash match is the strongest sync signal.
        if candidate.moviehash_match {
            score += 500.0;
        }

        // 3. Direct URL already ready vs needing download endpoint.
        if candidate.url.is_some() {
            score += 20.0;
        }

        // 4. Release name token overlap with video filename / release string.
        if !hint_tokens.is_empty() {
            if let Some(rel) = &candidate.release_name {
                let rel_tokens = tokenize_release(rel);
                let overlap = hint_tokens.intersection(&rel_tokens).count() as f64;
                score += overlap * 25.0;
            }
        }

        // 5. Mild penalty for hearing-impaired when standard tracks exist.
        if candidate.hearing_impaired {
            score -= 10.0;
        }

        // 6. Community rating and popularity tie-breakers.
        score += candidate.rating.clamp(0.0, 10.0) * 2.0;
        score += ((candidate.download_count as f64) + 1.0).log10() * 5.0;

        candidate.score = score;
    }

    candidates.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.moviehash_match.cmp(&a.moviehash_match))
            .then_with(|| b.download_count.cmp(&a.download_count))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// Returns the highest-ranked subtitle candidate matching preferences.
pub fn select_best_subtitle(
    candidates: &[SubtitleCandidate],
    preferred_langs: &[String],
    release_hint: Option<&str>,
) -> Option<SubtitleCandidate> {
    let mut ranked = candidates.to_vec();
    rank_subtitles(&mut ranked, preferred_langs, release_hint);
    ranked.into_iter().next()
}

fn tokenize_release(input: &str) -> HashSet<String> {
    input
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| tok.len() >= 2)
        .map(|tok| tok.to_ascii_lowercase())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    use super::*;

    static TEMP_SEQ: AtomicUsize = AtomicUsize::new(1);

    fn temp_file_path(name: &str) -> std::path::PathBuf {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "floatplay_sub_test_{}_{}_{}",
            std::process::id(),
            seq,
            name
        ))
    }

    #[test]
    fn opensubtitles_hash_rejects_short_inputs() {
        let buf = vec![0u8; 65_536];
        assert!(compute_opensubtitles_hash(1000, &buf, &buf).is_err());
        assert!(compute_opensubtitles_hash(65_536, &buf[..100], &buf).is_err());
        assert!(compute_opensubtitles_hash(65_536, &buf, &buf[..100]).is_err());
    }

    #[test]
    fn opensubtitles_hash_matches_exact_little_endian_64bit_sum() {
        let mut head = vec![0u8; OPENSUBTITLES_HASH_CHUNK_BYTES];
        let mut tail = vec![0u8; OPENSUBTITLES_HASH_CHUNK_BYTES];

        // Put known little-endian u64 values into first word of head and last word of tail.
        head[0..8].copy_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes());
        let tail_len = tail.len();
        tail[tail_len - 8..tail_len].copy_from_slice(&0x1020_3040_5060_7080u64.to_le_bytes());

        let file_size = 12_909_756u64;
        let expected = file_size
            .wrapping_add(0x0102_0304_0506_0708)
            .wrapping_add(0x1020_3040_5060_7080);

        let got = compute_opensubtitles_hash(file_size, &head, &tail).unwrap();
        assert_eq!(got, format!("{expected:016x}"));
        assert_eq!(got.len(), 16);
    }

    #[test]
    fn opensubtitles_hash_wrapping_overflow_behavior() {
        let mut head = vec![0u8; OPENSUBTITLES_HASH_CHUNK_BYTES];
        let tail = vec![0u8; OPENSUBTITLES_HASH_CHUNK_BYTES];
        head[0..8].copy_from_slice(&u64::MAX.to_le_bytes());

        let file_size = 100_000u64;
        let got = compute_opensubtitles_hash(file_size, &head, &tail).unwrap();
        // file_size + u64::MAX == file_size - 1 (mod 2^64)
        assert_eq!(got, format!("{:016x}", file_size - 1));
    }

    #[tokio::test]
    async fn local_file_and_http_range_hash_match_identically() {
        let total_size = 200_000usize;
        let mut payload = vec![0u8; total_size];
        for (idx, byte) in payload.iter_mut().enumerate() {
            *byte = ((idx * 31 + 7) & 0xFF) as u8;
        }

        let path = temp_file_path("sample.mkv");
        tokio::fs::write(&path, &payload).await.unwrap();
        let (file_hash, file_len) = compute_opensubtitles_hash_file(&path).await.unwrap();
        let _ = tokio::fs::remove_file(&path).await;
        assert_eq!(file_len, total_size as u64);

        // Spawn an HTTP server supporting Range: bytes=start-end
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let data = std::sync::Arc::new(payload);
        let data_clone = std::sync::Arc::clone(&data);

        tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 4096];
                let n = stream.read(&mut req_buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                assert!(req_str
                    .to_ascii_lowercase()
                    .contains("authorization: bearer secret"));

                let range_line = req_str
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("range:"))
                    .expect("Range header expected");
                let spec = range_line
                    .split_once(':')
                    .unwrap()
                    .1
                    .trim()
                    .strip_prefix("bytes=")
                    .unwrap();
                let (s_str, e_str) = spec.split_once('-').unwrap();
                let start: usize = s_str.parse().unwrap();
                let end: usize = e_str.parse().unwrap();
                let slice = &data_clone[start..=end];

                let header = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n",
                    total = data_clone.len(),
                    len = slice.len()
                );
                stream.write_all(header.as_bytes()).await.unwrap();
                stream.write_all(slice).await.unwrap();
                let _ = stream.shutdown().await;
            }
        });

        let client = reqwest::Client::new();
        let mut custom_headers = HashMap::new();
        custom_headers.insert("Authorization".to_string(), "Bearer secret".to_string());
        let (http_hash, http_len) = compute_opensubtitles_hash_http(
            &client,
            &format!("http://{addr}/video.mkv"),
            Some(&custom_headers),
        )
        .await
        .unwrap();

        assert_eq!(http_len, total_size as u64);
        assert_eq!(http_hash, file_hash);
    }

    #[tokio::test]
    async fn stremio_and_opensubtitles_rest_clients_parse_and_rank_candidates() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            // Serve 3 requests: Stremio addon, OpenSubtitles REST search, OpenSubtitles REST download
            for idx in 0..3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = match idx {
                    0 => {
                        assert!(req.contains("/subtitles/series/tt0903747%3A1%3A2"));
                        r#"{"subtitles":[{"id":"st1","url":"https://subs.strem.io/en1.srt","lang":"eng","m":"1"}]}"#
                    }
                    1 => {
                        assert!(req.contains("/subtitles?"));
                        assert!(req.contains("moviehash=deadbeef01234567"));
                        r#"{"data":[{"id":"os1","attributes":{"language":"en","download_count":500,"hearing_impaired":false,"ratings":9.2,"release":"Breaking.Bad.S01E02.1080p.BluRay","moviehash_match":true,"files":[{"file_id":777,"file_name":"bb.srt"}]}}]}"#
                    }
                    _ => {
                        assert!(req.contains("POST /download"));
                        r#"{"link":"https://dl.opensubtitles.com/777.srt","file_name":"bb.srt","remaining":19}"#
                    }
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
                let _ = stream.shutdown().await;
            }
        });

        let base = format!("http://{addr}");
        let stremio = StremioOpenSubtitlesClient::with_base_url(&base).unwrap();
        let mut candidates = stremio
            .fetch_subtitles(&StremioSubtitleQuery {
                imdb_id: "tt0903747".to_string(),
                season: Some(1),
                episode: Some(2),
                video_hash: Some("deadbeef01234567".to_string()),
                video_size: Some(1_000_000),
                filename: None,
            })
            .await
            .unwrap();
        assert_eq!(candidates.len(), 1);
        assert!(candidates[0].moviehash_match);
        assert_eq!(candidates[0].lang, "en");

        let rest = OpenSubtitlesRestClient::new(
            OpenSubtitlesRestConfig::default()
                .with_base_url(&base)
                .with_api_key("test_key"),
        )
        .unwrap();
        let rest_cands = rest
            .search(&OpenSubtitlesSearchQuery {
                moviehash: Some("deadbeef01234567".to_string()),
                moviebytesize: Some(1_000_000),
                imdb_id: Some("tt0903747".to_string()),
                season_number: Some(1),
                episode_number: Some(2),
                query: None,
                languages: vec!["eng".to_string()],
            })
            .await
            .unwrap();
        assert_eq!(rest_cands.len(), 1);
        assert_eq!(rest_cands[0].file_id, Some(777));

        let dl = rest.fetch_download_link(777).await.unwrap();
        assert_eq!(dl.link, "https://dl.opensubtitles.com/777.srt");

        candidates.extend(rest_cands);
        // Add an undesirable candidate to verify ranking order
        candidates.push(SubtitleCandidate {
            id: "es_hi".to_string(),
            url: Some("https://example.com/es.srt".to_string()),
            file_id: None,
            lang: "es".to_string(),
            label: "Spanish HI".to_string(),
            source: SubtitleSourceKind::External,
            moviehash_match: false,
            hearing_impaired: true,
            release_name: None,
            download_count: 10,
            rating: 5.0,
            score: 0.0,
        });

        let best = select_best_subtitle(
            &candidates,
            &["en".to_string()],
            Some("Breaking.Bad.S01E02.1080p.BluRay.x264"),
        )
        .unwrap();
        assert_eq!(best.lang, "en");
        assert!(best.moviehash_match);
        assert_eq!(best.id, "os1");
    }
}
