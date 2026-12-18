//! SponsorBlock, AniSkip, and MKV/MP4 chapter skip-segment discovery,
//! unified sorting/merging, and runtime auto-skip + 5-second Undo Skip tracker.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use mpv_bridge::{
    ChapterInfo, SkipSegment, SkipSegmentActionType, SkipSegmentCategory, SkipSegmentSource,
};
use regex::Regex;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};

use crate::{MediaIntelError, Result};

/// Default SponsorBlock API base URL.
pub const SPONSORBLOCK_BASE_URL: &str = "https://sponsor.ajay.app";

/// Default AniSkip API base URL.
pub const ANISKIP_BASE_URL: &str = "https://api.aniskip.com";

/// Default IntroDB API base URL for TV intro, recap, and outro timestamps.
pub const INTRODB_BASE_URL: &str = "https://api.introdb.app";

/// Default ARM IMDb-to-MAL ID mapping API base URL.
pub const ARM_BASE_URL: &str = "https://arm.haglund.dev";

/// Default Jikan v4 MyAnimeList search API base URL.
pub const JIKAN_BASE_URL: &str = "https://api.jikan.moe";

/// Default Kitsu public anime Edge API base URL.
pub const KITSU_BASE_URL: &str = "https://kitsu.app";

/// Timeout applied to background MAL ID resolution requests.
const MAL_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
const ANIME_ALIAS_LOOKUP_TIMEOUT: Duration = Duration::from_millis(2500);
const INTRODB_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
const INTRODB_MIN_CONFIDENCE: f64 = 0.25;

/// Default `"Undo Skip"` availability window (`5 seconds`).
pub const DEFAULT_UNDO_WINDOW: Duration = Duration::from_secs(5);

/// Default SponsorBlock categories requested when querying `skipSegments`.
pub const DEFAULT_SPONSORBLOCK_CATEGORIES: &[&str] = &[
    "sponsor",
    "intro",
    "outro",
    "selfpromo",
    "interaction",
    "music_offtopic",
    "preview",
    "filler",
];

#[derive(Debug, Deserialize)]
struct SponsorBlockRawSegment {
    segment: [f64; 2],
    #[serde(rename = "UUID")]
    uuid: String,
    category: String,
    #[serde(default, rename = "actionType")]
    action_type: Option<String>,
}

/// Async client for the SponsorBlock REST API (`https://sponsor.ajay.app/api/skipSegments`).
#[derive(Debug, Clone)]
pub struct SponsorBlockClient {
    base_url: String,
    http: reqwest::Client,
}

impl SponsorBlockClient {
    /// Creates a new SponsorBlock client targeting `https://sponsor.ajay.app`.
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .user_agent(format!("FloatPlay/{}", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self::with_client(http))
    }

    /// Creates a SponsorBlock client reusing a shared `reqwest::Client`.
    pub fn with_client(client: reqwest::Client) -> Self {
        Self {
            base_url: SPONSORBLOCK_BASE_URL.to_string(),
            http: client,
        }
    }

    /// Creates a SponsorBlock client with a custom base URL (for tests or mirrors).
    pub fn with_base_url(base_url: impl Into<String>) -> Result<Self> {
        let mut client = Self::new()?;
        client.base_url = base_url.into().trim_end_matches('/').to_string();
        Ok(client)
    }

    /// Creates a SponsorBlock client with a custom base URL and shared `reqwest::Client`.
    pub fn with_base_url_and_client(base_url: impl Into<String>, client: reqwest::Client) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            http: client,
        }
    }

    /// Queries skip segments for a YouTube `video_id`. Returns empty `Vec` on HTTP `404`.
    pub async fn fetch_segments(
        &self,
        video_id: &str,
        categories: Option<&[&str]>,
    ) -> Result<Vec<SkipSegment>> {
        let trimmed = video_id.trim();
        if trimmed.is_empty() {
            return Err(MediaIntelError::InvalidInput(
                "SponsorBlock video_id must not be empty".to_string(),
            ));
        }

        let cats = categories.unwrap_or(DEFAULT_SPONSORBLOCK_CATEGORIES);
        let cats_json = serde_json::to_string(cats)?;
        let actions_json = serde_json::to_string(&["skip", "mute", "poi"])?;

        let mut parsed = url::Url::parse(&format!("{}/api/skipSegments", self.base_url))?;
        parsed
            .query_pairs_mut()
            .append_pair("videoID", trimmed)
            .append_pair("categories", &cats_json)
            .append_pair("actionTypes", &actions_json);

        let url = parsed.to_string();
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

        let raw = resp.json::<Vec<SponsorBlockRawSegment>>().await?;
        let segments = raw
            .into_iter()
            .filter_map(|item| {
                let start_sec = item.segment[0];
                let end_sec = item.segment[1];
                if !start_sec.is_finite()
                    || !end_sec.is_finite()
                    || start_sec < 0.0
                    || end_sec < start_sec
                {
                    return None;
                }
                let category = map_sponsorblock_category(&item.category);
                let action_type = match item.action_type.as_deref() {
                    Some("mute") => SkipSegmentActionType::Mute,
                    Some("poi") => SkipSegmentActionType::Poi,
                    _ => SkipSegmentActionType::Skip,
                };
                if action_type != SkipSegmentActionType::Poi && end_sec <= start_sec {
                    return None;
                }
                Some(SkipSegment {
                    id: format!("sb:{}", item.uuid),
                    start_sec,
                    end_sec,
                    category,
                    source: SkipSegmentSource::Sponsorblock,
                    label: Some(sponsorblock_label(&item.category)),
                    auto_skip: Some(action_type == SkipSegmentActionType::Skip),
                    action_type: Some(action_type),
                })
            })
            .collect();

        Ok(merge_and_sort_segments(segments))
    }
}

/// Converts a raw SponsorBlock category slug into a clean user-facing label.
#[must_use]
pub fn sponsorblock_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "sponsor" => "Sponsor".to_string(),
        "intro" => "Intro".to_string(),
        "outro" => "Outro".to_string(),
        "selfpromo" => "Self-Promo".to_string(),
        "interaction" => "Interaction".to_string(),
        "music_offtopic" => "Off-Topic".to_string(),
        "preview" => "Preview".to_string(),
        "filler" => "Filler".to_string(),
        _ => title_case_category(raw),
    }
}

/// Converts a raw AniSkip `skipType` slug into a clean user-facing label.
#[must_use]
pub fn aniskip_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "op" | "mixed-op" => "Opening".to_string(),
        "ed" | "mixed-ed" => "Ending".to_string(),
        "recap" => "Recap".to_string(),
        _ => title_case_category(raw),
    }
}

fn title_case_category(raw: &str) -> String {
    let words: Vec<String> = raw
        .trim()
        .split(|c: char| c == '_' || c == '-' || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = String::new();
                    for ch in first.to_uppercase() {
                        out.push(ch);
                    }
                    out.push_str(&chars.as_str().to_lowercase());
                    out
                }
                None => String::new(),
            }
        })
        .collect();
    if words.is_empty() {
        "Segment".to_string()
    } else {
        words.join(" ")
    }
}

fn map_sponsorblock_category(raw: &str) -> SkipSegmentCategory {
    match raw.to_ascii_lowercase().as_str() {
        "sponsor" => SkipSegmentCategory::Sponsor,
        "intro" => SkipSegmentCategory::Intro,
        "outro" => SkipSegmentCategory::Outro,
        "selfpromo" => SkipSegmentCategory::Selfpromo,
        "interaction" => SkipSegmentCategory::Interaction,
        "music_offtopic" => SkipSegmentCategory::MusicOfftopic,
        "preview" => SkipSegmentCategory::Preview,
        "filler" => SkipSegmentCategory::Filler,
        _ => SkipSegmentCategory::Chapter,
    }
}

