//! Async clients for Stremio Cloud API (`api.strem.io`) and Stremio Desktop's
//! local streaming server (`127.0.0.1:11470`).

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::stremio::{
    encode_path_param, fuzzy_series_title_score, parse_release_info, CinemetaMeta,
    CinemetaSeriesMeta,
};
use crate::{MediaIntelError, Result};

/// Default Stremio cloud API base URL.
pub const STREMIO_API_BASE_URL: &str = "https://api.strem.io";

/// Default Stremio Desktop local streaming server base URL.
pub const STREMIO_LOCAL_BASE_URL: &str = "http://127.0.0.1:11470";

/// Per-addon stream query timeout (`8s`) so slow/unreachable addons don't stall episode expansion.
pub const ADDON_QUERY_TIMEOUT: Duration = Duration::from_secs(8);

/// Per-addon metadata lookup timeout (`6s`).
pub const ADDON_META_TIMEOUT: Duration = Duration::from_secs(6);

/// Per-addon catalog search timeout (`3s`) for series/anime fallback lookups.
pub const ADDON_CATALOG_SEARCH_TIMEOUT: Duration = Duration::from_secs(3);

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

/// Extra parameter entry advertised inside a Stremio addon [`StremioAddonCatalog`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioAddonCatalogExtra {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default)]
    pub is_required: bool,
}

/// Catalog entry advertised in a Stremio addon manifest (`manifest.catalogs`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioAddonCatalog {
    #[serde(
        rename = "type",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub media_type: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub extra: Vec<StremioAddonCatalogExtra>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub extra_supported: Vec<String>,
}

impl StremioAddonCatalog {
    /// Returns `true` when this catalog supports `search=<query>` queries.
    #[must_use]
    pub fn supports_search(&self) -> bool {
        self.extra
            .iter()
            .any(|e| e.name.eq_ignore_ascii_case("search"))
            || self
                .extra_supported
                .iter()
                .any(|s| s.eq_ignore_ascii_case("search"))
    }
}

/// Subset of a Stremio addon manifest needed to route stream, metadata, and catalog queries.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioAddonManifest {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub resources: Vec<StremioAddonResource>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub types: Vec<String>,
    #[serde(default)]
    pub id_prefixes: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub catalogs: Vec<StremioAddonCatalog>,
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

fn id_matches_prefixes(prefixes: Option<&[String]>, target_id: &str) -> bool {
    match prefixes {
        Some(list) if !list.is_empty() => list.iter().any(|p| {
            !p.is_empty()
                && target_id.len() >= p.len()
                && target_id[..p.len()].eq_ignore_ascii_case(p)
        }),
        _ => true,
    }
}

fn resource_name_is_stream(name: &str) -> bool {
    name.eq_ignore_ascii_case("stream") || name.eq_ignore_ascii_case("streams")
}

fn resource_name_is_meta(name: &str) -> bool {
    name.eq_ignore_ascii_case("meta")
}

fn resource_name_is_subtitles(name: &str) -> bool {
    name.eq_ignore_ascii_case("subtitles") || name.eq_ignore_ascii_case("subtitle")
}

fn resource_name_is_catalog(name: &str) -> bool {
    name.eq_ignore_ascii_case("catalog") || name.eq_ignore_ascii_case("catalogs")
}

impl StremioAddonDescriptor {
    /// Returns the normalized lowercase canonical identifier derived from [`Self::base_url`].
    #[must_use]
    pub fn canonical_id(&self) -> String {
        let base = self.base_url().to_ascii_lowercase();
        if !base.is_empty() {
            base
        } else {
            self.manifest.id.trim().to_ascii_lowercase()
        }
    }

