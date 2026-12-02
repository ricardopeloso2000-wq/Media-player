//! Async clients for Stremio Cloud API (`api.strem.io`) and Stremio Desktop's
//! local streaming server (`127.0.0.1:11470`).

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::stremio::parse_release_info;
use crate::{MediaIntelError, Result};

/// Default Stremio cloud API base URL.
pub const STREMIO_API_BASE_URL: &str = "https://api.strem.io";

/// Default Stremio Desktop local streaming server base URL.
pub const STREMIO_LOCAL_BASE_URL: &str = "http://127.0.0.1:11470";

const ADDON_QUERY_TIMEOUT: Duration = Duration::from_secs(25);

const VIDEO_EXTENSIONS: &[&str] = &[".mkv", ".mp4", ".avi", ".mov", ".webm", ".m4v", ".ts"];

/// Persisted Stremio account session (`authKey` + email, never the raw password).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioSession {
    pub auth_key: String,
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default = "default_sync_enabled")]
    pub sync_progress_enabled: bool,
}

fn default_sync_enabled() -> bool {
    true
}

/// Playback state nested inside a Stremio `libraryItem` record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StremioLibraryItemState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_watched: Option<String>,
    #[serde(default)]
    pub time_watched: u64,
    #[serde(default)]
    pub time_offset: u64,
    #[serde(default)]
    pub overall_time_watched: u64,
    #[serde(default)]
    pub times_watched: u32,
    #[serde(default)]
    pub flagged_watched: u32,
    #[serde(default)]
    pub duration: u64,
    #[serde(rename = "video_id", default, skip_serializing_if = "Option::is_none")]
    pub video_id: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Stremio `libraryItem` datastore document (`api.strem.io/api/datastoreGet` / `datastorePut`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StremioLibraryItem {
    #[serde(rename = "_id")]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster: Option<String>,
    #[serde(default)]
    pub removed: bool,
    #[serde(default)]
    pub temp: bool,
    #[serde(rename = "_ctime", default, skip_serializing_if = "Option::is_none")]
    pub ctime: Option<String>,
    #[serde(rename = "_mtime", default, skip_serializing_if = "Option::is_none")]
    pub mtime: Option<String>,
    #[serde(default)]
    pub state: StremioLibraryItemState,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

/// Resource entry in a Stremio addon manifest (either a string or a scoped object).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StremioAddonResource {
    Name(String),
    Detailed {
        name: String,
        #[serde(default, deserialize_with = "deserialize_null_default")]
        types: Vec<String>,
        #[serde(rename = "idPrefixes", default)]
        id_prefixes: Option<Vec<String>>,
    },
    Unknown(serde_json::Value),
}

/// Subset of a Stremio addon manifest needed to route stream queries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioAddonManifest {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub resources: Vec<StremioAddonResource>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub types: Vec<String>,
    #[serde(default)]
    pub id_prefixes: Option<Vec<String>>,
}

/// Installed Stremio addon descriptor returned by `addonCollectionGet`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioAddonDescriptor {
    pub transport_url: String,
    #[serde(default)]
    pub transport_name: Option<String>,
    pub manifest: StremioAddonManifest,
}

impl StremioAddonDescriptor {
    /// Returns `true` when this addon declares support for `"stream"` on `"series"`
    /// (or `"anime"` for `kitsu:` IDs) and its `idPrefixes` (if specified) match `imdb_id`.
    #[must_use]
    pub fn supports_series_stream(&self, imdb_id: &str) -> bool {
        let is_kitsu = imdb_id.trim().to_ascii_lowercase().starts_with("kitsu:");
        let matches_type = |t: &str| {
            t.eq_ignore_ascii_case("series") || (is_kitsu && t.eq_ignore_ascii_case("anime"))
        };

        let mut resource_match = false;
        let mut resource_prefixes: Option<&Vec<String>> = None;

        for resource in &self.manifest.resources {
            match resource {
                StremioAddonResource::Name(name)
                    if name.eq_ignore_ascii_case("stream")
                        || name.eq_ignore_ascii_case("streams") =>
                {
                    if self.manifest.types.iter().any(|t| matches_type(t)) {
                        resource_match = true;
                        break;
                    }
                }
                StremioAddonResource::Detailed {
                    name,
                    types,
                    id_prefixes,
                } if name.eq_ignore_ascii_case("stream")
                    || name.eq_ignore_ascii_case("streams") =>
                {
                    let type_ok = if types.is_empty() {
                        self.manifest.types.iter().any(|t| matches_type(t))
                    } else {
                        types.iter().any(|t| matches_type(t))
                    };
                    if type_ok {
                        resource_match = true;
                        resource_prefixes = id_prefixes.as_ref();
                        break;
                    }
                }
                _ => {}
            }
        }

        if !resource_match {
            return false;
        }

        let prefixes = resource_prefixes.or(self.manifest.id_prefixes.as_ref());
        match prefixes {
            Some(list) if !list.is_empty() => list.iter().any(|p| imdb_id.starts_with(p)),
            _ => true,
        }
    }