#[derive(Debug, Deserialize)]
struct AniSkipResponse {
    #[serde(default)]
    found: bool,
    #[serde(default)]
    results: Vec<AniSkipResultItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AniSkipResultItem {
    interval: AniSkipInterval,
    skip_type: String,
    skip_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AniSkipInterval {
    start_time: f64,
    end_time: f64,
}

#[derive(Debug, Deserialize)]
struct JikanSearchResponse {
    #[serde(default)]
    data: Vec<JikanAnimeEntry>,
}

#[derive(Debug, Deserialize)]
struct JikanAnimeEntry {
    mal_id: Option<u64>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    title_english: Option<String>,
    #[serde(default)]
    title_synonyms: Vec<String>,
    #[serde(default)]
    titles: Vec<JikanTitleEntry>,
}

#[derive(Debug, Deserialize)]
struct JikanTitleEntry {
    #[serde(default)]
    title: String,
}

/// Async client for the AniSkip v2 API (`https://api.aniskip.com/v2/skip-times/...`).
#[derive(Debug, Clone)]
pub struct AniSkipClient {
    base_url: String,
    arm_base_url: String,
    jikan_base_url: String,
    kitsu_base_url: String,
    http: reqwest::Client,
}

impl AniSkipClient {
    /// Creates a new AniSkip client targeting `https://api.aniskip.com`.
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .user_agent(format!("FloatPlay/{}", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self::with_client(http))
    }

    /// Creates an AniSkip client reusing a shared `reqwest::Client`.
    pub fn with_client(client: reqwest::Client) -> Self {
        Self {
            base_url: ANISKIP_BASE_URL.to_string(),
            arm_base_url: ARM_BASE_URL.to_string(),
            jikan_base_url: JIKAN_BASE_URL.to_string(),
            kitsu_base_url: KITSU_BASE_URL.to_string(),
            http: client,
        }
    }

    /// Creates an AniSkip client with a custom base URL (for tests or mirrors).
    pub fn with_base_url(base_url: impl Into<String>) -> Result<Self> {
        let mut client = Self::new()?;
        client.base_url = base_url.into().trim_end_matches('/').to_string();
        Ok(client)
    }

    /// Creates an AniSkip client with a custom base URL and shared `reqwest::Client`.
    pub fn with_base_url_and_client(base_url: impl Into<String>, client: reqwest::Client) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            arm_base_url: ARM_BASE_URL.to_string(),
            jikan_base_url: JIKAN_BASE_URL.to_string(),
            kitsu_base_url: KITSU_BASE_URL.to_string(),
            http: client,
        }
    }

    /// Overrides the ARM ID-mapping base URL (for tests or mirrors).
    #[must_use]
    pub fn with_arm_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.arm_base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    /// Overrides the Jikan v4 base URL (for tests or mirrors).
    #[must_use]
    pub fn with_jikan_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.jikan_base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    /// Overrides the Kitsu Edge API base URL (for tests or mirrors).
    #[must_use]
    pub fn with_kitsu_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.kitsu_base_url = base_url.into().trim_end_matches('/').to_string();
        self
    }

    /// Resolves a MyAnimeList ID (`mal_id`) from an IMDb/Kitsu ID (via ARM) and/or anime title (via Jikan).
    ///
    /// Runs best-effort lookups with a 5-second per-request timeout and returns `None` on
    /// network failures, non-2xx responses, parse errors, or non-matching titles.
    pub async fn resolve_mal_id(&self, imdb_id: Option<&str>, title: Option<&str>) -> Option<u64> {
        self.resolve_mal_id_for_season(imdb_id, None, title).await
    }

    /// Season-aware variant of [`Self::resolve_mal_id`] selecting the matching TV cour from ARM
    /// when `imdb_id` maps to multiple seasons, or falling back to Jikan title matching.
    pub async fn resolve_mal_id_for_season(
        &self,
        series_or_imdb_id: Option<&str>,
        season: Option<u32>,
        title: Option<&str>,
    ) -> Option<u64> {
        if let Some(trimmed_id) = series_or_imdb_id.map(str::trim).filter(|s| !s.is_empty()) {
            let lower = trimmed_id.to_ascii_lowercase();
            if lower.len() > 2 && lower.starts_with("tt") {
                if let Some(mal_id) = self.resolve_mal_id_via_arm(&lower, season).await {
                    return Some(mal_id);
                }
            } else if let Some(kitsu_raw) = lower.strip_prefix("kitsu:") {
                let kitsu_num = kitsu_raw.split(':').next().unwrap_or("").trim();
                if !kitsu_num.is_empty() {
                    if let Some(mapped) = self.resolve_arm_kitsu_mapping(kitsu_num).await {
                        if let Some(mal_id) = mapped.mal_id {
                            return Some(mal_id);
                        }
                        if let Some(ref mapped_imdb) = mapped.imdb_id {
                            let target_season = season.or(mapped.season);
                            if let Some(mal_id) = self
                                .resolve_mal_id_via_arm(mapped_imdb, target_season)
                                .await
                            {
                                return Some(mal_id);
                            }
                        }
                    }
                }
            }
        }

        if let Some(trimmed_title) = title.map(str::trim).filter(|s| !s.is_empty()) {
            if !normalize_anime_title(trimmed_title).is_empty() {
                return self.resolve_mal_id_via_jikan(trimmed_title).await;
            }
        }

        None
    }

    /// Resolves `(imdb_id, season)` for a `kitsu:<id>` series via ARM `/api/v2/ids?source=kitsu`.
    pub async fn resolve_imdb_from_kitsu(&self, kitsu_id: &str) -> Option<(String, Option<u32>)> {
        let trimmed = kitsu_id.trim();
        let raw_num = trimmed
            .strip_prefix("kitsu:")
            .or_else(|| trimmed.strip_prefix("KITSU:"))
            .unwrap_or(trimmed)
            .split(':')
            .next()
            .unwrap_or("")
            .trim();
        if raw_num.is_empty() || !raw_num.chars().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        let mapped = self.resolve_arm_kitsu_mapping(raw_num).await?;
        mapped.imdb_id.map(|imdb| (imdb, mapped.season))
    }

    /// Cross-validates an IMDb series candidate (`tt...`) against a romaji/alias `query_title`
    /// via ARM (`/api/v2/imdb?id=...`) + Kitsu Edge/Jikan titles.
    ///
    /// Returns `false` immediately for non-anime IMDb IDs where ARM returns 404/empty.
    pub async fn verify_imdb_candidate_matches_title(
        &self,
        imdb_id: &str,
        query_title: &str,
    ) -> bool {
        let norm_imdb = imdb_id.trim().to_ascii_lowercase();
        let trimmed_query = query_title.trim();
        if !norm_imdb.starts_with("tt") || norm_imdb.len() <= 2 || trimmed_query.is_empty() {
            return false;
        }

        let entries = self.resolve_arm_imdb_entries(&norm_imdb).await;
        if entries.is_empty() {
            return false;
        }

        for entry in &entries {
            if let Some(ref slug) = entry.anime_planet_slug {
                let slug_title = slug.replace('-', " ");
                if crate::stremio::fuzzy_series_title_score(&slug_title, trimmed_query) >= 65 {
                    return true;
                }
            }
        }

        if let Some(kitsu_id) = entries.iter().find_map(|e| e.kitsu_id) {
            if self
                .kitsu_anime_matches_title(kitsu_id, trimmed_query)
                .await
            {
                return true;
            }
        }

        if let Some(mal_id) = entries.iter().find_map(|e| e.mal_id) {
            if self.jikan_anime_matches_title(mal_id, trimmed_query).await {
                return true;
            }
        }

        false
    }

    async fn resolve_arm_imdb_entries(&self, imdb_id: &str) -> Vec<ArmAnimeMapping> {
        let Ok(mut parsed) = url::Url::parse(&format!("{}/api/v2/imdb", self.arm_base_url)) else {
            return Vec::new();
        };
        parsed.query_pairs_mut().append_pair("id", imdb_id);

        let Ok(resp) = self
            .http
            .get(parsed.as_str())
            .timeout(ANIME_ALIAS_LOOKUP_TIMEOUT)
            .send()
            .await
        else {
            return Vec::new();
        };
        if !resp.status().is_success() {
            return Vec::new();
        }
        let Ok(value) = resp.json::<serde_json::Value>().await else {
            return Vec::new();
        };
        match value {
            serde_json::Value::Object(ref map) => {
                extract_arm_mapping_obj(map).into_iter().collect()
            }
            serde_json::Value::Array(ref items) => items
                .iter()
                .filter_map(|item| item.as_object().and_then(extract_arm_mapping_obj))
                .collect(),
            _ => Vec::new(),
        }
    }

    async fn kitsu_anime_matches_title(&self, kitsu_id: u64, query_title: &str) -> bool {
        #[derive(Debug, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct KitsuAttrs {
            #[serde(default)]
            canonical_title: Option<String>,
            #[serde(default)]
            titles: std::collections::BTreeMap<String, String>,
            #[serde(default)]
            abbreviated_titles: Vec<String>,
        }
        #[derive(Debug, Deserialize)]
        struct KitsuData {
            attributes: KitsuAttrs,
        }
        #[derive(Debug, Deserialize)]
        struct KitsuAnimeResp {
            data: KitsuData,
        }

        let url = format!("{}/api/edge/anime/{kitsu_id}", self.kitsu_base_url);
        let Ok(resp) = self
            .http
            .get(&url)
            .timeout(ANIME_ALIAS_LOOKUP_TIMEOUT)
            .header(reqwest::header::ACCEPT, "application/vnd.api+json")
            .send()
            .await
        else {
            return false;
        };
        if !resp.status().is_success() {
            return false;
        }
        let Ok(payload) = resp.json::<KitsuAnimeResp>().await else {
            return false;
        };
        let attrs = payload.data.attributes;
        let candidates = attrs
            .canonical_title
            .iter()
            .chain(attrs.titles.values())
            .chain(attrs.abbreviated_titles.iter());
        for cand in candidates {
            if crate::stremio::fuzzy_series_title_score(cand, query_title) >= 65 {
                return true;
            }
        }
        false
    }

    async fn jikan_anime_matches_title(&self, mal_id: u64, query_title: &str) -> bool {
        #[derive(Debug, Deserialize)]
        struct JikanSingleResp {
            data: JikanAnimeEntry,
        }

        let url = format!("{}/v4/anime/{mal_id}", self.jikan_base_url);
        let Ok(resp) = self
            .http
            .get(&url)
            .timeout(ANIME_ALIAS_LOOKUP_TIMEOUT)
            .send()
            .await
        else {
            return false;
        };
        if !resp.status().is_success() {
            return false;
        }
        let Ok(payload) = resp.json::<JikanSingleResp>().await else {
            return false;
        };
        let entry = &payload.data;
        if jikan_title_matches(query_title, entry) {
            return true;
        }
        let candidates = entry
            .title
            .iter()
            .chain(entry.title_english.iter())
            .chain(entry.title_synonyms.iter())
            .chain(entry.titles.iter().map(|t| &t.title));
        candidates
            .into_iter()
            .any(|cand| crate::stremio::fuzzy_series_title_score(cand, query_title) >= 65)
    }

    async fn resolve_arm_kitsu_mapping(&self, kitsu_num: &str) -> Option<ArmAnimeMapping> {
        let mut parsed = url::Url::parse(&format!("{}/api/v2/ids", self.arm_base_url)).ok()?;
        parsed
            .query_pairs_mut()
            .append_pair("source", "kitsu")
            .append_pair("id", kitsu_num);

        let resp = self
            .http
            .get(parsed.as_str())
            .timeout(MAL_LOOKUP_TIMEOUT)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let value: serde_json::Value = resp.json().await.ok()?;
        extract_arm_mapping(&value)
    }

    async fn resolve_mal_id_via_arm(&self, imdb_id: &str, season: Option<u32>) -> Option<u64> {
        let mut parsed = url::Url::parse(&format!("{}/api/v2/imdb", self.arm_base_url)).ok()?;
        parsed.query_pairs_mut().append_pair("id", imdb_id);

        let resp = self
            .http
            .get(parsed.as_str())
            .timeout(MAL_LOOKUP_TIMEOUT)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let value: serde_json::Value = resp.json().await.ok()?;
        extract_arm_mal_id_for_season(&value, season)
    }

    async fn resolve_mal_id_via_jikan(&self, title: &str) -> Option<u64> {
        let mut parsed = url::Url::parse(&format!("{}/v4/anime", self.jikan_base_url)).ok()?;
        parsed
            .query_pairs_mut()
            .append_pair("q", title)
            .append_pair("limit", "1");

        let resp = self
            .http
            .get(parsed.as_str())
            .timeout(MAL_LOOKUP_TIMEOUT)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let payload: JikanSearchResponse = resp.json().await.ok()?;
        let entry = payload.data.first()?;
        let mal_id = entry.mal_id.filter(|&id| id > 0)?;
        if jikan_title_matches(title, entry) {
            Some(mal_id)
        } else {
            None
        }
    }

    /// Queries AniSkip timestamps for a MyAnimeList ID (`mal_id`) and `episode_number`.
    pub async fn fetch_skip_times(
        &self,
        mal_id: u64,
        episode_number: u32,
        episode_length_sec: Option<f64>,
    ) -> Result<Vec<SkipSegment>> {
        let mut parsed = url::Url::parse(&format!(
            "{}/v2/skip-times/{mal_id}/{episode_number}",
            self.base_url
        ))?;
        {
            let mut pairs = parsed.query_pairs_mut();
            for skip_type in ["op", "ed", "recap", "mixed-op", "mixed-ed"] {
                pairs.append_pair("types", skip_type);
            }
            let len = episode_length_sec
                .filter(|d| d.is_finite() && *d >= 0.0)
                .unwrap_or(0.0);
            pairs.append_pair("episodeLength", &format!("{len:.3}"));
        }

        let url = parsed.to_string();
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

        let payload = resp.json::<AniSkipResponse>().await?;
        if !payload.found {
            return Ok(Vec::new());
        }

        let segments = payload
            .results
            .into_iter()
            .filter_map(|item| {
                let start = item.interval.start_time;
                let end = item.interval.end_time;
                if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start {
                    return None;
                }
                let category = match item.skip_type.to_ascii_lowercase().as_str() {
                    "op" | "mixed-op" => SkipSegmentCategory::Op,
                    "ed" | "mixed-ed" => SkipSegmentCategory::Ed,
                    "recap" => SkipSegmentCategory::Recap,
                    _ => SkipSegmentCategory::Chapter,
                };
                Some(SkipSegment {
                    id: format!("aniskip:{}", item.skip_id),
                    start_sec: start,
                    end_sec: end,
                    category,
                    source: SkipSegmentSource::Aniskip,
                    label: Some(aniskip_label(&item.skip_type)),
                    auto_skip: Some(true),
                    action_type: Some(SkipSegmentActionType::Skip),
                })
            })
            .collect();

        Ok(merge_and_sort_segments(segments))
    }
}

