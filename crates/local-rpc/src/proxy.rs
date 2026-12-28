//! Localhost chunked-range HTTP stream proxy for YouTube (`googlevideo.com`) VOD streams.
//!
//! YouTube's CDN throttles single continuous unbounded `GET /videoplayback` connections
//! (often below real-time bitrate), while chunked `Range: bytes=start-end` requests
//! download at full line speed. This proxy exposes opaque per-session tokens on the
//! existing loopback RPC server (`127.0.0.1:21470`) and translates `libmpv`'s `GET`/`HEAD`
//! and `Range` requests into bounded upstream `Range` chunks with natural backpressure.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_core::Stream;
use tokio::sync::mpsc;
use tracing::{debug, warn};
use url::Url;
use uuid::Uuid;

use crate::server::RpcAppState;

/// Size of the first upstream chunk (512 KiB) for fast time-to-first-byte and seeks.
pub const FIRST_CHUNK_BYTES: u64 = 512 * 1024;
/// Size of subsequent upstream chunks (1 MiB) for sustained throughput without multi-megabyte overfetch.
pub const NEXT_CHUNK_BYTES: u64 = 1024 * 1024;
/// Maximum number of active proxied stream entries retained in memory.
pub const PROXY_MAX_ENTRIES: usize = 64;
/// Tightly bounded channel buffer (`<= 1 MiB` in flight) so upstream pulls pause promptly
/// once `libmpv` hits its configured `demuxer-readahead-secs` limit.
const PROXY_CHANNEL_CAPACITY: usize = 1;
/// Idle read / header timeout per upstream chunk request (never includes time spent waiting on
/// downstream backpressure while playback is paused or buffered full).
const CHUNK_READ_TIMEOUT: Duration = Duration::from_secs(20);
/// Maximum retries per chunk on transient transport or 5xx upstream errors.
const MAX_CHUNK_RETRIES: usize = 2;

/// Returns `true` when `raw_url` is a non-HLS YouTube `googlevideo.com/videoplayback` VOD URL
/// that benefits from chunked-range proxying.
#[must_use]
pub fn is_youtube_chunked_proxy_candidate(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return false;
    };
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return false;
    }
    let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    if host != "googlevideo.com" && !host.ends_with(".googlevideo.com") {
        return false;
    }
    let path = parsed.path().to_ascii_lowercase();
    if !path.contains("/videoplayback") {
        return false;
    }
    if path.ends_with(".m3u8") || path.contains("/playlist/") {
        return false;
    }
    true
}

/// Registered upstream stream metadata keyed by an opaque random token.
#[derive(Debug, Clone)]
pub struct ProxiedStreamEntry {
    pub upstream_url: String,
    pub headers: BTreeMap<String, String>,
    pub content_length: Option<u64>,
    pub content_type: Option<String>,
    created_at: Instant,
}

struct StreamProxyInner {
    entries: RwLock<HashMap<String, ProxiedStreamEntry>>,
    http_client: reqwest::Client,
    chunk_read_timeout: RwLock<Duration>,
}

/// Thread-safe registry of opaque proxy stream tokens paired with a shared IPv4 `reqwest::Client`.
#[derive(Clone)]
pub struct StreamProxyRegistry {
    inner: Arc<StreamProxyInner>,
}

impl Default for StreamProxyRegistry {
    fn default() -> Self {
        Self::new()
    }
}

fn build_proxy_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
        .pool_max_idle_per_host(8)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_keepalive(Duration::from_secs(30))
        .tcp_nodelay(true)
        .connect_timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

fn extract_query_metadata(raw_url: &str) -> (Option<u64>, Option<String>) {
    let Ok(parsed) = Url::parse(raw_url) else {
        return (None, None);
    };
    let mut content_length = None;
    let mut content_type = None;
    for (k, v) in parsed.query_pairs() {
        if k == "clen" && content_length.is_none() {
            if let Ok(len) = v.trim().parse::<u64>() {
                if len > 0 {
                    content_length = Some(len);
                }
            }
        } else if k == "mime" && content_type.is_none() {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                content_type = Some(trimmed.to_string());
            }
        }
    }
    (content_length, content_type)
}

impl StreamProxyRegistry {
    /// Creates an empty registry with a pooled IPv4 HTTP client.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(StreamProxyInner {
                entries: RwLock::new(HashMap::new()),
                http_client: build_proxy_http_client(),
                chunk_read_timeout: RwLock::new(CHUNK_READ_TIMEOUT),
            }),
        }
    }

    #[cfg(test)]
    fn set_chunk_read_timeout(&self, timeout: Duration) {
        if let Ok(mut guard) = self.inner.chunk_read_timeout.write() {
            *guard = timeout;
        }
    }

    fn chunk_read_timeout(&self) -> Duration {
        self.inner
            .chunk_read_timeout
            .read()
            .map(|d| *d)
            .unwrap_or(CHUNK_READ_TIMEOUT)
    }

    /// Registers an upstream URL and its headers, returning an opaque random token.
    pub fn register(&self, upstream_url: String, headers: BTreeMap<String, String>) -> String {
        let (content_length, content_type) = extract_query_metadata(&upstream_url);
        let token = Uuid::new_v4().simple().to_string();
        let entry = ProxiedStreamEntry {
            upstream_url,
            headers,
            content_length,
            content_type,
            created_at: Instant::now(),
        };

        if let Ok(mut guard) = self.inner.entries.write() {
            while guard.len() >= PROXY_MAX_ENTRIES {
                let oldest_key = guard
                    .iter()
                    .min_by_key(|(_, e)| e.created_at)
                    .map(|(k, _)| k.clone());
                if let Some(key) = oldest_key {
                    guard.remove(&key);
                } else {
                    break;
                }
            }
            guard.insert(token.clone(), entry);
        }

        token
    }

    /// Builds the loopback stream URL served by the local RPC Axum server.
    #[must_use]
    pub fn stream_url(&self, base_http_url: &str, token: &str) -> String {
        format!(
            "{}/v1/proxy/stream/{token}",
            base_http_url.trim_end_matches('/')
        )
    }

    /// Looks up a registered stream entry by opaque token.
    #[must_use]
    pub fn get(&self, token: &str) -> Option<ProxiedStreamEntry> {
        self.inner
            .entries
            .read()
            .ok()
            .and_then(|guard| guard.get(token).cloned())
    }

    /// Returns the number of currently registered proxy entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.entries.read().map(|g| g.len()).unwrap_or(0)
    }

    /// Returns `true` when no streams are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn update_metadata(
        &self,
        token: &str,
        content_length: Option<u64>,
        content_type: Option<String>,
    ) {
        if let Ok(mut guard) = self.inner.entries.write() {
            if let Some(entry) = guard.get_mut(token) {
                if let Some(len) = content_length.filter(|&l| l > 0) {
                    entry.content_length = Some(len);
                }
                if let Some(ct) = content_type.filter(|s| !s.trim().is_empty()) {
                    entry.content_type = Some(ct);
                }
            }
        }
    }

    fn http_client(&self) -> &reqwest::Client {
        &self.inner.http_client
    }
}