    /// Base URL for addon HTTP requests (normalizes `stremio://` -> `https://` and strips `/manifest.json`).
    #[must_use]
    pub fn base_url(&self) -> String {
        let trimmed = self.transport_url.trim().trim_end_matches('/');
        let normalized = if let Some(rest) = trimmed
            .strip_prefix("stremio://")
            .or_else(|| trimmed.strip_prefix("STREMIO://"))
        {
            format!("https://{rest}")
        } else {
            trimmed.to_string()
        };
        normalized
            .strip_suffix("/manifest.json")
            .unwrap_or(&normalized)
            .trim_end_matches('/')
            .to_string()
    }
}

/// Normalized stream candidate returned by a Stremio addon for an episode.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioAddonStream {
    pub addon_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_idx: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binge_group: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_headers: Option<BTreeMap<String, String>>,
}

/// Aggregated result and non-fatal per-addon errors returned by [`StremioApiClient::fetch_episode_streams_with_report`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StremioAddonQueryReport {
    pub streams: Vec<StremioAddonStream>,
    pub queried_addons: usize,
    pub errors: Vec<String>,
}

/// Video file inside an active torrent on Stremio's local streaming server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioTorrentFile {
    pub index: u32,
    pub name: String,
    pub length: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(bound(deserialize = "T: serde::Deserialize<'de>"))]
struct StremioApiEnvelope<T> {
    #[serde(default)]
    result: Option<T>,
    #[serde(default)]
    error: Option<StremioApiErrorBody>,
}

#[derive(Debug, Deserialize)]
struct StremioApiErrorBody {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    code: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StremioLoginResult {
    auth_key: String,
    user: StremioUserBody,
}

#[derive(Debug, Deserialize)]
struct StremioUserBody {
    #[serde(rename = "_id", default)]
    id: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StremioAddonCollectionResult {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    addons: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct RawAddonStreamResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    streams: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAddonStream {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    info_hash: Option<String>,
    #[serde(default, deserialize_with = "deserialize_flexible_u32_opt")]
    file_idx: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    sources: Vec<String>,
    #[serde(default)]
    behavior_hints: Option<RawStreamBehaviorHints>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStreamBehaviorHints {
    #[serde(default)]
    binge_group: Option<String>,
    #[serde(default)]
    proxy_headers: Option<RawStreamProxyHeaders>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStreamProxyHeaders {
    #[serde(default)]
    request: Option<BTreeMap<String, String>>,
}

fn deserialize_flexible_u32_opt<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match opt {
        Some(serde_json::Value::Number(n)) => n.as_u64().and_then(|v| u32::try_from(v).ok()),
        Some(serde_json::Value::String(s)) => s.trim().parse::<u32>().ok(),
        _ => None,
    })
}

fn parse_magnet_btih(magnet_url: &str) -> Option<(String, Vec<String>)> {
    let trimmed = magnet_url.trim();
    if !trimmed.to_ascii_lowercase().starts_with("magnet:") {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    let mut info_hash = None;
    let mut sources = Vec::new();
    for (k, v) in parsed.query_pairs() {
        if k.eq_ignore_ascii_case("xt") {
            if let Some(hash) = v
                .trim()
                .strip_prefix("urn:btih:")
                .or_else(|| v.trim().strip_prefix("URN:BTIH:"))
            {
                let clean = hash.trim().to_ascii_lowercase();
                if !clean.is_empty() {
                    info_hash = Some(clean);
                }
            }
        } else if k.eq_ignore_ascii_case("tr") && !v.trim().is_empty() {
            sources.push(format!("tracker:{}", v.trim()));
        }
    }
    info_hash.map(|h| (h, sources))
}

fn normalize_raw_stream(
    addon_name: &str,
    raw_val: serde_json::Value,
) -> Option<StremioAddonStream> {
    let s: RawAddonStream = serde_json::from_value(raw_val).ok()?;
    let mut url = s
        .url
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty());
    let mut info_hash = s
        .info_hash
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty());
    let mut sources = s
        .sources
        .into_iter()
        .map(|src| src.trim().to_string())
        .filter(|src| !src.is_empty())
        .collect::<Vec<_>>();

    if let Some(ref raw_url) = url {
        if let Some((mag_hash, mag_sources)) = parse_magnet_btih(raw_url) {
            if info_hash.is_none() {
                info_hash = Some(mag_hash);
            }
            if sources.is_empty() {
                sources = mag_sources;
            }
            url = None;
        }
    }

    if url.is_none() && info_hash.is_none() {
        return None;
    }

    let (binge_group, proxy_headers) = match s.behavior_hints {
        Some(bh) => {
            let headers = bh
                .proxy_headers
                .and_then(|ph| ph.request)
                .filter(|map| !map.is_empty());
            (bh.binge_group, headers)
        }
        None => (None, None),
    };

    Some(StremioAddonStream {
        addon_name: addon_name.to_string(),
        name: s.name,
        title: s.title,
        description: s.description,
        url,
        info_hash,
        file_idx: s.file_idx,
        binge_group,
        sources,
        proxy_headers,
    })
}

/// Async client for `https://api.strem.io` cloud sync and addon collection endpoints.
#[derive(Debug, Clone)]
pub struct StremioApiClient {
    base_url: String,
    http: reqwest::Client,
}

impl StremioApiClient {
    /// Creates a client pointing at `https://api.strem.io`.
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
            base_url: STREMIO_API_BASE_URL.to_string(),
            http: client,
        }
    }