#[derive(Debug, Deserialize)]
struct IntroDbSegmentEntry {
    #[serde(default)]
    start_sec: Option<f64>,
    #[serde(default)]
    end_sec: Option<f64>,
    #[serde(default)]
    start_ms: Option<u64>,
    #[serde(default)]
    end_ms: Option<u64>,
    #[serde(default)]
    confidence: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct IntroDbResponse {
    #[serde(default)]
    intro: Option<IntroDbSegmentEntry>,
    #[serde(default)]
    recap: Option<IntroDbSegmentEntry>,
    #[serde(default)]
    outro: Option<IntroDbSegmentEntry>,
}

/// Async client for the IntroDB API (`https://api.introdb.app/segments`).
#[derive(Debug, Clone)]
pub struct IntroDbClient {
    base_url: String,
    http: reqwest::Client,
}

impl IntroDbClient {
    /// Creates a new IntroDB client targeting `https://api.introdb.app`.
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(INTRODB_LOOKUP_TIMEOUT)
            .user_agent(format!("FloatPlay/{}", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self::with_client(http))
    }

    /// Creates an IntroDB client reusing a shared `reqwest::Client`.
    pub fn with_client(client: reqwest::Client) -> Self {
        Self {
            base_url: INTRODB_BASE_URL.to_string(),
            http: client,
        }
    }

    /// Creates an IntroDB client with a custom base URL (for tests or mirrors).
    pub fn with_base_url(base_url: impl Into<String>) -> Result<Self> {
        let mut client = Self::new()?;
        client.base_url = base_url.into().trim_end_matches('/').to_string();
        Ok(client)
    }

    /// Creates an IntroDB client with a custom base URL and shared `reqwest::Client`.
    pub fn with_base_url_and_client(base_url: impl Into<String>, client: reqwest::Client) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            http: client,
        }
    }

    /// Queries intro, recap, and outro segments for an IMDb episode.
    ///
    /// Returns an empty `Vec` on HTTP `400`/`404` or invalid/missing inputs.
    pub async fn fetch_segments(
        &self,
        imdb_id: &str,
        season: u32,
        episode: u32,
    ) -> Result<Vec<SkipSegment>> {
        let normalized_imdb = imdb_id.trim().to_ascii_lowercase();
        if !normalized_imdb.starts_with("tt") || season == 0 || episode == 0 {
            return Ok(Vec::new());
        }

        let mut parsed = url::Url::parse(&format!("{}/segments", self.base_url))?;
        {
            let mut pairs = parsed.query_pairs_mut();
            pairs.append_pair("imdb_id", &normalized_imdb);
            pairs.append_pair("season", &season.to_string());
            pairs.append_pair("episode", &episode.to_string());
        }

        let url = parsed.to_string();
        let resp = self
            .http
            .get(&url)
            .timeout(INTRODB_LOOKUP_TIMEOUT)
            .send()
            .await?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND || status == StatusCode::BAD_REQUEST {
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

        let payload = resp.json::<IntroDbResponse>().await?;
        let id_prefix = format!("introdb:{normalized_imdb}:s{season}e{episode}");
        let candidates = [
            parse_introdb_segment(
                payload.intro,
                &id_prefix,
                "intro",
                SkipSegmentCategory::Intro,
                "Intro",
            ),
            parse_introdb_segment(
                payload.recap,
                &id_prefix,
                "recap",
                SkipSegmentCategory::Recap,
                "Recap",
            ),
            parse_introdb_segment(
                payload.outro,
                &id_prefix,
                "outro",
                SkipSegmentCategory::Outro,
                "Outro",
            ),
        ];
        let segments: Vec<SkipSegment> = candidates.into_iter().flatten().collect();
        Ok(merge_and_sort_segments(segments))
    }
}

