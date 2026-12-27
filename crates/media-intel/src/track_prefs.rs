//! Persistent per-title (series/movie) and per-item (movie/episode) audio & subtitle
//! configuration types, canonical Stremio scope keys, and track-matching heuristics.

use std::collections::HashSet;
use std::sync::OnceLock;

use mpv_bridge::{SubtitleInput, SubtitleSource, TrackInfo, TrackType};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::stremio::parse_stremio_video_id;
use crate::subtitles::{normalize_sub_lang_code, SubtitleCandidate, SubtitleSourceKind};

/// Maximum number of per-title / per-item track preference entries retained on disk.
pub const MAX_MEDIA_TRACK_PREF_ENTRIES: usize = 200;

/// Minimum allowed subtitle delay offset in milliseconds (`-60s..=+60s`).
pub const SUB_DELAY_MIN_MS: f64 = -60_000.0;
/// Maximum allowed subtitle delay offset in milliseconds (`-60s..=+60s`).
pub const SUB_DELAY_MAX_MS: f64 = 60_000.0;

/// Minimum allowed audio delay offset in milliseconds (`-10s..=+10s`).
pub const AUDIO_DELAY_MIN_MS: f64 = -10_000.0;
/// Maximum allowed audio delay offset in milliseconds (`-10s..=+10s`).
pub const AUDIO_DELAY_MAX_MS: f64 = 10_000.0;

/// Persisted user preference for audio track selection within a Stremio series or movie.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrackPreference {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_external: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_commentary: Option<bool>,
}

impl AudioTrackPreference {
    /// Captures a matchable [`AudioTrackPreference`] from a selected [`TrackInfo`].
    #[must_use]
    pub fn from_track_info(track: &TrackInfo) -> Self {
        let title = clean_opt_str(track.title.as_deref());
        let lang = infer_effective_lang(track.lang.as_deref(), title.as_deref());
        let is_commentary = is_commentary_audio(title.as_deref());
        Self {
            lang,
            title,
            codec: clean_opt_str(track.codec.as_deref()).map(|c| c.to_ascii_lowercase()),
            channels: track.channels.filter(|&c| c > 0),
            is_external: track.external,
            is_commentary: Some(is_commentary),
        }
    }

    /// Creates a language-only audio track preference (e.g. from a `ContextProfile` fallback).
    #[must_use]
    pub fn from_lang(raw_lang: &str) -> Option<Self> {
        let lang = normalize_media_lang(raw_lang)?;
        Some(Self {
            lang: Some(lang),
            title: None,
            codec: None,
            channels: None,
            is_external: None,
            is_commentary: Some(false),
        })
    }

    /// Returns sanitized preference with normalized language/codec and trimmed title.
    #[must_use]
    pub fn sanitized(&self) -> Option<Self> {
        let title = clean_opt_str(self.title.as_deref());
        let lang = infer_effective_lang(self.lang.as_deref(), title.as_deref());
        let codec = clean_opt_str(self.codec.as_deref()).map(|c| c.to_ascii_lowercase());
        let channels = self.channels.filter(|&c| c > 0);
        if lang.is_none() && title.is_none() && codec.is_none() && channels.is_none() {
            return None;
        }
        Some(Self {
            lang,
            title,
            codec,
            channels,
            is_external: self.is_external,
            is_commentary: self.is_commentary,
        })
    }
}

/// Whether subtitles are explicitly disabled or set to a specific track preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubtitlePreferenceMode {
    Disabled,
    Track,
}

/// Persisted user preference for subtitle visibility and track selection within a series or movie.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleTrackPreference {
    pub mode: SubtitlePreferenceMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SubtitleSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addon_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hearing_impaired: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_external: Option<bool>,
}

impl SubtitleTrackPreference {
    /// Creates an explicit "Subtitles Off" preference (`sid=no`).
    #[must_use]
    pub fn disabled() -> Self {
        Self {
            mode: SubtitlePreferenceMode::Disabled,
            lang: None,
            title: None,
            source: None,
            addon_name: None,
            forced: None,
            hearing_impaired: None,
            is_external: None,
        }
    }

    /// Creates a language-level subtitle preference (flexible across embedded or external).
    #[must_use]
    pub fn from_lang(raw_lang: &str) -> Option<Self> {
        let norm = normalize_sub_lang_code(raw_lang);
        if norm == "off" {
            return Some(Self::disabled());
        }
        let lang = normalize_media_lang(&norm)?;
        Some(Self {
            mode: SubtitlePreferenceMode::Track,
            lang: Some(lang),
            title: None,
            source: None,
            addon_name: None,
            forced: Some(false),
            hearing_impaired: Some(false),
            is_external: None,
        })
    }

    /// Captures a matchable [`SubtitleTrackPreference`] from a selected [`TrackInfo`].
    #[must_use]
    pub fn from_track_info(track: &TrackInfo) -> Self {
        let title = clean_opt_str(track.title.as_deref());
        let lang = infer_effective_lang(track.lang.as_deref(), title.as_deref());
        let is_ext = track.external.unwrap_or(false);
        let forced = is_forced_subtitle(track.forced, title.as_deref());
        let hi = is_hearing_impaired_subtitle(title.as_deref());
        Self {
            mode: SubtitlePreferenceMode::Track,
            lang,
            title,
            source: Some(if is_ext {
                SubtitleSource::External
            } else {
                SubtitleSource::Embedded
            }),
            addon_name: None,
            forced: Some(forced),
            hearing_impaired: Some(hi),
            is_external: Some(is_ext),
        }
    }

    /// Captures a matchable [`SubtitleTrackPreference`] from an external subtitle selection.
    #[must_use]
    pub fn from_external_metadata(
        lang: Option<&str>,
        label: Option<&str>,
        source: SubtitleSource,
        addon_name: Option<&str>,
    ) -> Self {
        let title = clean_opt_str(label);
        let eff_lang = infer_effective_lang(lang, title.as_deref());
        let forced = is_forced_subtitle(None, title.as_deref());
        let hi = is_hearing_impaired_subtitle(title.as_deref());
        Self {
            mode: SubtitlePreferenceMode::Track,
            lang: eff_lang,
            title,
            source: Some(source),
            addon_name: clean_opt_str(addon_name),
            forced: Some(forced),
            hearing_impaired: Some(hi),
            is_external: Some(true),
        }
    }

    /// Returns sanitized preference with normalized language and trimmed metadata.
    #[must_use]
    pub fn sanitized(&self) -> Option<Self> {
        match self.mode {
            SubtitlePreferenceMode::Disabled => Some(Self::disabled()),
            SubtitlePreferenceMode::Track => {
                let title = clean_opt_str(self.title.as_deref());
                let lang = infer_effective_lang(self.lang.as_deref(), title.as_deref());
                let addon_name = clean_opt_str(self.addon_name.as_deref());
                if lang.is_none() && title.is_none() && addon_name.is_none() {
                    return None;
                }
                Some(Self {
                    mode: SubtitlePreferenceMode::Track,
                    lang,
                    title,
                    source: self.source,
                    addon_name,
                    forced: self.forced,
                    hearing_impaired: self.hearing_impaired,
                    is_external: self.is_external,
                })
            }
        }
    }
}

