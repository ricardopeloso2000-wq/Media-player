//! Trakt v2 OAuth2 Device Code authentication, playback resume lookup,
//! and real-time scrobbling (`start`, `pause`, `stop`).

use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};

use crate::{MediaIntelError, Result};

/// Default Trakt API v2 base URL.
pub const TRAKT_API_BASE_URL: &str = "https://api.trakt.tv";

/// Trakt API protocol version header value.
pub const TRAKT_API_VERSION: &str = "2";

/// Configuration for [`TraktClient`].
#[derive(Debug, Clone)]
pub struct TraktConfig {
    pub client_id: String,
    pub client_secret: String,
    pub base_url: String,
    pub app_version: String,
    pub app_date: Option<String>,
    pub request_timeout: Duration,
}

impl TraktConfig {
    /// Creates a new configuration pointing at `https://api.trakt.tv`.
    pub fn new(client_id: impl Into<String>, client_secret: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            base_url: TRAKT_API_BASE_URL.to_string(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            app_date: None,
            request_timeout: Duration::from_secs(15),
        }
    }

    /// Overrides the base API URL (primarily for local test servers or proxies).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    /// Sets optional app release date metadata sent in scrobble payloads.
    pub fn with_app_date(mut self, app_date: impl Into<String>) -> Self {
        self.app_date = Some(app_date.into());
        self
    }
}

/// Response returned by `POST /oauth/device/code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraktDeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// OAuth2 bearer + refresh token payload returned by Trakt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraktToken {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: u64,
    pub refresh_token: String,
    pub scope: String,
    pub created_at: u64,
}

impl TraktToken {
    /// Returns `true` if the token has reached or passed its expiration timestamp.
    pub fn is_expired(&self, now_unix_sec: u64) -> bool {
        now_unix_sec >= self.created_at.saturating_add(self.expires_in)
    }
}

/// Single poll outcome from `POST /oauth/device/token`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraktDevicePollOutcome {
    Authorized(TraktToken),
    Pending,
    SlowDown,
    Expired,
    Denied,
}

/// External media identifiers returned by Trakt.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraktIds {
    #[serde(default)]
    pub trakt: Option<u64>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub imdb: Option<String>,
    #[serde(default)]
    pub tmdb: Option<u64>,
    #[serde(default)]
    pub tvdb: Option<u64>,
}

/// Trakt movie object.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraktMovie {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub year: Option<u32>,
    #[serde(default)]
    pub ids: TraktIds,
}

/// Trakt show object.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraktShow {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub year: Option<u32>,
    #[serde(default)]
    pub ids: TraktIds,
}

/// Trakt episode object.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraktEpisode {
    pub season: u32,
    pub number: u32,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub ids: Option<TraktIds>,
}

/// Saved playback progress item returned by `GET /sync/playback`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraktPlaybackItem {
    pub id: u64,
    pub progress: f64,
    pub paused_at: String,
    #[serde(rename = "type")]
    pub item_type: String,
    #[serde(default)]
    pub movie: Option<TraktMovie>,
    #[serde(default)]
    pub episode: Option<TraktEpisode>,
    #[serde(default)]
    pub show: Option<TraktShow>,
}

/// Scrobble lifecycle action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScrobbleAction {
    Start,
    Pause,
    Stop,
}

impl ScrobbleAction {
    fn as_path_segment(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Pause => "pause",
            Self::Stop => "stop",
        }
    }
}

/// Target movie or episode to scrobble to Trakt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TraktMediaTarget {
    Movie {
        imdb_id: String,
        title: Option<String>,
        year: Option<u32>,
    },
    Episode {
        show_imdb_id: String,
        season: u32,
        episode: u32,
        show_title: Option<String>,
    },
}

impl TraktMediaTarget {
    /// Builds a [`TraktMediaTarget`] from optional IMDb ID and episode coordinates.
    pub fn from_media_metadata(
        imdb_id: Option<&str>,
        season: Option<u32>,
        episode: Option<u32>,
        title: Option<&str>,
    ) -> Option<Self> {
        let normalized_imdb = imdb_id.map(str::trim).filter(|s| !s.is_empty())?;
        match (season, episode) {
            (Some(s), Some(e)) => Some(Self::Episode {
                show_imdb_id: normalized_imdb.to_string(),
                season: s,
                episode: e,
                show_title: title.map(str::to_string),
            }),
            _ => Some(Self::Movie {
                imdb_id: normalized_imdb.to_string(),
                title: title.map(str::to_string),
                year: None,
            }),
        }
    }
}