fn parse_introdb_segment(
    entry: Option<IntroDbSegmentEntry>,
    id_prefix: &str,
    kind: &str,
    category: SkipSegmentCategory,
    label: &str,
) -> Option<SkipSegment> {
    let entry = entry?;
    let conf = entry.confidence.unwrap_or(1.0);
    if !conf.is_finite() || conf < INTRODB_MIN_CONFIDENCE {
        return None;
    }
    let start = entry
        .start_sec
        .or_else(|| entry.start_ms.map(|ms| ms as f64 / 1000.0))?;
    let end = entry
        .end_sec
        .or_else(|| entry.end_ms.map(|ms| ms as f64 / 1000.0))?;
    if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start {
        return None;
    }
    Some(SkipSegment {
        id: format!("{id_prefix}:{kind}"),
        start_sec: start,
        end_sec: end,
        category,
        source: SkipSegmentSource::Introdb,
        label: Some(label.to_string()),
        auto_skip: Some(true),
        action_type: Some(SkipSegmentActionType::Skip),
    })
}

struct ArmAnimeMapping {
    mal_id: Option<u64>,
    kitsu_id: Option<u64>,
    imdb_id: Option<String>,
    season: Option<u32>,
    anime_planet_slug: Option<String>,
}

fn arm_entry_season(map: &serde_json::Map<String, serde_json::Value>) -> Option<u32> {
    ["themoviedb-season", "thetvdb-season", "season"]
        .into_iter()
        .find_map(|key| {
            map.get(key)
                .and_then(|v| v.as_u64())
                .and_then(|n| u32::try_from(n).ok())
        })
}

fn arm_entry_media_rank(
    map: &serde_json::Map<String, serde_json::Value>,
    target_season: Option<u32>,
) -> i32 {
    let media = map
        .get("media")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if target_season == Some(0) {
        if media.eq_ignore_ascii_case("OVA") || media.eq_ignore_ascii_case("SPECIAL") {
            return 2;
        }
        return 0;
    }
    if media.eq_ignore_ascii_case("TV") {
        3
    } else if media.eq_ignore_ascii_case("TV_SHORT") || media.eq_ignore_ascii_case("ONA") {
        2
    } else if media.eq_ignore_ascii_case("OVA")
        || media.eq_ignore_ascii_case("SPECIAL")
        || media.eq_ignore_ascii_case("MOVIE")
    {
        0
    } else {
        1
    }
}

fn extract_arm_mapping_obj(
    obj: &serde_json::Map<String, serde_json::Value>,
) -> Option<ArmAnimeMapping> {
    let mal_id = obj
        .get("myanimelist")
        .and_then(|v| v.as_u64())
        .filter(|&id| id > 0);
    let kitsu_id = obj
        .get("kitsu")
        .and_then(|v| v.as_u64())
        .filter(|&id| id > 0);
    let imdb_id = obj
        .get("imdb")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.starts_with("tt") && s.len() > 2);
    let season = arm_entry_season(obj);
    let anime_planet_slug = obj
        .get("anime-planet")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if mal_id.is_none() && kitsu_id.is_none() && imdb_id.is_none() && anime_planet_slug.is_none() {
        return None;
    }
    Some(ArmAnimeMapping {
        mal_id,
        kitsu_id,
        imdb_id,
        season,
        anime_planet_slug,
    })
}

fn extract_arm_mapping(value: &serde_json::Value) -> Option<ArmAnimeMapping> {
    match value {
        serde_json::Value::Object(map) => extract_arm_mapping_obj(map),
        serde_json::Value::Array(items) => extract_arm_mapping_obj(items.first()?.as_object()?),
        _ => None,
    }
}

fn extract_arm_mal_id_for_season(value: &serde_json::Value, season: Option<u32>) -> Option<u64> {
    match value {
        serde_json::Value::Object(map) => map
            .get("myanimelist")
            .and_then(|v| v.as_u64())
            .filter(|&id| id > 0),
        serde_json::Value::Array(items) => {
            let candidates: Vec<(usize, &serde_json::Map<String, serde_json::Value>, u64)> = items
                .iter()
                .enumerate()
                .filter_map(|(idx, item)| {
                    let map = item.as_object()?;
                    let mal_id = map
                        .get("myanimelist")
                        .and_then(|v| v.as_u64())
                        .filter(|&id| id > 0)?;
                    Some((idx, map, mal_id))
                })
                .collect();
            if candidates.is_empty() {
                return None;
            }

            if let Some(target_season) = season {
                let any_has_season = candidates
                    .iter()
                    .any(|(_, map, _)| arm_entry_season(map).is_some());
                let season_matches: Vec<(usize, &serde_json::Map<String, serde_json::Value>, u64)> =
                    candidates
                        .iter()
                        .copied()
                        .filter(|(_, map, _)| arm_entry_season(map) == Some(target_season))
                        .collect();
                if !season_matches.is_empty() {
                    return season_matches
                        .into_iter()
                        .max_by(|(idx_a, map_a, _), (idx_b, map_b, _)| {
                            arm_entry_media_rank(map_a, Some(target_season))
                                .cmp(&arm_entry_media_rank(map_b, Some(target_season)))
                                .then_with(|| idx_b.cmp(idx_a))
                        })
                        .map(|(_, _, mal_id)| mal_id);
                }
                if any_has_season && target_season > 1 {
                    return None;
                }
            }

            candidates
                .into_iter()
                .max_by(|(idx_a, map_a, _), (idx_b, map_b, _)| {
                    let s1_bonus_a = i32::from(arm_entry_season(map_a) == Some(1));
                    let s1_bonus_b = i32::from(arm_entry_season(map_b) == Some(1));
                    arm_entry_media_rank(map_a, season)
                        .cmp(&arm_entry_media_rank(map_b, season))
                        .then_with(|| s1_bonus_a.cmp(&s1_bonus_b))
                        .then_with(|| idx_b.cmp(idx_a))
                })
                .map(|(_, _, mal_id)| mal_id)
        }
        _ => None,
    }
}

fn normalize_anime_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch == '\'' || ch == '’' {
            continue;
        }
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn tokens_similar(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.len() >= 5 && b.len() >= 5 {
        let prefix_len = a
            .chars()
            .zip(b.chars())
            .take_while(|(ca, cb)| ca == cb)
            .count();
        if prefix_len >= 5 {
            return true;
        }
    }
    false
}

fn jikan_title_matches(query: &str, entry: &JikanAnimeEntry) -> bool {
    let q_norm = normalize_anime_title(query);
    if q_norm.is_empty() {
        return false;
    }

    let mut candidates: Vec<&str> = Vec::new();
    if let Some(t) = entry
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        candidates.push(t);
    }
    if let Some(t) = entry
        .title_english
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        candidates.push(t);
    }
    for syn in &entry.title_synonyms {
        let t = syn.trim();
        if !t.is_empty() {
            candidates.push(t);
        }
    }
    for item in &entry.titles {
        let t = item.title.trim();
        if !t.is_empty() {
            candidates.push(t);
        }
    }
    if candidates.is_empty() {
        return true;
    }

    let q_compact: String = q_norm.chars().filter(|c| !c.is_whitespace()).collect();
    let q_tokens: Vec<&str> = q_norm.split_whitespace().collect();

    for cand in candidates {
        let c_norm = normalize_anime_title(cand);
        if c_norm.is_empty() {
            continue;
        }
        let c_compact: String = c_norm.chars().filter(|c| !c.is_whitespace()).collect();

        if q_norm == c_norm || q_compact == c_compact {
            return true;
        }

        if q_compact.len() >= 4
            && c_compact.len() >= 4
            && (c_norm.contains(&q_norm)
                || q_norm.contains(&c_norm)
                || c_compact.contains(&q_compact)
                || q_compact.contains(&c_compact))
        {
            return true;
        }

        let c_tokens: Vec<&str> = c_norm.split_whitespace().collect();
        if !q_tokens.is_empty() && !c_tokens.is_empty() {
            let matched_q = q_tokens
                .iter()
                .filter(|qt| c_tokens.iter().any(|ct| tokens_similar(qt, ct)))
                .count();
            let matched_c = c_tokens
                .iter()
                .filter(|ct| q_tokens.iter().any(|qt| tokens_similar(qt, ct)))
                .count();

            if matched_q == q_tokens.len() && (q_tokens.len() >= 2 || q_compact.len() >= 4) {
                return true;
            }
            if matched_c == c_tokens.len() && (c_tokens.len() >= 2 || c_compact.len() >= 4) {
                return true;
            }
            if matched_q * 100 >= q_tokens.len() * 60 && matched_c * 100 >= c_tokens.len() * 60 {
                return true;
            }
        }
    }

    false
}

