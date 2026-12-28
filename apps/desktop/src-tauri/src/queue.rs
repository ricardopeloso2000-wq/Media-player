//! Persistent Up-Next playback queue service layered over [`media_intel::ProfileStore`].
//!
//! All mutations follow the repository lock order (`profile_store_write_lock` -> `profile_store`)
//! and never hold `profile_store` across disk I/O or `MediaEngine::load_media`.

use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use local_rpc::{is_direct_stream_url, validate_open_media_payload};
use media_intel::{
    canonicalize_resume_url, clean_noisy_tab_title, extract_imdb_id, extract_youtube_video_id,
    generate_id, is_ephemeral_stream_url, title_needs_enrichment, CinemetaMediaType, QueueItem,
};
use mpv_bridge::{OpenMediaPayload, PlaybackBackend, PlaybackState};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use tracing::warn;
use url::Url;

use crate::state::AppState;

/// Tauri event name carrying [`QueueStateDto`] updates.
pub const QUEUE_CHANGED_EVENT: &str = "floatplay://queue-changed";

const QUEUE_ENRICH_HTTP_TIMEOUT: Duration = Duration::from_secs(6);
const QUEUE_ENRICH_YTDLP_TIMEOUT: Duration = Duration::from_secs(8);
const YOUTUBE_OEMBED_BASE: &str = "https://www.youtube.com";
const VIMEO_OEMBED_BASE: &str = "https://vimeo.com";
const MAX_THUMBNAIL_URL_LEN: usize = 2048;

#[derive(Debug, Clone, PartialEq)]
struct ResolvedQueueMetadata {
    title: Option<String>,
    thumbnail_url: Option<String>,
    duration_sec: Option<f64>,
    replace_generic_title: bool,
}

#[derive(Debug, Deserialize)]
struct YouTubeOEmbedResponse {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    thumbnail_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct VimeoOEmbedResponse {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    thumbnail_url: Option<String>,
    #[serde(default)]
    duration: Option<f64>,
}

struct InFlightEnrichGuard {
    set: Arc<Mutex<HashSet<String>>>,
    id: String,
}

impl Drop for InFlightEnrichGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = self.set.lock() {
            set.remove(&self.id);
        }
    }
}

fn has_valid_http_thumbnail(raw: Option<&str>) -> bool {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if trimmed.len() > MAX_THUMBNAIL_URL_LEN || trimmed.chars().any(char::is_control) {
        return false;
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.fragment().is_none()
}

/// Normalizes letterboxed YouTube `hqdefault` thumbnails to 16:9 `mqdefault`.
pub(crate) fn normalize_youtube_thumbnail_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(mut parsed) = Url::parse(trimmed) {
        let host = parsed
            .host_str()
            .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
            .unwrap_or_default();
        if host == "i.ytimg.com" || host == "img.youtube.com" {
            let path = parsed.path().to_string();
            if let Some(prefix) = path.strip_suffix("/hqdefault.jpg") {
                parsed.set_path(&format!("{prefix}/mqdefault.jpg"));
                return parsed.to_string();
            }
            if let Some(prefix) = path.strip_suffix("/hqdefault.webp") {
                parsed.set_path(&format!("{prefix}/mqdefault.webp"));
                return parsed.to_string();
            }
        }
    }
    trimmed.to_string()
}

pub(crate) fn is_metahub_fallback_thumbnail(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|url| {
        let lower = url.to_ascii_lowercase();
        lower.starts_with("https://episodes.metahub.space/")
            || lower.starts_with("https://images.metahub.space/background/medium/")
    })
}

fn is_file_url(raw_url: &str) -> bool {
    raw_url
        .trim_start()
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn derive_local_file_title(raw_url: &str) -> Option<String> {
    let path_str = Url::parse(raw_url.trim())
        .ok()
        .map(|u| u.path().to_string())
        .unwrap_or_else(|| {
            raw_url
                .trim()
                .trim_start_matches(|c: char| c.is_ascii_alphabetic() || c == ':')
                .to_string()
        });
    let file_name = path_str
        .rsplit(['/', '\\'])
        .find(|seg| !seg.trim().is_empty())?;
    let decoded = percent_decode_utf8(file_name);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stem = match trimmed.rfind('.') {
        Some(dot_idx) if dot_idx > 0 => &trimmed[..dot_idx],
        _ => trimmed,
    };
    let clean = stem.trim();
    (!clean.is_empty()).then(|| clean.to_string())
}

fn is_valid_imdb_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.len() >= 3
        && trimmed.is_char_boundary(2)
        && trimmed[..2].eq_ignore_ascii_case("tt")
        && trimmed[2..].bytes().all(|b| b.is_ascii_digit())
}

fn resolve_stremio_imdb_id(payload: &OpenMediaPayload) -> Option<String> {
    if let Some(raw_imdb) = payload.imdb_id.as_deref() {
        if is_valid_imdb_id(raw_imdb) {
            return Some(raw_imdb.trim().to_ascii_lowercase());
        }
    }
    extract_imdb_id(&payload.url)
}

fn is_vimeo_page_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let norm = host.trim_end_matches('.').to_ascii_lowercase();
    matches!(
        norm.as_str(),
        "vimeo.com" | "www.vimeo.com" | "player.vimeo.com"
    )
}

fn is_non_public_or_test_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return true;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return true;
    }
    let Some(raw_host) = parsed.host_str() else {
        return true;
    };
    let host = raw_host
        .trim_matches(|c| c == '[' || c == ']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".test")
        || host.ends_with(".example")
        || host.ends_with(".invalid")
        || matches!(host.as_str(), "example.com" | "example.org" | "example.net")
        || host.ends_with(".example.com")
        || host.ends_with(".example.org")
        || host.ends_with(".example.net")
    {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                let octets = v4.octets();
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
                    || v4.is_multicast()
                    || (octets[0] == 100 && (octets[1] & 0b1100_0000) == 64)
            }
            IpAddr::V6(v6) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    let octets = mapped.octets();
                    mapped.is_loopback()
                        || mapped.is_private()
                        || mapped.is_link_local()
                        || mapped.is_unspecified()
                        || mapped.is_broadcast()
                        || mapped.is_multicast()
                        || (octets[0] == 100 && (octets[1] & 0b1100_0000) == 64)
                } else {
                    let seg0 = v6.segments()[0];
                    v6.is_loopback()
                        || v6.is_unspecified()
                        || v6.is_multicast()
                        || (seg0 & 0xfe00) == 0xfc00
                        || (seg0 & 0xffc0) == 0xfe80
                }
            }
        };
    }
    false
}

/// Phase A (0ms deterministic) queue enrichment executed before storing an item.
fn apply_instant_queue_enrichment(
    payload: &mut OpenMediaPayload,
    thumbnail_url: &mut Option<String>,
) {
    if let Some(raw_title) = payload.title.as_deref() {
        payload.title = clean_noisy_tab_title(raw_title);
    }

    if let Some(video_id) = extract_youtube_video_id(&payload.url) {
        if !has_valid_http_thumbnail(thumbnail_url.as_deref()) {
            *thumbnail_url = Some(format!("https://i.ytimg.com/vi/{video_id}/mqdefault.jpg"));
        }
    }

    if is_file_url(&payload.url) && title_needs_enrichment(payload.title.as_deref()) {
        if let Some(stem) = derive_local_file_title(&payload.url) {
            payload.title = Some(stem);
        }
    }

    if let Some(imdb_id) = resolve_stremio_imdb_id(payload) {
        if !has_valid_http_thumbnail(thumbnail_url.as_deref()) {
            let thumb = match (payload.season, payload.episode) {
                (Some(s), Some(e)) if e > 0 => {
                    format!("https://episodes.metahub.space/{imdb_id}/{s}/{e}/w780.jpg")
                }
                _ => format!("https://images.metahub.space/background/medium/{imdb_id}/img"),
            };
            *thumbnail_url = Some(thumb);
        }
    }
}