/// Parses a single HTTP `Range` header value (`bytes=START-`, `bytes=START-END`, or `bytes=-SUFFIX`)
/// against `total_len` and returns inclusive `(start, end)` offsets.
#[must_use]
pub fn parse_http_byte_range(header_val: &str, total_len: u64) -> Option<(u64, u64)> {
    if total_len == 0 {
        return None;
    }
    let trimmed = header_val.trim();
    let prefix = trimmed.get(..6)?;
    if !prefix.eq_ignore_ascii_case("bytes=") {
        return None;
    }
    let spec = trimmed[6..].trim();
    if spec.is_empty() || spec.contains(',') {
        return None;
    }
    let (start_str, end_str) = spec.split_once('-')?;
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if start_str.is_empty() {
        let suffix: u64 = end_str.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix);
        return Some((start, total_len - 1));
    }

    let start: u64 = start_str.parse().ok()?;
    if start >= total_len {
        return None;
    }

    if end_str.is_empty() {
        Some((start, total_len - 1))
    } else {
        let end: u64 = end_str.parse().ok()?;
        if end < start {
            return None;
        }
        Some((start, end.min(total_len - 1)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedContentRange {
    start: u64,
    end: u64,
    total: Option<u64>,
}

fn parse_content_range_header(header_val: &str) -> Option<ParsedContentRange> {
    let trimmed = header_val.trim();
    let prefix = trimmed.get(..6)?;
    if !prefix.eq_ignore_ascii_case("bytes ") {
        return None;
    }
    let spec = trimmed[6..].trim();
    let (range_part, total_part) = spec.split_once('/')?;
    let total_str = total_part.trim();
    let total = if total_str == "*" {
        None
    } else {
        Some(total_str.parse::<u64>().ok().filter(|&n| n > 0)?)
    };
    let (start_str, end_str) = range_part.trim().split_once('-')?;
    let start: u64 = start_str.trim().parse().ok()?;
    let end: u64 = end_str.trim().parse().ok()?;
    if end < start {
        return None;
    }
    if let Some(t) = total {
        if end >= t {
            return None;
        }
    }
    Some(ParsedContentRange { start, end, total })
}

fn parse_content_range_total(header_val: &str) -> Option<u64> {
    if let Some(parsed) = parse_content_range_header(header_val) {
        return parsed.total;
    }
    let (_, total_part) = header_val.trim().rsplit_once('/')?;
    let total_str = total_part.trim();
    if total_str == "*" {
        return None;
    }
    total_str.parse::<u64>().ok().filter(|&n| n > 0)
}

#[derive(Debug, Clone)]
enum ChunkFetchError {
    UpstreamStatus {
        status: reqwest::StatusCode,
        message: String,
    },
    BadRangeResponse(String),
    Transport(String),
}

impl ChunkFetchError {
    fn message(&self) -> &str {
        match self {
            Self::UpstreamStatus { message, .. }
            | Self::BadRangeResponse(message)
            | Self::Transport(message) => message,
        }
    }

    fn into_response(self, total_len: Option<u64>) -> Response {
        match self {
            Self::UpstreamStatus { status, .. } if status == reqwest::StatusCode::FORBIDDEN => {
                StatusCode::FORBIDDEN.into_response()
            }
            Self::UpstreamStatus { status, .. } if status == reqwest::StatusCode::GONE => {
                StatusCode::GONE.into_response()
            }
            Self::UpstreamStatus { status, .. }
                if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE =>
            {
                range_not_satisfiable_response(total_len)
            }
            Self::UpstreamStatus { .. } | Self::BadRangeResponse(_) | Self::Transport(_) => {
                StatusCode::BAD_GATEWAY.into_response()
            }
        }
    }
}

fn range_not_satisfiable_response(total_len: Option<u64>) -> Response {
    let mut builder = Response::builder().status(StatusCode::RANGE_NOT_SATISFIABLE);
    if let Some(total) = total_len.filter(|&l| l > 0) {
        if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total}")) {
            builder = builder.header(header::CONTENT_RANGE, val);
        }
    }
    builder
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::RANGE_NOT_SATISFIABLE.into_response())
}

fn validate_chunk_response(
    resp: &reqwest::Response,
    range_start: u64,
) -> Result<(), ChunkFetchError> {
    let status = resp.status();
    if status == reqwest::StatusCode::PARTIAL_CONTENT {
        let Some(cr_raw) = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
        else {
            return Err(ChunkFetchError::BadRangeResponse(
                "upstream HTTP 206 missing Content-Range header".to_string(),
            ));
        };
        let Some(cr) = parse_content_range_header(cr_raw) else {
            return Err(ChunkFetchError::BadRangeResponse(format!(
                "upstream HTTP 206 invalid Content-Range header: {cr_raw}"
            )));
        };
        if cr.start != range_start {
            return Err(ChunkFetchError::BadRangeResponse(format!(
                "upstream HTTP 206 Content-Range start {} does not match requested offset {range_start}",
                cr.start
            )));
        }
        return Ok(());
    }

    if status == reqwest::StatusCode::OK {
        if range_start > 0 {
            return Err(ChunkFetchError::BadRangeResponse(format!(
                "upstream ignored Range header and returned HTTP 200 for offset {range_start}"
            )));
        }
        return Ok(());
    }

    Err(ChunkFetchError::BadRangeResponse(format!(
        "unexpected upstream HTTP {status} for range request at offset {range_start}"
    )))
}