/// Parses MKV/MP4 [`ChapterInfo`] titles into [`SkipSegment`] items using
/// `(?i)\b(intro|op|opening|recap|preview|ed|ending|credits|outro)\b`.
pub fn chapters_to_skip_segments(
    chapters: &[ChapterInfo],
    media_duration_sec: Option<f64>,
) -> Vec<SkipSegment> {
    static CHAPTER_SKIP_RE: OnceLock<Regex> = OnceLock::new();
    let re = CHAPTER_SKIP_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(intro|op|opening|recap|preview|ed|ending|credits|outro)\b")
            .expect("valid chapter skip regex")
    });

    if chapters.is_empty() {
        return Vec::new();
    }

    let mut sorted: Vec<&ChapterInfo> = chapters
        .iter()
        .filter(|c| c.start_sec.is_finite() && c.start_sec >= 0.0)
        .collect();
    sorted.sort_by(|a, b| {
        a.start_sec
            .total_cmp(&b.start_sec)
            .then_with(|| a.index.cmp(&b.index))
    });

    let mut out = Vec::new();
    for (idx, chapter) in sorted.iter().enumerate() {
        let Some(caps) = re.captures(&chapter.title) else {
            continue;
        };
        let Some(keyword) = caps.get(1).map(|m| m.as_str().to_ascii_lowercase()) else {
            continue;
        };

        let inferred_end = chapter
            .end_sec
            .filter(|e| e.is_finite() && *e > chapter.start_sec)
            .or_else(|| {
                sorted
                    .get(idx + 1)
                    .map(|next| next.start_sec)
                    .filter(|e| *e > chapter.start_sec)
            })
            .or_else(|| media_duration_sec.filter(|d| d.is_finite() && *d > chapter.start_sec));

        let Some(end_sec) = inferred_end else {
            continue;
        };

        let category = match keyword.as_str() {
            "intro" => SkipSegmentCategory::Intro,
            "op" | "opening" => SkipSegmentCategory::Op,
            "recap" => SkipSegmentCategory::Recap,
            "preview" => SkipSegmentCategory::Preview,
            "ed" | "ending" => SkipSegmentCategory::Ed,
            "credits" => SkipSegmentCategory::Credits,
            "outro" => SkipSegmentCategory::Outro,
            _ => SkipSegmentCategory::Chapter,
        };

        out.push(SkipSegment {
            id: format!("chapter:{}:{keyword}", chapter.index),
            start_sec: chapter.start_sec,
            end_sec,
            category,
            source: SkipSegmentSource::Chapter,
            label: Some(chapter.title.clone()),
            auto_skip: Some(true),
            action_type: Some(SkipSegmentActionType::Skip),
        });
    }

    merge_and_sort_segments(out)
}