    /// Creates a client with a custom base URL (for tests).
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

    async fn post_api<T: for<'de> Deserialize<'de>>(
        &self,
        endpoint: &str,
        body: &serde_json::Value,
    ) -> Result<T> {
        let url = format!("{}/api/{}", self.base_url, endpoint.trim_start_matches('/'));
        let resp = self.http.post(&url).json(body).send().await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(MediaIntelError::HttpStatus {
                status: status.as_u16(),
                url,
                body: text,
            });
        }

        let env: StremioApiEnvelope<T> = serde_json::from_str(&text)?;
        if let Some(err) = env.error {
            let msg = err
                .message
                .unwrap_or_else(|| "Stremio API error".to_string());
            if let Some(code) = err.code {
                return Err(MediaIntelError::Auth(format!("{msg} (code {code})")));
            }
            return Err(MediaIntelError::Auth(msg));
        }

        env.result.ok_or_else(|| {
            MediaIntelError::Parse(format!(
                "missing result field in Stremio response from {url}"
            ))
        })
    }

    /// Authenticates with email and password (`POST /api/login`) and returns a [`StremioSession`].
    pub async fn login(&self, email: &str, password: &str) -> Result<StremioSession> {
        let trimmed_email = email.trim();
        if trimmed_email.is_empty() || password.is_empty() {
            return Err(MediaIntelError::InvalidInput(
                "email and password are required".to_string(),
            ));
        }
        let result: StremioLoginResult = self
            .post_api(
                "login",
                &json!({
                    "type": "Auth",
                    "email": trimmed_email,
                    "password": password,
                }),
            )
            .await?;

        Ok(StremioSession {
            auth_key: result.auth_key,
            email: result
                .user
                .email
                .unwrap_or_else(|| trimmed_email.to_string()),
            user_id: result.user.id,
            sync_progress_enabled: true,
        })
    }

    /// Validates an existing `authKey` via `POST /api/getUser`.
    pub async fn validate_auth_key(&self, auth_key: &str) -> Result<StremioSession> {
        let trimmed = auth_key.trim();
        if trimmed.is_empty() {
            return Err(MediaIntelError::InvalidInput(
                "authKey must not be empty".to_string(),
            ));
        }
        let user: StremioUserBody = self
            .post_api(
                "getUser",
                &json!({
                    "type": "GetUser",
                    "authKey": trimmed,
                }),
            )
            .await?;

        Ok(StremioSession {
            auth_key: trimmed.to_string(),
            email: user.email.unwrap_or_else(|| "Stremio User".to_string()),
            user_id: user.id,
            sync_progress_enabled: true,
        })
    }

    /// Fetches a single `libraryItem` by IMDb ID (`POST /api/datastoreGet`).
    pub async fn get_library_item(
        &self,
        auth_key: &str,
        imdb_id: &str,
    ) -> Result<Option<StremioLibraryItem>> {
        let trimmed_id = imdb_id.trim();
        if auth_key.trim().is_empty() || trimmed_id.is_empty() {
            return Ok(None);
        }

        let items: Vec<StremioLibraryItem> = self
            .post_api(
                "datastoreGet",
                &json!({
                    "authKey": auth_key.trim(),
                    "collection": "libraryItem",
                    "ids": [trimmed_id],
                    "all": false,
                }),
            )
            .await?;

        Ok(items.into_iter().find(|item| !item.removed))
    }

    /// Writes updated playback progress back to Stremio (`POST /api/datastorePut`).
    pub async fn put_library_progress(
        &self,
        auth_key: &str,
        item: &StremioLibraryItem,
    ) -> Result<()> {
        if auth_key.trim().is_empty() {
            return Err(MediaIntelError::InvalidInput(
                "authKey must not be empty".to_string(),
            ));
        }

        let _res: serde_json::Value = self
            .post_api(
                "datastorePut",
                &json!({
                    "authKey": auth_key.trim(),
                    "collection": "libraryItem",
                    "changes": [item],
                }),
            )
            .await?;
        Ok(())
    }

    /// Fetches the user's installed Stremio addons (`POST /api/addonCollectionGet`),
    /// resiliently skipping individual malformed addon entries rather than failing the whole list.
    pub async fn get_addon_collection(
        &self,
        auth_key: &str,
    ) -> Result<Vec<StremioAddonDescriptor>> {
        if auth_key.trim().is_empty() {
            return Ok(Vec::new());
        }

        let result: StremioAddonCollectionResult = self
            .post_api(
                "addonCollectionGet",
                &json!({
                    "type": "AddonCollectionGet",
                    "authKey": auth_key.trim(),
                    "update": true,
                }),
            )
            .await?;

        let mut parsed = Vec::with_capacity(result.addons.len());
        for raw_addon in result.addons {
            if let Ok(desc) = serde_json::from_value::<StremioAddonDescriptor>(raw_addon) {
                parsed.push(desc);
            }
        }
        Ok(parsed)
    }

    /// Fetches and validates an external Stremio addon `manifest.json` URL (e.g. Torrentio)
    /// into a [`StremioAddonDescriptor`].
    pub async fn fetch_addon_descriptor(
        &self,
        manifest_url: &str,
    ) -> Result<StremioAddonDescriptor> {
        let normalized = crate::profiles::normalize_stremio_addon_url(manifest_url)?;
        let resp = self
            .http
            .get(&normalized)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(MediaIntelError::HttpStatus {
                status: status.as_u16(),
                url: normalized,
                body: text,
            });
        }
        let manifest: StremioAddonManifest = serde_json::from_str(&text)?;
        let transport_name = (!manifest.name.trim().is_empty()).then(|| manifest.name.clone());
        Ok(StremioAddonDescriptor {
            transport_url: normalized,
            transport_name,
            manifest,
        })
    }

    /// Queries all installed series-stream addons concurrently (with a 15s per-addon timeout)
    /// and returns normalized [`StremioAddonStream`] results plus per-addon diagnostic errors.
    pub async fn fetch_episode_streams_with_report(
        &self,
        addons: &[StremioAddonDescriptor],
        imdb_id: &str,
        season: u32,
        episode: u32,
    ) -> StremioAddonQueryReport {
        let trimmed_imdb = imdb_id.trim();
        if trimmed_imdb.is_empty() {
            return StremioAddonQueryReport::default();
        }

        let mut handles = Vec::new();
        for addon in addons {
            if !addon.supports_series_stream(trimmed_imdb) {
                continue;
            }
            let base = addon.base_url();
            if base.is_empty() {
                continue;
            }
            let addon_name = if addon.manifest.name.trim().is_empty() {
                addon.transport_name.clone().unwrap_or_else(|| base.clone())
            } else {
                addon.manifest.name.clone()
            };
            let url = format!("{base}/stream/series/{trimmed_imdb}:{season}:{episode}.json");
            let http = self.http.clone();

            handles.push(tokio::spawn(async move {
                let fut = async {
                    let resp = http
                        .get(&url)
                        .timeout(ADDON_QUERY_TIMEOUT)
                        .header(reqwest::header::ACCEPT, "application/json")
                        .send()
                        .await
                        .map_err(|e| {
                            if e.is_timeout() {
                                format!(
                                    "{addon_name}: timed out after {}s",
                                    ADDON_QUERY_TIMEOUT.as_secs()
                                )
                            } else {
                                format!("{addon_name}: {e}")
                            }
                        })?;
                    let status = resp.status();
                    if !status.is_success() {
                        return Err(format!("{addon_name}: HTTP {}", status.as_u16()));
                    }
                    let text = resp
                        .text()
                        .await
                        .map_err(|e| format!("{addon_name}: {e}"))?;
                    let parsed: RawAddonStreamResponse = serde_json::from_str(&text)
                        .map_err(|e| format!("{addon_name}: invalid JSON ({e})"))?;
                    Ok(parsed
                        .streams
                        .into_iter()
                        .filter_map(|raw_val| normalize_raw_stream(&addon_name, raw_val))
                        .collect::<Vec<_>>())
                };

                match tokio::time::timeout(ADDON_QUERY_TIMEOUT, fut).await {
                    Ok(res) => res,
                    Err(_) => Err(format!(
                        "{addon_name}: request timed out after {}s",
                        ADDON_QUERY_TIMEOUT.as_secs()
                    )),
                }
            }));
        }

        let queried_addons = handles.len();
        let mut out = Vec::new();
        let mut errors = Vec::new();
        for handle in handles {
            match handle.await {
                Ok(Ok(mut streams)) => out.append(&mut streams),
                Ok(Err(err)) => errors.push(err),
                Err(join_err) => errors.push(format!("addon task failed: {join_err}")),
            }
        }
        StremioAddonQueryReport {
            streams: out,
            queried_addons,
            errors,
        }
    }

    /// Queries all installed series-stream addons concurrently and returns normalized [`StremioAddonStream`] results.
    pub async fn fetch_episode_streams(
        &self,
        addons: &[StremioAddonDescriptor],
        imdb_id: &str,
        season: u32,
        episode: u32,
    ) -> Vec<StremioAddonStream> {
        self.fetch_episode_streams_with_report(addons, imdb_id, season, episode)
            .await
            .streams
    }
}

