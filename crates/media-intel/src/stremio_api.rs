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

const ADDON_QUERY_TIMEOUT: Duration = Duration::from_secs(6);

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

/// Resource entry in a Stremio addon manifest (either a string or a scoped object).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StremioAddonResource {
    Name(String),
    Detailed {
        name: String,
        #[serde(default)]
        types: Vec<String>,
        #[serde(rename = "idPrefixes", default)]
        id_prefixes: Option<Vec<String>>,
    },
}

/// Subset of a Stremio addon manifest needed to route stream queries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioAddonManifest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub resources: Vec<StremioAddonResource>,
    #[serde(default)]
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
    /// and its `idPrefixes` (if specified) match `imdb_id`.
    #[must_use]
    pub fn supports_series_stream(&self, imdb_id: &str) -> bool {
        let mut resource_match = false;
        let mut resource_prefixes: Option<&Vec<String>> = None;

        for resource in &self.manifest.resources {
            match resource {
                StremioAddonResource::Name(name) if name == "stream" => {
                    if self.manifest.types.iter().any(|t| t == "series") {
                        resource_match = true;
                        break;
                    }
                }
                StremioAddonResource::Detailed {
                    name,
                    types,
                    id_prefixes,
                } if name == "stream" => {
                    let type_ok = if types.is_empty() {
                        self.manifest.types.iter().any(|t| t == "series")
                    } else {
                        types.iter().any(|t| t == "series")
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

    /// Base URL for addon HTTP requests (strips trailing `/manifest.json` and `/`).
    #[must_use]
    pub fn base_url(&self) -> String {
        let trimmed = self.transport_url.trim().trim_end_matches('/');
        trimmed
            .strip_suffix("/manifest.json")
            .unwrap_or(trimmed)
            .trim_end_matches('/')
            .to_string()
    }
}

/// Normalized stream candidate returned by a Stremio addon for an episode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    #[serde(default)]
    addons: Vec<StremioAddonDescriptor>,
}

#[derive(Debug, Deserialize)]
struct RawAddonStreamResponse {
    #[serde(default)]
    streams: Vec<RawAddonStream>,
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
    #[serde(default)]
    file_idx: Option<u32>,
    #[serde(default)]
    behavior_hints: Option<RawStreamBehaviorHints>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStreamBehaviorHints {
    #[serde(default)]
    binge_group: Option<String>,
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

    /// Fetches the user's installed Stremio addons (`POST /api/addonCollectionGet`).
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

        Ok(result.addons)
    }

    /// Queries all installed series-stream addons concurrently (with a 6s per-addon timeout)
    /// and returns normalized [`StremioAddonStream`] results.
    pub async fn fetch_episode_streams(
        &self,
        addons: &[StremioAddonDescriptor],
        imdb_id: &str,
        season: u32,
        episode: u32,
    ) -> Vec<StremioAddonStream> {
        let trimmed_imdb = imdb_id.trim();
        if trimmed_imdb.is_empty() {
            return Vec::new();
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
            let addon_name = addon.manifest.name.clone();
            let url = format!("{base}/stream/series/{trimmed_imdb}:{season}:{episode}.json");
            let http = self.http.clone();

            handles.push(tokio::spawn(async move {
                let fut = async {
                    let resp = http.get(&url).send().await.ok()?;
                    if !resp.status().is_success() {
                        return None;
                    }
                    let parsed = resp.json::<RawAddonStreamResponse>().await.ok()?;
                    Some(
                        parsed
                            .streams
                            .into_iter()
                            .filter(|s| s.url.is_some() || s.info_hash.is_some())
                            .map(|s| StremioAddonStream {
                                addon_name: addon_name.clone(),
                                name: s.name,
                                title: s.title,
                                description: s.description,
                                url: s.url,
                                info_hash: s.info_hash,
                                file_idx: s.file_idx,
                                binge_group: s.behavior_hints.and_then(|bh| bh.binge_group),
                            })
                            .collect::<Vec<_>>(),
                    )
                };

                tokio::time::timeout(ADDON_QUERY_TIMEOUT, fut)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            }));
        }

        let mut out = Vec::new();
        for handle in handles {
            if let Ok(mut streams) = handle.await {
                out.append(&mut streams);
            }
        }
        out
    }
}

#[derive(Debug, Deserialize)]
struct LocalStatsResponse {
    #[serde(default)]
    files: Vec<LocalStatsFile>,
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

    /// Queries `GET /<info_hash>/stats.json`, filters to video files, and maps each file
    /// to its parsed `(season, episode)` via [`parse_release_info`].
    pub async fn fetch_torrent_files(&self, info_hash: &str) -> Result<Vec<StremioTorrentFile>> {
        let hash = info_hash.trim();
        if hash.is_empty() {
            return Ok(Vec::new());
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
        let mut files = Vec::new();
        for (pos, entry) in stats.files.into_iter().enumerate() {
            let lower = entry.name.to_ascii_lowercase();
            if !VIDEO_EXTENSIONS.iter().any(|ext| lower.ends_with(ext)) {
                continue;
            }
            let info = parse_release_info(&entry.name);
            files.push(StremioTorrentFile {
                index: entry.index.unwrap_or(pos as u32),
                name: entry.name,
                length: entry.length,
                season: info.season,
                episode: info.episode,
            });
        }
        Ok(files)
    }

    /// Ensures the torrent is registered on the local server (`POST /<info_hash>/create`)
    /// and returns the playable HTTP stream URL `http://127.0.0.1:11470/<info_hash>/<file_idx>`.
    pub async fn ensure_torrent_stream(&self, info_hash: &str, file_idx: u32) -> Result<String> {
        let hash = info_hash.trim();
        if hash.is_empty() {
            return Err(MediaIntelError::InvalidInput(
                "infoHash must not be empty".to_string(),
            ));
        }

        let create_url = format!("{}/{hash}/create", self.base_url);
        let resp = self.http.post(&create_url).json(&json!({})).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(MediaIntelError::HttpStatus {
                status: status.as_u16(),
                url: create_url,
                body,
            });
        }

        Ok(format!("{}/{hash}/{file_idx}", self.base_url))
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
}