/// Validates, deduplicates, and sorts skip segments chronologically.
pub fn merge_and_sort_segments(segments: Vec<SkipSegment>) -> Vec<SkipSegment> {
    let mut valid: Vec<SkipSegment> = segments
        .into_iter()
        .filter(|seg| {
            if !seg.start_sec.is_finite() || !seg.end_sec.is_finite() || seg.start_sec < 0.0 {
                return false;
            }
            if seg.action_type == Some(SkipSegmentActionType::Poi) {
                seg.end_sec >= seg.start_sec
            } else {
                seg.end_sec > seg.start_sec
            }
        })
        .collect();

    valid.sort_by(|a, b| {
        source_rank(a.source)
            .cmp(&source_rank(b.source))
            .then_with(|| a.start_sec.total_cmp(&b.start_sec))
            .then_with(|| a.end_sec.total_cmp(&b.end_sec))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut seen_ids = HashSet::new();
    let mut deduped: Vec<SkipSegment> = Vec::with_capacity(valid.len());
    for seg in valid {
        if !seen_ids.insert(seg.id.clone()) {
            continue;
        }
        let near_dup = deduped.iter().any(|existing| {
            let same_source_dup = existing.source == seg.source
                && existing.category == seg.category
                && (existing.start_sec - seg.start_sec).abs() < 0.1
                && (existing.end_sec - seg.end_sec).abs() < 0.1;
            same_source_dup || is_overlapping_cross_source_dup(existing, &seg)
        });
        if !near_dup {
            deduped.push(seg);
        }
    }

    deduped.sort_by(|a, b| {
        a.start_sec
            .total_cmp(&b.start_sec)
            .then_with(|| a.end_sec.total_cmp(&b.end_sec))
            .then_with(|| source_rank(a.source).cmp(&source_rank(b.source)))
            .then_with(|| a.id.cmp(&b.id))
    });
    deduped
}

fn source_rank(source: SkipSegmentSource) -> u8 {
    match source {
        SkipSegmentSource::Manual => 0,
        SkipSegmentSource::Sponsorblock => 1,
        SkipSegmentSource::Aniskip => 2,
        SkipSegmentSource::Introdb => 3,
        SkipSegmentSource::Chapter => 4,
    }
}

fn semantic_overlap_group(category: SkipSegmentCategory) -> u8 {
    match category {
        SkipSegmentCategory::Intro | SkipSegmentCategory::Op => 0,
        SkipSegmentCategory::Outro | SkipSegmentCategory::Ed | SkipSegmentCategory::Credits => 1,
        SkipSegmentCategory::Recap => 2,
        SkipSegmentCategory::Sponsor => 3,
        SkipSegmentCategory::Selfpromo => 4,
        SkipSegmentCategory::Interaction => 5,
        SkipSegmentCategory::MusicOfftopic => 6,
        SkipSegmentCategory::Preview => 7,
        SkipSegmentCategory::Filler => 8,
        SkipSegmentCategory::Chapter => 9,
    }
}

fn is_overlapping_cross_source_dup(existing: &SkipSegment, candidate: &SkipSegment) -> bool {
    if existing.source == candidate.source
        || existing.action_type == Some(SkipSegmentActionType::Poi)
        || candidate.action_type == Some(SkipSegmentActionType::Poi)
        || semantic_overlap_group(existing.category) != semantic_overlap_group(candidate.category)
    {
        return false;
    }
    let inter_start = existing.start_sec.max(candidate.start_sec);
    let inter_end = existing.end_sec.min(candidate.end_sec);
    let inter = (inter_end - inter_start).max(0.0);
    let union_start = existing.start_sec.min(candidate.start_sec);
    let union_end = existing.end_sec.max(candidate.end_sec);
    let union = union_end - union_start;
    union > 0.0 && (inter / union) >= 0.6
}

/// Action emitted by [`SegmentSkipTracker`] when playback enters an auto-skip segment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkipAction {
    pub segment: SkipSegment,
    pub original_time_sec: f64,
    pub seek_to_sec: f64,
    pub undo_window_ms: u64,
}

/// Active undo state held for up to 5 seconds after an automatic skip.
#[derive(Debug, Clone, PartialEq)]
pub struct UndoableSkip {
    pub segment: SkipSegment,
    pub original_time_sec: f64,
    pub skipped_to_sec: f64,
    pub skipped_at: Instant,
}

/// Runtime helper triggering automatic segment skips and managing 5-second `"Undo Skip"`.
#[derive(Debug, Clone)]
pub struct SegmentSkipTracker {
    segments: Vec<SkipSegment>,
    auto_skip_categories: HashSet<SkipSegmentCategory>,
    triggered_ids: HashSet<String>,
    undo_window: Duration,
    last_skip: Option<UndoableSkip>,
}

impl Default for SegmentSkipTracker {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl SegmentSkipTracker {
    /// Creates a new tracker with default auto-skip categories (`intro`, `op`, `ed`,
    /// `outro`, `recap`, `preview`, `sponsor`, `credits`) and a `5s` undo window.
    pub fn new(segments: Vec<SkipSegment>) -> Self {
        let default_cats = [
            SkipSegmentCategory::Intro,
            SkipSegmentCategory::Op,
            SkipSegmentCategory::Ed,
            SkipSegmentCategory::Outro,
            SkipSegmentCategory::Recap,
            SkipSegmentCategory::Preview,
            SkipSegmentCategory::Sponsor,
            SkipSegmentCategory::Credits,
        ]
        .into_iter()
        .collect();

        Self {
            segments: merge_and_sort_segments(segments),
            auto_skip_categories: default_cats,
            triggered_ids: HashSet::new(),
            undo_window: DEFAULT_UNDO_WINDOW,
            last_skip: None,
        }
    }

    /// Overrides the `"Undo Skip"` expiration window (default `5s`).
    #[must_use]
    pub fn with_undo_window(mut self, undo_window: Duration) -> Self {
        self.undo_window = undo_window;
        self
    }

    /// Replaces all loaded skip segments and clears previous trigger/undo state (for new media).
    pub fn reset(&mut self, segments: Vec<SkipSegment>) {
        self.segments = merge_and_sort_segments(segments);
        self.triggered_ids.clear();
        self.last_skip = None;
    }

    /// Updates skip segments mid-playback without forgetting which IDs were already skipped/undone.
    pub fn update_segments(&mut self, segments: Vec<SkipSegment>) {
        self.segments = merge_and_sort_segments(segments);
    }

    /// Replaces the set of categories eligible for automatic skipping.
    pub fn set_auto_skip_categories(
        &mut self,
        categories: impl IntoIterator<Item = SkipSegmentCategory>,
    ) {
        self.auto_skip_categories = categories.into_iter().collect();
    }

    pub fn segments(&self) -> &[SkipSegment] {
        &self.segments
    }

    pub fn auto_skip_categories(&self) -> &HashSet<SkipSegmentCategory> {
        &self.auto_skip_categories
    }

    /// Evaluates playback position `time_sec` at instant `now`, returning a [`SkipAction`]
    /// if an un-triggered eligible segment should be skipped.
    pub fn evaluate_at(&mut self, time_sec: f64, now: Instant) -> Option<SkipAction> {
        self.evaluate_filtered_at(time_sec, now, |_| true)
    }

    /// Evaluates playback position `time_sec` at instant `now`, filtering candidate
    /// segments with `predicate` before marking them triggered or recording undo state.
    pub fn evaluate_filtered_at<F>(
        &mut self,
        time_sec: f64,
        now: Instant,
        mut predicate: F,
    ) -> Option<SkipAction>
    where
        F: FnMut(&SkipSegment) -> bool,
    {
        if !time_sec.is_finite() || time_sec < 0.0 {
            return None;
        }

        if let Some(last) = &self.last_skip {
            if now.saturating_duration_since(last.skipped_at) > self.undo_window {
                self.last_skip = None;
            }
        }

        let matched = self.segments.iter().find(|seg| {
            if self.triggered_ids.contains(&seg.id) {
                return false;
            }
            if seg.auto_skip == Some(false) {
                return false;
            }
            if matches!(
                seg.action_type,
                Some(SkipSegmentActionType::Mute | SkipSegmentActionType::Poi)
            ) {
                return false;
            }
            if !self.auto_skip_categories.contains(&seg.category) {
                return false;
            }
            if !predicate(seg) {
                return false;
            }
            let end_guard = ((seg.end_sec - seg.start_sec) * 0.1).min(0.15);
            time_sec >= seg.start_sec && time_sec < (seg.end_sec - end_guard)
        })?;

        let seg = matched.clone();
        self.triggered_ids.insert(seg.id.clone());
        self.last_skip = Some(UndoableSkip {
            segment: seg.clone(),
            original_time_sec: time_sec,
            skipped_to_sec: seg.end_sec,
            skipped_at: now,
        });

        Some(SkipAction {
            seek_to_sec: seg.end_sec,
            segment: seg,
            original_time_sec: time_sec,
            undo_window_ms: self.undo_window.as_millis() as u64,
        })
    }

    /// Runtime wrapper calling [`Self::evaluate_filtered_at`] with [`Instant::now()`].
    pub fn evaluate_filtered<F>(&mut self, time_sec: f64, predicate: F) -> Option<SkipAction>
    where
        F: FnMut(&SkipSegment) -> bool,
    {
        self.evaluate_filtered_at(time_sec, Instant::now(), predicate)
    }

    /// Runtime wrapper calling [`Self::evaluate_at`] with [`Instant::now()`].
    pub fn evaluate(&mut self, time_sec: f64) -> Option<SkipAction> {
        self.evaluate_at(time_sec, Instant::now())
    }

    /// Returns active undo metadata if within the 5-second undo window.
    pub fn active_undo_at(&self, now: Instant) -> Option<&UndoableSkip> {
        self.last_skip
            .as_ref()
            .filter(|last| now.saturating_duration_since(last.skipped_at) <= self.undo_window)
    }

    /// Reverts the most recent skip if called within the 5-second undo window,
    /// returning the original pre-skip playback timestamp in seconds.
    /// Keeps the segment marked as triggered so playback does not immediately re-skip it.
    pub fn undo_last_skip_at(&mut self, now: Instant) -> Option<f64> {
        let last = self.last_skip.take()?;
        if now.saturating_duration_since(last.skipped_at) <= self.undo_window {
            Some(last.original_time_sec)
        } else {
            None
        }
    }

    /// Runtime wrapper calling [`Self::undo_last_skip_at`] with [`Instant::now()`].
    pub fn undo_last_skip(&mut self) -> Option<f64> {
        self.undo_last_skip_at(Instant::now())
    }

    /// Records a manual skip trigger for `segment_id` at instant `now` so it is
    /// marked triggered and eligible for the 5-second Undo Skip window.
    pub fn record_manual_skip_at(
        &mut self,
        segment_id: &str,
        current_time_sec: f64,
        now: Instant,
    ) -> Option<SkipAction> {
        let seg = self.segments.iter().find(|s| s.id == segment_id)?;
        let seg = seg.clone();
        let original_time_sec = if current_time_sec.is_finite() && current_time_sec >= 0.0 {
            current_time_sec
        } else {
            seg.start_sec
        };
        self.triggered_ids.insert(seg.id.clone());
        self.last_skip = Some(UndoableSkip {
            segment: seg.clone(),
            original_time_sec,
            skipped_to_sec: seg.end_sec,
            skipped_at: now,
        });
        Some(SkipAction {
            seek_to_sec: seg.end_sec,
            segment: seg,
            original_time_sec,
            undo_window_ms: self.undo_window.as_millis() as u64,
        })
    }

    /// Runtime wrapper calling [`Self::record_manual_skip_at`] with [`Instant::now()`].
    pub fn record_manual_skip(
        &mut self,
        segment_id: &str,
        current_time_sec: f64,
    ) -> Option<SkipAction> {
        self.record_manual_skip_at(segment_id, current_time_sec, Instant::now())
    }

    /// Clears triggered memory for all segments (e.g. if user restarts playback from 0).
    pub fn clear_triggers(&mut self) {
        self.triggered_ids.clear();
        self.last_skip = None;
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn chapter_parser_detects_intro_op_recap_ed_credits_and_sorts() {
        let chapters = vec![
            ChapterInfo {
                index: 2,
                title: "Main Episode".to_string(),
                start_sec: 120.0,
                end_sec: Some(1200.0),
            },
            ChapterInfo {
                index: 0,
                title: "Recap".to_string(),
                start_sec: 0.0,
                end_sec: None,
            },
            ChapterInfo {
                index: 1,
                title: "OP - Opening Theme".to_string(),
                start_sec: 30.0,
                end_sec: None,
            },
            ChapterInfo {
                index: 3,
                title: "ED / Ending Credits".to_string(),
                start_sec: 1200.0,
                end_sec: None,
            },
            ChapterInfo {
                index: 4,
                title: "Next Episode Preview".to_string(),
                start_sec: 1290.0,
                end_sec: None,
            },
        ];

        let segments = chapters_to_skip_segments(&chapters, Some(1320.0));
        assert_eq!(segments.len(), 4);

        assert_eq!(segments[0].category, SkipSegmentCategory::Recap);
        assert_eq!(segments[0].start_sec, 0.0);
        assert_eq!(segments[0].end_sec, 30.0);

        assert_eq!(segments[1].category, SkipSegmentCategory::Op);
        assert_eq!(segments[1].start_sec, 30.0);
        assert_eq!(segments[1].end_sec, 120.0);

        assert_eq!(segments[2].category, SkipSegmentCategory::Ed);
        assert_eq!(segments[2].start_sec, 1200.0);
        assert_eq!(segments[2].end_sec, 1290.0);

        assert_eq!(segments[3].category, SkipSegmentCategory::Preview);
        assert_eq!(segments[3].start_sec, 1290.0);
        assert_eq!(segments[3].end_sec, 1320.0);
    }

    #[test]
    fn segment_skip_tracker_triggers_and_supports_5s_undo_without_reskipping() {
        let segs = vec![
            SkipSegment {
                id: "sb:1".to_string(),
                start_sec: 60.0,
                end_sec: 95.0,
                category: SkipSegmentCategory::Sponsor,
                source: SkipSegmentSource::Sponsorblock,
                label: Some("Sponsor".to_string()),
                auto_skip: Some(true),
                action_type: Some(SkipSegmentActionType::Skip),
            },
            SkipSegment {
                id: "sb:2".to_string(),
                start_sec: 200.0,
                end_sec: 230.0,
                category: SkipSegmentCategory::Outro,
                source: SkipSegmentSource::Sponsorblock,
                label: Some("Outro".to_string()),
                auto_skip: Some(true),
                action_type: Some(SkipSegmentActionType::Skip),
            },
        ];

        let mut tracker = SegmentSkipTracker::new(segs);
        let t0 = Instant::now();

        assert!(tracker.evaluate_at(30.0, t0).is_none());

        // Enter first segment at 61.25s -> auto-skips to 95.0s.
        let action = tracker.evaluate_at(61.25, t0).unwrap();
        assert_eq!(action.segment.id, "sb:1");
        assert_eq!(action.seek_to_sec, 95.0);
        assert_eq!(action.original_time_sec, 61.25);

        // User clicks "Undo Skip" 3 seconds later -> returns 61.25s.
        let undone_pos = tracker
            .undo_last_skip_at(t0 + Duration::from_secs(3))
            .unwrap();
        assert_eq!(undone_pos, 61.25);

        // Playback resumes inside sb:1 at 61.5s -> must NOT re-skip sb:1!
        assert!(tracker
            .evaluate_at(61.5, t0 + Duration::from_secs(4))
            .is_none());

        // Enter second segment at 201.0s -> auto-skips to 230.0s.
        let t_second = t0 + Duration::from_secs(20);
        let action2 = tracker.evaluate_at(201.0, t_second).unwrap();
        assert_eq!(action2.segment.id, "sb:2");

        // After 6 seconds (> 5s undo window), undo expires and returns None.
        assert!(tracker
            .active_undo_at(t_second + Duration::from_secs(6))
            .is_none());
        assert_eq!(
            tracker.undo_last_skip_at(t_second + Duration::from_secs(6)),
            None
        );
    }

    #[tokio::test]
    async fn sponsorblock_and_aniskip_clients_query_and_parse_segments() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            for idx in 0..3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let (status, body) = match idx {
                    0 => {
                        assert!(req.contains("/api/skipSegments?videoID=dQw4w9WgXcQ"));
                        (
                            "200 OK",
                            r#"[{"segment":[10.5,42.0],"UUID":"u1","category":"sponsor","actionType":"skip"},{"segment":[100.0,100.0],"UUID":"u2","category":"intro","actionType":"poi"}]"#,
                        )
                    }
                    1 => {
                        assert!(req.contains("/v2/skip-times/52991/28"));
                        (
                            "200 OK",
                            r#"{"found":true,"results":[{"interval":{"startTime":85.0,"endTime":175.0},"skipType":"op","skipId":"ani1"}]}"#,
                        )
                    }
                    _ => ("404 Not Found", r#"{"found":false,"results":[]}"#),
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
                let _ = stream.shutdown().await;
            }
        });

        let base = format!("http://{addr}");
        let sb = SponsorBlockClient::with_base_url(&base).unwrap();
        let sb_segs = sb.fetch_segments("dQw4w9WgXcQ", None).await.unwrap();
        assert_eq!(sb_segs.len(), 2);
        assert_eq!(sb_segs[0].category, SkipSegmentCategory::Sponsor);
        assert_eq!(sb_segs[0].source, SkipSegmentSource::Sponsorblock);
        assert_eq!(sb_segs[0].label.as_deref(), Some("Sponsor"));
        assert_eq!(sb_segs[1].action_type, Some(SkipSegmentActionType::Poi));
        assert_eq!(sb_segs[1].label.as_deref(), Some("Intro"));

        let ani = AniSkipClient::with_base_url(&base).unwrap();
        let ani_segs = ani.fetch_skip_times(52991, 28, Some(1420.0)).await.unwrap();
        assert_eq!(ani_segs.len(), 1);
        assert_eq!(ani_segs[0].category, SkipSegmentCategory::Op);
        assert_eq!(ani_segs[0].source, SkipSegmentSource::Aniskip);
        assert_eq!(ani_segs[0].label.as_deref(), Some("Opening"));
        assert_eq!(ani_segs[0].start_sec, 85.0);
        assert_eq!(ani_segs[0].end_sec, 175.0);

        // 404 yields empty Vec cleanly.
        let empty = ani.fetch_skip_times(999_999, 1, None).await.unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn sponsorblock_and_aniskip_labels_are_clean_and_user_friendly() {
        assert_eq!(sponsorblock_label("sponsor"), "Sponsor");
        assert_eq!(sponsorblock_label("intro"), "Intro");
        assert_eq!(sponsorblock_label("outro"), "Outro");
        assert_eq!(sponsorblock_label("selfpromo"), "Self-Promo");
        assert_eq!(sponsorblock_label("interaction"), "Interaction");
        assert_eq!(sponsorblock_label("music_offtopic"), "Off-Topic");
        assert_eq!(sponsorblock_label("preview"), "Preview");
        assert_eq!(sponsorblock_label("filler"), "Filler");
        assert_eq!(sponsorblock_label("exclusive_access"), "Exclusive Access");
        assert_eq!(sponsorblock_label(""), "Segment");

        assert_eq!(aniskip_label("op"), "Opening");
        assert_eq!(aniskip_label("mixed-op"), "Opening");
        assert_eq!(aniskip_label("ed"), "Ending");
        assert_eq!(aniskip_label("mixed-ed"), "Ending");
        assert_eq!(aniskip_label("recap"), "Recap");
        assert_eq!(aniskip_label("mixed-recap"), "Mixed Recap");
    }

    #[tokio::test]
    async fn aniskip_resolve_mal_id_supports_arm_imdb_and_jikan_fallback() {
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

                    let (status, body) = if first_line.contains("/api/v2/imdb?id=tt22248376") {
                        // Single JSON object response
                        (
                            "200 OK",
                            r#"{"anilist":154587,"myanimelist":52991,"kitsu":46474}"#,
                        )
                    } else if first_line.contains("/api/v2/imdb?id=tt2560140") {
                        // JSON array across seasons + OVA
                        (
                            "200 OK",
                            r#"[{"anilist":16498},{"myanimelist":18397,"media":"OVA","themoviedb-season":0},{"myanimelist":16498,"anilist":16498,"media":"TV","themoviedb-season":1},{"myanimelist":25777,"media":"TV","themoviedb-season":2}]"#,
                        )
                    } else if first_line.contains("/api/v2/ids?source=kitsu&id=43806") {
                        (
                            "200 OK",
                            r#"{"myanimelist":44511,"imdb":"tt13616990","themoviedb-season":1}"#,
                        )
                    } else if first_line.contains("/api/v2/imdb?id=tt0903747") {
                        // IMDb with no anime mapping in ARM -> falls through to Jikan
                        ("404 Not Found", r#"{"message":"not found"}"#)
                    } else if first_line.contains("/api/v2/imdb?id=tt9999999") {
                        // Empty array from ARM -> falls through to Jikan
                        ("200 OK", r#"[]"#)
                    } else if first_line.contains("/api/v2/imdb?id=tt5555555") {
                        // Non-2xx server error -> falls through gracefully
                        ("500 Internal Server Error", r#"error"#)
                    } else if first_line.contains("/v4/anime?q=Frieren")
                        && first_line.contains("limit=1")
                    {
                        (
                            "200 OK",
                            r#"{"data":[{"mal_id":52991,"title":"Sousou no Frieren","title_english":"Frieren: Beyond Journey's End"}]}"#,
                        )
                    } else if first_line.contains("/v4/anime?q=Breaking")
                        && first_line.contains("limit=1")
                    {
                        // Non-anime query returning an unrelated anime title must be rejected
                        (
                            "200 OK",
                            r#"{"data":[{"mal_id":999,"title":"Bad Apple Wars"}]}"#,
                        )
                    } else if first_line.contains("/v4/anime?q=Naruto") {
                        (
                            "200 OK",
                            r#"{"data":[{"mal_id":1735,"title":"Naruto: Shippuuden"}]}"#,
                        )
                    } else if first_line.contains("/v4/anime?q=BrokenJson") {
                        ("200 OK", r#"{not valid json"#)
                    } else {
                        ("404 Not Found", r#"{"data":[]}"#)
                    };

                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let base = format!("http://{addr}");
        let client = AniSkipClient::with_base_url(&base)
            .unwrap()
            .with_arm_base_url(&base)
            .with_jikan_base_url(&base);

        // 1. ARM IMDb mapping returning JSON object.
        assert_eq!(
            client
                .resolve_mal_id(Some("tt22248376"), Some("Breaking Bad"))
                .await,
            Some(52991)
        );

        // 2. ARM IMDb mapping returning JSON array + uppercase TT normalization (prefers TV s1 over OVA).
        assert_eq!(
            client.resolve_mal_id(Some(" TT2560140 "), None).await,
            Some(16498)
        );
        assert_eq!(
            client
                .resolve_mal_id_for_season(Some("tt2560140"), Some(2), None)
                .await,
            Some(25777)
        );
        assert_eq!(
            client
                .resolve_mal_id_for_season(Some("tt2560140"), Some(0), None)
                .await,
            Some(18397)
        );
        assert_eq!(
            client
                .resolve_mal_id_for_season(Some("kitsu:43806"), Some(1), None)
                .await,
            Some(44511)
        );
        assert_eq!(
            client.resolve_imdb_from_kitsu("kitsu:43806:2").await,
            Some(("tt13616990".to_string(), Some(1)))
        );

        // 3. ARM 200 empty array falls back to Jikan title match.
        assert_eq!(
            client
                .resolve_mal_id(Some("tt9999999"), Some("Frieren: Beyond Journey's End"))
                .await,
            Some(52991)
        );

        // 4. ARM 404 falls back to Jikan, and unrelated non-anime title is rejected.
        assert_eq!(
            client
                .resolve_mal_id(Some("tt0903747"), Some("Breaking Bad"))
                .await,
            None
        );

        // 5. ARM 500 falls back to Jikan cleanly with romanization tolerance.
        assert_eq!(
            client
                .resolve_mal_id(Some("tt5555555"), Some("Naruto Shippuden"))
                .await,
            Some(1735)
        );

        // 6. Non-IMDb ID skips ARM and uses Jikan fallback.
        assert_eq!(
            client
                .resolve_mal_id(Some("youtube:abc"), Some("Frieren"))
                .await,
            Some(52991)
        );

        // 7. Malformed JSON returns None cleanly without failing.
        assert_eq!(client.resolve_mal_id(None, Some("BrokenJson")).await, None);

        // 8. Empty inputs and unreachable server return None cleanly.
        assert_eq!(client.resolve_mal_id(None, None).await, None);
        assert_eq!(client.resolve_mal_id(Some("   "), Some("   ")).await, None);
        let offline = AniSkipClient::new()
            .unwrap()
            .with_arm_base_url("http://127.0.0.1:1")
            .with_jikan_base_url("http://127.0.0.1:1");
        assert_eq!(
            offline
                .resolve_mal_id(Some("tt22248376"), Some("Frieren"))
                .await,
            None
        );
    }

    #[tokio::test]
    async fn introdb_client_parses_segments_filters_confidence_and_handles_not_found() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let (status, body) = if idx == 0 {
                    assert!(req.contains("/segments?imdb_id=tt0903747&season=1&episode=1"));
                    (
                        "200 OK",
                        r#"{"imdb_id":"tt0903747","season":1,"episode":1,"intro":{"start_sec":12.5,"end_sec":48.0,"confidence":0.94},"recap":{"start_sec":0.0,"end_sec":10.0,"confidence":0.10},"outro":{"start_ms":2700000,"end_ms":2765000,"confidence":0.85}}"#,
                    )
                } else {
                    ("404 Not Found", r#"{"error":"not found"}"#)
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
                let _ = stream.shutdown().await;
            }
        });

        let base = format!("http://{addr}");
        let client = IntroDbClient::with_base_url(&base).unwrap();
        let segs = client.fetch_segments(" TT0903747 ", 1, 1).await.unwrap();
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].id, "introdb:tt0903747:s1e1:intro");
        assert_eq!(segs[0].source, SkipSegmentSource::Introdb);
        assert_eq!(segs[0].category, SkipSegmentCategory::Intro);
        assert_eq!(segs[0].label.as_deref(), Some("Intro"));
        assert_eq!(segs[0].start_sec, 12.5);
        assert_eq!(segs[0].end_sec, 48.0);
        assert_eq!(segs[1].id, "introdb:tt0903747:s1e1:outro");
        assert_eq!(segs[1].category, SkipSegmentCategory::Outro);
        assert_eq!(segs[1].start_sec, 2700.0);
        assert_eq!(segs[1].end_sec, 2765.0);

        let missing = client.fetch_segments("tt0903747", 1, 2).await.unwrap();
        assert!(missing.is_empty());
        assert!(client.fetch_segments("", 1, 1).await.unwrap().is_empty());
        let bad_season = client.fetch_segments("tt0903747", 0, 1).await.unwrap();
        assert!(bad_season.is_empty());
        let bad_imdb = client.fetch_segments("mal:123", 1, 1).await.unwrap();
        assert!(bad_imdb.is_empty());
    }

    #[test]
    fn merge_and_sort_segments_deduplicates_overlapping_cross_source_segments() {
        let merged = merge_and_sort_segments(vec![
            SkipSegment {
                id: "ch:0".to_string(),
                start_sec: 10.0,
                end_sec: 70.0,
                category: SkipSegmentCategory::Intro,
                source: SkipSegmentSource::Chapter,
                label: Some("Intro".to_string()),
                auto_skip: Some(true),
                action_type: Some(SkipSegmentActionType::Skip),
            },
            SkipSegment {
                id: "idb:intro".to_string(),
                start_sec: 12.0,
                end_sec: 71.0,
                category: SkipSegmentCategory::Op,
                source: SkipSegmentSource::Introdb,
                label: Some("Intro".to_string()),
                auto_skip: Some(true),
                action_type: Some(SkipSegmentActionType::Skip),
            },
            SkipSegment {
                id: "sb:credits".to_string(),
                start_sec: 1200.0,
                end_sec: 1290.0,
                category: SkipSegmentCategory::Outro,
                source: SkipSegmentSource::Sponsorblock,
                label: Some("Outro".to_string()),
                auto_skip: Some(true),
                action_type: Some(SkipSegmentActionType::Skip),
            },
            SkipSegment {
                id: "idb:outro".to_string(),
                start_sec: 1202.0,
                end_sec: 1290.0,
                category: SkipSegmentCategory::Credits,
                source: SkipSegmentSource::Introdb,
                label: Some("Outro".to_string()),
                auto_skip: Some(true),
                action_type: Some(SkipSegmentActionType::Skip),
            },
            SkipSegment {
                id: "idb:recap".to_string(),
                start_sec: 0.0,
                end_sec: 9.0,
                category: SkipSegmentCategory::Recap,
                source: SkipSegmentSource::Introdb,
                label: Some("Recap".to_string()),
                auto_skip: Some(true),
                action_type: Some(SkipSegmentActionType::Skip),
            },
        ]);

        let ids: Vec<&str> = merged.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["idb:recap", "idb:intro", "sb:credits"]);
    }

    #[test]
    fn manual_skip_records_undo_window_and_marks_segment_triggered() {
        let mut tracker = SegmentSkipTracker::new(vec![SkipSegment {
            id: "idb:intro".to_string(),
            start_sec: 20.0,
            end_sec: 80.0,
            category: SkipSegmentCategory::Intro,
            source: SkipSegmentSource::Introdb,
            label: Some("Intro".to_string()),
            auto_skip: Some(true),
            action_type: Some(SkipSegmentActionType::Skip),
        }]);

        let t0 = Instant::now();
        let action = tracker
            .record_manual_skip_at("idb:intro", 24.5, t0)
            .expect("manual skip action");
        assert_eq!(action.seek_to_sec, 80.0);
        assert_eq!(action.original_time_sec, 24.5);
        assert_eq!(tracker.evaluate_at(25.0, t0), None);
        let t_undo = t0 + Duration::from_secs(2);
        let t_after = t0 + Duration::from_secs(3);
        assert!(tracker.active_undo_at(t_undo).is_some());
        assert_eq!(tracker.undo_last_skip_at(t_undo), Some(24.5));
        assert_eq!(tracker.undo_last_skip_at(t_after), None);
    }

    #[tokio::test]
    async fn aniskip_verify_imdb_candidate_matches_romaji_aliases_and_rejects_unrelated() {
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
                    let (status, body) = if first_line.contains("/api/v2/imdb?id=tt43691353") {
                        (
                            "200 OK",
                            r#"{"imdb":"tt43691353","kitsu":50743,"myanimelist":64340,"anime-planet":"overgeared"}"#,
                        )
                    } else if first_line.contains("/api/edge/anime/50743") {
                        (
                            "200 OK",
                            r#"{"data":{"attributes":{"canonicalTitle":"Temppal: Item no Chikara","titles":{"en_jp":"Temppal: Item no Chikara"},"abbreviatedTitles":["OVERGEARED"]}}}"#,
                        )
                    } else if first_line.contains("/api/v2/imdb?id=tt2560140") {
                        (
                            "200 OK",
                            r#"[{"imdb":"tt2560140","kitsu":7442,"myanimelist":16498,"anime-planet":"attack-on-titan"}]"#,
                        )
                    } else if first_line.contains("/v4/anime/16498") {
                        (
                            "200 OK",
                            r#"{"data":{"mal_id":16498,"title":"Shingeki no Kyojin","title_english":"Attack on Titan"}}"#,
                        )
                    } else {
                        ("404 Not Found", r#"{"error":"not found"}"#)
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let base = format!("http://{addr}");
        let client = AniSkipClient::with_base_url(&base)
            .unwrap()
            .with_arm_base_url(&base)
            .with_jikan_base_url(&base)
            .with_kitsu_base_url(&base);

        assert!(
            client
                .verify_imdb_candidate_matches_title("tt43691353", "Tempal - Item no Chikara")
                .await
        );
        assert!(
            client
                .verify_imdb_candidate_matches_title("tt2560140", "Shingeki no Kyojin")
                .await
        );
        assert!(
            !client
                .verify_imdb_candidate_matches_title("tt43691353", "Totally Unrelated Series")
                .await
        );
        assert!(
            !client
                .verify_imdb_candidate_matches_title("tt0903747", "Breaking Bad")
                .await
        );
    }
}