fn build_upstream_chunk_request(
    client: &reqwest::Client,
    entry: &ProxiedStreamEntry,
    range_start: u64,
    range_end: u64,
) -> reqwest::RequestBuilder {
    let mut req = client.get(&entry.upstream_url).header(
        reqwest::header::RANGE,
        format!("bytes={range_start}-{range_end}"),
    );

    for (k, v) in &entry.headers {
        let lower = k.trim().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "range" | "host" | "connection" | "accept-encoding" | "content-length"
        ) {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            reqwest::header::HeaderName::from_bytes(k.trim().as_bytes()),
            reqwest::header::HeaderValue::from_str(v.trim()),
        ) {
            req = req.header(name, val);
        }
    }

    req
}

async fn fetch_upstream_chunk_with_retries(
    client: &reqwest::Client,
    entry: &ProxiedStreamEntry,
    range_start: u64,
    range_end: u64,
    read_timeout: Duration,
) -> Result<reqwest::Response, ChunkFetchError> {
    let mut last_err = ChunkFetchError::Transport("upstream request not attempted".to_string());
    for attempt in 0..=MAX_CHUNK_RETRIES {
        let send_res = tokio::time::timeout(
            read_timeout,
            build_upstream_chunk_request(client, entry, range_start, range_end).send(),
        )
        .await;
        match send_res {
            Ok(Ok(resp)) => {
                let status = resp.status();
                if status.is_success() {
                    validate_chunk_response(&resp, range_start)?;
                    return Ok(resp);
                }
                last_err = ChunkFetchError::UpstreamStatus {
                    status,
                    message: format!("upstream HTTP {status}"),
                };
                if !status.is_server_error() || attempt == MAX_CHUNK_RETRIES {
                    return Err(last_err);
                }
            }
            Ok(Err(err)) => {
                last_err = ChunkFetchError::Transport(format!("upstream transport error: {err}"));
                if attempt == MAX_CHUNK_RETRIES {
                    return Err(last_err);
                }
            }
            Err(_) => {
                last_err = ChunkFetchError::Transport(format!(
                    "upstream response headers timed out after {read_timeout:?}"
                ));
                if attempt == MAX_CHUNK_RETRIES {
                    return Err(last_err);
                }
            }
        }
        let backoff_ms = if attempt == 0 { 150 } else { 400 };
        tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
    }
    Err(last_err)
}

enum DrainOutcome {
    Closed,
    Eof,
    Error(String),
}

async fn drain_chunk_response(
    mut resp: reqwest::Response,
    tx: &mpsc::Sender<Result<Bytes, io::Error>>,
    offset: &mut u64,
    end: u64,
    chunk_read_timeout: Duration,
) -> (u64, DrainOutcome) {
    let mut got_bytes: u64 = 0;
    while *offset <= end {
        // Wait for downstream capacity FIRST without ticking the upstream idle read timer,
        // so pausing playback or filling mpv's readahead buffer never times out the request.
        let permit = match tx.reserve().await {
            Ok(p) => p,
            Err(_) => return (got_bytes, DrainOutcome::Closed),
        };

        let mut next_chunk = loop {
            let chunk_res = tokio::select! {
                biased;
                () = tx.closed() => return (got_bytes, DrainOutcome::Closed),
                res = tokio::time::timeout(chunk_read_timeout, resp.chunk()) => res,
            };
            match chunk_res {
                Ok(Ok(Some(chunk))) if chunk.is_empty() => continue,
                Ok(Ok(Some(chunk))) => break chunk,
                Ok(Ok(None)) => return (got_bytes, DrainOutcome::Eof),
                Ok(Err(err)) => return (got_bytes, DrainOutcome::Error(err.to_string())),
                Err(_) => {
                    return (
                        got_bytes,
                        DrainOutcome::Error(format!(
                            "upstream chunk read timed out after {chunk_read_timeout:?}"
                        )),
                    );
                }
            }
        };

        let remaining = (end - *offset + 1) as usize;
        if next_chunk.len() > remaining {
            next_chunk = next_chunk.slice(..remaining);
        }
        let n = next_chunk.len() as u64;
        permit.send(Ok(next_chunk));
        *offset += n;
        got_bytes += n;
    }
    (got_bytes, DrainOutcome::Eof)
}

struct MpscByteStream {
    rx: mpsc::Receiver<Result<Bytes, io::Error>>,
}

impl Stream for MpscByteStream {
    type Item = Result<Bytes, io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::get_mut(self).rx.poll_recv(cx)
    }
}

