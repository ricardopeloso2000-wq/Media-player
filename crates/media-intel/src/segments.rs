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

/// Default ARM IMDb-to-MAL ID mapping API base URL.
pub const ARM_BASE_URL: &str = "https://arm.haglund.dev";

/// Default Jikan v4 MyAnimeList search API base URL.
pub const JIKAN_BASE_URL: &str = "https://api.jikan.moe";

/// Timeout applied to background MAL ID resolution requests.
const MAL_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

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

/// Async client for the AniSkip v2 API (`https://api.aniskip.com/v2/skip-time/...`).
#[derive(Debug, Clone)]
pub struct AniSkipClient {
    base_url: String,
    arm_base_url: String,
    jikan_base_url: String,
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

    /// Resolves a MyAnimeList ID (`mal_id`) from an IMDb ID (via ARM) and/or anime title (via Jikan).
    ///
    /// Runs best-effort lookups with a 5-second per-request timeout and returns `None` on
    /// network failures, non-2xx responses, parse errors, or non-matching titles.
    pub async fn resolve_mal_id(&self, imdb_id: Option<&str>, title: Option<&str>) -> Option<u64> {
        if let Some(trimmed_imdb) = imdb_id.map(str::trim).filter(|s| !s.is_empty()) {
            if trimmed_imdb.len() > 2 && trimmed_imdb[..2].eq_ignore_ascii_case("tt") {
                let normalized_imdb = trimmed_imdb.to_ascii_lowercase();
                if let Some(mal_id) = self.resolve_mal_id_via_arm(&normalized_imdb).await {
                    return Some(mal_id);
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

    async fn resolve_mal_id_via_arm(&self, imdb_id: &str) -> Option<u64> {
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
        extract_arm_mal_id(&value)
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
            "{}/v2/skip-time/{mal_id}/{episode_number}",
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

fn extract_arm_mal_id(value: &serde_json::Value) -> Option<u64> {
    match value {
        serde_json::Value::Object(map) => map
            .get("myanimelist")
            .and_then(|v| v.as_u64())
            .filter(|&id| id > 0),
        serde_json::Value::Array(items) => items.iter().find_map(|item| {
            item.as_object()
                .and_then(|map| map.get("myanimelist"))
                .and_then(|v| v.as_u64())
                .filter(|&id| id > 0)
        }),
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
        a.start_sec
            .total_cmp(&b.start_sec)
            .then_with(|| a.end_sec.total_cmp(&b.end_sec))
            .then_with(|| source_rank(a.source).cmp(&source_rank(b.source)))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut seen_ids = HashSet::new();
    let mut deduped: Vec<SkipSegment> = Vec::with_capacity(valid.len());
    for seg in valid {
        if !seen_ids.insert(seg.id.clone()) {
            continue;
        }
        let near_dup = deduped.iter().any(|existing| {
            existing.source == seg.source
                && existing.category == seg.category
                && (existing.start_sec - seg.start_sec).abs() < 0.1
                && (existing.end_sec - seg.end_sec).abs() < 0.1
        });
        if !near_dup {
            deduped.push(seg);
        }
    }
    deduped
}

fn source_rank(source: SkipSegmentSource) -> u8 {
    match source {
        SkipSegmentSource::Manual => 0,
        SkipSegmentSource::Sponsorblock => 1,
        SkipSegmentSource::Aniskip => 2,
        SkipSegmentSource::Chapter => 3,
    }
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
                        assert!(req.contains("/v2/skip-time/52991/28"));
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
                        // JSON array of objects response (first lacks myanimelist, second has it)
                        (
                            "200 OK",
                            r#"[{"anilist":16498},{"myanimelist":16498,"anilist":16498}]"#,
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

        // 2. ARM IMDb mapping returning JSON array + uppercase TT normalization.
        assert_eq!(
            client.resolve_mal_id(Some(" TT2560140 "), None).await,
            Some(16498)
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
        assert_eq!(
            client.resolve_mal_id(None, Some("BrokenJson")).await,
            None
        );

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
}