/// Exact external subtitle reference stored ONLY at item scope (same movie or exact episode replay).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSubtitleRef {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SubtitleSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addon_name: Option<String>,
}

impl ExternalSubtitleRef {
    /// Sanitizes and validates the external subtitle reference.
    #[must_use]
    pub fn sanitized(&self) -> Option<Self> {
        let url = self.url.trim();
        if url.is_empty() {
            return None;
        }
        let label = clean_opt_str(self.label.as_deref());
        let lang = infer_effective_lang(self.lang.as_deref(), label.as_deref());
        Some(Self {
            url: url.to_string(),
            lang,
            label,
            source: self.source,
            addon_name: clean_opt_str(self.addon_name.as_deref()),
        })
    }

    /// Converts this persisted reference into an [`mpv_bridge::SubtitleInput`] for replay attachment.
    #[must_use]
    pub fn to_subtitle_input(&self) -> SubtitleInput {
        SubtitleInput {
            url: self.url.clone(),
            lang: self.lang.clone().unwrap_or_else(|| "und".to_string()),
            label: self
                .label
                .clone()
                .unwrap_or_else(|| "Saved Subtitle".to_string()),
            is_default: Some(true),
            source: self.source.or(Some(SubtitleSource::External)),
        }
    }
}

/// On-disk track & delay configuration entry stored in `floatplay_store.json`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaTrackPreferenceEntry {
    pub scope_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<AudioTrackPreference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<SubtitleTrackPreference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_sub: Option<ExternalSubtitleRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_subtitle: Option<SubtitleTrackPreference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_external_sub: Option<ExternalSubtitleRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_delay_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_delay_ms: Option<f64>,
    #[serde(default)]
    pub updated_at: String,
}

impl MediaTrackPreferenceEntry {
    /// Returns `true` when this entry carries no saved audio, subtitle, or delay preferences.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.audio.is_none()
            && self.subtitle.is_none()
            && self.external_sub.is_none()
            && self.secondary_subtitle.is_none()
            && self.secondary_external_sub.is_none()
            && self.sub_delay_ms.is_none()
            && self.audio_delay_ms.is_none()
    }

    /// Sanitizes scope key, track metadata, and numeric delay clamps.
    #[must_use]
    pub fn sanitized(&self) -> Option<Self> {
        let scope_key = normalize_track_scope_key(&self.scope_key)?;
        let entry = Self {
            scope_key,
            audio: self
                .audio
                .as_ref()
                .and_then(AudioTrackPreference::sanitized),
            subtitle: self
                .subtitle
                .as_ref()
                .and_then(SubtitleTrackPreference::sanitized),
            external_sub: self
                .external_sub
                .as_ref()
                .and_then(ExternalSubtitleRef::sanitized),
            secondary_subtitle: self
                .secondary_subtitle
                .as_ref()
                .and_then(SubtitleTrackPreference::sanitized),
            secondary_external_sub: self
                .secondary_external_sub
                .as_ref()
                .and_then(ExternalSubtitleRef::sanitized),
            sub_delay_ms: sanitize_delay_ms(self.sub_delay_ms, SUB_DELAY_MIN_MS, SUB_DELAY_MAX_MS),
            audio_delay_ms: sanitize_delay_ms(
                self.audio_delay_ms,
                AUDIO_DELAY_MIN_MS,
                AUDIO_DELAY_MAX_MS,
            ),
            updated_at: self.updated_at.trim().to_string(),
        };
        if entry.is_empty() {
            None
        } else {
            Some(entry)
        }
    }
}

/// Merged effective preferences resolved from title/series scope + item/episode scope.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EffectiveMediaTrackPreferences {
    pub audio: Option<AudioTrackPreference>,
    pub subtitle: Option<SubtitleTrackPreference>,
    /// Exact external subtitle reference from item scope, included only when compatible with `subtitle`.
    pub external_sub: Option<ExternalSubtitleRef>,
    /// Title-scoped secondary subtitle preference (for dual subtitles).
    pub secondary_subtitle: Option<SubtitleTrackPreference>,
    /// Item-scoped exact secondary external subtitle ref, when compatible with `secondary_subtitle`.
    pub secondary_external_sub: Option<ExternalSubtitleRef>,
    /// Item-scoped subtitle sync delay (only from exact movie or exact episode).
    pub sub_delay_ms: Option<f64>,
    /// Item-scoped audio sync delay (only from exact movie or exact episode).
    pub audio_delay_ms: Option<f64>,
}

/// Lightweight view of an external subtitle candidate for unified preference scoring.
#[derive(Debug, Clone, Copy)]
pub struct ExternalSubtitleDescriptor<'a> {
    pub lang: &'a str,
    pub label: &'a str,
    pub source: SubtitleSource,
    pub addon_name: Option<&'a str>,
    pub is_auto: bool,
    pub moviehash_match: bool,
    pub hearing_impaired: bool,
}

impl<'a> ExternalSubtitleDescriptor<'a> {
    /// Builds a descriptor from a [`SubtitleCandidate`].
    #[must_use]
    pub fn from_candidate(cand: &'a SubtitleCandidate) -> Self {
        let source = match cand.source {
            SubtitleSourceKind::StremioOpenSubtitles => SubtitleSource::Stremio,
            SubtitleSourceKind::OpenSubtitlesRest => SubtitleSource::Opensubtitles,
            SubtitleSourceKind::External => SubtitleSource::External,
        };
        let label_lower = cand.label.to_ascii_lowercase();
        let is_auto = label_lower.contains("(auto)") || label_lower.contains("auto-generated");
        Self {
            lang: cand.lang.as_str(),
            label: cand.label.as_str(),
            source,
            addon_name: cand.addon_name.as_deref(),
            is_auto,
            moviehash_match: cand.moviehash_match,
            hearing_impaired: cand.hearing_impaired
                || is_hearing_impaired_subtitle(Some(cand.label.as_str())),
        }
    }
}