fn format_stremio_series_title(
    series_name: &str,
    season: Option<u32>,
    episode: Option<u32>,
    ep_title: Option<&str>,
) -> Option<String> {
    let name = series_name.trim();
    if name.is_empty() {
        return None;
    }
    match (season, episode) {
        (Some(s), Some(e)) if e > 0 => {
            let clean_ep = ep_title.map(str::trim).filter(|t| !t.is_empty());
            if let Some(t) = clean_ep {
                Some(format!("{name} \u{00b7} S{s:02}E{e:02} \u{2014} {t}"))
            } else {
                Some(format!("{name} \u{00b7} S{s:02}E{e:02}"))
            }
        }
        _ => Some(name.to_string()),
    }
}

fn resolve_stremio_series_thumbnail(
    imdb_id: &str,
    season: Option<u32>,
    episode: Option<u32>,
    ep_thumbnail: Option<&str>,
    meta_background: Option<&str>,
    meta_poster: Option<&str>,
) -> Option<String> {
    if let Some(url) = ep_thumbnail.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(url.to_string());
    }
    if let (Some(s), Some(e)) = (season, episode) {
        if e > 0 && is_valid_imdb_id(imdb_id) {
            return Some(format!(
                "https://episodes.metahub.space/{}/{s}/{e}/w780.jpg",
                imdb_id.trim().to_ascii_lowercase()
            ));
        }
    }
    if let Some(url) = meta_background.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(url.to_string());
    }
    meta_poster
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn resolve_stremio_movie_thumbnail(
    imdb_id: &str,
    meta_background: Option<&str>,
    meta_poster: Option<&str>,
) -> Option<String> {
    if let Some(url) = meta_background.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(url.to_string());
    }
    if is_valid_imdb_id(imdb_id) {
        return Some(format!(
            "https://images.metahub.space/background/medium/{}/img",
            imdb_id.trim().to_ascii_lowercase()
        ));
    }
    meta_poster
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn stremio_title_needs_upgrade(payload: &OpenMediaPayload) -> bool {
    if title_needs_enrichment(payload.title.as_deref()) {
        return true;
    }
    if let (Some(s), Some(e)) = (payload.season, payload.episode) {
        if e > 0 {
            let marker = format!("s{s:02}e{e:02}");
            let title_lower = payload
                .title
                .as_deref()
                .unwrap_or_default()
                .to_ascii_lowercase();
            return !title_lower.contains(&marker) || !title_lower.contains('\u{00b7}');
        }
    }
    false
}

fn needs_background_enrichment(item: &QueueItem) -> bool {
    if is_file_url(&item.payload.url) {
        return false;
    }
    if extract_youtube_video_id(&item.payload.url).is_some() {
        return title_needs_enrichment(item.payload.title.as_deref())
            || item.thumbnail_url.is_none();
    }
    if resolve_stremio_imdb_id(&item.payload).is_some() {
        return stremio_title_needs_upgrade(&item.payload)
            || item.thumbnail_url.is_none()
            || is_metahub_fallback_thumbnail(item.thumbnail_url.as_deref());
    }
    if is_direct_stream_url(&item.payload.url) || is_non_public_or_test_url(&item.payload.url) {
        return false;
    }
    title_needs_enrichment(item.payload.title.as_deref()) || item.thumbnail_url.is_none()
}

fn parse_youtube_oembed_response(body: &str) -> Option<ResolvedQueueMetadata> {
    let parsed: YouTubeOEmbedResponse = serde_json::from_str(body).ok()?;
    let title = parsed.title.as_deref().and_then(clean_noisy_tab_title);
    let thumbnail_url = parsed
        .thumbnail_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_youtube_thumbnail_url);
    if title.is_none() && thumbnail_url.is_none() {
        return None;
    }
    Some(ResolvedQueueMetadata {
        title,
        thumbnail_url,
        duration_sec: None,
        replace_generic_title: false,
    })
}

fn parse_vimeo_oembed_response(body: &str) -> Option<ResolvedQueueMetadata> {
    let parsed: VimeoOEmbedResponse = serde_json::from_str(body).ok()?;
    let title = parsed.title.as_deref().and_then(clean_noisy_tab_title);
    let thumbnail_url = parsed
        .thumbnail_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let duration_sec = parsed.duration.filter(|d| d.is_finite() && *d > 0.0);
    if title.is_none() && thumbnail_url.is_none() && duration_sec.is_none() {
        return None;
    }
    Some(ResolvedQueueMetadata {
        title,
        thumbnail_url,
        duration_sec,
        replace_generic_title: false,
    })
}

async fn fetch_youtube_oembed_from(
    client: &reqwest::Client,
    base_url: &str,
    video_id: &str,
) -> Option<ResolvedQueueMetadata> {
    let watch_url = format!("https://www.youtube.com/watch?v={video_id}");
    let endpoint = format!("{}/oembed", base_url.trim_end_matches('/'));
    let request_url = Url::parse_with_params(
        &endpoint,
        &[("url", watch_url.as_str()), ("format", "json")],
    )
    .ok()?;
    let resp = client
        .get(request_url)
        .timeout(QUEUE_ENRICH_HTTP_TIMEOUT)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = resp.text().await.ok()?;
    parse_youtube_oembed_response(&body)
}

async fn fetch_vimeo_oembed_from(
    client: &reqwest::Client,
    base_url: &str,
    page_url: &str,
) -> Option<ResolvedQueueMetadata> {
    let endpoint = format!("{}/api/oembed.json", base_url.trim_end_matches('/'));
    let request_url = Url::parse_with_params(&endpoint, &[("url", page_url)]).ok()?;
    let resp = client
        .get(request_url)
        .timeout(QUEUE_ENRICH_HTTP_TIMEOUT)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = resp.text().await.ok()?;
    parse_vimeo_oembed_response(&body)
}

fn build_stremio_series_resolved_metadata(
    imdb_id: &str,
    meta: &media_intel::CinemetaSeriesMeta,
    season: Option<u32>,
    episode: Option<u32>,
    replace_generic_title: bool,
) -> ResolvedQueueMetadata {
    let matched_ep = match (season, episode) {
        (Some(s), Some(e)) => meta
            .videos
            .iter()
            .find(|vid| vid.season == s && vid.episode == e),
        _ => None,
    };
    let ep_title = matched_ep.and_then(|ep| ep.title.as_deref());
    let ep_thumb = matched_ep.and_then(|ep| ep.thumbnail.as_deref());
    ResolvedQueueMetadata {
        title: format_stremio_series_title(&meta.name, season, episode, ep_title),
        thumbnail_url: resolve_stremio_series_thumbnail(
            imdb_id,
            season,
            episode,
            ep_thumb,
            meta.background.as_deref(),
            meta.poster.as_deref(),
        ),
        duration_sec: None,
        replace_generic_title,
    }
}