#[derive(Debug, Deserialize)]
struct LocalStatsResponse {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    files: Vec<LocalStatsFile>,
}

/// Top-level torrent metadata plus parsed video files from Stremio's `/<info_hash>/stats.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioTorrentStats {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub files: Vec<StremioTorrentFile>,
}

#[derive(Debug, Deserialize)]
struct LocalStatsFile {
    #[serde(default)]
    index: Option<u32>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    length: u64,
}

/// Async client for Stremio Desktop's local streaming server (`http://127.0.0.1:11470`).
#[derive(Debug, Clone)]
pub struct StremioLocalServerClient {
    base_url: String,
    http: reqwest::Client,
}

impl StremioLocalServerClient {
    /// Creates a client pointing at `http://127.0.0.1:11470`.
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent(format!("FloatPlay/{}", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self::with_client(http))
    }

    /// Creates a client reusing a shared `reqwest::Client`.
    pub fn with_client(client: reqwest::Client) -> Self {
        Self {
            base_url: STREMIO_LOCAL_BASE_URL.to_string(),
            http: client,
        }
    }

    /// Creates a client with a custom base URL (for tests).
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

    /// Returns the base URL of the local Stremio server.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Queries `GET /<info_hash>/stats.json`, returning the torrent's top-level name and
    /// all video files mapped to `(season, episode)` via [`parse_release_info`].
    pub async fn fetch_torrent_stats(&self, info_hash: &str) -> Result<StremioTorrentStats> {
        let hash = info_hash.trim();
        if hash.is_empty() {
            return Ok(StremioTorrentStats::default());
        }

        let url = format!("{}/{hash}/stats.json", self.base_url);
        let resp = self.http.get(&url).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(MediaIntelError::HttpStatus {
                status: status.as_u16(),
                url,
                body,
            });
        }