fn clean_opt_str(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn sanitize_delay_ms(raw: Option<f64>, min: f64, max: f64) -> Option<f64> {
    let val = raw?;
    if !val.is_finite() {
        return None;
    }
    let clamped = val.clamp(min, max);
    if clamped.abs() < 1e-6 {
        None
    } else {
        Some(clamped)
    }
}

/// Normalizes a track preference storage key (`trimmed`, `lowercase`).
#[must_use]
pub fn normalize_track_scope_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Normalizes a canonical Stremio title identifier (`tt...`, `kitsu:...`, `tmdb:...`, etc.),
/// stripping any trailing `:season:episode` video suffix if present.
#[must_use]
pub fn normalize_stremio_title_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains("://") || trimmed.chars().any(char::is_whitespace) {
        return None;
    }

    if let Some((series_id, _, _)) = parse_stremio_video_id(trimmed) {
        return normalize_stremio_title_id(&series_id);
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("tt")
        && lower.len() >= 8
        && lower.len() <= 12
        && lower[2..].chars().all(|c| c.is_ascii_digit())
    {
        return Some(lower);
    }

    if let Some((ns, rest)) = lower.split_once(':') {
        let id = rest.trim();
        if matches!(ns, "kitsu" | "tmdb" | "tvdb" | "mal" | "anilist" | "anidb")
            && !id.is_empty()
            && !id.contains(':')
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Some(format!("{ns}:{id}"));
        }
    }

    None
}

/// Extracts a canonical Stremio title identifier (`tt...`, `kitsu:...`, or `tmdb:...`) from
/// arbitrary text or a stream URL.
#[must_use]
pub fn extract_stremio_title_id(input: &str) -> Option<String> {
    static TITLE_ID_RE: OnceLock<Regex> = OnceLock::new();
    let re = TITLE_ID_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[^A-Za-z0-9])(?:(tt\d{6,10})(?:$|[^A-Za-z0-9])|((?:kitsu|tmdb|tvdb|mal|anilist|anidb):[A-Za-z0-9_-]+)(?:$|[^A-Za-z0-9_-]))")
            .expect("valid stremio title id regex")
    });
    re.captures(input)
        .and_then(|caps| caps.get(1).or_else(|| caps.get(2)))
        .and_then(|m| normalize_stremio_title_id(m.as_str()))
}

fn format_title_scope_key_from_id(canonical_id: &str) -> String {
    if canonical_id.starts_with("tt") {
        format!("imdb:{canonical_id}")
    } else {
        canonical_id.to_string()
    }
}

/// Computes the title/series-level scope key shared across all episodes of a Stremio series
/// or all replays/streams of a Stremio movie.
///
/// Priority:
/// 1. Canonical title ID (`imdb:tt0903747`, `kitsu:7442`, `tmdb:1396`)
/// 2. Signed-out Stremio Desktop torrent pack fallback (`stremio-hash:<info_hash>`)
#[must_use]
pub fn compute_stremio_title_scope_key(
    series_or_movie_id: Option<&str>,
    local_info_hash: Option<&str>,
) -> Option<String> {
    if let Some(id) = series_or_movie_id.and_then(normalize_stremio_title_id) {
        return Some(format_title_scope_key_from_id(&id));
    }
    if let Some(hash) = local_info_hash
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(str::to_ascii_lowercase)
    {
        return Some(format!("stremio-hash:{hash}"));
    }
    None
}

/// Computes the item-level scope key for a specific Stremio movie or episode
/// (used for replay-only `external_sub` and per-item `sub_delay_ms` / `audio_delay_ms`).
///
/// - Movie: matches the title key (`imdb:tt15239678`, `tmdb:693134`, etc.).
/// - Series episode with `(season, episode)`: `<title_key>:sXXeYY`.
/// - Series whose `(season, episode)` is unknown yet: falls back to `stremio-local:<hash>:<idx>`
///   when available, or `None` (avoiding conflating an unknown episode with the series title key).
/// - Signed-out local Stremio torrent: `stremio-local:<hash>:<idx>`.
#[must_use]
pub fn compute_stremio_item_scope_key(
    series_or_movie_id: Option<&str>,
    season: Option<u32>,
    episode: Option<u32>,
    is_series_hint: bool,
    local_info_hash: Option<&str>,
    local_file_index: Option<u32>,
) -> Option<String> {
    let norm_hash = local_info_hash
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(str::to_ascii_lowercase);

    if let Some(id) = series_or_movie_id.and_then(normalize_stremio_title_id) {
        let base = format_title_scope_key_from_id(&id);
        match (season, episode) {
            (Some(s), Some(e)) if !(s == 0 && e == 0) => {
                return Some(format!("{base}:s{s:02}e{e:02}"));
            }
            _ if is_series_hint => {
                return match (norm_hash, local_file_index) {
                    (Some(hash), Some(idx)) => Some(format!("stremio-local:{hash}:{idx}")),
                    _ => None,
                };
            }
            _ => return Some(base),
        }
    }

    match (norm_hash, local_file_index) {
        (Some(hash), Some(idx)) => Some(format!("stremio-local:{hash}:{idx}")),
        (Some(hash), None) => Some(format!("stremio-hash:{hash}")),
        _ => None,
    }
}

/// Resolves effective preferences by combining title/series scope (audio + subtitle) with
/// item/episode scope (replay `external_sub` + per-item delays).
#[must_use]
pub fn merge_effective_track_prefs(
    title_entry: Option<&MediaTrackPreferenceEntry>,
    item_entry: Option<&MediaTrackPreferenceEntry>,
) -> EffectiveMediaTrackPreferences {
    let audio = title_entry
        .and_then(|e| e.audio.clone())
        .or_else(|| item_entry.and_then(|e| e.audio.clone()));
    let subtitle = title_entry
        .and_then(|e| e.subtitle.clone())
        .or_else(|| item_entry.and_then(|e| e.subtitle.clone()));

    let external_sub = item_entry
        .and_then(|e| e.external_sub.as_ref())
        .filter(|ext_ref| {
            subtitle
                .as_ref()
                .is_some_and(|sub_pref| external_sub_ref_compatible_with_pref(ext_ref, sub_pref))
        })
        .cloned();

    let secondary_subtitle = title_entry
        .and_then(|e| e.secondary_subtitle.clone())
        .or_else(|| item_entry.and_then(|e| e.secondary_subtitle.clone()));

    let secondary_external_sub = item_entry
        .and_then(|e| e.secondary_external_sub.as_ref())
        .filter(|ext_ref| {
            secondary_subtitle
                .as_ref()
                .is_some_and(|sub_pref| external_sub_ref_compatible_with_pref(ext_ref, sub_pref))
        })
        .cloned();

    let sub_delay_ms = item_entry.and_then(|e| e.sub_delay_ms);
    let audio_delay_ms = item_entry.and_then(|e| e.audio_delay_ms);

    EffectiveMediaTrackPreferences {
        audio,
        subtitle,
        external_sub,
        secondary_subtitle,
        secondary_external_sub,
        sub_delay_ms,
        audio_delay_ms,
    }
}