async fn fetch_stremio_queue_metadata(
    state: &AppState,
    imdb_id: &str,
    media_type: Option<&str>,
    season: Option<u32>,
    episode: Option<u32>,
    replace_generic_title: bool,
) -> Option<ResolvedQueueMetadata> {
    let explicit_movie = media_type.is_some_and(|t| t.trim().eq_ignore_ascii_case("movie"));
    let explicit_series = media_type.is_some_and(|t| t.trim().eq_ignore_ascii_case("series"));
    let is_series = !explicit_movie && (explicit_series || season.is_some() || episode.is_some());

    if is_series {
        if let Some(cached) = state
            .cinemeta_meta_cache
            .lock()
            .ok()
            .and_then(|mut cache| cache.get_series(imdb_id))
        {
            return Some(build_stremio_series_resolved_metadata(
                imdb_id,
                &cached,
                season,
                episode,
                replace_generic_title,
            ));
        }
        let fetched = {
            let Ok(_permit) = state.queue_enrich_http_sem.acquire().await else {
                return None;
            };
            if state.shutting_down.load(Ordering::Relaxed) {
                return None;
            }
            tokio::time::timeout(
                QUEUE_ENRICH_HTTP_TIMEOUT,
                state.cinemeta.fetch_series_meta(imdb_id),
            )
            .await
            .ok()?
            .ok()??
        };
        if let Ok(mut cache) = state.cinemeta_meta_cache.lock() {
            cache.insert_series(imdb_id, fetched.clone());
        }
        return Some(build_stremio_series_resolved_metadata(
            imdb_id,
            &fetched,
            season,
            episode,
            replace_generic_title,
        ));
    }

    if let Some(cached) = state
        .cinemeta_meta_cache
        .lock()
        .ok()
        .and_then(|mut cache| cache.get_movie(imdb_id))
    {
        return Some(ResolvedQueueMetadata {
            title: clean_noisy_tab_title(&cached.name),
            thumbnail_url: resolve_stremio_movie_thumbnail(
                imdb_id,
                cached.background.as_deref(),
                cached.poster.as_deref(),
            ),
            duration_sec: None,
            replace_generic_title: false,
        });
    }
    if !explicit_movie {
        if let Some(cached) = state
            .cinemeta_meta_cache
            .lock()
            .ok()
            .and_then(|mut cache| cache.get_series(imdb_id))
        {
            return Some(build_stremio_series_resolved_metadata(
                imdb_id,
                &cached,
                season,
                episode,
                replace_generic_title,
            ));
        }
    }

    let movie_meta = {
        let Ok(_permit) = state.queue_enrich_http_sem.acquire().await else {
            return None;
        };
        if state.shutting_down.load(Ordering::Relaxed) {
            return None;
        }
        tokio::time::timeout(
            QUEUE_ENRICH_HTTP_TIMEOUT,
            state.cinemeta.get_meta(CinemetaMediaType::Movie, imdb_id),
        )
        .await
        .ok()
        .and_then(|res| res.ok())
        .flatten()
    };
    if let Some(movie) = movie_meta {
        if let Ok(mut cache) = state.cinemeta_meta_cache.lock() {
            cache.insert_movie(imdb_id, movie.clone());
        }
        return Some(ResolvedQueueMetadata {
            title: clean_noisy_tab_title(&movie.name),
            thumbnail_url: resolve_stremio_movie_thumbnail(
                imdb_id,
                movie.background.as_deref(),
                movie.poster.as_deref(),
            ),
            duration_sec: None,
            replace_generic_title: false,
        });
    }
    if !explicit_movie {
        let series_meta = {
            let Ok(_permit) = state.queue_enrich_http_sem.acquire().await else {
                return None;
            };
            if state.shutting_down.load(Ordering::Relaxed) {
                return None;
            }
            tokio::time::timeout(
                QUEUE_ENRICH_HTTP_TIMEOUT,
                state.cinemeta.fetch_series_meta(imdb_id),
            )
            .await
            .ok()?
            .ok()??
        };
        if let Ok(mut cache) = state.cinemeta_meta_cache.lock() {
            cache.insert_series(imdb_id, series_meta.clone());
        }
        return Some(build_stremio_series_resolved_metadata(
            imdb_id,
            &series_meta,
            season,
            episode,
            replace_generic_title,
        ));
    }
    None
}

async fn fetch_ytdlp_queue_metadata(state: &AppState, url: &str) -> Option<ResolvedQueueMetadata> {
    let Ok(_permit) = state.queue_enrich_ytdlp_sem.acquire().await else {
        return None;
    };
    if state.shutting_down.load(Ordering::Relaxed) {
        return None;
    }
    let summary = tokio::time::timeout(
        QUEUE_ENRICH_YTDLP_TIMEOUT,
        state.ytdlp.extract_metadata_fast(url),
    )
    .await
    .ok()?
    .ok()?;
    let title = summary.title.as_deref().and_then(clean_noisy_tab_title);
    let thumbnail_url = summary
        .thumbnail
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_youtube_thumbnail_url);
    let duration_sec = summary.duration_sec.filter(|d| d.is_finite() && *d > 0.0);
    if title.is_none() && thumbnail_url.is_none() && duration_sec.is_none() {
        return None;
    }
    Some(ResolvedQueueMetadata {
        title,
        thumbnail_url,
        duration_sec,
        replace_generic_title: false,
    })
}

async fn resolve_queue_item_metadata(
    state: &AppState,
    item: &QueueItem,
) -> Option<ResolvedQueueMetadata> {
    if let Some(video_id) = extract_youtube_video_id(&item.payload.url) {
        let oembed = {
            let Ok(_permit) = state.queue_enrich_http_sem.acquire().await else {
                return None;
            };
            if state.shutting_down.load(Ordering::Relaxed) {
                return None;
            }
            fetch_youtube_oembed_from(&state.http_client, YOUTUBE_OEMBED_BASE, &video_id).await
        };
        if oembed.as_ref().is_some_and(|m| m.title.is_some()) {
            return oembed;
        }
        if title_needs_enrichment(item.payload.title.as_deref()) {
            if let Some(mut ytdlp_meta) = fetch_ytdlp_queue_metadata(state, &item.payload.url).await
            {
                if ytdlp_meta.thumbnail_url.is_none() {
                    ytdlp_meta.thumbnail_url = oembed.and_then(|m| m.thumbnail_url);
                }
                return Some(ytdlp_meta);
            }
        }
        return oembed;
    }

    if let Some(imdb_id) = resolve_stremio_imdb_id(&item.payload) {
        let replace_generic_title = stremio_title_needs_upgrade(&item.payload);
        return fetch_stremio_queue_metadata(
            state,
            &imdb_id,
            item.payload.media_type.as_deref(),
            item.payload.season,
            item.payload.episode,
            replace_generic_title,
        )
        .await;
    }

    if is_file_url(&item.payload.url)
        || is_direct_stream_url(&item.payload.url)
        || is_non_public_or_test_url(&item.payload.url)
    {
        return None;
    }

    if is_vimeo_page_url(&item.payload.url) {
        let Ok(_permit) = state.queue_enrich_http_sem.acquire().await else {
            return None;
        };
        if state.shutting_down.load(Ordering::Relaxed) {
            return None;
        }
        return fetch_vimeo_oembed_from(&state.http_client, VIMEO_OEMBED_BASE, &item.payload.url)
            .await;
    }

    fetch_ytdlp_queue_metadata(state, &item.payload.url).await
}