        let stats: LocalStatsResponse = resp.json().await?;
        let torrent_name = stats
            .name
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty());

        let mut files = Vec::new();
        for (pos, entry) in stats.files.into_iter().enumerate() {
            let lower = entry.name.to_ascii_lowercase();
            if !VIDEO_EXTENSIONS.iter().any(|ext| lower.ends_with(ext)) {
                continue;
            }
            let mut info = parse_release_info(&entry.name);
            if info.season.is_none() || info.episode.is_none() {
                if let Some(ref t_name) = torrent_name {
                    let combined = parse_release_info(&format!("{t_name}/{}", entry.name));
                    if info.season.is_none() {
                        info.season = combined.season;
                    }
                    if info.episode.is_none() {
                        info.episode = combined.episode;
                    }
                }
            }
            files.push(StremioTorrentFile {
                index: entry.index.unwrap_or(pos as u32),
                name: entry.name,
                length: entry.length,
                season: info.season,
                episode: info.episode,
            });
        }
        Ok(StremioTorrentStats {
            name: torrent_name,
            files,
        })
    }

    /// Queries `GET /<info_hash>/stats.json`, filters to video files, and maps each file
    /// to its parsed `(season, episode)` via [`parse_release_info`].
    pub async fn fetch_torrent_files(&self, info_hash: &str) -> Result<Vec<StremioTorrentFile>> {
        Ok(self.fetch_torrent_stats(info_hash).await?.files)
    }

    /// Ensures the torrent is registered on the local server (`POST /<info_hash>/create`)
    /// and returns the playable HTTP stream URL `http://127.0.0.1:11470/<info_hash>/<file_idx>`.
    pub async fn ensure_torrent_stream(&self, info_hash: &str, file_idx: u32) -> Result<String> {
        self.ensure_torrent_stream_with_options(info_hash, Some(file_idx), &[], None, None)
            .await
    }

    /// Registers a torrent on Stremio Desktop's local server (forwarding addon tracker `sources`
    /// when supplied) and resolves the matching episode `file_idx` via `/stats.json` when omitted.
    pub async fn ensure_torrent_stream_with_options(
        &self,
        info_hash: &str,
        file_idx: Option<u32>,
        sources: &[String],
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Result<String> {
        let hash = info_hash.trim().to_ascii_lowercase();
        if hash.is_empty() {
            return Err(MediaIntelError::InvalidInput(
                "infoHash must not be empty".to_string(),
            ));
        }

        let create_url = format!("{}/{hash}/create", self.base_url);
        let body = if sources.is_empty() {
            json!({ "torrent": { "infoHash": hash } })
        } else {
            json!({
                "torrent": { "infoHash": hash },
                "peerSearch": {
                    "sources": sources,
                    "min": 40,
                    "max": 200,
                }
            })
        };

        let resp = self.http.post(&create_url).json(&body).send().await.map_err(|err| {
            if err.is_connect() {
                MediaIntelError::InvalidInput(format!(
                    "Stremio Desktop streaming server is not reachable at {}. Start Stremio Desktop to play P2P torrent streams, or pick a Debrid/HTTP stream.",
                    self.base_url
                ))
            } else {
                MediaIntelError::Http(err)
            }
        })?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(MediaIntelError::HttpStatus {
                status: status.as_u16(),
                url: create_url,
                body,
            });
        }

        let resolved_idx = match file_idx {
            Some(idx) => idx,
            None => {
                if let Ok(files) = self.fetch_torrent_files(&hash).await {
                    files
                        .iter()
                        .find(|f| {
                            season.is_some()
                                && episode.is_some()
                                && f.season == season
                                && f.episode == episode
                        })
                        .or_else(|| files.iter().max_by_key(|f| f.length))
                        .map(|f| f.index)
                        .unwrap_or(0)
                } else {
                    0
                }
            }
        };

        Ok(format!("{}/{hash}/{resolved_idx}", self.base_url))
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn stremio_api_client_login_library_and_addons_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);

                let body = if req.contains("POST /api/login") {
                    r#"{"result":{"authKey":"key-123","user":{"_id":"u1","email":"fan@example.com"}}}"#
                } else if req.contains("POST /api/datastoreGet") {
                    r#"{"result":[{"_id":"tt0944947","name":"Game of Thrones","type":"series","state":{"timeOffset":425000,"duration":3300000,"video_id":"tt0944947:1:2","timeWatched":425000}}]}"#
                } else if req.contains("POST /api/datastorePut") {
                    assert!(req.contains("tt0944947:1:2"));
                    r#"{"result":{"success":true}}"#
                } else if req.contains("POST /api/addonCollectionGet") {
                    r#"{"result":{"addons":[{"transportUrl":"https://torrentio.example/manifest.json","manifest":{"id":"torrentio","name":"Torrentio","resources":["stream"],"types":["movie","series"],"idPrefixes":["tt"]}}]}}"#
                } else {
                    "{}"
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

        let client = StremioApiClient::with_base_url(format!("http://{addr}")).unwrap();
        let session = client.login("fan@example.com", "secret").await.unwrap();
        assert_eq!(session.auth_key, "key-123");
        assert_eq!(session.email, "fan@example.com");
        assert!(session.sync_progress_enabled);

        let item = client
            .get_library_item(&session.auth_key, "tt0944947")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.state.time_offset, 425_000);
        assert_eq!(item.state.video_id.as_deref(), Some("tt0944947:1:2"));

        client
            .put_library_progress(&session.auth_key, &item)
            .await
            .unwrap();

        let addons = client
            .get_addon_collection(&session.auth_key)
            .await
            .unwrap();
        assert_eq!(addons.len(), 1);
        assert!(addons[0].supports_series_stream("tt0944947"));
        assert!(!addons[0].supports_series_stream("kitsu:123"));
    }

    #[tokio::test]
    async fn fetch_episode_streams_merges_addons_and_ignores_errors() {
        let ok_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ok_addr = ok_listener.local_addr().unwrap();

        let err_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let err_addr = err_listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (mut stream, _) = ok_listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.contains("GET /stream/series/tt0944947:1:3.json"));
            let body = r#"{"streams":[{"name":"Torrentio\n1080p","title":"Show.S01E03.1080p.mkv","infoHash":"abcd1234","fileIdx":2,"behaviorHints":{"bingeGroup":"group-1"}},{"name":"Direct","url":"https://cdn.example/s01e03.mp4"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        });

        tokio::spawn(async move {
            let (mut stream, _) = err_listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await.unwrap();
            let resp = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            stream.write_all(resp.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        });

        let addons = vec![
            StremioAddonDescriptor {
                transport_url: format!("http://{ok_addr}/manifest.json"),
                transport_name: None,
                manifest: StremioAddonManifest {
                    id: "addon-ok".to_string(),
                    name: "Torrentio".to_string(),
                    resources: vec![StremioAddonResource::Name("stream".to_string())],
                    types: vec!["series".to_string()],
                    id_prefixes: Some(vec!["tt".to_string()]),
                },
            },
            StremioAddonDescriptor {
                transport_url: format!("http://{err_addr}/manifest.json"),
                transport_name: None,
                manifest: StremioAddonManifest {
                    id: "addon-err".to_string(),
                    name: "BrokenAddon".to_string(),
                    resources: vec![StremioAddonResource::Name("stream".to_string())],
                    types: vec!["series".to_string()],
                    id_prefixes: None,
                },
            },
        ];

        let client = StremioApiClient::new().unwrap();
        let streams = client
            .fetch_episode_streams(&addons, "tt0944947", 1, 3)
            .await;
        assert_eq!(streams.len(), 2);
        assert_eq!(streams[0].addon_name, "Torrentio");
        assert_eq!(streams[0].info_hash.as_deref(), Some("abcd1234"));
        assert_eq!(streams[0].file_idx, Some(2));
        assert_eq!(streams[0].binge_group.as_deref(), Some("group-1"));
        assert_eq!(
            streams[1].url.as_deref(),
            Some("https://cdn.example/s01e03.mp4")
        );
    }

    #[tokio::test]
    async fn local_server_client_maps_stats_files_to_season_episode() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.contains("GET /deadbeef/stats.json") {
                    r#"{"files":[{"index":0,"name":"Show.S01E01.1080p.mkv","length":1000},{"index":1,"name":"Show.S01E02.1080p.mkv","length":1200},{"index":2,"name":"ReadMe.txt","length":50}]}"#
                } else {
                    assert!(req.contains("POST /deadbeef/create"));
                    r#"{"infoHash":"deadbeef"}"#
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

        let client = StremioLocalServerClient::with_base_url(format!("http://{addr}")).unwrap();
        let files = client.fetch_torrent_files("deadbeef").await.unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].index, 0);
        assert_eq!(files[0].season, Some(1));
        assert_eq!(files[0].episode, Some(1));
        assert_eq!(files[1].index, 1);
        assert_eq!(files[1].season, Some(1));
        assert_eq!(files[1].episode, Some(2));

        let url = client.ensure_torrent_stream("deadbeef", 1).await.unwrap();
        assert_eq!(url, format!("http://{addr}/deadbeef/1"));
    }

    #[tokio::test]
    async fn addon_collection_and_streams_tolerate_quirks_and_resolve_missing_file_idx() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);

                let body = if req.contains("POST /api/addonCollectionGet") {
                    format!(
                        r#"{{"result":{{"addons":[{{"invalidAddon":true}},{{"transportUrl":"stremio://broken.invalid"}},{{"transportUrl":"http://{addr}/torrentio/manifest.json","manifest":{{"id":"com.stremio.torrentio.addon","name":"Torrentio","resources":[{{"name":"stream","types":["movie","series"],"idPrefixes":["tt"]}}],"types":null,"idPrefixes":null}}}}]}}}}"#
                    )
                } else if req.contains("GET /torrentio/stream/series/tt0944947:1:2.json") {
                    r#"{"streams":[{"fileIdx":"not-a-number"},{"name":"Torrentio\n1080p","infoHash":"DEADBEEF","fileIdx":"1","sources":["tracker:udp://tracker.opentrackr.org:1337/announce"],"behaviorHints":{"bingeGroup":"torrentio|abc"}}]}"#.to_string()
                } else if req.contains("POST /deadbeef/create") {
                    assert!(req.contains("tracker.opentrackr.org"));
                    r#"{"infoHash":"deadbeef"}"#.to_string()
                } else if req.contains("GET /deadbeef/stats.json") {
                    r#"{"files":[{"index":0,"name":"ReadMe.txt","length":50},{"index":3,"name":"Show.S01E02.mkv","length":1500}]}"#.to_string()
                } else {
                    "{}".to_string()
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

        let api = StremioApiClient::with_base_url(format!("http://{addr}")).unwrap();
        let addons = api.get_addon_collection("auth-ok").await.unwrap();
        assert_eq!(addons.len(), 1);
        assert_eq!(addons[0].manifest.name, "Torrentio");

        let report = api
            .fetch_episode_streams_with_report(&addons, "tt0944947", 1, 2)
            .await;
        assert_eq!(report.queried_addons, 1);
        assert!(report.errors.is_empty());
        assert_eq!(report.streams.len(), 1);
        assert_eq!(report.streams[0].info_hash.as_deref(), Some("deadbeef"));
        assert_eq!(report.streams[0].file_idx, Some(1));
        assert_eq!(
            report.streams[0].sources,
            vec!["tracker:udp://tracker.opentrackr.org:1337/announce"]
        );

        let local = StremioLocalServerClient::with_base_url(format!("http://{addr}")).unwrap();
        let url = local
            .ensure_torrent_stream_with_options(
                "DEADBEEF",
                None,
                &report.streams[0].sources,
                Some(1),
                Some(2),
            )
            .await
            .unwrap();
        assert_eq!(url, format!("http://{addr}/deadbeef/3"));
    }

    #[ignore = "requires network access to torrentio.strem.fun"]
    #[tokio::test]
    async fn live_torrentio_manifest_and_episode_streams_smoke_test() {
        let client = StremioApiClient::new().unwrap();
        let manifest: StremioAddonManifest = client
            .http
            .get("https://torrentio.strem.fun/manifest.json")
            .send()
            .await
            .expect("GET torrentio manifest")
            .json()
            .await
            .expect("parse torrentio manifest");

        let descriptor = StremioAddonDescriptor {
            transport_url: "https://torrentio.strem.fun/manifest.json".to_string(),
            transport_name: None,
            manifest,
        };
        assert!(descriptor.supports_series_stream("tt0944947"));

        let streams = client
            .fetch_episode_streams(&[descriptor], "tt0944947", 1, 1)
            .await;
        eprintln!("[torrentio-smoke] fetched {} streams", streams.len());
        assert!(!streams.is_empty(), "expected non-empty Torrentio streams");
    }
}