/// Axum handler for `GET` / `HEAD` `/v1/proxy/stream/{token}`.
pub async fn proxy_stream_handler(
    State(state): State<RpcAppState>,
    Path(token): Path<String>,
    method: Method,
    req_headers: HeaderMap,
) -> Response {
    let Some(entry) = state.stream_proxy.get(&token) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let raw_range = req_headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let client = state.stream_proxy.http_client().clone();
    let chunk_read_timeout = state.stream_proxy.chunk_read_timeout();
    let mut initial_resp: Option<reqwest::Response> = None;

    let (total_len, content_type) = if let Some(len) = entry.content_length.filter(|&l| l > 0) {
        (
            len,
            entry
                .content_type
                .clone()
                .unwrap_or_else(|| "application/octet-stream".to_string()),
        )
    } else {
        let probe_end = if method == Method::HEAD {
            0
        } else {
            FIRST_CHUNK_BYTES - 1
        };
        let resp = match fetch_upstream_chunk_with_retries(
            &client,
            &entry,
            0,
            probe_end,
            chunk_read_timeout,
        )
        .await
        {
            Ok(r) => r,
            Err(err) => {
                warn!(token = %token, error = %err.message(), "stream proxy metadata probe failed");
                return err.into_response(None);
            }
        };

        let probed_ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let probed_len = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range_total)
            .or_else(|| {
                if resp.status() == reqwest::StatusCode::OK {
                    resp.content_length().filter(|&n| n > 0)
                } else {
                    None
                }
            });

        let Some(len) = probed_len else {
            warn!(token = %token, "stream proxy could not determine upstream content length");
            return StatusCode::BAD_GATEWAY.into_response();
        };

        let resolved_ct = probed_ct
            .or_else(|| entry.content_type.clone())
            .unwrap_or_else(|| "application/octet-stream".to_string());

        state
            .stream_proxy
            .update_metadata(&token, Some(len), Some(resolved_ct.clone()));

        if method == Method::GET {
            initial_resp = Some(resp);
        }
        (len, resolved_ct)
    };

    let (start, end, is_partial) = if let Some(ref range_header) = raw_range {
        match parse_http_byte_range(range_header, total_len) {
            Some((s, e)) => (s, e, true),
            None => return range_not_satisfiable_response(Some(total_len)),
        }
    } else {
        (0, total_len - 1, false)
    };

    // Only reuse the 0-based probe response when the requested range also starts at byte 0.
    if start != 0 {
        initial_resp = None;
    }

    // For GET requests, confirm the first upstream chunk's HTTP status and Content-Range BEFORE
    // sending 206/200 headers downstream so 403/410/416/5xx/bad-range surface explicitly.
    if method == Method::GET && initial_resp.is_none() {
        let first_chunk_end = start.saturating_add(FIRST_CHUNK_BYTES - 1).min(end);
        match fetch_upstream_chunk_with_retries(
            &client,
            &entry,
            start,
            first_chunk_end,
            chunk_read_timeout,
        )
        .await
        {
            Ok(resp) => {
                initial_resp = Some(resp);
            }
            Err(err) => {
                warn!(
                    token = %token,
                    start,
                    first_chunk_end,
                    error = %err.message(),
                    "stream proxy initial chunk fetch failed"
                );
                return err.into_response(Some(total_len));
            }
        }
    }

    let response_len = end - start + 1;
    let status = if is_partial {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };

    let mut builder = Response::builder()
        .status(status)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_LENGTH, response_len.to_string());

    if let Ok(ct_val) = HeaderValue::from_str(&content_type) {
        builder = builder.header(header::CONTENT_TYPE, ct_val);
    } else {
        builder = builder.header(header::CONTENT_TYPE, "application/octet-stream");
    }

    if is_partial {
        if let Ok(cr_val) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total_len}")) {
            builder = builder.header(header::CONTENT_RANGE, cr_val);
        }
    }

    if method == Method::HEAD {
        return builder
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(PROXY_CHANNEL_CAPACITY);
    let token_for_log = token.clone();

    tokio::spawn(async move {
        let mut offset = start;
        let mut is_first_req = true;
        let mut consecutive_empty_or_err: usize = 0;

        if let Some(resp) = initial_resp {
            let (got_bytes, outcome) =
                drain_chunk_response(resp, &tx, &mut offset, end, chunk_read_timeout).await;
            if matches!(outcome, DrainOutcome::Closed) {
                return;
            }
            if got_bytes > 0 {
                is_first_req = false;
                if let DrainOutcome::Error(err) = outcome {
                    debug!(
                        token = %token_for_log,
                        offset,
                        error = %err,
                        "initial chunk read ended early; resuming via range"
                    );
                }
            } else if let DrainOutcome::Error(err) = outcome {
                debug!(
                    token = %token_for_log,
                    offset,
                    error = %err,
                    "initial chunk yielded no bytes; retrying via range"
                );
            }
        }

        while offset <= end {
            if tx.is_closed() {
                return;
            }

            let chunk_size = if is_first_req {
                FIRST_CHUNK_BYTES
            } else {
                NEXT_CHUNK_BYTES
            };
            let chunk_end = offset.saturating_add(chunk_size - 1).min(end);

            let resp = match fetch_upstream_chunk_with_retries(
                &client,
                &entry,
                offset,
                chunk_end,
                chunk_read_timeout,
            )
            .await
            {
                Ok(r) => r,
                Err(err) => {
                    warn!(
                        token = %token_for_log,
                        offset,
                        chunk_end,
                        error = %err.message(),
                        "stream proxy chunk request failed"
                    );
                    let _ = tx
                        .send(Err(io::Error::other(err.message().to_string())))
                        .await;
                    return;
                }
            };

            let (got_bytes, outcome) =
                drain_chunk_response(resp, &tx, &mut offset, end, chunk_read_timeout).await;
            if matches!(outcome, DrainOutcome::Closed) {
                return;
            }
            let read_error = match outcome {
                DrainOutcome::Error(err) => Some(err),
                DrainOutcome::Eof | DrainOutcome::Closed => None,
            };

            if got_bytes > 0 {
                consecutive_empty_or_err = 0;
                is_first_req = false;
                if let Some(err) = read_error {
                    debug!(
                        token = %token_for_log,
                        offset,
                        error = %err,
                        "mid-chunk read interrupted; resuming next chunk from new offset"
                    );
                }
            } else {
                consecutive_empty_or_err += 1;
                if consecutive_empty_or_err > MAX_CHUNK_RETRIES {
                    let msg = read_error.unwrap_or_else(|| {
                        format!("unexpected EOF from upstream at offset {offset}")
                    });
                    warn!(token = %token_for_log, offset, error = %msg, "stream proxy aborting after repeated empty/failed chunks");
                    let _ = tx
                        .send(Err(io::Error::new(io::ErrorKind::UnexpectedEof, msg)))
                        .await;
                    return;
                }
                let backoff_ms = if consecutive_empty_or_err == 1 {
                    150
                } else {
                    400
                };
                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
            }
        }
    });

    builder
        .body(Body::from_stream(MpscByteStream { rx }))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use axum::routing::get;
    use axum::Router;
    use mpv_bridge::MockMpvEngine;
    use tokio::net::TcpListener;

    use super::*;
    use crate::auth::{AuthConfig, OriginAuthStore};
    use crate::server::{spawn_rpc_server, EngineBridgeAdapter, RpcServerConfig};
    use crate::ytdlp::YtDlpManager;

    #[test]
    fn classifies_youtube_googlevideo_vod_candidates_accurately() {
        assert!(is_youtube_chunked_proxy_candidate(
            "https://rr1---sn-abc.googlevideo.com/videoplayback?expire=123&clen=5000&mime=video%2Fwebm"
        ));
        assert!(is_youtube_chunked_proxy_candidate(
            "https://googlevideo.com/videoplayback?itag=140"
        ));

        // Reject HLS manifests, live playlists, Stremio localhost, Twitch, and non-HTTP schemes.
        assert!(!is_youtube_chunked_proxy_candidate(
            "https://manifest.googlevideo.com/api/manifest/hls_playlist/expire/123/index.m3u8"
        ));
        assert!(!is_youtube_chunked_proxy_candidate(
            "https://rr1---sn-abc.googlevideo.com/videoplayback/playlist/index.m3u8"
        ));
        assert!(!is_youtube_chunked_proxy_candidate(
            "http://127.0.0.1:11470/abcdef/0"
        ));
        assert!(!is_youtube_chunked_proxy_candidate(
            "https://video-weaver.jfk04.hls.ttvnw.net/v1/playlist/foo.m3u8"
        ));
        assert!(!is_youtube_chunked_proxy_candidate(
            "https://example.com/videoplayback?clen=100"
        ));
        assert!(!is_youtube_chunked_proxy_candidate(
            "file:///C:/videoplayback.mp4"
        ));
        assert!(!is_youtube_chunked_proxy_candidate(""));
    }

    #[test]
    fn parses_http_byte_ranges_and_rejects_invalid_or_unsatisfiable() {
        assert_eq!(parse_http_byte_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_http_byte_range("bytes=500-", 1000), Some((500, 999)));
        assert_eq!(
            parse_http_byte_range("bytes=500-5000", 1000),
            Some((500, 999))
        );
        assert_eq!(parse_http_byte_range("bytes=-200", 1000), Some((800, 999)));
        assert_eq!(parse_http_byte_range("bytes=-5000", 1000), Some((0, 999)));
        assert_eq!(parse_http_byte_range("BYTES=10-20", 1000), Some((10, 20)));

        assert_eq!(parse_http_byte_range("bytes=1000-", 1000), None);
        assert_eq!(parse_http_byte_range("bytes=50-40", 1000), None);
        assert_eq!(parse_http_byte_range("bytes=-0", 1000), None);
        assert_eq!(parse_http_byte_range("bytes=0-10, 20-30", 1000), None);
        assert_eq!(parse_http_byte_range("items=0-10", 1000), None);
        assert_eq!(parse_http_byte_range("bytes=0-10", 0), None);
    }

    #[test]
    fn extracts_query_metadata_and_evicts_oldest_entries_beyond_capacity() {
        let registry = StreamProxyRegistry::new();
        let first_tok = registry.register(
            "https://rr1.googlevideo.com/videoplayback?clen=123456&mime=video%2Fmp4".to_string(),
            BTreeMap::new(),
        );
        let first_entry = registry.get(&first_tok).expect("first entry");
        assert_eq!(first_entry.content_length, Some(123_456));
        assert_eq!(first_entry.content_type.as_deref(), Some("video/mp4"));

        let mut last_tok = first_tok;
        for i in 0..PROXY_MAX_ENTRIES + 5 {
            last_tok = registry.register(
                format!("https://rr1.googlevideo.com/videoplayback?id={i}&clen=1024"),
                BTreeMap::new(),
            );
        }
        assert_eq!(registry.len(), PROXY_MAX_ENTRIES);
        assert!(registry.get(&last_tok).is_some());
    }

    #[tokio::test]
    async fn chunked_proxy_serves_full_get_partial_range_head_416_404_and_probed_clen() {
        // 2.75 MiB deterministic payload so full GET requires 512 KiB + 1 MiB + 1 MiB + 256 KiB chunks.
        let total_size: usize = 2 * 1024 * 1024 + 768 * 1024;
        let payload = Arc::new(
            (0..total_size)
                .map(|i| (i % 251) as u8)
                .collect::<Vec<u8>>(),
        );
        let recorded_ranges: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        let mock_payload = Arc::clone(&payload);
        let mock_ranges = Arc::clone(&recorded_ranges);
        let upstream_router = Router::new().route(
            "/videoplayback",
            get(move |headers: HeaderMap| {
                let data = Arc::clone(&mock_payload);
                let ranges = Arc::clone(&mock_ranges);
                async move {
                    let range_str = headers
                        .get(header::RANGE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    if let Ok(mut g) = ranges.lock() {
                        g.push(range_str.clone());
                    }
                    let total = data.len() as u64;
                    if let Some((s, e)) = parse_http_byte_range(&range_str, total) {
                        let slice = data[s as usize..=e as usize].to_vec();
                        Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(header::CONTENT_TYPE, "video/webm")
                            .header(header::CONTENT_LENGTH, slice.len().to_string())
                            .header(header::CONTENT_RANGE, format!("bytes {s}-{e}/{total}"))
                            .body(Body::from(slice))
                            .unwrap()
                    } else {
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "video/webm")
                            .header(header::CONTENT_LENGTH, total.to_string())
                            .body(Body::from((*data).clone()))
                            .unwrap()
                    }
                }
            }),
        );

        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let _ = axum::serve(upstream_listener, upstream_router).await;
        });

        let auth_store = OriginAuthStore::in_memory(AuthConfig::default());
        let engine = Arc::new(MockMpvEngine::new());
        let bridge = Arc::new(EngineBridgeAdapter::new(engine));
        let ytdlp = Arc::new(YtDlpManager::system_only());
        let rpc = spawn_rpc_server(RpcServerConfig::for_testing(), bridge, auth_store, ytdlp)
            .await
            .unwrap();

        let proxy = rpc.stream_proxy();
        let upstream_with_clen =
            format!("http://{upstream_addr}/videoplayback?clen={total_size}&mime=video%2Fwebm");
        let token = proxy.register(upstream_with_clen, BTreeMap::new());
        let proxied_url = proxy.stream_url(&rpc.http_url(), &token);

        let client = reqwest::Client::new();

        // 1. Full GET must assemble all 5.5 MiB across multiple chunked Range requests.
        let resp = client.get(&proxied_url).send().await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok()),
            Some("bytes")
        );
        assert_eq!(resp.content_length(), Some(total_size as u64));
        let body = resp.bytes().await.unwrap();
        assert_eq!(body.len(), total_size);
        assert_eq!(body.as_ref(), payload.as_slice());

        {
            let recorded = recorded_ranges.lock().unwrap();
            assert_eq!(
                recorded.as_slice(),
                &[
                    format!("bytes=0-{}", FIRST_CHUNK_BYTES - 1),
                    format!(
                        "bytes={}-{}",
                        FIRST_CHUNK_BYTES,
                        FIRST_CHUNK_BYTES + NEXT_CHUNK_BYTES - 1
                    ),
                    format!(
                        "bytes={}-{}",
                        FIRST_CHUNK_BYTES + NEXT_CHUNK_BYTES,
                        FIRST_CHUNK_BYTES + 2 * NEXT_CHUNK_BYTES - 1
                    ),
                    format!(
                        "bytes={}-{}",
                        FIRST_CHUNK_BYTES + 2 * NEXT_CHUNK_BYTES,
                        total_size as u64 - 1
                    ),
                ]
            );
        }

        // 2. Partial Range GET spanning multiple chunks (mid-file seek).
        recorded_ranges.lock().unwrap().clear();
        let range_start = 1_000_000usize;
        let range_end = 2_200_000usize;
        let resp = client
            .get(&proxied_url)
            .header(header::RANGE, format!("bytes={range_start}-{range_end}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok()),
            Some(format!("bytes {range_start}-{range_end}/{total_size}").as_str())
        );
        let partial_body = resp.bytes().await.unwrap();
        assert_eq!(partial_body.as_ref(), &payload[range_start..=range_end]);
        assert!(recorded_ranges.lock().unwrap().len() >= 2);

        // 3. HEAD returns metadata with empty body without fetching chunks.
        recorded_ranges.lock().unwrap().clear();
        let head_resp = client.head(&proxied_url).send().await.unwrap();
        assert_eq!(head_resp.status(), reqwest::StatusCode::OK);
        assert_eq!(
            head_resp
                .headers()
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok()),
            Some(total_size.to_string().as_str())
        );
        assert!(recorded_ranges.lock().unwrap().is_empty());

        // 4. Unsatisfiable range returns 416.
        let r416 = client
            .get(&proxied_url)
            .header(header::RANGE, "bytes=99999999-")
            .send()
            .await
            .unwrap();
        assert_eq!(r416.status(), reqwest::StatusCode::RANGE_NOT_SATISFIABLE);

        // 5. Unknown token returns 404.
        let r404 = client
            .get(proxy.stream_url(&rpc.http_url(), "does-not-exist"))
            .send()
            .await
            .unwrap();
        assert_eq!(r404.status(), reqwest::StatusCode::NOT_FOUND);

        // 6. Upstream URL without `&clen=` resolves length via probe chunk and streams intact.
        let no_clen_tok = proxy.register(
            format!("http://{upstream_addr}/videoplayback"),
            BTreeMap::new(),
        );
        let no_clen_url = proxy.stream_url(&rpc.http_url(), &no_clen_tok);
        let probed_resp = client
            .get(&no_clen_url)
            .header(header::RANGE, "bytes=0-1500000")
            .send()
            .await
            .unwrap();
        assert_eq!(probed_resp.status(), reqwest::StatusCode::PARTIAL_CONTENT);
        let probed_bytes = probed_resp.bytes().await.unwrap();
        assert_eq!(probed_bytes.as_ref(), &payload[..=1_500_000]);
        assert_eq!(
            proxy.get(&no_clen_tok).and_then(|e| e.content_length),
            Some(total_size as u64)
        );

        rpc.stop().await;
        upstream_task.abort();
    }

    #[tokio::test]
    async fn proxy_surfaces_upstream_403_416_503_before_emitting_206() {
        let upstream_router = Router::new()
            .route(
                "/s403",
                get(|| async { (StatusCode::FORBIDDEN, "expired signature") }),
            )
            .route(
                "/s416",
                get(|| async {
                    Response::builder()
                        .status(StatusCode::RANGE_NOT_SATISFIABLE)
                        .header(header::CONTENT_RANGE, "bytes */500")
                        .body(Body::empty())
                        .unwrap()
                }),
            )
            .route(
                "/s503",
                get(|| async { (StatusCode::SERVICE_UNAVAILABLE, "overloaded") }),
            );

        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let _ = axum::serve(upstream_listener, upstream_router).await;
        });

        let auth_store = OriginAuthStore::in_memory(AuthConfig::default());
        let engine = Arc::new(MockMpvEngine::new());
        let bridge = Arc::new(EngineBridgeAdapter::new(engine));
        let ytdlp = Arc::new(YtDlpManager::system_only());
        let rpc = spawn_rpc_server(RpcServerConfig::for_testing(), bridge, auth_store, ytdlp)
            .await
            .unwrap();
        let proxy = rpc.stream_proxy();
        let client = reqwest::Client::new();

        for (path, expected) in [
            ("/s403", reqwest::StatusCode::FORBIDDEN),
            ("/s416", reqwest::StatusCode::RANGE_NOT_SATISFIABLE),
            ("/s503", reqwest::StatusCode::BAD_GATEWAY),
        ] {
            let tok = proxy.register(
                format!("http://{upstream_addr}{path}?clen=1000000&mime=video%2Fmp4"),
                BTreeMap::new(),
            );
            let resp = client
                .get(proxy.stream_url(&rpc.http_url(), &tok))
                .header(header::RANGE, "bytes=200000-")
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), expected, "unexpected status for {path}");
        }

        rpc.stop().await;
        upstream_task.abort();
    }

    #[tokio::test]
    async fn proxy_rejects_200_ok_on_nonzero_range_and_mismatched_content_range_start() {
        let total_size = 1_000_000usize;
        let payload = Arc::new(vec![0xABu8; total_size]);
        let p_200 = Arc::clone(&payload);
        let p_bad_cr = Arc::clone(&payload);

        let upstream_router = Router::new()
            .route(
                "/ignores-range",
                get(move || {
                    let data = Arc::clone(&p_200);
                    async move {
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "video/mp4")
                            .header(header::CONTENT_LENGTH, data.len().to_string())
                            .body(Body::from((*data).clone()))
                            .unwrap()
                    }
                }),
            )
            .route(
                "/wrong-start",
                get(move || {
                    let data = Arc::clone(&p_bad_cr);
                    async move {
                        let slice = data[..512].to_vec();
                        Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(header::CONTENT_TYPE, "video/mp4")
                            .header(header::CONTENT_LENGTH, slice.len().to_string())
                            .header(header::CONTENT_RANGE, format!("bytes 0-511/{total_size}"))
                            .body(Body::from(slice))
                            .unwrap()
                    }
                }),
            );

        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let _ = axum::serve(upstream_listener, upstream_router).await;
        });

        let auth_store = OriginAuthStore::in_memory(AuthConfig::default());
        let engine = Arc::new(MockMpvEngine::new());
        let bridge = Arc::new(EngineBridgeAdapter::new(engine));
        let ytdlp = Arc::new(YtDlpManager::system_only());
        let rpc = spawn_rpc_server(RpcServerConfig::for_testing(), bridge, auth_store, ytdlp)
            .await
            .unwrap();
        let proxy = rpc.stream_proxy();
        let client = reqwest::Client::new();

        let tok_200 = proxy.register(
            format!("http://{upstream_addr}/ignores-range?clen={total_size}"),
            BTreeMap::new(),
        );
        let r_200 = client
            .get(proxy.stream_url(&rpc.http_url(), &tok_200))
            .header(header::RANGE, "bytes=100000-200000")
            .send()
            .await
            .unwrap();
        assert_eq!(r_200.status(), reqwest::StatusCode::BAD_GATEWAY);

        // offset == 0 with 200 OK is still accepted cleanly.
        let r_zero = client
            .get(proxy.stream_url(&rpc.http_url(), &tok_200))
            .header(header::RANGE, "bytes=0-1023")
            .send()
            .await
            .unwrap();
        assert_eq!(r_zero.status(), reqwest::StatusCode::PARTIAL_CONTENT);
        assert_eq!(r_zero.bytes().await.unwrap().len(), 1024);

        let tok_bad_cr = proxy.register(
            format!("http://{upstream_addr}/wrong-start?clen={total_size}"),
            BTreeMap::new(),
        );
        let r_bad_cr = client
            .get(proxy.stream_url(&rpc.http_url(), &tok_bad_cr))
            .header(header::RANGE, "bytes=100000-200000")
            .send()
            .await
            .unwrap();
        assert_eq!(r_bad_cr.status(), reqwest::StatusCode::BAD_GATEWAY);

        // Missing Content-Range on 206 is rejected via unit test too.
        assert_eq!(
            parse_content_range_header("bytes 100-199/500"),
            Some(ParsedContentRange {
                start: 100,
                end: 199,
                total: Some(500),
            })
        );
        assert_eq!(parse_content_range_header("bytes 200-100/500"), None);
        assert_eq!(parse_content_range_header("bytes 0-500/500"), None);
        assert_eq!(parse_content_range_header("items 0-10/500"), None);

        rpc.stop().await;
        upstream_task.abort();
    }

    #[tokio::test]
    async fn proxy_handles_simultaneous_video_audio_seeks_and_rapid_abort_reseek() {
        let total_size = 2 * 1024 * 1024usize;
        let video_data = Arc::new((0..total_size).map(|i| (i % 251) as u8).collect::<Vec<_>>());
        let audio_data = Arc::new(
            (0..total_size)
                .map(|i| ((i * 7) % 251) as u8)
                .collect::<Vec<_>>(),
        );
        let v_clone = Arc::clone(&video_data);
        let a_clone = Arc::clone(&audio_data);
        let seen_video_ua = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_audio_ua = Arc::new(Mutex::new(Vec::<String>::new()));
        let v_ua = Arc::clone(&seen_video_ua);
        let a_ua = Arc::clone(&seen_audio_ua);

        let serve = |data: Arc<Vec<u8>>, uas: Arc<Mutex<Vec<String>>>, mime: &'static str| {
            move |headers: HeaderMap| {
                let data = Arc::clone(&data);
                let uas = Arc::clone(&uas);
                async move {
                    if let Some(ua) = headers
                        .get(header::USER_AGENT)
                        .and_then(|v| v.to_str().ok())
                    {
                        if let Ok(mut g) = uas.lock() {
                            g.push(ua.to_string());
                        }
                    }
                    let total = data.len() as u64;
                    let range_str = headers
                        .get(header::RANGE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let (s, e) = parse_http_byte_range(range_str, total).unwrap();
                    let slice = data[s as usize..=e as usize].to_vec();
                    Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(header::CONTENT_TYPE, mime)
                        .header(header::CONTENT_LENGTH, slice.len().to_string())
                        .header(header::CONTENT_RANGE, format!("bytes {s}-{e}/{total}"))
                        .body(Body::from(slice))
                        .unwrap()
                }
            }
        };

        let upstream_router = Router::new()
            .route("/video", get(serve(v_clone, v_ua, "video/webm")))
            .route("/audio", get(serve(a_clone, a_ua, "audio/webm")));

        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let _ = axum::serve(upstream_listener, upstream_router).await;
        });

        let auth_store = OriginAuthStore::in_memory(AuthConfig::default());
        let engine = Arc::new(MockMpvEngine::new());
        let bridge = Arc::new(EngineBridgeAdapter::new(engine));
        let ytdlp = Arc::new(YtDlpManager::system_only());
        let rpc = spawn_rpc_server(RpcServerConfig::for_testing(), bridge, auth_store, ytdlp)
            .await
            .unwrap();
        let proxy = rpc.stream_proxy();

        let mut vh = BTreeMap::new();
        vh.insert("User-Agent".to_string(), "VideoUA/1.0".to_string());
        let mut ah = BTreeMap::new();
        ah.insert("User-Agent".to_string(), "AudioUA/2.0".to_string());

        let v_tok = proxy.register(
            format!("http://{upstream_addr}/video?clen={total_size}"),
            vh,
        );
        let a_tok = proxy.register(
            format!("http://{upstream_addr}/audio?clen={total_size}"),
            ah,
        );
        let v_url = proxy.stream_url(&rpc.http_url(), &v_tok);
        let a_url = proxy.stream_url(&rpc.http_url(), &a_tok);

        let client = reqwest::Client::new();
        // Rapid abort/re-seek burst across both video and audio streams.
        for i in 0..10u64 {
            let start = (i * 150_000) as usize;
            let end = start + 700_000;
            let (vr, ar) = tokio::join!(
                client
                    .get(&v_url)
                    .header(header::RANGE, format!("bytes={start}-{end}"))
                    .send(),
                client
                    .get(&a_url)
                    .header(header::RANGE, format!("bytes={start}-{end}"))
                    .send(),
            );
            let mut vr = vr.unwrap();
            let mut ar = ar.unwrap();
            assert_eq!(vr.status(), reqwest::StatusCode::PARTIAL_CONTENT);
            assert_eq!(ar.status(), reqwest::StatusCode::PARTIAL_CONTENT);
            if i < 9 {
                // Drop mid-stream before draining to simulate rapid seek cancellation.
                let _ = vr.chunk().await;
                let _ = ar.chunk().await;
                drop(vr);
                drop(ar);
            } else {
                assert_eq!(vr.bytes().await.unwrap().as_ref(), &video_data[start..=end]);
                assert_eq!(ar.bytes().await.unwrap().as_ref(), &audio_data[start..=end]);
            }
        }

        assert!(seen_video_ua
            .lock()
            .unwrap()
            .iter()
            .all(|u| u == "VideoUA/1.0"));
        assert!(seen_audio_ua
            .lock()
            .unwrap()
            .iter()
            .all(|u| u == "AudioUA/2.0"));

        rpc.stop().await;
        upstream_task.abort();
    }

    #[tokio::test]
    async fn proxy_survives_downstream_pause_longer_than_chunk_read_timeout() {
        let total_size = 512 * 1024usize;
        let payload = Arc::new((0..total_size).map(|i| (i % 199) as u8).collect::<Vec<_>>());
        let p_clone = Arc::clone(&payload);
        let upstream_requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let req_count = Arc::clone(&upstream_requests);

        let upstream_router = Router::new().route(
            "/videoplayback",
            get(move |headers: HeaderMap| {
                let data = Arc::clone(&p_clone);
                let count = Arc::clone(&req_count);
                async move {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let total = data.len() as u64;
                    let range_str = headers
                        .get(header::RANGE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let (s, e) = parse_http_byte_range(range_str, total).unwrap();
                    let full = data[s as usize..=e as usize].to_vec();
                    let full_len = full.len();
                    let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(8);
                    tokio::spawn(async move {
                        for chunk in full.chunks(64 * 1024) {
                            if tx.send(Ok(Bytes::copy_from_slice(chunk))).await.is_err() {
                                return;
                            }
                        }
                    });
                    Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(header::CONTENT_TYPE, "video/webm")
                        .header(header::CONTENT_LENGTH, full_len.to_string())
                        .header(header::CONTENT_RANGE, format!("bytes {s}-{e}/{total}"))
                        .body(Body::from_stream(MpscByteStream { rx }))
                        .unwrap()
                }
            }),
        );

        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        let upstream_task = tokio::spawn(async move {
            let _ = axum::serve(upstream_listener, upstream_router).await;
        });

        let auth_store = OriginAuthStore::in_memory(AuthConfig::default());
        let engine = Arc::new(MockMpvEngine::new());
        let bridge = Arc::new(EngineBridgeAdapter::new(engine));
        let ytdlp = Arc::new(YtDlpManager::system_only());
        let rpc = spawn_rpc_server(RpcServerConfig::for_testing(), bridge, auth_store, ytdlp)
            .await
            .unwrap();
        let proxy = rpc.stream_proxy();
        proxy.set_chunk_read_timeout(Duration::from_millis(120));

        let tok = proxy.register(
            format!("http://{upstream_addr}/videoplayback?clen={total_size}"),
            BTreeMap::new(),
        );
        let client = reqwest::Client::new();
        let mut resp = client
            .get(proxy.stream_url(&rpc.http_url(), &tok))
            .header(header::RANGE, "bytes=0-")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::PARTIAL_CONTENT);

        let mut received = Vec::with_capacity(total_size);
        let first = resp.chunk().await.unwrap().unwrap();
        received.extend_from_slice(&first);

        // Pause reading for 3x the chunk_read_timeout; stream must finish cleanly in a single
        // upstream request without timing out while blocked on downstream backpressure.
        tokio::time::sleep(Duration::from_millis(380)).await;

        while let Some(chunk) = resp.chunk().await.unwrap() {
            received.extend_from_slice(&chunk);
        }
        assert_eq!(received, *payload);
        assert_eq!(
            upstream_requests.load(std::sync::atomic::Ordering::SeqCst),
            1
        );

        rpc.stop().await;
        upstream_task.abort();
    }
}