/// Returns `true` when a saved item-level `ExternalSubtitleRef` is still consistent with the
/// active title-level [`SubtitleTrackPreference`] (i.e. subtitles are not disabled, external
/// source is preferred/allowed, and languages do not conflict).
#[must_use]
pub fn external_sub_ref_compatible_with_pref(
    ext_ref: &ExternalSubtitleRef,
    pref: &SubtitleTrackPreference,
) -> bool {
    if pref.mode != SubtitlePreferenceMode::Track {
        return false;
    }
    if pref.is_external == Some(false) {
        return false;
    }
    if let (Some(pref_lang), Some(ext_lang)) = (
        infer_effective_lang(pref.lang.as_deref(), pref.title.as_deref()),
        infer_effective_lang(ext_ref.lang.as_deref(), ext_ref.label.as_deref()),
    ) {
        if !langs_compatible(&pref_lang, &ext_lang) {
            return false;
        }
    }
    true
}

/// Normalizes a media track language tag, returning `None` for empty / `"und"` / `"off"` / `"system"`.
#[must_use]
pub fn normalize_media_lang(raw: &str) -> Option<String> {
    let norm = normalize_sub_lang_code(raw);
    if norm.is_empty() || matches!(norm.as_str(), "und" | "off" | "system") {
        None
    } else {
        Some(norm)
    }
}

fn lang_base(lang: &str) -> &str {
    lang.split('-').next().unwrap_or(lang)
}

fn langs_compatible(a: &str, b: &str) -> bool {
    a == b || (!lang_base(a).is_empty() && lang_base(a) == lang_base(b))
}

/// Returns `true` when `title` clearly indicates Brazilian Portuguese (`pt-br`).
#[must_use]
pub fn title_indicates_pt_br(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    if lower.contains("pt-br")
        || lower.contains("pt_br")
        || lower.contains("pt.br")
        || lower.contains("ptbr")
        || lower.contains("por-br")
        || lower.contains("brazil")
        || lower.contains("brasil")
        || lower.contains("brasileir")
        || lower.contains("(br)")
        || lower.contains("[br]")
        || lower.contains("dublado")
    {
        return true;
    }
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.contains(&"pob") || tokens.contains(&"ptb") {
        return true;
    }
    let has_pt_context = tokens.iter().any(|t| {
        matches!(*t, "pt" | "por" | "portuguese" | "portugues") || t.starts_with("portugu")
    });
    has_pt_context && tokens.contains(&"br")
}

/// Returns `true` when `title` clearly indicates European Portuguese (`pt` / `pt-pt`).
#[must_use]
pub fn title_indicates_pt_pt(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.contains("pt-pt")
        || lower.contains("pt_pt")
        || lower.contains("ptpt")
        || lower.contains("portugal")
        || lower.contains("european portuguese")
        || lower.contains("português europeu")
        || lower.contains("portugues europeu")
}

fn infer_lang_from_title(title: &str) -> Option<String> {
    let lower = title.to_ascii_lowercase();
    if title_indicates_pt_br(&lower) {
        return Some("pt-br".to_string());
    }
    if title_indicates_pt_pt(&lower) {
        return Some("pt".to_string());
    }
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    for tok in &tokens {
        match *tok {
            "english" | "ingles" | "inglês" => return Some("en".to_string()),
            "japanese" | "japones" | "japonês" | "nihongo" => return Some("ja".to_string()),
            "portuguese" | "portugues" | "português" => return Some("pt".to_string()),
            "spanish" | "espanol" | "español" | "castellano" | "latino" => {
                return Some("es".to_string())
            }
            "french" | "francais" | "français" => return Some("fr".to_string()),
            "german" | "deutsch" => return Some("de".to_string()),
            "italian" | "italiano" => return Some("it".to_string()),
            "korean" => return Some("ko".to_string()),
            "chinese" | "mandarin" | "cantonese" => return Some("zh".to_string()),
            "russian" => return Some("ru".to_string()),
            "arabic" => return Some("ar".to_string()),
            "dutch" | "nederlands" => return Some("nl".to_string()),
            "polish" | "polski" => return Some("pl".to_string()),
            "turkish" | "turkce" | "türkçe" => return Some("tr".to_string()),
            "hindi" => return Some("hi".to_string()),
            "thai" => return Some("th".to_string()),
            "indonesian" => return Some("id".to_string()),
            "vietnamese" => return Some("vi".to_string()),
            "ukrainian" => return Some("uk".to_string()),
            "swedish" => return Some("sv".to_string()),
            "norwegian" => return Some("no".to_string()),
            "danish" => return Some("da".to_string()),
            "finnish" => return Some("fi".to_string()),
            "czech" => return Some("cs".to_string()),
            "greek" => return Some("el".to_string()),
            "hebrew" => return Some("he".to_string()),
            "hungarian" => return Some("hu".to_string()),
            "romanian" => return Some("ro".to_string()),
            _ => {}
        }
    }
    None
}

/// Derives a canonical effective language tag from `(track.lang, track.title)`, refining
/// generic `"pt"`/`"por"` tracks labeled `"Brazil"`/`"PT-BR"` to `"pt-br"` and inferring
/// missing/`"und"` languages from human-readable track titles.
#[must_use]
pub fn infer_effective_lang(lang: Option<&str>, title: Option<&str>) -> Option<String> {
    let base = lang.and_then(normalize_media_lang);
    let title_str = title.map(str::trim).filter(|s| !s.is_empty());

    match (base, title_str) {
        (Some(ref b), Some(t)) if b == "pt" => {
            if title_indicates_pt_br(t) {
                Some("pt-br".to_string())
            } else {
                Some("pt".to_string())
            }
        }
        (Some(b), _) => Some(b),
        (None, Some(t)) => infer_lang_from_title(t),
        (None, None) => None,
    }
}

/// Detects whether a subtitle track is forced or signs/songs-only.
#[must_use]
pub fn is_forced_subtitle(forced_flag: Option<bool>, title: Option<&str>) -> bool {
    if forced_flag == Some(true) {
        return true;
    }
    let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let lower = t.to_ascii_lowercase();
    if lower.contains("signs & songs")
        || lower.contains("signs and songs")
        || lower.contains("signs/songs")
        || lower.contains("forced")
        || lower.contains("forçada")
        || lower.contains("forcada")
    {
        return true;
    }
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    tokens.contains(&"forced") || tokens.contains(&"signs") || tokens.contains(&"songs")
}

/// Detects whether a subtitle track is Hearing-Impaired / SDH / Closed Captions.
#[must_use]
pub fn is_hearing_impaired_subtitle(title: Option<&str>) -> bool {
    let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let lower = t.to_ascii_lowercase();
    if lower.contains("[hi]")
        || lower.contains("(hi)")
        || lower.contains("[cc]")
        || lower.contains("(cc)")
        || lower.contains("hearing impaired")
        || lower.contains("closed caption")
    {
        return true;
    }
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    tokens.contains(&"sdh") || tokens.contains(&"cc")
}