/// Response payload returned by `POST /scrobble/{start|pause|stop}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraktScrobbleResponse {
    #[serde(default)]
    pub id: Option<u64>,
    pub action: String,
    pub progress: f64,
    #[serde(default)]
    pub sharing: Option<serde_json::Value>,
    #[serde(default)]
    pub movie: Option<TraktMovie>,
    #[serde(default)]
    pub episode: Option<TraktEpisode>,
    #[serde(default)]
    pub show: Option<TraktShow>,
}

#[derive(Serialize)]
struct DeviceCodeRequest<'a> {
    client_id: &'a str,
}

#[derive(Serialize)]
struct DeviceTokenRequest<'a> {
    code: &'a str,
    client_id: &'a str,
    client_secret: &'a str,
}

#[derive(Serialize)]
struct RefreshTokenRequest<'a> {
    refresh_token: &'a str,
    client_id: &'a str,
    client_secret: &'a str,
    redirect_uri: &'a str,
    grant_type: &'a str,
}

#[derive(Serialize)]
struct ScrobbleMovieBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    year: Option<u32>,
    ids: ScrobbleIds<'a>,
}

#[derive(Serialize)]
struct ScrobbleShowBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    ids: ScrobbleIds<'a>,
}

#[derive(Serialize)]
struct ScrobbleEpisodeBody {
    season: u32,
    number: u32,
}

#[derive(Serialize)]
struct ScrobbleIds<'a> {
    imdb: &'a str,
}

#[derive(Serialize)]
struct ScrobbleRequestBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    movie: Option<ScrobbleMovieBody<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    show: Option<ScrobbleShowBody<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    episode: Option<ScrobbleEpisodeBody>,
    progress: f64,
    app_version: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_date: Option<&'a str>,
}

/// Async client for the Trakt v2 API.
#[derive(Debug, Clone)]
pub struct TraktClient {
    config: TraktConfig,
    http: reqwest::Client,
}