    /// Returns the human-friendly addon display name (`manifest.name` -> `transport_name` -> URL host).
    #[must_use]
    pub fn display_name(&self) -> String {
        let manifest_name = self.manifest.name.trim();
        if !manifest_name.is_empty() {
            return manifest_name.to_string();
        }
        if let Some(tn) = self
            .transport_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return tn.to_string();
        }
        let base = self.base_url();
        if let Ok(parsed) = url::Url::parse(&base) {
            if let Some(host) = parsed.host_str() {
                return host.to_string();
            }
        }
        if !base.is_empty() {
            return base;
        }
        self.manifest.id.trim().to_string()
    }

    /// Returns `true` when this addon declares `"stream"`/`"streams"` support for `"series"` or `"anime"`.
    #[must_use]
    pub fn supports_any_series_stream(&self) -> bool {
        let is_series_or_anime =
            |t: &str| t.eq_ignore_ascii_case("series") || t.eq_ignore_ascii_case("anime");

        for resource in &self.manifest.resources {
            match resource {
                StremioAddonResource::Name(name) if resource_name_is_stream(name) => {
                    if self.manifest.types.iter().any(|t| is_series_or_anime(t)) {
                        return true;
                    }
                }
                StremioAddonResource::Detailed { name, types, .. }
                    if resource_name_is_stream(name) =>
                {
                    let effective_types = if types.is_empty() {
                        &self.manifest.types
                    } else {
                        types
                    };
                    if effective_types.iter().any(|t| is_series_or_anime(t)) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// Returns `true` when this addon declares `"stream"`/`"streams"` support for `"movie"`.
    #[must_use]
    pub fn supports_any_movie_stream(&self) -> bool {
        let is_movie = |t: &str| t.eq_ignore_ascii_case("movie");

        for resource in &self.manifest.resources {
            match resource {
                StremioAddonResource::Name(name) if resource_name_is_stream(name) => {
                    if self.manifest.types.iter().any(|t| is_movie(t)) {
                        return true;
                    }
                }
                StremioAddonResource::Detailed { name, types, .. }
                    if resource_name_is_stream(name) =>
                {
                    let effective_types = if types.is_empty() {
                        &self.manifest.types
                    } else {
                        types
                    };
                    if effective_types.iter().any(|t| is_movie(t)) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// Returns `true` when this addon declares support for `"stream"` on `"movie"`
    /// and its `idPrefixes` (if specified) match `imdb_id`.
    #[must_use]
    pub fn supports_movie_stream(&self, imdb_id: &str) -> bool {
        let trimmed = imdb_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        let is_movie = |t: &str| t.eq_ignore_ascii_case("movie");

        for resource in &self.manifest.resources {
            match resource {
                StremioAddonResource::Name(name) if resource_name_is_stream(name) => {
                    if self.manifest.types.iter().any(|t| is_movie(t))
                        && id_matches_prefixes(self.manifest.id_prefixes.as_deref(), trimmed)
                    {
                        return true;
                    }
                }
                StremioAddonResource::Detailed {
                    name,
                    types,
                    id_prefixes,
                } if resource_name_is_stream(name) => {
                    let effective_types = if types.is_empty() {
                        &self.manifest.types
                    } else {
                        types
                    };
                    let prefixes = id_prefixes
                        .as_deref()
                        .or(self.manifest.id_prefixes.as_deref());
                    if effective_types.iter().any(|t| is_movie(t))
                        && id_matches_prefixes(prefixes, trimmed)
                    {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// Returns `true` when this addon declares support for `"stream"` on `"series"`
    /// (or `"anime"` for `kitsu:` IDs) and its `idPrefixes` (if specified) match `imdb_id`.
    #[must_use]
    pub fn supports_series_stream(&self, imdb_id: &str) -> bool {
        let trimmed = imdb_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        let is_kitsu = trimmed.to_ascii_lowercase().starts_with("kitsu:");
        let matches_type = |t: &str| {
            t.eq_ignore_ascii_case("series") || (is_kitsu && t.eq_ignore_ascii_case("anime"))
        };

        for resource in &self.manifest.resources {
            match resource {
                StremioAddonResource::Name(name) if resource_name_is_stream(name) => {
                    if self.manifest.types.iter().any(|t| matches_type(t))
                        && id_matches_prefixes(self.manifest.id_prefixes.as_deref(), trimmed)
                    {
                        return true;
                    }
                }
                StremioAddonResource::Detailed {
                    name,
                    types,
                    id_prefixes,
                } if resource_name_is_stream(name) => {
                    let effective_types = if types.is_empty() {
                        &self.manifest.types
                    } else {
                        types
                    };
                    let prefixes = id_prefixes
                        .as_deref()
                        .or(self.manifest.id_prefixes.as_deref());
                    if effective_types.iter().any(|t| matches_type(t))
                        && id_matches_prefixes(prefixes, trimmed)
                    {
                        return true;
                    }
                }
                _ => {}
            }
        }

        false
    }

    /// Returns `true` when this addon declares `"meta"` support for `"series"`
    /// (or `"anime"` for `kitsu:` IDs) and its `idPrefixes` match `series_id`.
    #[must_use]
    pub fn supports_series_meta(&self, series_id: &str) -> bool {
        let trimmed = series_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        let is_kitsu = trimmed.to_ascii_lowercase().starts_with("kitsu:");
        let matches_type = |t: &str| {
            t.eq_ignore_ascii_case("series") || (is_kitsu && t.eq_ignore_ascii_case("anime"))
        };

        for resource in &self.manifest.resources {
            match resource {
                StremioAddonResource::Name(name) if resource_name_is_meta(name) => {
                    if self.manifest.types.iter().any(|t| matches_type(t))
                        && id_matches_prefixes(self.manifest.id_prefixes.as_deref(), trimmed)
                    {
                        return true;
                    }
                }
                StremioAddonResource::Detailed {
                    name,
                    types,
                    id_prefixes,
                } if resource_name_is_meta(name) => {
                    let effective_types = if types.is_empty() {
                        &self.manifest.types
                    } else {
                        types
                    };
                    let prefixes = id_prefixes
                        .as_deref()
                        .or(self.manifest.id_prefixes.as_deref());
                    if effective_types.iter().any(|t| matches_type(t))
                        && id_matches_prefixes(prefixes, trimmed)
                    {
                        return true;
                    }
                }
                _ => {}
            }
        }

        false
    }

    /// Returns `true` when this addon declares `"subtitles"` resource support.
    #[must_use]
    pub fn supports_subtitles(&self) -> bool {
        self.manifest
            .resources
            .iter()
            .any(|resource| match resource {
                StremioAddonResource::Name(name) => resource_name_is_subtitles(name),
                StremioAddonResource::Detailed { name, .. } => resource_name_is_subtitles(name),
                StremioAddonResource::Unknown(val) => {
                    val.as_str().is_some_and(resource_name_is_subtitles)
                        || val
                            .get("name")
                            .and_then(|v| v.as_str())
                            .is_some_and(resource_name_is_subtitles)
                }
            })
    }

    /// Returns `true` when this addon declares `"catalog"` resource support.
    #[must_use]
    pub fn declares_catalog_resource(&self) -> bool {
        self.manifest
            .resources
            .iter()
            .any(|resource| match resource {
                StremioAddonResource::Name(name) => resource_name_is_catalog(name),
                StremioAddonResource::Detailed { name, .. } => resource_name_is_catalog(name),
                StremioAddonResource::Unknown(val) => {
                    val.as_str().is_some_and(resource_name_is_catalog)
                        || val
                            .get("name")
                            .and_then(|v| v.as_str())
                            .is_some_and(resource_name_is_catalog)
                }
            })
    }

    /// Returns `(media_type, catalog_id)` pairs for searchable `"anime"` / `"series"` catalogs
    /// advertised by non-Cinemeta user addons.
    #[must_use]
    pub fn searchable_series_catalogs(&self) -> Vec<(String, String)> {
        let addon_id = self.manifest.id.trim().to_ascii_lowercase();
        if matches!(
            addon_id.as_str(),
            "com.linvo.cinemeta" | "com.linvo.stremiochannels"
        ) {
            return Vec::new();
        }
        if !self.declares_catalog_resource() {
            return Vec::new();
        }

        let mut out: Vec<(String, String)> = self
            .manifest
            .catalogs
            .iter()
            .filter(|cat| {
                !cat.id.trim().is_empty()
                    && (cat.media_type.eq_ignore_ascii_case("anime")
                        || cat.media_type.eq_ignore_ascii_case("series"))
                    && cat.supports_search()
            })
            .map(|cat| {
                (
                    cat.media_type.trim().to_ascii_lowercase(),
                    cat.id.trim().to_string(),
                )
            })
            .collect();

        // Pre-upgrade stremio_addons_cache.json files omit `manifest.catalogs`; provide the
        // well-known Kitsu search catalog immediately until background SWR refreshes manifests.
        if out.is_empty()
            && self.manifest.catalogs.is_empty()
            && (addon_id == "community.anime.kitsu"
                || self.base_url().to_ascii_lowercase().contains("anime-kitsu"))
        {
            out.push(("anime".to_string(), "kitsu-anime-list".to_string()));
        }
        out
    }

    fn declared_series_and_anime_for_resource(
        &self,
        matches_resource: fn(&str) -> bool,
        target_id: &str,
    ) -> (bool, bool) {
        let mut has_series = false;
        let mut has_anime = false;

        for resource in &self.manifest.resources {
            match resource {
                StremioAddonResource::Name(name) if matches_resource(name) => {
                    if id_matches_prefixes(self.manifest.id_prefixes.as_deref(), target_id) {
                        if self
                            .manifest
                            .types
                            .iter()
                            .any(|t| t.eq_ignore_ascii_case("series"))
                        {
                            has_series = true;
                        }
                        if self
                            .manifest
                            .types
                            .iter()
                            .any(|t| t.eq_ignore_ascii_case("anime"))
                        {
                            has_anime = true;
                        }
                    }
                }
                StremioAddonResource::Detailed {
                    name,
                    types,
                    id_prefixes,
                } if matches_resource(name) => {
                    let prefixes = id_prefixes
                        .as_deref()
                        .or(self.manifest.id_prefixes.as_deref());
                    if id_matches_prefixes(prefixes, target_id) {
                        let effective_types = if types.is_empty() {
                            &self.manifest.types
                        } else {
                            types
                        };
                        if effective_types
                            .iter()
                            .any(|t| t.eq_ignore_ascii_case("series"))
                        {
                            has_series = true;
                        }
                        if effective_types
                            .iter()
                            .any(|t| t.eq_ignore_ascii_case("anime"))
                        {
                            has_anime = true;
                        }
                    }
                }
                _ => {}
            }
        }

        (has_series, has_anime)
    }

    /// Base URL for addon HTTP requests (normalizes `stremio://` -> `https://` and strips `/manifest.json`).
    #[must_use]
    pub fn base_url(&self) -> String {
        let trimmed = self.transport_url.trim().trim_end_matches('/');
        let normalized = if trimmed.len() >= 10 && trimmed[..10].eq_ignore_ascii_case("stremio://")
        {
            format!("https://{}", &trimmed[10..])
        } else {
            trimmed.to_string()
        };
        let without_manifest = if normalized.len() >= 14
            && normalized[normalized.len() - 14..].eq_ignore_ascii_case("/manifest.json")
        {
            &normalized[..normalized.len() - 14]
        } else {
            normalized.as_str()
        };
        without_manifest.trim_end_matches('/').to_string()
    }
}

/// Normalized stream candidate returned by a Stremio addon for an episode.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioAddonStream {
    #[serde(default)]
    pub addon_id: String,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default)]
    pub stream_key: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_headers: Option<BTreeMap<String, String>>,
}

/// Persisted/active addon player path preference used to preserve the exact addon player
/// across consecutive episodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioPlayerPreference {
    pub addon_id: String,
    pub addon_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binge_group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_group: Option<String>,
    pub prefer_direct_http: bool,
}

impl StremioPlayerPreference {
    /// Captures the active addon player path profile from a chosen [`StremioAddonStream`].
    #[must_use]
    pub fn from_stream(stream: &StremioAddonStream) -> Self {
        let (resolution, release_group) = extract_stream_release_profile(stream);
        let player_signature = effective_player_signature(stream);

        Self {
            addon_id: stream.addon_id.trim().to_ascii_lowercase(),
            addon_name: stream.addon_name.clone(),
            binge_group: stream
                .binge_group
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            stream_name: stream
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            player_signature,
            resolution,
            release_group,
            prefer_direct_http: is_direct_http_stream(stream),
        }
    }
}

/// Computes an episode-agnostic player signature from a stream's `name` (or the first non-empty
/// line of `title`), lowercasing, stripping episode markers (`S01E02`, `1x02`, `Ep 02`, `Episode 2`,
/// `Season 1 Episode 2`), and collapsing whitespace.
#[must_use]
pub fn compute_player_signature(name: Option<&str>, title: Option<&str>) -> Option<String> {
    let from_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(normalize_player_signature_text);
    if from_name.is_some() {
        return from_name;
    }

    title
        .and_then(|t| t.lines().map(str::trim).find(|line| !line.is_empty()))
        .and_then(normalize_player_signature_text)
}

fn normalize_player_signature_text(raw: &str) -> Option<String> {
    static SEASON_EP_RE: OnceLock<Regex> = OnceLock::new();
    static SXXEXX_RE: OnceLock<Regex> = OnceLock::new();
    static NXNN_RE: OnceLock<Regex> = OnceLock::new();
    static EP_WORD_RE: OnceLock<Regex> = OnceLock::new();
    static STANDALONE_E_RE: OnceLock<Regex> = OnceLock::new();
    static EMPTY_BRACKETS_RE: OnceLock<Regex> = OnceLock::new();

    let flattened = raw.replace(['\r', '\n', '\t'], " ").to_ascii_lowercase();

    let season_ep_re = SEASON_EP_RE.get_or_init(|| {
        Regex::new(r"(?i)\bseason[\s._-]*\d{1,2}[\s._-]*(?:episode|ep\.?)[\s._-]*\d{1,3}\b")
            .expect("valid season episode sig regex")
    });
    let sxxexx_re = SXXEXX_RE.get_or_init(|| {
        Regex::new(r"(?i)\b[st]\d{1,2}[\s._-]*e\d{1,3}(?:(?:[\s._-]*e|-)\d{1,3})?\b")
            .expect("valid sxxexx sig regex")
    });
    let nxnn_re =
        NXNN_RE.get_or_init(|| Regex::new(r"(?i)\b\d{1,2}x\d{2,3}\b").expect("valid nxnn regex"));
    let ep_word_re = EP_WORD_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:episode|episodio|episódio|ep)\.?\s*[-_.]?\s*\d{1,4}\b")
            .expect("valid ep word sig regex")
    });
    let standalone_e_re = STANDALONE_E_RE
        .get_or_init(|| Regex::new(r"(?i)\be\d{2,3}\b").expect("valid standalone E regex"));
    let empty_brackets_re = EMPTY_BRACKETS_RE
        .get_or_init(|| Regex::new(r"\(\s*\)|\[\s*\]").expect("valid empty brackets regex"));

    let step1 = season_ep_re.replace_all(&flattened, " ");
    let step2 = sxxexx_re.replace_all(&step1, " ");
    let step3 = nxnn_re.replace_all(&step2, " ");
    let step4 = ep_word_re.replace_all(&step3, " ");
    let step5 = standalone_e_re.replace_all(&step4, " ");
    let step6 = empty_brackets_re.replace_all(&step5, " ");

    let collapsed = step6.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = collapsed
        .trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '-' | '|' | ':' | '/' | '·' | '•' | ',')
        })
        .trim();

    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

/// Computes a deterministic stream identity key from `addon_id`, `url` / `info_hash:file_idx`,
/// `name`, and `title`.
#[must_use]
pub fn compute_stream_key(stream: &StremioAddonStream) -> String {
    let addon_part = {
        let id = stream.addon_id.trim();
        if !id.is_empty() {
            id.to_ascii_lowercase()
        } else {
            stream.addon_name.trim().to_ascii_lowercase()
        }
    };

    let locator = if let Some(url) = stream
        .url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        format!("url:{url}")
    } else if let Some(hash) = stream
        .info_hash
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
    {
        match stream.file_idx {
            Some(idx) => format!("bt:{}:{idx}", hash.to_ascii_lowercase()),
            None => format!("bt:{}", hash.to_ascii_lowercase()),
        }
    } else {
        "none".to_string()
    };

    let name_part = stream.name.as_deref().unwrap_or("").trim();
    let title_part = stream.title.as_deref().unwrap_or("").trim();
    format!("{addon_part}|{locator}|{name_part}|{title_part}")
}

fn is_direct_http_stream(stream: &StremioAddonStream) -> bool {
    stream
        .url
        .as_deref()
        .map(str::trim)
        .is_some_and(|u| !u.is_empty())
}

fn effective_player_signature(stream: &StremioAddonStream) -> Option<String> {
    stream
        .player_signature
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| compute_player_signature(stream.name.as_deref(), stream.title.as_deref()))
}

fn effective_stream_key(stream: &StremioAddonStream) -> String {
    let trimmed = stream.stream_key.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        compute_stream_key(stream)
    }
}