/// Detects whether an audio track is commentary or audio description rather than primary audio.
#[must_use]
pub fn is_commentary_audio(title: Option<&str>) -> bool {
    let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let lower = t.to_ascii_lowercase();
    if lower.contains("commentary")
        || lower.contains("comentário")
        || lower.contains("comentario")
        || lower.contains("audio description")
        || lower.contains("descriptive audio")
        || lower.contains("visually impaired")
        || lower.contains("[ad]")
        || lower.contains("(ad)")
    {
        return true;
    }
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    tokens.contains(&"commentary")
}

fn normalize_title_for_cmp(title: Option<&str>) -> Option<String> {
    let raw = title?.trim();
    if raw.is_empty() {
        return None;
    }
    let cleaned: String = raw
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        None
    } else {
        Some(collapsed)
    }
}

fn tokenize_track_title(title: Option<&str>) -> HashSet<String> {
    normalize_title_for_cmp(title)
        .map(|norm| {
            norm.split_whitespace()
                .filter(|t| t.len() >= 2)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn title_similarity_score(
    pref_norm: Option<&str>,
    pref_tokens: &HashSet<String>,
    cand_title: Option<&str>,
    exact_bonus: i32,
    max_overlap_bonus: i32,
) -> i32 {
    let cand_norm = normalize_title_for_cmp(cand_title);
    if let (Some(p), Some(c)) = (pref_norm, cand_norm.as_deref()) {
        if p == c {
            return exact_bonus;
        }
    }
    if pref_tokens.is_empty() {
        return 0;
    }
    let cand_tokens = tokenize_track_title(cand_title);
    if cand_tokens.is_empty() {
        return 0;
    }
    let inter = pref_tokens.intersection(&cand_tokens).count();
    if inter == 0 {
        return 0;
    }
    let denom = pref_tokens.len() + cand_tokens.len();
    ((2 * inter * (max_overlap_bonus as usize)) / denom) as i32
}

/// Selects the best matching audio track ID from `tracks` for `pref`, returning `None` when
/// no track meets the compatibility threshold (allowing `mpv` to keep its default track).
#[must_use]
pub fn match_audio_track(tracks: &[TrackInfo], pref: &AudioTrackPreference) -> Option<u64> {
    let pref_lang = infer_effective_lang(pref.lang.as_deref(), pref.title.as_deref());
    let pref_norm_title = normalize_title_for_cmp(pref.title.as_deref());
    let pref_tokens = tokenize_track_title(pref.title.as_deref());
    let pref_commentary = pref
        .is_commentary
        .unwrap_or_else(|| is_commentary_audio(pref.title.as_deref()));

    if pref_lang.is_none()
        && pref_norm_title.is_none()
        && pref.codec.is_none()
        && pref.channels.is_none()
    {
        return None;
    }

    let mut best: Option<(i32, bool, u64)> = None;

    for track in tracks.iter().filter(|t| t.track_type == TrackType::Audio) {
        let cand_lang = infer_effective_lang(track.lang.as_deref(), track.title.as_deref());
        let cand_commentary = is_commentary_audio(track.title.as_deref());
        let mut score: i32 = 0;

        match (&pref_lang, &cand_lang) {
            (Some(pl), Some(cl)) => {
                if pl == cl {
                    score += 1000;
                } else if lang_base(pl) == lang_base(cl) {
                    score += 550;
                } else {
                    // Never pick a track in a different known language.
                    continue;
                }
            }
            (Some(_), None) => {
                // Candidate has no identifiable language; only match via strong title match below.
            }
            (None, _) => {}
        }

        if pref_commentary == cand_commentary {
            score += if pref_commentary { 250 } else { 100 };
        } else {
            score -= 450;
        }

        let title_score = title_similarity_score(
            pref_norm_title.as_deref(),
            &pref_tokens,
            track.title.as_deref(),
            300,
            160,
        );
        score += title_score;

        if pref_lang.is_some() && cand_lang.is_none() && title_score < 220 {
            continue;
        }

        if let (Some(pc), Some(cc)) = (pref.channels, track.channels) {
            if pc == cc {
                score += 60;
            }
        }
        if let (Some(ref pcodec), Some(ref ccodec)) = (&pref.codec, &track.codec) {
            if pcodec.eq_ignore_ascii_case(ccodec.trim()) {
                score += 40;
            }
        }
        if let (Some(pext), Some(cext)) = (pref.is_external, track.external) {
            if pext == cext {
                score += 20;
            }
        }
        if track.default == Some(true) {
            score += 10;
        }

        if score < 200 {
            continue;
        }

        let candidate_key = (
            score,
            track.default == Some(true),
            std::cmp::Reverse(track.id),
        );
        match best {
            Some((b_score, b_def, b_id))
                if (b_score, b_def, std::cmp::Reverse(b_id)) >= candidate_key => {}
            _ => best = Some((score, track.default == Some(true), track.id)),
        }
    }

    best.map(|(_, _, id)| id)
}

/// Selects the best matching embedded subtitle track ID from `tracks` for `pref`.
///
/// Only evaluates non-external (`track.external != Some(true)`) `TrackType::Sub` tracks,
/// respects `forced` / `hearing_impaired` flags, and rejects forced/signs-only tracks when
/// full dialogue subtitles were requested.
#[must_use]
pub fn match_embedded_subtitle_track(
    tracks: &[TrackInfo],
    pref: &SubtitleTrackPreference,
) -> Option<u64> {
    if pref.mode != SubtitlePreferenceMode::Track {
        return None;
    }

    let pref_lang = infer_effective_lang(pref.lang.as_deref(), pref.title.as_deref());
    let pref_norm_title = normalize_title_for_cmp(pref.title.as_deref());
    let pref_tokens = tokenize_track_title(pref.title.as_deref());
    let pref_forced = pref
        .forced
        .unwrap_or_else(|| is_forced_subtitle(None, pref.title.as_deref()));
    let pref_hi = pref
        .hearing_impaired
        .unwrap_or_else(|| is_hearing_impaired_subtitle(pref.title.as_deref()));

    if pref_lang.is_none() && pref_norm_title.is_none() {
        return None;
    }

    let mut best: Option<(i32, bool, u64)> = None;

    for track in tracks
        .iter()
        .filter(|t| t.track_type == TrackType::Sub && t.external != Some(true))
    {
        let cand_lang = infer_effective_lang(track.lang.as_deref(), track.title.as_deref());
        let cand_forced = is_forced_subtitle(track.forced, track.title.as_deref());
        let cand_hi = is_hearing_impaired_subtitle(track.title.as_deref());

        // Never auto-select a forced / signs-only track when full dialogue subtitles were requested.
        if !pref_forced && cand_forced {
            continue;
        }

        let mut score: i32 = 0;
        match (&pref_lang, &cand_lang) {
            (Some(pl), Some(cl)) => {
                if pl == cl {
                    score += 1000;
                } else if lang_base(pl) == lang_base(cl) {
                    score += 550;
                } else {
                    continue;
                }
            }
            (Some(_), None) => {}
            (None, _) => {}
        }

        if pref_forced == cand_forced {
            score += if pref_forced { 250 } else { 120 };
        } else {
            score -= 400;
        }

        if pref_hi == cand_hi {
            score += if pref_hi { 140 } else { 60 };
        } else {
            score -= 90;
        }

        let title_score = title_similarity_score(
            pref_norm_title.as_deref(),
            &pref_tokens,
            track.title.as_deref(),
            250,
            120,
        );
        score += title_score;

        if pref_lang.is_some() && cand_lang.is_none() && title_score < 200 {
            continue;
        }

        if track.default == Some(true) {
            score += 10;
        }

        if score < 200 {
            continue;
        }

        let candidate_key = (
            score,
            track.default == Some(true),
            std::cmp::Reverse(track.id),
        );
        match best {
            Some((b_score, b_def, b_id))
                if (b_score, b_def, std::cmp::Reverse(b_id)) >= candidate_key => {}
            _ => best = Some((score, track.default == Some(true), track.id)),
        }
    }

    best.map(|(_, _, id)| id)
}

/// Scores an external subtitle descriptor against a saved [`SubtitleTrackPreference`].
/// Returns `None` when the candidate's language or forced-status is incompatible.
#[must_use]
pub fn score_external_subtitle_for_pref(
    cand: &ExternalSubtitleDescriptor<'_>,
    pref: &SubtitleTrackPreference,
) -> Option<i32> {
    if pref.mode != SubtitlePreferenceMode::Track {
        return None;
    }

    let pref_lang = infer_effective_lang(pref.lang.as_deref(), pref.title.as_deref());
    let cand_lang = infer_effective_lang(Some(cand.lang), Some(cand.label));
    let pref_norm_title = normalize_title_for_cmp(pref.title.as_deref());
    let pref_tokens = tokenize_track_title(pref.title.as_deref());
    let pref_forced = pref
        .forced
        .unwrap_or_else(|| is_forced_subtitle(None, pref.title.as_deref()));
    let cand_forced = is_forced_subtitle(None, Some(cand.label));
    let pref_hi = pref
        .hearing_impaired
        .unwrap_or_else(|| is_hearing_impaired_subtitle(pref.title.as_deref()));

    if !pref_forced && cand_forced {
        return None;
    }

    let mut score: i32 = 0;
    match (&pref_lang, &cand_lang) {
        (Some(pl), Some(cl)) => {
            if pl == cl {
                score += 1000;
            } else if lang_base(pl) == lang_base(cl) {
                score += 550;
            } else {
                return None;
            }
        }
        (Some(_), None) => {
            // Require strong title overlap if external candidate has no identifiable language.
            let title_score = title_similarity_score(
                pref_norm_title.as_deref(),
                &pref_tokens,
                Some(cand.label),
                250,
                120,
            );
            if title_score < 200 {
                return None;
            }
            score += title_score;
        }
        (None, _) => {
            if pref_norm_title.is_none() && pref.addon_name.is_none() {
                return None;
            }
        }
    }

    if pref_forced == cand_forced {
        score += if pref_forced { 200 } else { 80 };
    } else {
        score -= 350;
    }

    if pref_hi == cand.hearing_impaired {
        score += if pref_hi { 120 } else { 50 };
    } else {
        score -= 80;
    }

    if let (Some(ref pref_addon), Some(cand_addon)) = (&pref.addon_name, cand.addon_name) {
        if pref_addon.eq_ignore_ascii_case(cand_addon.trim()) {
            score += 180;
        }
    }

    if pref.source == Some(cand.source) {
        score += 60;
    }

    if cand.moviehash_match {
        score += 250;
    }

    if !cand.is_auto {
        score += 100;
    }

    if cand_lang.is_some() || pref_lang.is_none() {
        score += title_similarity_score(
            pref_norm_title.as_deref(),
            &pref_tokens,
            Some(cand.label),
            120,
            80,
        );
    }

    (score >= 200).then_some(score)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio_track(
        id: u64,
        lang: Option<&str>,
        title: Option<&str>,
        codec: Option<&str>,
        channels: Option<u32>,
        default: Option<bool>,
    ) -> TrackInfo {
        TrackInfo {
            id,
            track_type: TrackType::Audio,
            title: title.map(ToString::to_string),
            lang: lang.map(ToString::to_string),
            codec: codec.map(ToString::to_string),
            selected: false,
            default,
            forced: None,
            external: Some(false),
            channels,
            sample_rate_hz: Some(48000),
            width: None,
            height: None,
        }
    }

    fn sub_track(
        id: u64,
        lang: Option<&str>,
        title: Option<&str>,
        forced: Option<bool>,
        default: Option<bool>,
        external: Option<bool>,
    ) -> TrackInfo {
        TrackInfo {
            id,
            track_type: TrackType::Sub,
            title: title.map(ToString::to_string),
            lang: lang.map(ToString::to_string),
            codec: Some("subrip".to_string()),
            selected: false,
            default,
            forced,
            external,
            channels: None,
            sample_rate_hz: None,
            width: None,
            height: None,
        }
    }

    #[test]
    fn scope_keys_cover_imdb_kitsu_tmdb_and_signed_out_local_hashes() {
        assert_eq!(
            compute_stremio_title_scope_key(Some("TT0903747"), None).as_deref(),
            Some("imdb:tt0903747")
        );
        assert_eq!(
            compute_stremio_title_scope_key(Some("tt0903747:1:2"), None).as_deref(),
            Some("imdb:tt0903747")
        );
        assert_eq!(
            compute_stremio_title_scope_key(Some("KITSU:7442"), None).as_deref(),
            Some("kitsu:7442")
        );
        assert_eq!(
            compute_stremio_title_scope_key(Some("tmdb:1396"), None).as_deref(),
            Some("tmdb:1396")
        );
        assert_eq!(
            compute_stremio_title_scope_key(None, Some("ABCDEF1234")).as_deref(),
            Some("stremio-hash:abcdef1234")
        );

        // Movie item scope equals title scope.
        assert_eq!(
            compute_stremio_item_scope_key(Some("tt15239678"), None, None, false, None, None)
                .as_deref(),
            Some("imdb:tt15239678")
        );
        // Series episode item scope includes sXXeYY.
        assert_eq!(
            compute_stremio_item_scope_key(Some("tt0903747"), Some(1), Some(2), true, None, None)
                .as_deref(),
            Some("imdb:tt0903747:s01e02")
        );
        // Series without S/E yet avoids writing episode-only data to series title scope.
        assert_eq!(
            compute_stremio_item_scope_key(Some("tt0903747"), None, None, true, None, None),
            None
        );
        assert_eq!(
            compute_stremio_item_scope_key(
                Some("tt0903747"),
                None,
                None,
                true,
                Some("abcdef"),
                Some(3)
            )
            .as_deref(),
            Some("stremio-local:abcdef:3")
        );
        // Signed-out Stremio Desktop local torrent.
        assert_eq!(
            compute_stremio_item_scope_key(None, None, None, false, Some("deadbeef"), Some(1))
                .as_deref(),
            Some("stremio-local:deadbeef:1")
        );
    }

    #[test]
    fn extracts_stremio_title_ids_from_urls_and_text() {
        assert_eq!(
            extract_stremio_title_id("https://cdn.example/series/tt0903747/s01e02.mkv").as_deref(),
            Some("tt0903747")
        );
        assert_eq!(
            extract_stremio_title_id("Breaking.Bad_tt0903747_1080p.mkv").as_deref(),
            Some("tt0903747")
        );
        assert_eq!(
            extract_stremio_title_id("stream/kitsu:7442:5/video.mkv").as_deref(),
            Some("kitsu:7442")
        );
        assert_eq!(
            extract_stremio_title_id("meta/tmdb:1396/1/2").as_deref(),
            Some("tmdb:1396")
        );
    }

    #[test]
    fn infers_pt_br_vs_pt_pt_and_missing_lang_from_titles() {
        assert_eq!(
            infer_effective_lang(Some("por"), Some("Portuguese (Brazil)")).as_deref(),
            Some("pt-br")
        );
        assert_eq!(
            infer_effective_lang(Some("por"), Some("Portuguese (Portugal)")).as_deref(),
            Some("pt")
        );
        assert_eq!(
            infer_effective_lang(Some("pob"), Some("Subtitles")).as_deref(),
            Some("pt-br")
        );
        assert_eq!(
            infer_effective_lang(None, Some("Japanese 5.1 FLAC")).as_deref(),
            Some("ja")
        );
        assert_eq!(
            infer_effective_lang(Some("und"), Some("English BluRay")).as_deref(),
            Some("en")
        );
        assert!(!title_indicates_pt_br("English BluRay Rip"));
    }

    #[test]
    fn audio_matcher_handles_reordered_ids_commentary_and_channels_codec() {
        // Episode 1 user chose Japanese 5.1 EAC3 (id=2).
        let ep1_jp = audio_track(
            2,
            Some("jpn"),
            Some("Japanese 5.1"),
            Some("eac3"),
            Some(6),
            Some(false),
        );
        let pref = AudioTrackPreference::from_track_info(&ep1_jp);
        assert_eq!(pref.lang.as_deref(), Some("ja"));
        assert_eq!(pref.is_commentary, Some(false));

        // Episode 2 has reordered tracks with Japanese at id=3 (and stereo Japanese at id=2).
        let ep2_tracks = vec![
            audio_track(
                1,
                Some("eng"),
                Some("English 5.1"),
                Some("eac3"),
                Some(6),
                Some(true),
            ),
            audio_track(
                2,
                Some("jpn"),
                Some("Japanese Stereo"),
                Some("aac"),
                Some(2),
                Some(false),
            ),
            audio_track(
                3,
                Some("ja"),
                Some("Japanese 5.1"),
                Some("eac3"),
                Some(6),
                Some(false),
            ),
        ];
        assert_eq!(match_audio_track(&ep2_tracks, &pref), Some(3));

        // Never pick French if Japanese isn't present.
        let no_jp = vec![
            audio_track(
                1,
                Some("eng"),
                Some("English"),
                Some("aac"),
                Some(2),
                Some(true),
            ),
            audio_track(
                2,
                Some("fre"),
                Some("French"),
                Some("aac"),
                Some(2),
                Some(false),
            ),
        ];
        assert_eq!(match_audio_track(&no_jp, &pref), None);

        // Main English must not match Director's Commentary when main English exists.
        let main_en = AudioTrackPreference::from_track_info(&audio_track(
            1,
            Some("eng"),
            Some("English"),
            Some("eac3"),
            Some(6),
            Some(true),
        ));
        let tracks_with_commentary = vec![
            audio_track(
                1,
                Some("eng"),
                Some("Director's Commentary"),
                Some("aac"),
                Some(2),
                Some(false),
            ),
            audio_track(
                2,
                Some("eng"),
                Some("English 5.1"),
                Some("eac3"),
                Some(6),
                Some(true),
            ),
        ];
        assert_eq!(
            match_audio_track(&tracks_with_commentary, &main_en),
            Some(2)
        );

        // Conversely, choosing Commentary matches Commentary on next episode.
        let commentary_pref = AudioTrackPreference::from_track_info(&tracks_with_commentary[0]);
        assert_eq!(
            match_audio_track(&tracks_with_commentary, &commentary_pref),
            Some(1)
        );
    }

    #[test]
    fn audio_matcher_matches_pt_br_vs_pt_pt_and_missing_lang_tracks() {
        let pt_br_pref = AudioTrackPreference::from_track_info(&audio_track(
            2,
            Some("por"),
            Some("Portuguese (Brazil)"),
            Some("aac"),
            Some(2),
            Some(false),
        ));
        let tracks = vec![
            audio_track(
                1,
                Some("por"),
                Some("Portuguese (Portugal)"),
                Some("aac"),
                Some(2),
                Some(true),
            ),
            audio_track(
                2,
                Some("por"),
                Some("Português [BR]"),
                Some("aac"),
                Some(2),
                Some(false),
            ),
        ];
        assert_eq!(match_audio_track(&tracks, &pt_br_pref), Some(2));

        // Missing lang tag inferred from title.
        let untagged_tracks = vec![
            audio_track(1, None, Some("English"), Some("aac"), Some(2), Some(true)),
            audio_track(
                2,
                None,
                Some("Japanese Original"),
                Some("flac"),
                Some(2),
                Some(false),
            ),
        ];
        let jp_pref = AudioTrackPreference::from_lang("ja").unwrap();
        assert_eq!(match_audio_track(&untagged_tracks, &jp_pref), Some(2));
    }

    #[test]
    fn embedded_subtitle_matcher_distinguishes_pt_br_forced_and_sdh() {
        // User selected full non-HI Brazilian Portuguese embedded subtitle.
        let pref = SubtitleTrackPreference::from_track_info(&sub_track(
            3,
            Some("por"),
            Some("Portuguese (Brazil)"),
            Some(false),
            Some(false),
            Some(false),
        ));
        assert_eq!(pref.lang.as_deref(), Some("pt-br"));
        assert_eq!(pref.forced, Some(false));
        assert_eq!(pref.hearing_impaired, Some(false));

        let ep2_subs = vec![
            sub_track(
                1,
                Some("por"),
                Some("Portuguese (Portugal)"),
                Some(false),
                Some(true),
                Some(false),
            ),
            sub_track(
                2,
                Some("pob"),
                Some("Portuguese (Brazil) [Forced]"),
                Some(true),
                Some(false),
                Some(false),
            ),
            sub_track(
                3,
                Some("pob"),
                Some("Portuguese (Brazil) [SDH]"),
                Some(false),
                Some(false),
                Some(false),
            ),
            sub_track(
                4,
                Some("por"),
                Some("Português (Brasil)"),
                Some(false),
                Some(false),
                Some(false),
            ),
        ];
        assert_eq!(match_embedded_subtitle_track(&ep2_subs, &pref), Some(4));

        // Forced-only container must NOT match when user wanted full dialogue subtitles.
        let forced_only = vec![sub_track(
            1,
            Some("eng"),
            Some("English (Signs & Songs)"),
            Some(true),
            Some(true),
            Some(false),
        )];
        let full_en = SubtitleTrackPreference::from_lang("en").unwrap();
        assert_eq!(match_embedded_subtitle_track(&forced_only, &full_en), None);

        // Explicitly choosing forced DOES match forced track.
        let forced_pref = SubtitleTrackPreference::from_track_info(&forced_only[0]);
        assert_eq!(forced_pref.forced, Some(true));
        assert_eq!(
            match_embedded_subtitle_track(&forced_only, &forced_pref),
            Some(1)
        );

        // Disabled preference never matches any track.
        assert_eq!(
            match_embedded_subtitle_track(&ep2_subs, &SubtitleTrackPreference::disabled()),
            None
        );
    }

    #[test]
    fn external_subtitle_scorer_prefers_matching_addon_and_hash_and_rejects_wrong_lang() {
        let pref = SubtitleTrackPreference::from_external_metadata(
            Some("pt-br"),
            Some("SubDL Brazilian Portuguese"),
            SubtitleSource::Stremio,
            Some("SubDL"),
        );

        let en_desc = ExternalSubtitleDescriptor {
            lang: "en",
            label: "OpenSubtitles English",
            source: SubtitleSource::Stremio,
            addon_name: Some("OpenSubtitles v3"),
            is_auto: false,
            moviehash_match: true,
            hearing_impaired: false,
        };
        assert_eq!(score_external_subtitle_for_pref(&en_desc, &pref), None);

        let os_ptbr = ExternalSubtitleDescriptor {
            lang: "pt-br",
            label: "OpenSubtitles PT-BR",
            source: SubtitleSource::Stremio,
            addon_name: Some("OpenSubtitles v3"),
            is_auto: false,
            moviehash_match: false,
            hearing_impaired: false,
        };
        let subdl_ptbr = ExternalSubtitleDescriptor {
            lang: "pt-br",
            label: "SubDL PT-BR",
            source: SubtitleSource::Stremio,
            addon_name: Some("SubDL"),
            is_auto: false,
            moviehash_match: false,
            hearing_impaired: false,
        };
        let s_os = score_external_subtitle_for_pref(&os_ptbr, &pref).unwrap();
        let s_subdl = score_external_subtitle_for_pref(&subdl_ptbr, &pref).unwrap();
        assert!(s_subdl > s_os);
    }

    #[test]
    fn merge_effective_prefs_isolates_item_delays_and_guards_stale_external_sub() {
        let series_entry = MediaTrackPreferenceEntry {
            scope_key: "imdb:tt0903747".to_string(),
            audio: AudioTrackPreference::from_lang("ja"),
            subtitle: Some(SubtitleTrackPreference::disabled()),
            external_sub: None,
            secondary_subtitle: SubtitleTrackPreference::from_lang("ja"),
            secondary_external_sub: None,
            sub_delay_ms: None,
            audio_delay_ms: None,
            updated_at: "2026-12-24T20:00:00Z".to_string(),
        };
        let ep1_entry = MediaTrackPreferenceEntry {
            scope_key: "imdb:tt0903747:s01e01".to_string(),
            audio: None,
            subtitle: None,
            external_sub: Some(ExternalSubtitleRef {
                url: "https://subs.example/e01-ptbr.srt".to_string(),
                lang: Some("pt-br".to_string()),
                label: Some("PT-BR".to_string()),
                source: Some(SubtitleSource::Stremio),
                addon_name: None,
            }),
            secondary_subtitle: None,
            secondary_external_sub: Some(ExternalSubtitleRef {
                url: "https://subs.example/e01-jp.srt".to_string(),
                lang: Some("ja".to_string()),
                label: Some("Japanese".to_string()),
                source: Some(SubtitleSource::Stremio),
                addon_name: None,
            }),
            sub_delay_ms: Some(250.0),
            audio_delay_ms: Some(-100.0),
            updated_at: "2026-12-24T19:00:00Z".to_string(),
        };

        // Replaying S01E01 after disabling subs on S01E02 must NOT resurrect S01E01's external_sub.
        let eff_ep1 = merge_effective_track_prefs(Some(&series_entry), Some(&ep1_entry));
        assert_eq!(eff_ep1.audio.as_ref().unwrap().lang.as_deref(), Some("ja"));
        assert_eq!(
            eff_ep1.subtitle.as_ref().unwrap().mode,
            SubtitlePreferenceMode::Disabled
        );
        assert!(eff_ep1.external_sub.is_none());
        assert_eq!(
            eff_ep1.secondary_subtitle.as_ref().unwrap().lang.as_deref(),
            Some("ja")
        );
        assert_eq!(
            eff_ep1.secondary_external_sub.as_ref().unwrap().url,
            "https://subs.example/e01-jp.srt"
        );
        assert_eq!(eff_ep1.sub_delay_ms, Some(250.0));
        assert_eq!(eff_ep1.audio_delay_ms, Some(-100.0));

        // Advancing to S01E02 (no item entry): inherits series audio/subtitle/secondary, zero delays, no E01 external_sub.
        let eff_ep2 = merge_effective_track_prefs(Some(&series_entry), None);
        assert_eq!(eff_ep2.audio.as_ref().unwrap().lang.as_deref(), Some("ja"));
        assert_eq!(
            eff_ep2.subtitle.as_ref().unwrap().mode,
            SubtitlePreferenceMode::Disabled
        );
        assert!(eff_ep2.external_sub.is_none());
        assert_eq!(
            eff_ep2.secondary_subtitle.as_ref().unwrap().lang.as_deref(),
            Some("ja")
        );
        assert!(eff_ep2.secondary_external_sub.is_none());
        assert!(eff_ep2.sub_delay_ms.is_none());
        assert!(eff_ep2.audio_delay_ms.is_none());
    }
}