impl TraktClient {
    /// Creates a new [`TraktClient`] with a configured `reqwest::Client`.
    pub fn new(config: TraktConfig) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(config.request_timeout)
            .user_agent(format!("FloatPlay/{}", config.app_version))
            .build()?;
        Ok(Self { config, http })
    }

    /// Creates a [`TraktClient`] reusing a shared `reqwest::Client`.
    pub fn with_client(client: reqwest::Client, config: TraktConfig) -> Self {
        Self {
            config,
            http: client,
        }
    }

    /// Creates a [`TraktClient`] reusing an existing `reqwest::Client`.
    pub fn with_http_client(config: TraktConfig, http: reqwest::Client) -> Self {
        Self::with_client(http, config)
    }

    /// Returns a reference to the client's configuration.
    pub fn config(&self) -> &TraktConfig {
        &self.config
    }

    fn base_headers(&self, access_token: Option<&str>) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            HeaderName::from_static("trakt-api-version"),
            HeaderValue::from_static(TRAKT_API_VERSION),
        );
        let api_key = HeaderValue::from_str(self.config.client_id.trim())
            .map_err(|err| MediaIntelError::InvalidInput(format!("invalid client_id: {err}")))?;
        headers.insert(HeaderName::from_static("trakt-api-key"), api_key);

        if let Some(token) = access_token {
            let bearer =
                HeaderValue::from_str(&format!("Bearer {}", token.trim())).map_err(|err| {
                    MediaIntelError::Auth(format!("invalid bearer token format: {err}"))
                })?;
            headers.insert(AUTHORIZATION, bearer);
        }
        Ok(headers)
    }

    /// Initiates the OAuth2 Device Code flow (`POST /oauth/device/code`).
    pub async fn request_device_code(&self) -> Result<TraktDeviceCodeResponse> {
        if self.config.client_id.trim().is_empty() {
            return Err(MediaIntelError::InvalidInput(
                "Trakt client_id must not be empty".to_string(),
            ));
        }

        let url = format!("{}/oauth/device/code", self.config.base_url);
        let resp = self
            .http
            .post(&url)
            .headers(self.base_headers(None)?)
            .json(&DeviceCodeRequest {
                client_id: &self.config.client_id,
            })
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

        Ok(resp.json::<TraktDeviceCodeResponse>().await?)
    }

    /// Polls `POST /oauth/device/token` once and maps Trakt's status codes cleanly.
    pub async fn poll_device_token_once(
        &self,
        device_code: &str,
    ) -> Result<TraktDevicePollOutcome> {
        let url = format!("{}/oauth/device/token", self.config.base_url);
        let resp = self
            .http
            .post(&url)
            .headers(self.base_headers(None)?)
            .json(&DeviceTokenRequest {
                code: device_code,
                client_id: &self.config.client_id,
                client_secret: &self.config.client_secret,
            })
            .send()
            .await?;

        match resp.status() {
            StatusCode::OK => Ok(TraktDevicePollOutcome::Authorized(
                resp.json::<TraktToken>().await?,
            )),
            StatusCode::BAD_REQUEST => Ok(TraktDevicePollOutcome::Pending),
            StatusCode::TOO_MANY_REQUESTS => Ok(TraktDevicePollOutcome::SlowDown),
            StatusCode::GONE => Ok(TraktDevicePollOutcome::Expired),
            StatusCode::IM_A_TEAPOT => Ok(TraktDevicePollOutcome::Denied),
            StatusCode::NOT_FOUND | StatusCode::CONFLICT => {
                let code = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                Err(MediaIntelError::AuthRejected(format!(
                    "device code invalid or already used (HTTP {code}): {body}"
                )))
            }
            other => {
                let body = resp.text().await.unwrap_or_default();
                Err(MediaIntelError::HttpStatus {
                    status: other.as_u16(),
                    url,
                    body,
                })
            }
        }
    }

    /// Polls `POST /oauth/device/token` until authorization completes, is denied, or expires.
    pub async fn poll_device_token_until_authorized(
        &self,
        device: &TraktDeviceCodeResponse,
    ) -> Result<TraktToken> {
        let mut interval = Duration::from_secs(device.interval.max(1));
        let deadline = Instant::now() + Duration::from_secs(device.expires_in.max(1));

        loop {
            match self.poll_device_token_once(&device.device_code).await? {
                TraktDevicePollOutcome::Authorized(token) => return Ok(token),
                TraktDevicePollOutcome::Pending => {}
                TraktDevicePollOutcome::SlowDown => {
                    interval += Duration::from_secs(1);
                }
                TraktDevicePollOutcome::Expired => {
                    return Err(MediaIntelError::AuthRejected(
                        "Trakt device code expired".to_string(),
                    ));
                }
                TraktDevicePollOutcome::Denied => {
                    return Err(MediaIntelError::AuthRejected(
                        "Trakt authorization denied by user".to_string(),
                    ));
                }
            }

            if Instant::now() >= deadline {
                return Err(MediaIntelError::AuthRejected(
                    "Trakt device code timed out".to_string(),
                ));
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            tokio::time::sleep(interval.min(remaining)).await;
        }
    }

    /// Exchanges a refresh token for a fresh OAuth2 access token (`POST /oauth/token`).
    pub async fn refresh_access_token(&self, refresh_token: &str) -> Result<TraktToken> {
        let url = format!("{}/oauth/token", self.config.base_url);
        let resp = self
            .http
            .post(&url)
            .headers(self.base_headers(None)?)
            .json(&RefreshTokenRequest {
                refresh_token,
                client_id: &self.config.client_id,
                client_secret: &self.config.client_secret,
                redirect_uri: "urn:ietf:wg:oauth:2.0:oob",
                grant_type: "refresh_token",
            })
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

        Ok(resp.json::<TraktToken>().await?)
    }

    /// Fetches all saved playback resume items (`GET /sync/playback`).
    pub async fn get_playback_progress(
        &self,
        access_token: &str,
    ) -> Result<Vec<TraktPlaybackItem>> {
        let url = format!("{}/sync/playback", self.config.base_url);
        let resp = self
            .http
            .get(&url)
            .headers(self.base_headers(Some(access_token))?)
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

        Ok(resp.json::<Vec<TraktPlaybackItem>>().await?)
    }

    /// Finds the best matching resume entry for a movie or episode by IMDb ID.
    pub async fn find_resume_progress(
        &self,
        access_token: &str,
        imdb_id: &str,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Result<Option<TraktPlaybackItem>> {
        let items = self.get_playback_progress(access_token).await?;
        Ok(match_playback_item(items, imdb_id, season, episode))
    }

    /// Sends a scrobble event (`POST /scrobble/{start|pause|stop}`).
    pub async fn scrobble(
        &self,
        access_token: &str,
        action: ScrobbleAction,
        target: &TraktMediaTarget,
        progress_pct: f64,
    ) -> Result<TraktScrobbleResponse> {
        let clamped_progress = clamp_progress_percent(progress_pct);
        let url = format!(
            "{}/scrobble/{}",
            self.config.base_url,
            action.as_path_segment()
        );

        let body = match target {
            TraktMediaTarget::Movie {
                imdb_id,
                title,
                year,
            } => ScrobbleRequestBody {
                movie: Some(ScrobbleMovieBody {
                    title: title.as_deref(),
                    year: *year,
                    ids: ScrobbleIds { imdb: imdb_id },
                }),
                show: None,
                episode: None,
                progress: clamped_progress,
                app_version: &self.config.app_version,
                app_date: self.config.app_date.as_deref(),
            },
            TraktMediaTarget::Episode {
                show_imdb_id,
                season,
                episode,
                show_title,
            } => ScrobbleRequestBody {
                movie: None,
                show: Some(ScrobbleShowBody {
                    title: show_title.as_deref(),
                    ids: ScrobbleIds { imdb: show_imdb_id },
                }),
                episode: Some(ScrobbleEpisodeBody {
                    season: *season,
                    number: *episode,
                }),
                progress: clamped_progress,
                app_version: &self.config.app_version,
                app_date: self.config.app_date.as_deref(),
            },
        };

        let resp = self
            .http
            .post(&url)
            .headers(self.base_headers(Some(access_token))?)
            .json(&body)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(MediaIntelError::HttpStatus {
                status: status.as_u16(),
                url,
                body: text,
            });
        }

        Ok(resp.json::<TraktScrobbleResponse>().await?)
    }

    /// Convenience wrapper for `POST /scrobble/start`.
    pub async fn scrobble_start(
        &self,
        access_token: &str,
        target: &TraktMediaTarget,
        progress_pct: f64,
    ) -> Result<TraktScrobbleResponse> {
        self.scrobble(access_token, ScrobbleAction::Start, target, progress_pct)
            .await
    }

    /// Convenience wrapper for `POST /scrobble/pause`.
    pub async fn scrobble_pause(
        &self,
        access_token: &str,
        target: &TraktMediaTarget,
        progress_pct: f64,
    ) -> Result<TraktScrobbleResponse> {
        self.scrobble(access_token, ScrobbleAction::Pause, target, progress_pct)
            .await
    }

    /// Convenience wrapper for `POST /scrobble/stop`.
    pub async fn scrobble_stop(
        &self,
        access_token: &str,
        target: &TraktMediaTarget,
        progress_pct: f64,
    ) -> Result<TraktScrobbleResponse> {
        self.scrobble(access_token, ScrobbleAction::Stop, target, progress_pct)
            .await
    }
}