fn extract_stream_release_profile(stream: &StremioAddonStream) -> (Option<String>, Option<String>) {
    let mut resolution: Option<String> = None;
    let mut release_group: Option<String> = None;

    for source_text in [
        stream.filename.as_deref(),
        stream.title.as_deref(),
        stream.description.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let info = parse_release_info(source_text);
        if resolution.is_none() {
            resolution = info.resolution;
        }
        if release_group.is_none() {
            release_group = info.release_group;
        }
        if resolution.is_some() && release_group.is_some() {
            break;
        }
    }

    if resolution.is_none() {
        if let Some(name) = stream.name.as_deref() {
            resolution = parse_release_info(name).resolution;
        }
    }

    (resolution, release_group)
}

fn is_stream_in_failed_keys(stream: &StremioAddonStream, failed_keys: &[String]) -> bool {
    if failed_keys.is_empty() {
        return false;
    }
    let eff_key = effective_stream_key(stream);
    let raw_key = stream.stream_key.trim();
    failed_keys
        .iter()
        .any(|fk| fk == &eff_key || (!raw_key.is_empty() && fk == raw_key))
}

fn pick_best_tiebreak<'a>(
    matches: &[&'a StremioAddonStream],
    pref: &StremioPlayerPreference,
    active_info_hash: Option<&str>,
) -> Option<&'a StremioAddonStream> {
    use std::cmp::Reverse;

    let norm_hash = active_info_hash.map(str::trim).filter(|h| !h.is_empty());
    let pref_group = pref
        .release_group
        .as_deref()
        .map(str::trim)
        .filter(|g| !g.is_empty());

    matches
        .iter()
        .enumerate()
        .max_by_key(|(idx, s)| {
            let hash_match = norm_hash.is_some_and(|h| {
                s.info_hash
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|sh| sh.eq_ignore_ascii_case(h))
            });
            let group_match = pref_group.is_some_and(|g| {
                let (_, cand_grp) = extract_stream_release_profile(s);
                cand_grp
                    .as_deref()
                    .is_some_and(|cg| cg.eq_ignore_ascii_case(g))
            });
            let transport_match = is_direct_http_stream(s) == pref.prefer_direct_http;
            (hash_match, group_match, transport_match, Reverse(*idx))
        })
        .map(|(_, s)| *s)
}

/// Strictly matches a stream from the same addon as `pref` (never crossing addons and skipping
/// `failed_keys`) in priority order:
/// 1. exact `binge_group`
/// 2. exact `player_signature`
/// 3. same `info_hash` (`active_info_hash`)
/// 4. unambiguous matching `(resolution, release_group, prefer_direct_http)`
///
/// Returns `None` when no same-addon player path matches so callers can surface fallback options.
#[must_use]
pub fn match_stream_for_player_path(
    streams: &[StremioAddonStream],
    pref: &StremioPlayerPreference,
    active_info_hash: Option<&str>,
    failed_keys: &[String],
) -> Option<StremioAddonStream> {
    let target_addon_id = pref.addon_id.trim();
    if target_addon_id.is_empty() {
        return None;
    }

    let candidates: Vec<&StremioAddonStream> = streams
        .iter()
        .filter(|s| {
            s.addon_id.trim().eq_ignore_ascii_case(target_addon_id)
                && !is_stream_in_failed_keys(s, failed_keys)
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }

    // 1. Exact binge_group match.
    if let Some(target_bg) = pref
        .binge_group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let bg_matches: Vec<&StremioAddonStream> = candidates
            .iter()
            .copied()
            .filter(|s| s.binge_group.as_deref().map(str::trim) == Some(target_bg))
            .collect();
        if let Some(best) = pick_best_tiebreak(&bg_matches, pref, active_info_hash) {
            return Some(best.clone());
        }
    }

    // 2. Exact player_signature match.
    if let Some(target_sig) = pref
        .player_signature
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let sig_matches: Vec<&StremioAddonStream> = candidates
            .iter()
            .copied()
            .filter(|s| {
                effective_player_signature(s)
                    .as_deref()
                    .is_some_and(|sig| sig.eq_ignore_ascii_case(target_sig))
            })
            .collect();
        if let Some(best) = pick_best_tiebreak(&sig_matches, pref, active_info_hash) {
            return Some(best.clone());
        }
    }

    // 3. Same info_hash (season pack continuity).
    if let Some(target_hash) = active_info_hash.map(str::trim).filter(|h| !h.is_empty()) {
        let hash_matches: Vec<&StremioAddonStream> = candidates
            .iter()
            .copied()
            .filter(|s| {
                s.info_hash
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|h| h.eq_ignore_ascii_case(target_hash))
            })
            .collect();
        if let Some(best) = pick_best_tiebreak(&hash_matches, pref, Some(target_hash)) {
            return Some(best.clone());
        }
    }

    // 4. Unambiguous (resolution, release_group, prefer_direct_http) release profile match.
    let pref_res = pref
        .resolution
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let pref_grp = pref
        .release_group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if pref_res.is_some() || pref_grp.is_some() {
        let pref_sig = pref
            .player_signature
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let profile_matches: Vec<&StremioAddonStream> = candidates
            .iter()
            .copied()
            .filter(|s| {
                if is_direct_http_stream(s) != pref.prefer_direct_http {
                    return false;
                }
                let (cand_res, cand_grp) = extract_stream_release_profile(s);
                if let Some(target_res) = pref_res {
                    if !cand_res
                        .as_deref()
                        .is_some_and(|r| r.eq_ignore_ascii_case(target_res))
                    {
                        return false;
                    }
                }
                if let Some(target_grp) = pref_grp {
                    if !cand_grp
                        .as_deref()
                        .is_some_and(|g| g.eq_ignore_ascii_case(target_grp))
                    {
                        return false;
                    }
                } else if let (Some(p_sig), Some(c_sig)) = (pref_sig, effective_player_signature(s))
                {
                    if !c_sig.eq_ignore_ascii_case(p_sig) {
                        return false;
                    }
                }
                true
            })
            .collect();

        if profile_matches.len() == 1 {
            return Some(profile_matches[0].clone());
        }
    }

    None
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
    filename: Option<String>,
    #[serde(default)]
    proxy_headers: Option<RawStreamProxyHeaders>,
}