async fn commit_queue_item_enrichment(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    item_id: &str,
    expected_canonical_url: &str,
    resolved: ResolvedQueueMetadata,
) -> bool {
    if state.shutting_down.load(Ordering::Relaxed) {
        return false;
    }
    let updated_items = {
        let _write_guard = state.profile_store_write_lock.lock().await;
        let mut store = state.profile_store.lock().await;
        let Some(existing) = store.get_queue_item(item_id) else {
            return false;
        };
        if canonicalize_resume_url(&existing.payload.url) != expected_canonical_url {
            return false;
        }
        let changed = store.update_queue_item_metadata(
            item_id,
            resolved.title,
            resolved.thumbnail_url,
            resolved.duration_sec,
            resolved.replace_generic_title,
        );
        if changed {
            Some(store.queue().to_vec())
        } else {
            None
        }
    };
    let Some(items) = updated_items else {
        return false;
    };
    let (active_item_id, auto_advance) = state
        .overlay
        .read()
        .map(|ov| (ov.active_queue_item_id.clone(), ov.queue_auto_advance))
        .unwrap_or((None, true));
    if let Err(err) = state.persist_profile_store_async().await {
        warn!(
            error = %err,
            queue_item_id = %item_id,
            "failed to persist enriched queue item metadata"
        );
    }
    emit_queue_changed(
        app,
        state,
        &QueueStateDto {
            items,
            active_item_id,
            auto_advance,
        },
    );
    true
}

/// Spawns non-blocking Phase B background enrichment for a newly queued item when
/// its title or thumbnail can be improved, guarded by shutdown, concurrency limits,
/// and per-item in-flight deduplication.
pub fn spawn_queue_item_enrichment(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    item: QueueItem,
) {
    if state.shutting_down.load(Ordering::Relaxed) || !needs_background_enrichment(&item) {
        return;
    }
    let inserted = state
        .queue_enrich_in_flight
        .lock()
        .map(|mut set| set.insert(item.id.clone()))
        .unwrap_or(false);
    if !inserted {
        return;
    }
    let guard = InFlightEnrichGuard {
        set: Arc::clone(&state.queue_enrich_in_flight),
        id: item.id.clone(),
    };
    let expected_canonical_url = canonicalize_resume_url(&item.payload.url);
    let app_clone = app.cloned();
    let state_clone = Arc::clone(state);
    tokio::spawn(async move {
        let _guard = guard;
        if state_clone.shutting_down.load(Ordering::Relaxed) {
            return;
        }
        if let Some(resolved) = resolve_queue_item_metadata(&state_clone, &item).await {
            commit_queue_item_enrichment(
                app_clone.as_ref(),
                &state_clone,
                &item.id,
                &expected_canonical_url,
                resolved,
            )
            .await;
        }
    });
}

/// Frontend-synchronized playback queue snapshot emitted on `floatplay://queue-changed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct QueueStateDto {
    pub items: Vec<QueueItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_item_id: Option<String>,
    pub auto_advance: bool,
}

/// Emits `floatplay://queue-changed` to all Tauri windows when running inside Tauri
/// and broadcasts `RpcEvent::QueueChanged` to connected WebSocket RPC clients.
pub fn emit_queue_changed(app: Option<&AppHandle>, state: &AppState, dto: &QueueStateDto) {
    if let Some(app_handle) = app {
        let _ = app_handle.emit(QUEUE_CHANGED_EVENT, dto);
    }
    let queue_length = dto.items.iter().filter(|item| !item.played).count();
    state.broadcast_rpc(local_rpc::RpcEvent::QueueChanged { queue_length });
}

/// Returns the current [`QueueStateDto`] without touching disk.
pub async fn get_queue_state(state: &Arc<AppState>) -> QueueStateDto {
    let (active_item_id, auto_advance) = state
        .overlay
        .read()
        .map(|ov| (ov.active_queue_item_id.clone(), ov.queue_auto_advance))
        .unwrap_or((None, true));
    let items = {
        let store = state.profile_store.lock().await;
        store.queue().to_vec()
    };
    QueueStateDto {
        items,
        active_item_id,
        auto_advance,
    }
}

/// Validates and adds an item to the persistent queue, honoring `allow_file_url`
/// (`true` only for trusted desktop UI IPC, strictly `false` for RPC and `floatplay://queue`).
#[allow(clippy::too_many_arguments)]
pub async fn enqueue_item(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    mut payload: OpenMediaPayload,
    resolve_with_ytdlp: Option<bool>,
    play_next: bool,
    duration_sec: Option<f64>,
    mut thumbnail_url: Option<String>,
    allow_file_url: bool,
) -> Result<QueueStateDto, String> {
    validate_open_media_payload(&payload, allow_file_url).map_err(|e| e.to_string())?;
    if payload.url.trim().is_empty() || is_ephemeral_stream_url(&payload.url) {
        return Err("cannot queue an empty or temporary expiring stream URL".to_string());
    }

    apply_instant_queue_enrichment(&mut payload, &mut thumbnail_url);

    let should_resolve = resolve_with_ytdlp.unwrap_or_else(|| {
        payload.playback_backend != PlaybackBackend::Webview
            && extract_youtube_video_id(&payload.url).is_some()
    });
    let (after_id, auto_advance) = state
        .overlay
        .read()
        .map(|ov| (ov.active_queue_item_id.clone(), ov.queue_auto_advance))
        .unwrap_or((None, true));

    let item = QueueItem {
        id: generate_id("q"),
        payload,
        added_at: String::new(),
        played: false,
        last_played_at: None,
        resolve_with_ytdlp: should_resolve,
        duration_sec,
        thumbnail_url,
    };

    let (stored_item, items) = {
        let mut store = state.profile_store.lock().await;
        let Some(stored) = store.enqueue_with_position(item, play_next, after_id.as_deref()) else {
            return Err("queue item URL could not be normalized".to_string());
        };
        (stored.clone(), store.queue().to_vec())
    };
    state
        .persist_profile_store_async()
        .await
        .map_err(|e| e.to_string())?;

    let dto = QueueStateDto {
        items,
        active_item_id: after_id,
        auto_advance,
    };
    emit_queue_changed(app, state, &dto);
    #[cfg(not(test))]
    spawn_queue_item_enrichment(app, state, stored_item);
    #[cfg(test)]
    let _ = stored_item;
    Ok(dto)
}

/// Removes a single queue item by `id` and persists the updated queue.
pub async fn remove_item(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    id: &str,
) -> Result<QueueStateDto, String> {
    let trimmed = id.trim();
    let (removed, items) = {
        let mut store = state.profile_store.lock().await;
        let removed = store.remove_queue_item(trimmed);
        (removed, store.queue().to_vec())
    };

    let (active_item_id, auto_advance) = if let Ok(mut ov) = state.overlay.write() {
        if ov.active_queue_item_id.as_deref() == Some(trimmed) {
            ov.active_queue_item_id = None;
        }
        (ov.active_queue_item_id.clone(), ov.queue_auto_advance)
    } else {
        (None, true)
    };

    if removed {
        state
            .persist_profile_store_async()
            .await
            .map_err(|e| e.to_string())?;
    }

    let dto = QueueStateDto {
        items,
        active_item_id,
        auto_advance,
    };
    emit_queue_changed(app, state, &dto);
    Ok(dto)
}