/// Computes playback progress percentage in `[0.0, 100.0]`.
pub fn compute_progress_percent(time_pos_sec: f64, duration_sec: f64) -> f64 {
    if !time_pos_sec.is_finite() || !duration_sec.is_finite() || duration_sec <= 0.0 {
        return 0.0;
    }
    ((time_pos_sec / duration_sec) * 100.0).clamp(0.0, 100.0)
}

/// Converts a `[0.0, 100.0]` Trakt progress percentage into playback seconds.
pub fn progress_percent_to_seconds(progress_pct: f64, duration_sec: f64) -> f64 {
    if !progress_pct.is_finite() || !duration_sec.is_finite() || duration_sec <= 0.0 {
        return 0.0;
    }
    (clamp_progress_percent(progress_pct) / 100.0) * duration_sec
}

fn clamp_progress_percent(progress_pct: f64) -> f64 {
    if progress_pct.is_finite() {
        progress_pct.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

fn match_playback_item(
    items: Vec<TraktPlaybackItem>,
    imdb_id: &str,
    season: Option<u32>,
    episode: Option<u32>,
) -> Option<TraktPlaybackItem> {
    let target_imdb = imdb_id.trim();
    if target_imdb.is_empty() {
        return None;
    }

    items.into_iter().find(|item| match (season, episode) {
        (Some(s), Some(e)) => {
            let show_matches = item
                .show
                .as_ref()
                .and_then(|sh| sh.ids.imdb.as_deref())
                .map(|id| id.eq_ignore_ascii_case(target_imdb))
                .unwrap_or(false);
            let ep_matches = item
                .episode
                .as_ref()
                .map(|ep| ep.season == s && ep.number == e)
                .unwrap_or(false);
            show_matches && ep_matches
        }
        _ => item
            .movie
            .as_ref()
            .and_then(|m| m.ids.imdb.as_deref())
            .map(|id| id.eq_ignore_ascii_case(target_imdb))
            .unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    struct MockResponse {
        status: u16,
        body: String,
    }

    async fn spawn_mock_http_server(
        responses: Vec<MockResponse>,
    ) -> (String, Arc<Mutex<Vec<RecordedRequest>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
        let recorded = Arc::new(Mutex::new(Vec::new()));

        let queue_clone = Arc::clone(&queue);
        let recorded_clone = Arc::clone(&recorded);

        tokio::spawn(async move {
            loop {
                let next_resp = { queue_clone.lock().unwrap().pop_front() };
                let Some(resp) = next_resp else {
                    break;
                };
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                recorded_clone.lock().unwrap().push(req);

                let status_text = match resp.status {
                    200 => "OK",
                    400 => "Bad Request",
                    410 => "Gone",
                    418 => "I'm a teapot",
                    429 => "Too Many Requests",
                    _ => "Status",
                };
                let raw_resp = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp.status,
                    status_text,
                    resp.body.len(),
                    resp.body
                );
                stream.write_all(raw_resp.as_bytes()).await.unwrap();
                let _ = stream.shutdown().await;
            }
        });

        (format!("http://{addr}"), recorded)
    }

    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> RecordedRequest {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut header_end = None;
        let mut content_length = 0usize;

        loop {
            let n = stream.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if header_end.is_none() {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(pos + 4);
                    let header_str = String::from_utf8_lossy(&buf[..pos]);
                    for line in header_str.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                content_length = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
            }
            if let Some(end) = header_end {
                if buf.len() >= end + content_length {
                    break;
                }
            }
        }

        let end = header_end.unwrap_or(buf.len());
        let header_str = String::from_utf8_lossy(&buf[..end]).to_string();
        let body =
            String::from_utf8_lossy(&buf[end..end.saturating_add(content_length).min(buf.len())])
                .to_string();

        let mut lines = header_str.lines();
        let first_line = lines.next().unwrap_or_default();
        let mut parts = first_line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_string();
        let path = parts.next().unwrap_or_default().to_string();
        let headers = lines
            .filter_map(|line| {
                line.split_once(':')
                    .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            })
            .collect();

        RecordedRequest {
            method,
            path,
            headers,
            body,
        }
    }

    #[test]
    fn progress_math_is_clamped_and_safe() {
        assert_eq!(compute_progress_percent(50.0, 200.0), 25.0);
        assert_eq!(compute_progress_percent(300.0, 200.0), 100.0);
        assert_eq!(compute_progress_percent(-10.0, 200.0), 0.0);
        assert_eq!(compute_progress_percent(50.0, 0.0), 0.0);
        assert_eq!(progress_percent_to_seconds(25.0, 200.0), 50.0);
        assert_eq!(progress_percent_to_seconds(120.0, 200.0), 200.0);
    }

    #[tokio::test]
    async fn device_code_flow_handles_pending_slowdown_and_authorization() {
        let (base_url, recorded) = spawn_mock_http_server(vec![
            MockResponse {
                status: 200,
                body: r#"{"device_code":"dev123","user_code":"ABCD1234","verification_url":"https://trakt.tv/activate","expires_in":300,"interval":0}"#.to_string(),
            },
            MockResponse {
                status: 400,
                body: r#"{"error":"authorization_pending"}"#.to_string(),
            },
            MockResponse {
                status: 429,
                body: r#"{"error":"slow_down"}"#.to_string(),
            },
            MockResponse {
                status: 200,
                body: r#"{"access_token":"tok_abc","token_type":"bearer","expires_in":7776000,"refresh_token":"ref_xyz","scope":"public","created_at":1700000000}"#.to_string(),
            },
        ])
        .await;

        let client =
            TraktClient::new(TraktConfig::new("cid_123", "csec_456").with_base_url(base_url))
                .unwrap();

        let code = client.request_device_code().await.unwrap();
        assert_eq!(code.user_code, "ABCD1234");
        assert_eq!(code.device_code, "dev123");

        assert_eq!(
            client
                .poll_device_token_once(&code.device_code)
                .await
                .unwrap(),
            TraktDevicePollOutcome::Pending
        );
        assert_eq!(
            client
                .poll_device_token_once(&code.device_code)
                .await
                .unwrap(),
            TraktDevicePollOutcome::SlowDown
        );
        let outcome = client
            .poll_device_token_once(&code.device_code)
            .await
            .unwrap();
        match outcome {
            TraktDevicePollOutcome::Authorized(token) => {
                assert_eq!(token.access_token, "tok_abc");
                assert_eq!(token.refresh_token, "ref_xyz");
                assert!(!token.is_expired(1_700_000_100));
                assert!(token.is_expired(1_710_000_000));
            }
            other => panic!("expected authorized token, got {other:?}"),
        }

        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[0].path, "/oauth/device/code");
        assert!(reqs[0]
            .headers
            .iter()
            .any(|(k, v)| k == "trakt-api-key" && v == "cid_123"));
        assert!(reqs[0]
            .headers
            .iter()
            .any(|(k, v)| k == "trakt-api-version" && v == "2"));
    }

    #[tokio::test]
    async fn sync_playback_and_scrobble_lifecycle() {
        let playback_json = r#"[
            {
                "id": 11,
                "progress": 42.5,
                "paused_at": "2026-11-30T10:00:00.000Z",
                "type": "episode",
                "episode": { "season": 1, "number": 3, "title": "Cat's in the Bag" },
                "show": { "title": "Breaking Bad", "year": 2008, "ids": { "imdb": "tt0903747" } }
            },
            {
                "id": 12,
                "progress": 18.0,
                "paused_at": "2026-11-30T09:00:00.000Z",
                "type": "movie",
                "movie": { "title": "Dune: Part Two", "year": 2024, "ids": { "imdb": "tt15239678" } }
            }
        ]"#;

        let scrobble_start = r#"{"id":101,"action":"start","progress":10.5}"#;
        let scrobble_pause = r#"{"id":102,"action":"pause","progress":45.0}"#;
        let scrobble_stop = r#"{"id":103,"action":"scrobble","progress":95.0}"#;

        let (base_url, recorded) = spawn_mock_http_server(vec![
            MockResponse {
                status: 200,
                body: playback_json.to_string(),
            },
            MockResponse {
                status: 200,
                body: scrobble_start.to_string(),
            },
            MockResponse {
                status: 200,
                body: scrobble_pause.to_string(),
            },
            MockResponse {
                status: 200,
                body: scrobble_stop.to_string(),
            },
        ])
        .await;

        let client =
            TraktClient::new(TraktConfig::new("cid_123", "csec_456").with_base_url(base_url))
                .unwrap();

        let resume = client
            .find_resume_progress("tok_abc", "tt0903747", Some(1), Some(3))
            .await
            .unwrap()
            .expect("matching episode resume item");
        assert!((resume.progress - 42.5).abs() < 1e-6);

        let ep_target = TraktMediaTarget::Episode {
            show_imdb_id: "tt0903747".to_string(),
            season: 1,
            episode: 3,
            show_title: Some("Breaking Bad".to_string()),
        };

        let s1 = client
            .scrobble_start("tok_abc", &ep_target, 10.5)
            .await
            .unwrap();
        assert_eq!(s1.action, "start");

        let s2 = client
            .scrobble_pause("tok_abc", &ep_target, 45.0)
            .await
            .unwrap();
        assert_eq!(s2.action, "pause");

        let s3 = client
            .scrobble_stop("tok_abc", &ep_target, 95.0)
            .await
            .unwrap();
        assert_eq!(s3.action, "scrobble");

        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs[0].method, "GET");
        assert_eq!(reqs[0].path, "/sync/playback");
        assert_eq!(reqs[1].path, "/scrobble/start");
        assert_eq!(reqs[2].path, "/scrobble/pause");
        assert_eq!(reqs[3].path, "/scrobble/stop");
        assert!(reqs[1].body.contains("\"imdb\":\"tt0903747\""));
        assert!(reqs[1].body.contains("\"season\":1"));
        assert!(reqs[1].body.contains("\"number\":3"));
        assert!(reqs[1]
            .headers
            .iter()
            .any(|(k, v)| k == "authorization" && v == "Bearer tok_abc"));
    }
}