#[derive(Debug, Deserialize)]
struct RawAddonSeriesMetaResponse {
    #[serde(default)]
    meta: Option<CinemetaSeriesMeta>,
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
    addon_id: &str,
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

    let (binge_group, filename, proxy_headers) = match s.behavior_hints {
        Some(bh) => {
            let bg = bh
                .binge_group
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty());
            let fname = bh
                .filename
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty());
            let headers = bh
                .proxy_headers
                .and_then(|ph| ph.request)
                .filter(|map| !map.is_empty());
            (bg, fname, headers)
        }
        None => (None, None, None),
    };

    let player_signature = compute_player_signature(s.name.as_deref(), s.title.as_deref());

    let mut stream = StremioAddonStream {
        addon_id: addon_id.trim().to_ascii_lowercase(),
        addon_name: addon_name.to_string(),
        name: s.name,
        title: s.title,
        description: s.description,
        url,
        info_hash,
        file_idx: s.file_idx,
        binge_group,
        player_signature,
        filename,
        stream_key: String::new(),
        sources,
        proxy_headers,
    };
    stream.stream_key = compute_stream_key(&stream);
    Some(stream)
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

    /// Fetches all non-removed `libraryItem` entries for the user's Stremio account
    /// (`POST /api/datastoreGet`, `collection: "libraryItem"`, `all: true`), resiliently
    /// skipping malformed entries.
    pub async fn get_library_items(&self, auth_key: &str) -> Result<Vec<StremioLibraryItem>> {
        let trimmed_auth = auth_key.trim();
        if trimmed_auth.is_empty() {
            return Ok(Vec::new());
        }

        let raw_items: Vec<serde_json::Value> = self
            .post_api(
                "datastoreGet",
                &json!({
                    "authKey": trimmed_auth,
                    "collection": "libraryItem",
                    "ids": [],
                    "all": true,
                }),
            )
            .await?;

        Ok(raw_items
            .into_iter()
            .filter_map(|val| serde_json::from_value::<StremioLibraryItem>(val).ok())
            .filter(|item| !item.removed)
            .collect())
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

    /// Fetches the user's installed Stremio addons (`POST /api/addonCollectionGet`) with an
    /// explicit `"update"` flag, resiliently skipping individual malformed addon entries.
    pub async fn get_addon_collection_with_update(
        &self,
        auth_key: &str,
        force_update: bool,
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
                    "update": force_update,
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

    /// Fetches the user's installed Stremio addons (`POST /api/addonCollectionGet` with `"update": false`),
    /// resiliently skipping individual malformed addon entries rather than failing the whole list.
    pub async fn get_addon_collection(
        &self,
        auth_key: &str,
    ) -> Result<Vec<StremioAddonDescriptor>> {
        self.get_addon_collection_with_update(auth_key, false).await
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

    /// Queries installed meta addons supporting `series_id` concurrently (`GET {base}/meta/{type}/{series_id}.json`),
    /// returning the first non-empty episode list immediately and aborting remaining slow addons.
    pub async fn fetch_addon_series_meta(
        &self,
        addons: &[StremioAddonDescriptor],
        series_id: &str,
    ) -> Option<CinemetaSeriesMeta> {
        let trimmed = series_id.trim();
        if trimmed.is_empty() {
            return None;
        }

        let is_kitsu = trimmed.to_ascii_lowercase().starts_with("kitsu:");
        let mut set = tokio::task::JoinSet::new();

        for addon in addons {
            if !addon.supports_series_meta(trimmed) {
                continue;
            }
            let base = addon.base_url();
            if base.is_empty() {
                continue;
            }

            let (has_series, has_anime) =
                addon.declared_series_and_anime_for_resource(resource_name_is_meta, trimmed);
            let mut media_types: Vec<&'static str> = Vec::with_capacity(2);
            if is_kitsu {
                if has_anime {
                    media_types.push("anime");
                }
                if has_series {
                    media_types.push("series");
                }
            } else if has_series {
                media_types.push("series");
            }
            if media_types.is_empty() {
                media_types.push("series");
            }

            for media_type in media_types {
                let url = format!("{base}/meta/{media_type}/{trimmed}.json");
                let http = self.http.clone();
                set.spawn(async move {
                    let req_fut = async {
                        let resp = http
                            .get(&url)
                            .timeout(ADDON_META_TIMEOUT)
                            .header(reqwest::header::ACCEPT, "application/json")
                            .send()
                            .await
                            .ok()?;
                        if !resp.status().is_success() {
                            return None;
                        }
                        let text = resp.text().await.ok()?;
                        let parsed: RawAddonSeriesMetaResponse =
                            serde_json::from_str(&text).ok()?;
                        parsed.meta
                    };
                    tokio::time::timeout(ADDON_META_TIMEOUT, req_fut)
                        .await
                        .ok()
                        .flatten()
                });
            }
        }

        let mut fallback_empty_videos: Option<CinemetaSeriesMeta> = None;
        while let Some(res) = set.join_next().await {
            if let Ok(Some(meta)) = res {
                if !meta.videos.is_empty() {
                    set.abort_all();
                    return Some(meta);
                }
                if fallback_empty_videos.is_none() {
                    fallback_empty_videos = Some(meta);
                }
            }
        }

        fallback_empty_videos
    }

    /// Searches enabled user catalog addons (`anime`/`series` searchable catalogs, e.g. Anime Kitsu)
    /// concurrently with bounded per-request timeouts and fuzzy token matching.
    pub async fn search_catalog_addons(
        &self,
        addons: &[StremioAddonDescriptor],
        title_queries: &[String],
    ) -> Option<AddonCatalogSearchHit> {
        #[derive(Debug, Deserialize)]
        struct RawAddonCatalogSearchResponse {
            #[serde(default)]
            metas: Vec<CinemetaMeta>,
        }

        let clean_queries: Vec<String> = title_queries
            .iter()
            .map(|q| q.trim().to_string())
            .filter(|q| !q.is_empty() && q.chars().any(|c| c.is_alphabetic()))
            .collect();
        if clean_queries.is_empty() {
            return None;
        }

        let targets: Vec<(String, String, String)> = addons
            .iter()
            .filter_map(|addon| {
                let base = addon.base_url();
                if base.is_empty() {
                    return None;
                }
                Some(
                    addon
                        .searchable_series_catalogs()
                        .into_iter()
                        .map(move |(media_type, cat_id)| (base.clone(), media_type, cat_id)),
                )
            })
            .flatten()
            .collect();
        if targets.is_empty() {
            return None;
        }

        async fn run_search_pass(
            http: &reqwest::Client,
            targets: &[(String, String, String)],
            fetch_queries: &[String],
            compare_queries: &[String],
        ) -> Option<AddonCatalogSearchHit> {
            let mut set = tokio::task::JoinSet::new();
            for query in fetch_queries {
                let encoded_q = encode_path_param(query);
                for (base, media_type, cat_id) in targets {
                    let encoded_cat = encode_path_param(cat_id);
                    let url = format!(
                        "{base}/catalog/{media_type}/{encoded_cat}/search={encoded_q}.json"
                    );
                    let http = http.clone();
                    set.spawn(async move {
                        let req_fut = async {
                            let resp = http
                                .get(&url)
                                .timeout(ADDON_CATALOG_SEARCH_TIMEOUT)
                                .header(reqwest::header::ACCEPT, "application/json")
                                .send()
                                .await
                                .ok()?;
                            if !resp.status().is_success() {
                                return None;
                            }
                            let text = resp.text().await.ok()?;
                            let parsed: RawAddonCatalogSearchResponse =
                                serde_json::from_str(&text).ok()?;
                            Some(parsed.metas)
                        };
                        tokio::time::timeout(ADDON_CATALOG_SEARCH_TIMEOUT, req_fut)
                            .await
                            .ok()
                            .flatten()
                    });
                }
            }

            let mut best: Option<AddonCatalogSearchHit> = None;
            while let Some(joined) = set.join_next().await {
                let Ok(Some(metas)) = joined else {
                    continue;
                };
                for meta in metas {
                    if meta.media_type.eq_ignore_ascii_case("movie") {
                        continue;
                    }
                    let id_trimmed = meta.id.trim();
                    if id_trimmed.is_empty() {
                        continue;
                    }
                    let score = compare_queries
                        .iter()
                        .map(|q| fuzzy_series_title_score(&meta.name, q))
                        .max()
                        .unwrap_or(0);
                    if score < 60 {
                        continue;
                    }
                    let imdb_id = meta
                        .imdb_id
                        .as_deref()
                        .or_else(|| {
                            id_trimmed
                                .to_ascii_lowercase()
                                .starts_with("tt")
                                .then_some(id_trimmed)
                        })
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| s.starts_with("tt") && s.len() > 2);
                    let kitsu_id = id_trimmed
                        .to_ascii_lowercase()
                        .starts_with("kitsu:")
                        .then(|| id_trimmed.to_string());
                    let resolved_id = imdb_id.clone().unwrap_or_else(|| id_trimmed.to_string());
                    let candidate = AddonCatalogSearchHit {
                        resolved_id,
                        imdb_id,
                        kitsu_id,
                        title: meta.name,
                        score,
                    };
                    let replace = best.as_ref().is_none_or(|cur| {
                        (candidate.score, candidate.imdb_id.is_some())
                            > (cur.score, cur.imdb_id.is_some())
                    });
                    if replace {
                        best = Some(candidate);
                    }
                }
            }
            best
        }

        if let Some(hit) =
            run_search_pass(&self.http, &targets, &clean_queries, &clean_queries).await
        {
            return Some(hit);
        }

        // Fallback pass for hyphenated anime titles (`Tempal - Item no Chikara` -> `Tempal`).
        let prefix_queries: Vec<String> = clean_queries
            .iter()
            .filter_map(|q| {
                let prefix = q.split(" - ").next()?.trim();
                (prefix.len() >= 4
                    && !prefix.eq_ignore_ascii_case(q)
                    && !clean_queries
                        .iter()
                        .any(|existing| existing.eq_ignore_ascii_case(prefix)))
                .then(|| prefix.to_string())
            })
            .collect();
        if prefix_queries.is_empty() {
            return None;
        }
        run_search_pass(&self.http, &targets, &prefix_queries, &clean_queries).await
    }

    async fn fetch_streams_for_jobs_streaming<F>(
        &self,
        jobs: Vec<(&StremioAddonDescriptor, String)>,
        mut on_addon_done: F,
    ) -> StremioAddonQueryReport
    where
        F: FnMut(&StremioAddonDescriptor, std::result::Result<&[StremioAddonStream], &str>),
    {
        let mut eligible: Vec<&StremioAddonDescriptor> = Vec::with_capacity(jobs.len());
        let mut set = tokio::task::JoinSet::new();

        for (addon, url) in jobs {
            let addon_idx = eligible.len();
            eligible.push(addon);

            let addon_id = addon.canonical_id();
            let addon_name = addon.display_name();
            let http = self.http.clone();

            set.spawn(async move {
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
                        .filter_map(|raw_val| normalize_raw_stream(&addon_id, &addon_name, raw_val))
                        .collect::<Vec<_>>())
                };

                let res = match tokio::time::timeout(ADDON_QUERY_TIMEOUT, fut).await {
                    Ok(res) => res,
                    Err(_) => Err(format!(
                        "{addon_name}: request timed out after {}s",
                        ADDON_QUERY_TIMEOUT.as_secs()
                    )),
                };
                (addon_idx, res)
            });
        }

        let queried_addons = eligible.len();
        let mut out = Vec::new();
        let mut errors = Vec::new();
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok((addon_idx, Ok(mut streams))) => {
                    on_addon_done(eligible[addon_idx], Ok(&streams));
                    out.append(&mut streams);
                }
                Ok((addon_idx, Err(err))) => {
                    on_addon_done(eligible[addon_idx], Err(&err));
                    errors.push(err);
                }
                Err(join_err) => errors.push(format!("addon task failed: {join_err}")),
            }
        }

        StremioAddonQueryReport {
            streams: out,
            queried_addons,
            errors,
        }
    }

    /// Queries all installed series-stream addons concurrently with a `tokio::task::JoinSet`,
    /// invoking `on_addon_done` immediately as each addon finishes so fast addons stream results
    /// without waiting for slow/unreachable addons.
    pub async fn fetch_episode_streams_streaming<F>(
        &self,
        addons: &[StremioAddonDescriptor],
        imdb_id: &str,
        season: u32,
        episode: u32,
        on_addon_done: F,
    ) -> StremioAddonQueryReport
    where
        F: FnMut(&StremioAddonDescriptor, std::result::Result<&[StremioAddonStream], &str>),
    {
        let trimmed_imdb = imdb_id.trim();
        if trimmed_imdb.is_empty() {
            return StremioAddonQueryReport::default();
        }
        let is_kitsu = trimmed_imdb.to_ascii_lowercase().starts_with("kitsu:");
        let mut jobs = Vec::new();

        for addon in addons {
            if !addon.supports_series_stream(trimmed_imdb) {
                continue;
            }
            let base = addon.base_url();
            if base.is_empty() {
                continue;
            }
            let (has_series, has_anime) =
                addon.declared_series_and_anime_for_resource(resource_name_is_stream, trimmed_imdb);
            let stream_type = if is_kitsu && has_anime && !has_series {
                "anime"
            } else {
                "series"
            };
            let url = format!("{base}/stream/{stream_type}/{trimmed_imdb}:{season}:{episode}.json");
            jobs.push((addon, url));
        }

        self.fetch_streams_for_jobs_streaming(jobs, on_addon_done)
            .await
    }

    /// Queries all installed movie-stream addons concurrently with a `tokio::task::JoinSet`,
    /// hitting `{base}/stream/movie/{imdb_id}.json` and invoking `on_addon_done` per addon.
    pub async fn fetch_movie_streams_streaming<F>(
        &self,
        addons: &[StremioAddonDescriptor],
        imdb_id: &str,
        on_addon_done: F,
    ) -> StremioAddonQueryReport
    where
        F: FnMut(&StremioAddonDescriptor, std::result::Result<&[StremioAddonStream], &str>),
    {
        let trimmed_imdb = imdb_id.trim();
        if trimmed_imdb.is_empty() {
            return StremioAddonQueryReport::default();
        }
        let mut jobs = Vec::new();
        for addon in addons {
            if !addon.supports_movie_stream(trimmed_imdb) {
                continue;
            }
            let base = addon.base_url();
            if base.is_empty() {
                continue;
            }
            let url = format!("{base}/stream/movie/{trimmed_imdb}.json");
            jobs.push((addon, url));
        }

        self.fetch_streams_for_jobs_streaming(jobs, on_addon_done)
            .await
    }

    /// Queries all installed movie-stream addons concurrently and returns normalized streams plus errors.
    pub async fn fetch_movie_streams_with_report(
        &self,
        addons: &[StremioAddonDescriptor],
        imdb_id: &str,
    ) -> StremioAddonQueryReport {
        self.fetch_movie_streams_streaming(addons, imdb_id, |_, _| {})
            .await
    }

    /// Queries all installed movie-stream addons concurrently and returns normalized [`StremioAddonStream`] results.
    pub async fn fetch_movie_streams(
        &self,
        addons: &[StremioAddonDescriptor],
        imdb_id: &str,
    ) -> Vec<StremioAddonStream> {
        self.fetch_movie_streams_with_report(addons, imdb_id)
            .await
            .streams
    }

    /// Queries all installed series-stream addons concurrently (with a per-addon timeout)
    /// and returns normalized [`StremioAddonStream`] results plus per-addon diagnostic errors.
    pub async fn fetch_episode_streams_with_report(
        &self,
        addons: &[StremioAddonDescriptor],
        imdb_id: &str,
        season: u32,
        episode: u32,
    ) -> StremioAddonQueryReport {
        self.fetch_episode_streams_streaming(addons, imdb_id, season, episode, |_, _| {})
            .await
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

/// Result returned by [`StremioApiClient::search_catalog_addons`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddonCatalogSearchHit {
    pub resolved_id: String,
    pub imdb_id: Option<String>,
    pub kitsu_id: Option<String>,
    pub title: String,
    pub score: i32,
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
                    ..Default::default()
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
                    ..Default::default()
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

    #[test]
    fn addon_descriptor_helpers_cover_canonical_id_display_name_and_meta_routing() {
        let desc = StremioAddonDescriptor {
            transport_url: "STREMIO://Kitsu.Example.COM/manifest.json/".to_string(),
            transport_name: Some("Fallback Name".to_string()),
            manifest: StremioAddonManifest {
                id: "com.example.kitsu".to_string(),
                name: String::new(),
                version: Some("1.2.3".to_string()),
                description: Some("Anime catalog & meta".to_string()),
                logo: Some("https://kitsu.example.com/logo.png".to_string()),
                resources: vec![
                    StremioAddonResource::Detailed {
                        name: "meta".to_string(),
                        types: vec!["anime".to_string()],
                        id_prefixes: Some(vec!["kitsu:".to_string()]),
                    },
                    StremioAddonResource::Detailed {
                        name: "stream".to_string(),
                        types: vec!["anime".to_string()],
                        id_prefixes: Some(vec!["kitsu:".to_string()]),
                    },
                ],
                types: vec!["anime".to_string()],
                id_prefixes: None,
                catalogs: vec![],
            },
        };

        assert_eq!(desc.canonical_id(), "https://kitsu.example.com");
        assert_eq!(desc.display_name(), "Fallback Name");
        assert!(desc.supports_any_series_stream());
        assert!(desc.supports_series_stream("kitsu:12345"));
        assert!(!desc.supports_series_stream("tt0903747"));
        assert!(desc.supports_series_meta("kitsu:12345"));
        assert!(!desc.supports_series_meta("tt0903747"));

        let host_fallback = StremioAddonDescriptor {
            transport_url: "https://mediafusion.elfhosted.com/manifest.json".to_string(),
            transport_name: None,
            manifest: StremioAddonManifest::default(),
        };
        assert_eq!(host_fallback.display_name(), "mediafusion.elfhosted.com");
        assert!(!host_fallback.supports_any_series_stream());
    }

    #[test]
    fn compute_player_signature_and_stream_key_normalize_across_episodes() {
        let ep1_sig = compute_player_signature(Some("SuperFlix\nS01E01 | 1080p"), None);
        let ep2_sig = compute_player_signature(Some("SuperFlix\nS01E02 | 1080p"), None);
        assert_eq!(ep1_sig, Some("superflix | 1080p".to_string()));
        assert_eq!(ep1_sig, ep2_sig);

        assert_eq!(
            compute_player_signature(Some("Player 1 - Ep 02"), None),
            Some("player 1".to_string())
        );
        assert_eq!(
            compute_player_signature(Some("Player 2 - Episode 03"), None),
            Some("player 2".to_string())
        );
        assert_eq!(
            compute_player_signature(Some("Addon 1x05 HD"), None),
            Some("addon hd".to_string())
        );
        assert_eq!(
            compute_player_signature(None, Some("FastCDN [1080p] S01E04\nDirect Link")),
            Some("fastcdn [1080p]".to_string())
        );
        assert_eq!(compute_player_signature(Some("S01E02"), None), None);

        let s1 = StremioAddonStream {
            addon_id: "https://torrentio.example".to_string(),
            addon_name: "Torrentio".to_string(),
            name: Some("Torrentio 1080p".to_string()),
            title: Some("Show.S01E02.1080p.mkv".to_string()),
            url: Some("https://cdn.example/ep2.mkv".to_string()),
            ..Default::default()
        };
        let s2 = StremioAddonStream {
            url: Some("https://cdn.example/ep2-alt.mkv".to_string()),
            ..s1.clone()
        };
        assert_eq!(compute_stream_key(&s1), compute_stream_key(&s1));
        assert_ne!(compute_stream_key(&s1), compute_stream_key(&s2));
    }

    #[test]
    fn match_stream_for_player_path_enforces_priority_same_addon_and_failed_keys() {
        let make_stream = |addon_id: &str,
                           addon_name: &str,
                           name: Option<&str>,
                           title: Option<&str>,
                           filename: Option<&str>,
                           binge: Option<&str>,
                           url: Option<&str>,
                           info_hash: Option<&str>| {
            let mut s = StremioAddonStream {
                addon_id: addon_id.to_string(),
                addon_name: addon_name.to_string(),
                name: name.map(ToString::to_string),
                title: title.map(ToString::to_string),
                filename: filename.map(ToString::to_string),
                binge_group: binge.map(ToString::to_string),
                url: url.map(ToString::to_string),
                info_hash: info_hash.map(ToString::to_string),
                player_signature: compute_player_signature(name, title),
                ..Default::default()
            };
            s.stream_key = compute_stream_key(&s);
            s
        };

        let picked = make_stream(
            "https://addon-a.example",
            "AddonA",
            Some("Player 1 S01E01 1080p"),
            Some("Show.S01E01.1080p.WEB-DL.x264-FLUX.mkv"),
            Some("Show.S01E01.1080p.WEB-DL.x264-FLUX.mkv"),
            Some("bg-flux-1080p"),
            Some("https://cdn.a/ep1.mkv"),
            None,
        );
        let pref = StremioPlayerPreference::from_stream(&picked);
        assert_eq!(pref.addon_id, "https://addon-a.example");
        assert_eq!(pref.binge_group.as_deref(), Some("bg-flux-1080p"));
        assert_eq!(pref.player_signature.as_deref(), Some("player 1 1080p"));
        assert_eq!(pref.resolution.as_deref(), Some("1080p"));
        assert_eq!(pref.release_group.as_deref(), Some("FLUX"));
        assert!(pref.prefer_direct_http);

        // 1. Exact binge_group wins over player_signature and same info_hash.
        let s_sig = make_stream(
            "https://addon-a.example",
            "AddonA",
            Some("Player 1 S01E02 1080p"),
            Some("Show.S01E02.1080p-NTb.mkv"),
            None,
            Some("bg-other"),
            Some("https://cdn.a/ep2-sig.mkv"),
            None,
        );
        let s_bg = make_stream(
            "https://addon-a.example",
            "AddonA",
            Some("Player 9 S01E02 1080p"),
            Some("Show.S01E02.1080p-FLUX.mkv"),
            None,
            Some("bg-flux-1080p"),
            Some("https://cdn.a/ep2-bg.mkv"),
            None,
        );
        let matched = match_stream_for_player_path(
            &[s_sig.clone(), s_bg.clone()],
            &pref,
            Some("packhash"),
            &[],
        )
        .unwrap();
        assert_eq!(matched.url.as_deref(), Some("https://cdn.a/ep2-bg.mkv"));

        // 2. When binge_group stream is in failed_keys, falls back to exact player_signature.
        let matched_after_fail = match_stream_for_player_path(
            &[s_sig.clone(), s_bg.clone()],
            &pref,
            Some("packhash"),
            std::slice::from_ref(&s_bg.stream_key),
        )
        .unwrap();
        assert_eq!(
            matched_after_fail.url.as_deref(),
            Some("https://cdn.a/ep2-sig.mkv")
        );

        // 3. Same info_hash matches when binge_group & player_signature do not.
        let s_pack = make_stream(
            "https://addon-a.example",
            "AddonA",
            Some("Different Name"),
            Some("Show.S01E02.720p-OTHER.mkv"),
            None,
            None,
            None,
            Some("packhash"),
        );
        let matched_pack = match_stream_for_player_path(
            std::slice::from_ref(&s_pack),
            &pref,
            Some("PACKHASH"),
            &[],
        )
        .unwrap();
        assert_eq!(matched_pack.info_hash.as_deref(), Some("packhash"));

        // 4. Unambiguous (resolution, release_group, prefer_direct_http) matches.
        let s_profile = make_stream(
            "https://addon-a.example",
            "AddonA",
            Some("Renamed Mirror"),
            Some("Show.S01E02.1080p.WEB-DL-FLUX.mkv"),
            None,
            None,
            Some("https://cdn.a/ep2-flux.mkv"),
            None,
        );
        let s_other_group = make_stream(
            "https://addon-a.example",
            "AddonA",
            Some("Other Mirror"),
            Some("Show.S01E02.1080p.WEB-DL-NTb.mkv"),
            None,
            None,
            Some("https://cdn.a/ep2-ntb.mkv"),
            None,
        );
        let matched_profile = match_stream_for_player_path(
            &[s_other_group.clone(), s_profile.clone()],
            &pref,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(
            matched_profile.url.as_deref(),
            Some("https://cdn.a/ep2-flux.mkv")
        );

        // Ambiguous profile (two streams with same resolution & release_group) -> None.
        let s_profile_dup = make_stream(
            "https://addon-a.example",
            "AddonA",
            Some("Renamed Mirror 2"),
            Some("Show.S01E02.1080p.WEB-DL-FLUX.mkv"),
            None,
            None,
            Some("https://cdn.a/ep2-flux-2.mkv"),
            None,
        );
        assert!(
            match_stream_for_player_path(&[s_profile, s_profile_dup], &pref, None, &[]).is_none()
        );

        // 5. Strict same-addon check: never jumps to a different addon even with identical binge_group!
        let other_addon_stream = make_stream(
            "https://addon-b.example",
            "AddonB",
            Some("Player 1 S01E02 1080p"),
            Some("Show.S01E02.1080p.WEB-DL-FLUX.mkv"),
            None,
            Some("bg-flux-1080p"),
            Some("https://cdn.b/ep2.mkv"),
            None,
        );
        assert!(match_stream_for_player_path(&[other_addon_stream], &pref, None, &[]).is_none());

        // 6. Without release_group, a failed named player does NOT silently switch to a different named player.
        let named_p1 = make_stream(
            "https://addon-a.example",
            "AddonA",
            Some("Player 1 1080p"),
            None,
            None,
            None,
            Some("https://cdn.a/p1-ep1.mp4"),
            None,
        );
        let named_pref = StremioPlayerPreference::from_stream(&named_p1);
        let named_p2 = make_stream(
            "https://addon-a.example",
            "AddonA",
            Some("Player 2 1080p"),
            None,
            None,
            None,
            Some("https://cdn.a/p2-ep2.mp4"),
            None,
        );
        assert!(match_stream_for_player_path(&[named_p2], &named_pref, None, &[]).is_none());
    }

    #[tokio::test]
    async fn get_library_items_filters_removed_and_tolerates_malformed_entries() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.contains("POST /api/datastoreGet"));
            assert!(req.contains("\"collection\":\"libraryItem\""));
            assert!(req.contains("\"all\":true"));

            let body = r#"{"result":[
                {"_id":"tt0903747","name":"Breaking Bad","type":"series","removed":false,"state":{"video_id":"tt0903747:1:2","timeOffset":120000}},
                {"_id":"tt0944947","name":"Game of Thrones","type":"series","removed":true,"state":{"video_id":"tt0944947:1:1"}},
                {"_id":"kitsu:12345","name":"Frieren","type":"anime","removed":false,"state":{"video_id":"kitsu:12345:5"}},
                {"corruptWithoutId":true}
            ]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        });

        let api = StremioApiClient::with_base_url(format!("http://{addr}")).unwrap();
        let items = api.get_library_items("auth-key-1").await.unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "tt0903747");
        assert_eq!(items[0].state.video_id.as_deref(), Some("tt0903747:1:2"));
        assert_eq!(items[1].id, "kitsu:12345");
        assert_eq!(items[1].state.video_id.as_deref(), Some("kitsu:12345:5"));
    }

    #[tokio::test]
    async fn fetch_addon_series_meta_and_kitsu_anime_stream_routing() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);

                let body = if req.contains("GET /anime-addon/meta/anime/kitsu:12345.json") {
                    r#"{"meta":{"id":"kitsu:12345","name":"Sousou no Frieren","videos":[{"id":"kitsu:12345:1","season":1,"episode":1,"number":1,"title":"The Journey's End","name":"Alt Title"},{"id":"kitsu:12345:2","number":2,"name":"It Didn't Have to Be Magic"}]}}"#
                } else if req.contains("GET /anime-addon/stream/anime/kitsu:12345:1:2.json") {
                    r#"{"streams":[{"name":"AnimeAddon S01E02\n1080p","title":"[SubsPlease] Frieren - 02.mkv","url":"https://anime.cdn/ep2.mkv","behaviorHints":{"bingeGroup":"anime-sp-1080p","filename":"Frieren.S01E02.1080p.mkv"}}]}"#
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

        let addon = StremioAddonDescriptor {
            transport_url: format!("http://{addr}/anime-addon/manifest.json"),
            transport_name: None,
            manifest: StremioAddonManifest {
                id: "com.example.anime".to_string(),
                name: "AnimeAddon".to_string(),
                resources: vec![
                    StremioAddonResource::Detailed {
                        name: "meta".to_string(),
                        types: vec!["anime".to_string()],
                        id_prefixes: Some(vec!["kitsu:".to_string()]),
                    },
                    StremioAddonResource::Detailed {
                        name: "stream".to_string(),
                        types: vec!["anime".to_string()],
                        id_prefixes: Some(vec!["kitsu:".to_string()]),
                    },
                ],
                types: vec!["anime".to_string()],
                id_prefixes: Some(vec!["kitsu:".to_string()]),
                ..Default::default()
            },
        };

        let api = StremioApiClient::new().unwrap();
        let meta = api
            .fetch_addon_series_meta(std::slice::from_ref(&addon), "kitsu:12345")
            .await
            .unwrap();
        assert_eq!(meta.id, "kitsu:12345");
        assert_eq!(meta.videos.len(), 2);
        assert_eq!(meta.videos[0].season, 1);
        assert_eq!(meta.videos[0].episode, 1);
        assert_eq!(meta.videos[0].title.as_deref(), Some("The Journey's End"));
        assert_eq!(meta.videos[1].season, 1);
        assert_eq!(meta.videos[1].episode, 2);

        let report = api
            .fetch_episode_streams_with_report(&[addon], "kitsu:12345", 1, 2)
            .await;
        assert_eq!(report.queried_addons, 1);
        assert!(report.errors.is_empty());
        assert_eq!(report.streams.len(), 1);
        let s = &report.streams[0];
        assert_eq!(s.addon_id, format!("http://{addr}/anime-addon"));
        assert_eq!(s.addon_name, "AnimeAddon");
        assert_eq!(s.player_signature.as_deref(), Some("animeaddon 1080p"));
        assert_eq!(s.filename.as_deref(), Some("Frieren.S01E02.1080p.mkv"));
        assert!(!s.stream_key.is_empty());
        assert_eq!(s.stream_key, compute_stream_key(s));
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

    #[test]
    fn addon_timeouts_and_supports_subtitles_cover_manifest_variants() {
        assert_eq!(ADDON_QUERY_TIMEOUT, Duration::from_secs(8));
        assert_eq!(ADDON_META_TIMEOUT, Duration::from_secs(6));

        let sub_name = StremioAddonDescriptor {
            transport_url: "https://subs.example/manifest.json".to_string(),
            transport_name: None,
            manifest: StremioAddonManifest {
                id: "subs-name".to_string(),
                resources: vec![StremioAddonResource::Name("subtitles".to_string())],
                ..Default::default()
            },
        };
        assert!(sub_name.supports_subtitles());

        let sub_detailed = StremioAddonDescriptor {
            transport_url: "https://subs2.example/manifest.json".to_string(),
            transport_name: None,
            manifest: StremioAddonManifest {
                id: "subs-detailed".to_string(),
                resources: vec![StremioAddonResource::Detailed {
                    name: "subtitles".to_string(),
                    types: vec!["movie".to_string(), "series".to_string()],
                    id_prefixes: Some(vec!["tt".to_string()]),
                }],
                ..Default::default()
            },
        };
        assert!(sub_detailed.supports_subtitles());

        let stream_only = StremioAddonDescriptor {
            transport_url: "https://stream.example/manifest.json".to_string(),
            transport_name: None,
            manifest: StremioAddonManifest {
                id: "stream-only".to_string(),
                resources: vec![
                    StremioAddonResource::Name("stream".to_string()),
                    StremioAddonResource::Name("meta".to_string()),
                ],
                ..Default::default()
            },
        };
        assert!(!stream_only.supports_subtitles());
    }

    #[tokio::test]
    async fn addon_collection_with_update_sends_requested_flag_and_defaults_false() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                if idx == 0 {
                    assert!(req.contains("\"update\":false"));
                } else {
                    assert!(req.contains("\"update\":true"));
                }
                let body = r#"{"result":{"addons":[]}}"#;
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
        assert!(api.get_addon_collection("auth-1").await.unwrap().is_empty());
        assert!(api
            .get_addon_collection_with_update("auth-1", true)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn fetch_addon_series_meta_returns_first_non_empty_and_aborts_slow_addons() {
        let fast_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fast_addr = fast_listener.local_addr().unwrap();
        let slow_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let slow_addr = slow_listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (mut stream, _) = slow_listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf).await;
            tokio::time::sleep(Duration::from_secs(4)).await;
        });

        tokio::spawn(async move {
            let (mut stream, _) = fast_listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf).await;
            let body = r#"{"meta":{"id":"tt0903747","name":"Breaking Bad","videos":[{"id":"tt0903747:1:1","season":1,"episode":1,"name":"Pilot"}]}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        });

        let slow_addon = StremioAddonDescriptor {
            transport_url: format!("http://{slow_addr}/manifest.json"),
            transport_name: None,
            manifest: StremioAddonManifest {
                id: "slow-meta".to_string(),
                name: "SlowMeta".to_string(),
                resources: vec![StremioAddonResource::Name("meta".to_string())],
                types: vec!["series".to_string()],
                ..Default::default()
            },
        };
        let fast_addon = StremioAddonDescriptor {
            transport_url: format!("http://{fast_addr}/manifest.json"),
            transport_name: None,
            manifest: StremioAddonManifest {
                id: "fast-meta".to_string(),
                name: "FastMeta".to_string(),
                resources: vec![StremioAddonResource::Name("meta".to_string())],
                types: vec!["series".to_string()],
                ..Default::default()
            },
        };

        let api = StremioApiClient::new().unwrap();
        let started = std::time::Instant::now();
        // Put slow addon FIRST to prove parallel JoinSet does not wait sequentially for it.
        let meta = api
            .fetch_addon_series_meta(&[slow_addon, fast_addon], "tt0903747")
            .await
            .unwrap();
        let elapsed = started.elapsed();

        assert_eq!(meta.videos.len(), 1);
        assert!(
            elapsed < Duration::from_secs(2),
            "parallel meta lookup stalled for {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn fetch_episode_streams_streaming_delivers_fast_addon_before_slow_addon() {
        let fast_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fast_addr = fast_listener.local_addr().unwrap();
        let slow_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let slow_addr = slow_listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (mut stream, _) = fast_listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf).await;
            let body =
                r#"{"streams":[{"name":"Fast 1080p","url":"https://fast.example/ep1.mp4"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        });

        tokio::spawn(async move {
            let (mut stream, _) = slow_listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf).await;
            tokio::time::sleep(Duration::from_millis(600)).await;
            let body = r#"{"streams":[{"name":"Slow 720p","url":"https://slow.example/ep1.mp4"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        });

        let slow_addon = StremioAddonDescriptor {
            transport_url: format!("http://{slow_addr}/manifest.json"),
            transport_name: None,
            manifest: StremioAddonManifest {
                id: "slow".to_string(),
                name: "SlowAddon".to_string(),
                resources: vec![StremioAddonResource::Name("stream".to_string())],
                types: vec!["series".to_string()],
                ..Default::default()
            },
        };
        let fast_addon = StremioAddonDescriptor {
            transport_url: format!("http://{fast_addr}/manifest.json"),
            transport_name: None,
            manifest: StremioAddonManifest {
                id: "fast".to_string(),
                name: "FastAddon".to_string(),
                resources: vec![StremioAddonResource::Name("stream".to_string())],
                types: vec!["series".to_string()],
                ..Default::default()
            },
        };

        let api = StremioApiClient::new().unwrap();
        let started = std::time::Instant::now();
        let mut events: Vec<(String, std::time::Duration, usize)> = Vec::new();
        let report = api
            .fetch_episode_streams_streaming(
                &[slow_addon, fast_addon],
                "tt0903747",
                1,
                1,
                |desc, res| {
                    let count = res.map(|s| s.len()).unwrap_or(0);
                    events.push((desc.display_name(), started.elapsed(), count));
                },
            )
            .await;

        assert_eq!(report.queried_addons, 2);
        assert!(report.errors.is_empty());
        assert_eq!(report.streams.len(), 2);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].0, "FastAddon");
        assert_eq!(events[0].2, 1);
        assert!(events[0].1 < Duration::from_millis(400));
        assert_eq!(events[1].0, "SlowAddon");
        assert_eq!(events[1].2, 1);
        assert!(events[1].1 >= Duration::from_millis(500));
    }

    #[tokio::test]
    async fn search_catalog_addons_matches_fuzzy_anime_titles_and_prefers_imdb_id() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let body = if first_line
                        .contains("/kitsu/catalog/anime/kitsu-anime-list/search=Tempal")
                    {
                        r#"{"metas":[{"id":"kitsu:10381","type":"movie","name":"Chikara Bashi"},{"id":"kitsu:50743","imdb_id":"tt43691353","type":"series","name":"Temppal: Item no Chikara"}]}"#
                    } else {
                        r#"{"metas":[]}"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let kitsu_addon = StremioAddonDescriptor {
            transport_url: format!("http://{addr}/kitsu/manifest.json"),
            transport_name: None,
            manifest: StremioAddonManifest {
                id: "community.anime.kitsu".to_string(),
                name: "Anime Kitsu".to_string(),
                resources: vec![StremioAddonResource::Name("catalog".to_string())],
                types: vec!["anime".to_string(), "series".to_string()],
                catalogs: vec![StremioAddonCatalog {
                    media_type: "anime".to_string(),
                    id: "kitsu-anime-list".to_string(),
                    name: Some("Kitsu".to_string()),
                    extra: vec![StremioAddonCatalogExtra {
                        name: "search".to_string(),
                        is_required: true,
                    }],
                    extra_supported: Vec::new(),
                }],
                ..Default::default()
            },
        };

        // Pre-upgrade cache omission fallback also yields kitsu-anime-list.
        let legacy_kitsu = StremioAddonDescriptor {
            manifest: StremioAddonManifest {
                catalogs: Vec::new(),
                ..kitsu_addon.manifest.clone()
            },
            ..kitsu_addon.clone()
        };
        assert_eq!(
            legacy_kitsu.searchable_series_catalogs(),
            vec![("anime".to_string(), "kitsu-anime-list".to_string())]
        );

        let api = StremioApiClient::new().unwrap();
        let hit = api
            .search_catalog_addons(&[kitsu_addon], &["Tempal - Item no Chikara".to_string()])
            .await
            .expect("kitsu catalog hit");
        assert_eq!(hit.resolved_id, "tt43691353");
        assert_eq!(hit.imdb_id.as_deref(), Some("tt43691353"));
        assert_eq!(hit.kitsu_id.as_deref(), Some("kitsu:50743"));
        assert!(hit.score >= 80);

        let miss = api
            .search_catalog_addons(&[legacy_kitsu], &["Completely Unrelated".to_string()])
            .await;
        assert!(miss.is_none());
    }

    #[tokio::test]
    async fn supports_movie_stream_and_fetch_movie_streams_streaming_hit_movie_endpoint() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_paths = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_paths_srv = std::sync::Arc::clone(&seen_paths);

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                seen_paths_srv.lock().unwrap().push(path.clone());

                let body = if path == "/movie-addon/stream/movie/tt15239678.json" {
                    r#"{"streams":[{"name":"MovieAddon 4K","title":"Dune.Part.Two.2024.2160p.mkv","url":"https://cdn.example.com/dune2.mkv"}]}"#
                } else {
                    r#"{"streams":[]}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        let movie_addon = StremioAddonDescriptor {
            transport_url: format!("http://{addr}/movie-addon/manifest.json"),
            transport_name: Some("Movie Addon".to_string()),
            manifest: StremioAddonManifest {
                id: "com.test.movies".to_string(),
                name: "Movie Addon".to_string(),
                resources: vec![StremioAddonResource::Name("stream".to_string())],
                types: vec!["movie".to_string()],
                id_prefixes: Some(vec!["tt".to_string()]),
                ..Default::default()
            },
        };
        let series_only_addon = StremioAddonDescriptor {
            transport_url: format!("http://{addr}/series-addon/manifest.json"),
            transport_name: Some("Series Only".to_string()),
            manifest: StremioAddonManifest {
                id: "com.test.series".to_string(),
                name: "Series Only".to_string(),
                resources: vec![StremioAddonResource::Name("stream".to_string())],
                types: vec!["series".to_string()],
                id_prefixes: Some(vec!["tt".to_string()]),
                ..Default::default()
            },
        };

        assert!(movie_addon.supports_any_movie_stream());
        assert!(movie_addon.supports_movie_stream("tt15239678"));
        assert!(!movie_addon.supports_movie_stream("kitsu:123"));
        assert!(!movie_addon.supports_any_series_stream());
        assert!(!series_only_addon.supports_any_movie_stream());
        assert!(!series_only_addon.supports_movie_stream("tt15239678"));

        let api = StremioApiClient::new().unwrap();
        let mut callbacks = 0usize;
        let report = api
            .fetch_movie_streams_streaming(
                &[movie_addon, series_only_addon],
                "tt15239678",
                |_addon, res| {
                    callbacks += 1;
                    assert!(res.is_ok());
                    assert_eq!(res.unwrap().len(), 1);
                },
            )
            .await;

        assert_eq!(callbacks, 1);
        assert_eq!(report.queried_addons, 1);
        assert!(report.errors.is_empty());
        assert_eq!(report.streams.len(), 1);
        assert_eq!(
            report.streams[0].url.as_deref(),
            Some("https://cdn.example.com/dune2.mkv")
        );
        assert_eq!(
            *seen_paths.lock().unwrap(),
            vec!["/movie-addon/stream/movie/tt15239678.json".to_string()]
        );
    }
}