/// Moves queue item `id` to `to_index` (clamped to queue bounds) and persists the new order.
pub async fn reorder_item(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    id: &str,
    to_index: usize,
) -> Result<QueueStateDto, String> {
    let (changed, items) = {
        let mut store = state.profile_store.lock().await;
        let changed = store.reorder_queue_item(id.trim(), to_index);
        (changed, store.queue().to_vec())
    };
    if changed {
        state
            .persist_profile_store_async()
            .await
            .map_err(|e| e.to_string())?;
    }
    let (active_item_id, auto_advance) = state
        .overlay
        .read()
        .map(|ov| (ov.active_queue_item_id.clone(), ov.queue_auto_advance))
        .unwrap_or((None, true));
    let dto = QueueStateDto {
        items,
        active_item_id,
        auto_advance,
    };
    if changed {
        emit_queue_changed(app, state, &dto);
    }
    Ok(dto)
}

/// Clears either played items (`played_only == true`, preserving the currently playing item)
/// or the entire queue (`played_only == false`).
pub async fn clear(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    played_only: bool,
) -> Result<QueueStateDto, String> {
    let prev_active = state
        .overlay
        .read()
        .ok()
        .and_then(|ov| ov.active_queue_item_id.clone());

    let (changed, items) = {
        let mut store = state.profile_store.lock().await;
        let changed = if played_only {
            store.clear_played_queue_items(prev_active.as_deref()) > 0
        } else {
            let had_items = !store.queue().is_empty();
            store.clear_queue();
            had_items
        };
        (changed, store.queue().to_vec())
    };

    let (active_item_id, auto_advance) = if let Ok(mut ov) = state.overlay.write() {
        if !played_only {
            ov.active_queue_item_id = None;
        }
        (ov.active_queue_item_id.clone(), ov.queue_auto_advance)
    } else {
        (None, true)
    };

    if changed {
        state
            .persist_profile_store_async()
            .await
            .map_err(|e| e.to_string())?;
    }

    let dto = QueueStateDto {
        items,
        active_item_id,
        auto_advance,
    };
    emit_queue_changed(app, state, &dto);
    Ok(dto)
}

/// Enables or disables automatic advancing to the next queued item on clean EOF.
pub async fn set_auto_advance(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    enabled: bool,
) -> Result<QueueStateDto, String> {
    let active_item_id = if let Ok(mut ov) = state.overlay.write() {
        ov.queue_auto_advance = enabled;
        ov.active_queue_item_id.clone()
    } else {
        None
    };

    let items = {
        let mut store = state.profile_store.lock().await;
        store.preferences_mut().queue_auto_advance = enabled;
        store.queue().to_vec()
    };
    state
        .persist_profile_store_async()
        .await
        .map_err(|e| e.to_string())?;

    let dto = QueueStateDto {
        items,
        active_item_id,
        auto_advance: enabled,
    };
    emit_queue_changed(app, state, &dto);
    crate::player::emit_prefs_changed(app, state);
    Ok(dto)
}

/// Clears `active_queue_item_id` and recent start dedupe tracking when playback is closed manually.
pub fn clear_active_item_on_close(state: &AppState) {
    if let Ok(mut ov) = state.overlay.write() {
        ov.active_queue_item_id = None;
        ov.queue_last_started = None;
    }
}

/// Clears recent start dedupe state (e.g. on EOF) so immediate manual replay is permitted.
pub fn clear_last_started(state: &AppState) {
    if let Ok(mut ov) = state.overlay.write() {
        ov.queue_last_started = None;
    }
}

const QUEUE_PLAY_DEDUPE_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);

struct QueuePlayInFlightGuard<'a> {
    state: &'a AppState,
    id: String,
}

impl Drop for QueuePlayInFlightGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut ov) = self.state.overlay.write() {
            if ov.queue_play_in_flight_id.as_deref() == Some(self.id.as_str()) {
                ov.queue_play_in_flight_id = None;
            }
        }
    }
}

/// Marks queue item `id` played and loads it into the player, rolling back `played`,
/// `last_played_at`, and `active_queue_item_id` if loading fails.
///
/// Rapid duplicate triggers for the same in-flight or just-started active item (for example
/// when the frontend Skip-to-Next countdown and backend `advance_on_eof` race) return cleanly
/// without double-reloading, while manual replay of finished/older items remains permitted.
pub async fn play_item(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
    id: &str,
) -> Result<PlaybackState, String> {
    let trimmed = id.trim();
    let should_skip_duplicate = state
        .overlay
        .write()
        .map(|mut ov| {
            let is_duplicate = ov.queue_play_in_flight_id.as_deref() == Some(trimmed)
                || (ov.active_queue_item_id.as_deref() == Some(trimmed)
                    && ov
                        .queue_last_started
                        .as_ref()
                        .is_some_and(|(started_id, at)| {
                            started_id == trimmed && at.elapsed() < QUEUE_PLAY_DEDUPE_WINDOW
                        }));
            if is_duplicate {
                true
            } else {
                ov.queue_play_in_flight_id = Some(trimmed.to_string());
                false
            }
        })
        .unwrap_or(false);
    if should_skip_duplicate {
        return Ok(state.compose_playback_state().await);
    }
    let _in_flight_guard = QueuePlayInFlightGuard {
        state,
        id: trimmed.to_string(),
    };

    let (item, prev_played, prev_last_played_at, items_after_mark) = {
        let mut store = state.profile_store.lock().await;
        let Some(existing) = store.get_queue_item(trimmed).cloned() else {
            return Err(format!("queue item `{trimmed}` not found"));
        };
        let prev_played = existing.played;
        let prev_last_played_at = existing.last_played_at.clone();
        store.set_queue_item_played(trimmed, true);
        (
            existing,
            prev_played,
            prev_last_played_at,
            store.queue().to_vec(),
        )
    };
    let (prev_active, prev_last_started, auto_advance) = if let Ok(mut ov) = state.overlay.write() {
        let prev = ov.active_queue_item_id.replace(item.id.clone());
        let prev_started = ov
            .queue_last_started
            .replace((item.id.clone(), std::time::Instant::now()));
        (prev, prev_started, ov.queue_auto_advance)
    } else {
        (None, None, true)
    };

    emit_queue_changed(
        app,
        state,
        &QueueStateDto {
            items: items_after_mark,
            active_item_id: Some(item.id.clone()),
            auto_advance,
        },
    );

    let origin_hint = item.payload.url.clone();
    let resolve_ytdlp = item.resolve_with_ytdlp
        || (item.payload.playback_backend != PlaybackBackend::Webview
            && extract_youtube_video_id(&item.payload.url).is_some());
    let allow_file = item
        .payload
        .url
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("file:");

    match crate::player::open_media_unified_with_options(
        app,
        state,
        item.payload,
        resolve_ytdlp,
        allow_file,
        None,
        Vec::new(),
        Some(origin_hint),
        false,
        true,
    )
    .await
    {
        Ok(pb_state) => {
            if let Err(err) = state.persist_profile_store_async().await {
                warn!(error = %err, "failed to persist played flag for queue item");
            }
            Ok(pb_state)
        }
        Err(err) => {
            let reverted_items = {
                let mut store = state.profile_store.lock().await;
                store.restore_queue_item_played_state(trimmed, prev_played, prev_last_played_at);
                store.queue().to_vec()
            };
            if let Ok(mut ov) = state.overlay.write() {
                if ov.active_queue_item_id.as_deref() == Some(trimmed) {
                    ov.active_queue_item_id = prev_active.clone();
                }
                if ov
                    .queue_last_started
                    .as_ref()
                    .is_some_and(|(started_id, _)| started_id == trimmed)
                {
                    ov.queue_last_started = prev_last_started;
                }
            }
            emit_queue_changed(
                app,
                state,
                &QueueStateDto {
                    items: reverted_items,
                    active_item_id: prev_active,
                    auto_advance,
                },
            );
            Err(err)
        }
    }
}

/// Plays the next unplayed item in the queue, returning `Ok(None)` when the queue is exhausted.
pub async fn play_next(
    app: Option<&AppHandle>,
    state: &Arc<AppState>,
) -> Result<Option<PlaybackState>, String> {
    let next_id = {
        let store = state.profile_store.lock().await;
        store.next_unplayed().map(|q| q.id.clone())
    };
    let Some(id) = next_id else {
        return Ok(None);
    };
    play_item(app, state, &id).await.map(Some)
}

/// Invoked on clean `EngineEvent::Eof { reason_error: None }`.
/// Returns `true` when an unplayed queue item is available and auto-advance has been scheduled
/// so Stremio Next Episode does not race against the user's explicit queue.
pub async fn advance_on_eof(app: Option<&AppHandle>, state: &Arc<AppState>, is_live: bool) -> bool {
    if is_live {
        return false;
    }
    let auto_advance = state
        .overlay
        .read()
        .map(|ov| ov.queue_auto_advance)
        .unwrap_or(true);
    if !auto_advance {
        return false;
    }
    let next_id = {
        let store = state.profile_store.lock().await;
        store.next_unplayed().map(|q| q.id.clone())
    };
    let Some(next_id) = next_id else {
        return false;
    };

    let seq_at_eof = state.media_open_seq.load(Ordering::SeqCst);
    let state_clone = Arc::clone(state);
    let app_clone = app.cloned();
    tokio::spawn(async move {
        if state_clone.shutting_down.load(Ordering::SeqCst)
            || state_clone.media_open_seq.load(Ordering::SeqCst) != seq_at_eof
        {
            return;
        }
        if let Err(err) = play_item(app_clone.as_ref(), &state_clone, &next_id).await {
            warn!(error = %err, queue_item_id = %next_id, "queue auto-advance failed");
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use local_rpc::{AuthConfig, OriginAuthStore, YtDlpManager};
    use media_intel::ProfileStore;
    use mpv_bridge::MockMpvEngine;
    use overlay_win32::{MockGameHookBackend, NoopOverlayHost};

    async fn make_test_state() -> Arc<AppState> {
        let dir = std::env::temp_dir().join(format!(
            "floatplay_queue_test_{}_{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let engine = Arc::new(MockMpvEngine::new());
        let store = ProfileStore::new(dir.join("floatplay_store.json"));
        Arc::new(
            AppState::new(
                engine,
                dir.clone(),
                dir.join("shaders"),
                Box::new(NoopOverlayHost::default()),
                Box::new(MockGameHookBackend::default()),
                store,
                OriginAuthStore::in_memory(AuthConfig::default()),
                Arc::new(YtDlpManager::new(&dir)),
                None,
            )
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn enqueue_validates_security_reorders_and_clears_played() {
        let state = make_test_state().await;

        // Remote/RPC callers must not queue file:// URLs.
        let file_err = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "file:///etc/passwd".to_string(),
                ..Default::default()
            },
            None,
            false,
            None,
            None,
            false,
        )
        .await;
        assert!(file_err.is_err());

        // Ephemeral stream proxy URLs are rejected even for local IPC.
        let proxy_err = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "http://127.0.0.1:21470/v1/proxy/stream/abc".to_string(),
                ..Default::default()
            },
            None,
            false,
            None,
            None,
            true,
        )
        .await;
        assert!(proxy_err.is_err());

        let q1 = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://example.com/1.mp4".to_string(),
                title: Some("First".to_string()),
                ..Default::default()
            },
            None,
            false,
            Some(120.0),
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(q1.items.len(), 1);
        let id1 = q1.items[0].id.clone();

        let q2 = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
                title: Some("YT".to_string()),
                ..Default::default()
            },
            None,
            true,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(q2.items.len(), 2);
        assert_eq!(q2.items[0].payload.title.as_deref(), Some("YT"));
        assert!(q2.items[0].resolve_with_ytdlp);

        let moved = reorder_item(None, &state, &id1, 0).await.unwrap();
        assert_eq!(moved.items[0].id, id1);

        let auto_off = set_auto_advance(None, &state, false).await.unwrap();
        assert!(!auto_off.auto_advance);
        assert!(!advance_on_eof(None, &state, false).await);

        let cleared = clear(None, &state, false).await.unwrap();
        assert!(cleared.items.is_empty());
    }

    #[tokio::test]
    async fn play_item_and_advance_on_eof_mark_played_and_set_active() {
        let state = make_test_state().await;
        let q = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://example.com/next.mkv".to_string(),
                title: Some("Next Up".to_string()),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let id = q.items[0].id.clone();

        let scheduled = advance_on_eof(None, &state, false).await;
        assert!(scheduled);
        for _ in 0..120 {
            let cur = get_queue_state(&state).await;
            let in_flight = state
                .overlay
                .read()
                .unwrap()
                .queue_play_in_flight_id
                .is_some();
            if cur.active_item_id.as_deref() == Some(id.as_str())
                && cur.items[0].played
                && !in_flight
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }

        let after = get_queue_state(&state).await;
        assert_eq!(after.active_item_id.as_deref(), Some(id.as_str()));
        assert!(after.items[0].played);
    }

    #[tokio::test]
    async fn queue_mutations_broadcast_rpc_queue_changed_events() {
        let state = make_test_state().await;
        let mut rx = state.rpc_events_tx.subscribe();

        let q = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://example.com/rpc-q1.mkv".to_string(),
                title: Some("RPC Q1".to_string()),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let id1 = q.items[0].id.clone();
        match rx.try_recv().unwrap() {
            local_rpc::RpcEvent::QueueChanged { queue_length } => assert_eq!(queue_length, 1),
            other => panic!("expected QueueChanged(1), got {other:?}"),
        }

        enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://example.com/rpc-q2.mkv".to_string(),
                title: Some("RPC Q2".to_string()),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        match rx.try_recv().unwrap() {
            local_rpc::RpcEvent::QueueChanged { queue_length } => assert_eq!(queue_length, 2),
            other => panic!("expected QueueChanged(2), got {other:?}"),
        }

        remove_item(None, &state, &id1).await.unwrap();
        match rx.try_recv().unwrap() {
            local_rpc::RpcEvent::QueueChanged { queue_length } => assert_eq!(queue_length, 1),
            other => panic!("expected QueueChanged(1) after remove, got {other:?}"),
        }

        clear(None, &state, false).await.unwrap();
        match rx.try_recv().unwrap() {
            local_rpc::RpcEvent::QueueChanged { queue_length } => assert_eq!(queue_length, 0),
            other => panic!("expected QueueChanged(0) after clear, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn eof_advances_to_next_unplayed_while_keeping_finished_in_history() {
        let state = make_test_state().await;
        let q1 = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://example.com/ep1.mkv".to_string(),
                title: Some("Episode 1".to_string()),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let id1 = q1.items[0].id.clone();

        let q2 = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://example.com/ep2.mkv".to_string(),
                title: Some("Episode 2".to_string()),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let id2 = q2.items[1].id.clone();

        play_item(None, &state, &id1).await.unwrap();
        let after_ep1 = get_queue_state(&state).await;
        assert_eq!(after_ep1.active_item_id.as_deref(), Some(id1.as_str()));
        assert!(after_ep1.items[0].played);
        assert!(after_ep1.items[0].last_played_at.is_some());

        // Trigger clean EOF via the handler path used by `spawn_engine_event_loop`.
        clear_last_started(&state);
        assert!(advance_on_eof(None, &state, false).await);
        for _ in 0..120 {
            let cur = get_queue_state(&state).await;
            let in_flight = state
                .overlay
                .read()
                .unwrap()
                .queue_play_in_flight_id
                .is_some();
            if cur.active_item_id.as_deref() == Some(id2.as_str())
                && cur.items[1].played
                && cur.items[1].last_played_at.is_some()
                && !in_flight
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }

        let after_eof = get_queue_state(&state).await;
        assert_eq!(after_eof.items.len(), 2, "finished item stays in history");
        assert_eq!(after_eof.active_item_id.as_deref(), Some(id2.as_str()));
        assert!(after_eof.items[0].played);
        assert!(after_eof.items[0].last_played_at.is_some());
        assert!(after_eof.items[1].played);
        assert!(after_eof.items[1].last_played_at.is_some());

        // Calling play_item immediately again for the just-started id2 is deduped cleanly,
        // while after EOF clearing last_started, manual replay of id1 succeeds.
        let deduped = play_item(None, &state, &id2).await.unwrap();
        assert_eq!(
            deduped.media.as_ref().map(|m| m.url.as_str()),
            Some("https://example.com/ep2.mkv")
        );
        clear_last_started(&state);
        let replayed = play_item(None, &state, &id1).await.unwrap();
        assert_eq!(
            replayed.media.as_ref().map(|m| m.url.as_str()),
            Some("https://example.com/ep1.mkv")
        );
    }

    #[tokio::test]
    async fn play_item_rollback_restores_previous_played_state_and_timestamp() {
        let state = make_test_state().await;
        let q = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://example.com/ok.mkv".to_string(),
                title: Some("Initially Playable".to_string()),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let id = q.items[0].id.clone();

        // Mark played with a known historical timestamp.
        let prev_ts = {
            let mut store = state.profile_store.lock().await;
            store.set_queue_item_played(&id, true);
            let ts = store.get_queue_item(&id).unwrap().last_played_at.clone();
            assert!(ts.is_some());
            ts
        };

        // Trigger a guaranteed load failure via an unreachable local endpoint.
        let bad = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "http://127.0.0.1:1/bad-ytdlp".to_string(),
                title: Some("Needs YtDlp".to_string()),
                ..Default::default()
            },
            Some(true),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let bad_id = bad.items.iter().find(|i| i.id != id).unwrap().id.clone();
        let bad_prev_ts = {
            let mut store = state.profile_store.lock().await;
            store.set_queue_item_played(&bad_id, true);
            store
                .get_queue_item(&bad_id)
                .unwrap()
                .last_played_at
                .clone()
        };
        let err = play_item(None, &state, &bad_id).await;
        assert!(err.is_err(), "yt-dlp resolution on fake URL should fail");
        let after = get_queue_state(&state).await;
        let rolled = after.items.iter().find(|i| i.id == bad_id).unwrap();
        assert!(rolled.played);
        assert_eq!(rolled.last_played_at, bad_prev_ts);
        assert!(prev_ts.is_some());
    }

    #[tokio::test]
    async fn phase_a_instant_enrichment_handles_youtube_stremio_local_and_noisy_titles() {
        let state = make_test_state().await;

        // 1. YouTube: noisy tab title cleaned + instant mqdefault.jpg thumbnail.
        let yt = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
                title: Some("(3) Rick Astley - Never Gonna Give You Up - YouTube".to_string()),
                ..Default::default()
            },
            None,
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            yt.items[0].payload.title.as_deref(),
            Some("Rick Astley - Never Gonna Give You Up")
        );
        assert_eq!(
            yt.items[0].thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg")
        );

        // 2. YouTube with pure site placeholder cleans to None (ready for Phase B oEmbed).
        let yt_generic = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://youtu.be/jNQXAC9IVRw".to_string(),
                title: Some("(2) YouTube".to_string()),
                ..Default::default()
            },
            None,
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(yt_generic.items[1].payload.title, None);
        assert_eq!(
            yt_generic.items[1].thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/vi/jNQXAC9IVRw/mqdefault.jpg")
        );

        // 3. Stremio series episode -> episodes.metahub.space w780.jpg.
        let ep = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "http://127.0.0.1:11470/abcdef123456/0".to_string(),
                title: Some("0".to_string()),
                imdb_id: Some("TT0944947".to_string()),
                media_type: Some("series".to_string()),
                season: Some(1),
                episode: Some(2),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(ep.items[2].payload.title, None);
        assert_eq!(
            ep.items[2].thumbnail_url.as_deref(),
            Some("https://episodes.metahub.space/tt0944947/1/2/w780.jpg")
        );

        // 4. Stremio movie (IMDb extracted from URL) -> images.metahub.space background URL.
        let movie = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "https://stream.example.com/movies/tt1375666/video.mkv".to_string(),
                title: Some("Inception".to_string()),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(movie.items[3].payload.title.as_deref(), Some("Inception"));
        assert_eq!(
            movie.items[3].thumbnail_url.as_deref(),
            Some("https://images.metahub.space/background/medium/tt1375666/img")
        );

        // 5. Local file:/// URL -> percent-decoded filename stem.
        let local = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "file:///C:/Videos/My%20Cool%20Movie%20%5B1080p%5D.mkv".to_string(),
                title: None,
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            local.items[4].payload.title.as_deref(),
            Some("My Cool Movie [1080p]")
        );
    }

    #[test]
    fn youtube_and_vimeo_oembed_parsing_normalizes_thumbnails() {
        let yt = parse_youtube_oembed_response(
            r#"{
                "title": "Cool Video - YouTube",
                "thumbnail_url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg?sqp=abc"
            }"#,
        )
        .unwrap();
        assert_eq!(yt.title.as_deref(), Some("Cool Video"));
        assert_eq!(
            yt.thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg?sqp=abc")
        );
        assert_eq!(
            normalize_youtube_thumbnail_url("https://img.youtube.com/vi/abc/hqdefault.jpg"),
            "https://img.youtube.com/vi/abc/mqdefault.jpg"
        );
        assert_eq!(
            normalize_youtube_thumbnail_url("https://cdn.example.com/hqdefault.jpg"),
            "https://cdn.example.com/hqdefault.jpg"
        );

        let vimeo = parse_vimeo_oembed_response(
            r#"{
                "title": "Short Film - Vimeo",
                "thumbnail_url": "https://i.vimeocdn.com/video/12345_640.jpg",
                "duration": 342
            }"#,
        )
        .unwrap();
        assert_eq!(vimeo.title.as_deref(), Some("Short Film"));
        assert_eq!(
            vimeo.thumbnail_url.as_deref(),
            Some("https://i.vimeocdn.com/video/12345_640.jpg")
        );
        assert_eq!(vimeo.duration_sec, Some(342.0));
    }

    #[test]
    fn stremio_formatting_thumbnail_chain_and_cinemeta_cache_expiry() {
        use crate::state::{
            CinemetaMetaCache, CINEMETA_META_CACHE_MAX_ENTRIES, CINEMETA_META_CACHE_TTL,
        };
        use media_intel::CinemetaSeriesMeta;

        assert_eq!(
            format_stremio_series_title("Breaking Bad", Some(1), Some(1), Some("Pilot")),
            Some("Breaking Bad \u{00b7} S01E01 \u{2014} Pilot".to_string())
        );
        assert_eq!(
            format_stremio_series_title("Breaking Bad", Some(2), Some(5), None),
            Some("Breaking Bad \u{00b7} S02E05".to_string())
        );

        // Series thumbnail chain: ep.thumbnail -> episodes.metahub -> meta.background -> meta.poster.
        assert_eq!(
            resolve_stremio_series_thumbnail(
                "tt0903747",
                Some(1),
                Some(1),
                Some("https://ep.img/1.jpg"),
                Some("https://bg.img/bg.jpg"),
                Some("https://poster.img/p.jpg"),
            )
            .as_deref(),
            Some("https://ep.img/1.jpg")
        );
        assert_eq!(
            resolve_stremio_series_thumbnail(
                "tt0903747",
                Some(1),
                Some(1),
                None,
                Some("https://bg.img/bg.jpg"),
                Some("https://poster.img/p.jpg"),
            )
            .as_deref(),
            Some("https://episodes.metahub.space/tt0903747/1/1/w780.jpg")
        );
        assert_eq!(
            resolve_stremio_series_thumbnail(
                "kitsu:123",
                Some(1),
                Some(1),
                None,
                Some("https://bg.img/bg.jpg"),
                Some("https://poster.img/p.jpg"),
            )
            .as_deref(),
            Some("https://bg.img/bg.jpg")
        );
        assert_eq!(
            resolve_stremio_series_thumbnail(
                "kitsu:123",
                None,
                None,
                None,
                None,
                Some("https://poster.img/p.jpg")
            )
            .as_deref(),
            Some("https://poster.img/p.jpg")
        );

        // Movie thumbnail chain: meta.background -> images.metahub -> meta.poster.
        assert_eq!(
            resolve_stremio_movie_thumbnail(
                "tt1375666",
                Some("https://bg.img/inception.jpg"),
                Some("https://poster.img/inception.jpg"),
            )
            .as_deref(),
            Some("https://bg.img/inception.jpg")
        );
        assert_eq!(
            resolve_stremio_movie_thumbnail(
                "tt1375666",
                None,
                Some("https://poster.img/inception.jpg")
            )
            .as_deref(),
            Some("https://images.metahub.space/background/medium/tt1375666/img")
        );

        // CinemetaMetaCache hit, case normalization, TTL expiry, and bounded eviction.
        let mut cache = CinemetaMetaCache::default();
        let make_series = |id: &str| CinemetaSeriesMeta {
            id: id.to_string(),
            imdb_id: Some(id.to_string()),
            name: format!("Show {id}"),
            poster: None,
            background: None,
            videos: Vec::new(),
        };
        cache.insert_series("TT0903747", make_series("tt0903747"));
        assert!(!cache.is_empty());
        assert!(cache.get_series("tt0903747").is_some());
        cache.backdate_entry(
            "series",
            "tt0903747",
            CINEMETA_META_CACHE_TTL + Duration::from_secs(1),
        );
        assert!(cache.get_series("tt0903747").is_none());

        for idx in 0..(CINEMETA_META_CACHE_MAX_ENTRIES + 5) {
            let id = format!("tt{idx:07}");
            cache.insert_series(&id, make_series(&id));
        }
        assert_eq!(cache.len(), CINEMETA_META_CACHE_MAX_ENTRIES);
    }

    #[tokio::test]
    async fn spawn_enrichment_fetches_cinemeta_once_and_commits_safely() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let body = r#"{
                    "meta": {
                        "id": "tt0903747",
                        "name": "Breaking Bad",
                        "background": "https://img.example/bb-bg.jpg",
                        "videos": [
                            {
                                "id": "tt0903747:1:1",
                                "season": 1,
                                "episode": 1,
                                "name": "Pilot",
                                "thumbnail": "https://img.example/bb-s1e1.jpg"
                            },
                            {
                                "id": "tt0903747:1:2",
                                "season": 1,
                                "episode": 2,
                                "name": "Cat's in the Bag...",
                                "thumbnail": "https://img.example/bb-s1e2.jpg"
                            }
                        ]
                    }
                }"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });

        let dir = std::env::temp_dir().join(format!(
            "floatplay_queue_enrich_test_{}_{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let mut raw_state = AppState::new(
            Arc::new(MockMpvEngine::new()),
            dir.clone(),
            dir.join("shaders"),
            Box::new(NoopOverlayHost::default()),
            Box::new(MockGameHookBackend::default()),
            ProfileStore::new(dir.join("floatplay_store.json")),
            OriginAuthStore::in_memory(AuthConfig::default()),
            Arc::new(YtDlpManager::new(&dir)),
            None,
        )
        .unwrap();
        raw_state.cinemeta = media_intel::CinemetaClient::with_base_url_and_client(
            format!("http://{addr}"),
            raw_state.http_client.clone(),
        );
        let state = Arc::new(raw_state);

        let q1 = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "http://127.0.0.1:11470/hash1/0".to_string(),
                imdb_id: Some("tt0903747".to_string()),
                media_type: Some("series".to_string()),
                season: Some(1),
                episode: Some(1),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let q2 = enqueue_item(
            None,
            &state,
            OpenMediaPayload {
                url: "http://127.0.0.1:11470/hash1/1".to_string(),
                imdb_id: Some("tt0903747".to_string()),
                media_type: Some("series".to_string()),
                season: Some(1),
                episode: Some(2),
                ..Default::default()
            },
            Some(false),
            false,
            None,
            None,
            false,
        )
        .await
        .unwrap();

        spawn_queue_item_enrichment(None, &state, q1.items[0].clone());
        // Wait for first request to populate CinemetaMetaCache and drop InFlightEnrichGuard
        // before triggering episode 2.
        for _ in 0..120 {
            let cur = get_queue_state(&state).await;
            if cur.items[0].payload.title.is_some()
                && state.queue_enrich_in_flight.lock().unwrap().is_empty()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        spawn_queue_item_enrichment(None, &state, q2.items[1].clone());
        for _ in 0..120 {
            let cur = get_queue_state(&state).await;
            if cur.items[1].payload.title.is_some()
                && state.queue_enrich_in_flight.lock().unwrap().is_empty()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let final_state = get_queue_state(&state).await;
        assert_eq!(
            final_state.items[0].payload.title.as_deref(),
            Some("Breaking Bad \u{00b7} S01E01 \u{2014} Pilot")
        );
        assert_eq!(
            final_state.items[0].thumbnail_url.as_deref(),
            Some("https://img.example/bb-s1e1.jpg")
        );
        assert_eq!(
            final_state.items[1].payload.title.as_deref(),
            Some("Breaking Bad \u{00b7} S01E02 \u{2014} Cat's in the Bag...")
        );
        assert_eq!(
            final_state.items[1].thumbnail_url.as_deref(),
            Some("https://img.example/bb-s1e2.jpg")
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "second episode must hit CinemetaMetaCache"
        );
        assert!(state.queue_enrich_in_flight.lock().unwrap().is_empty());

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
