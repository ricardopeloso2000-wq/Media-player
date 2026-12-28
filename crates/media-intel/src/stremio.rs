//! Stremio `.m3u` / `.m3u8` playlist parser, release filename parser,
//! and Stremio Cinemeta (`v3-cinemeta.strem.io`) IMDb metadata resolver.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

use mpv_bridge::OpenMediaPayload;
use regex::Regex;
use reqwest::StatusCode;
use serde::{Deserialize, Deserializer, Serialize};

use crate::{MediaIntelError, Result};

/// Default local streaming HTTP port used by Stremio Desktop.
pub const STREMIO_STREAM_PORT: u16 = 11470;

/// Default Stremio Cinemeta addon base URL.
pub const CINEMETA_BASE_URL: &str = "https://v3-cinemeta.strem.io";

/// Parsed metadata extracted from a media release filename or stream title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseInfo {
    pub raw: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_end: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_codec: Option<String>,
    #[serde(default)]
    pub hdr: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imdb_id: Option<String>,
    pub is_anime: bool,
}

/// Parsed playlist item from a Stremio `.m3u` or `.m3u8` handoff file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioPlaylistItem {
    pub payload: OpenMediaPayload,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_sec: Option<f64>,
    #[serde(default)]
    pub attributes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_info: Option<ReleaseInfo>,
    pub is_stremio_local_stream: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_index: Option<u32>,
}

/// Returns `true` when `content` looks like an HLS media/master manifest (`#EXT-X-TARGETDURATION` / `#EXT-X-STREAM-INF`)
/// rather than a Stremio external-player `.m3u`/`.m3u8` stream playlist.
pub fn is_hls_media_playlist(content: &str) -> bool {
    content.lines().any(|line| {
        let trimmed = line.trim().trim_start_matches('\u{feff}');
        trimmed.starts_with("#EXT-X-TARGETDURATION:")
            || trimmed.starts_with("#EXT-X-STREAM-INF:")
            || trimmed.starts_with("#EXT-X-MEDIA-SEQUENCE:")
    })
}

/// Parses a Stremio `.m3u` / `.m3u8` playlist into [`StremioPlaylistItem`] entries.
pub fn parse_stremio_m3u(content: &str) -> Result<Vec<StremioPlaylistItem>> {
    let normalized = content.trim_start_matches('\u{feff}');
    if is_hls_media_playlist(normalized) {
        return Err(MediaIntelError::Parse(
            "input appears to be an HLS segment/master manifest rather than an M3U playlist"
                .to_string(),
        ));
    }

    let mut items = Vec::new();
    let mut pending_title: Option<String> = None;
    let mut pending_duration: Option<f64> = None;
    let mut pending_attrs: BTreeMap<String, String> = BTreeMap::new();
    let mut pending_headers: BTreeMap<String, String> = BTreeMap::new();

    for raw_line in normalized.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        if line.starts_with('#') {
            if line.eq_ignore_ascii_case("#EXTM3U") || line.starts_with("#EXTM3U ") {
                continue;
            }
            if let Some(rest) = strip_prefix_ascii_ci(line, "#EXTINF:") {
                let (dur, attrs, title) = parse_extinf_line(rest);
                pending_duration = dur;
                for (k, v) in attrs {
                    pending_attrs.insert(k, v);
                }
                if !title.is_empty() {
                    pending_title = Some(title);
                }
            } else if let Some(rest) = strip_prefix_ascii_ci(line, "#EXTVLCOPT:") {
                apply_extvlcopt(rest.trim(), &mut pending_headers);
            } else if let Some(rest) = strip_prefix_ascii_ci(line, "#EXTHTTP:") {
                if let Ok(map) = serde_json::from_str::<BTreeMap<String, String>>(rest.trim()) {
                    for (k, v) in map {
                        pending_headers.insert(canonical_header_name(&k), v);
                    }
                }
            } else if let Some(rest) = strip_prefix_ascii_ci(line, "#EXTGRP:") {
                let grp = rest.trim();
                if !grp.is_empty() && !pending_attrs.contains_key("group-title") {
                    pending_attrs.insert("group-title".to_string(), grp.to_string());
                }
            }
            continue;
        }

        let (stream_url, inline_headers) = split_inline_pipe_headers(line);
        for (k, v) in inline_headers {
            pending_headers.insert(k, v);
        }

        if stream_url.is_empty() {
            continue;
        }

        let url_filename = extract_filename_from_url(&stream_url);
        let title_from_extinf = pending_title.take();
        let display_title = title_from_extinf.clone().or_else(|| url_filename.clone());

        let release_from_title = title_from_extinf.as_deref().map(parse_release_info);
        let release_from_url = url_filename.as_deref().map(parse_release_info);
        let release_info = merge_release_infos(release_from_title, release_from_url);

        let imdb_id = pending_attrs
            .get("imdb-id")
            .or_else(|| pending_attrs.get("tvg-id"))
            .and_then(|s| extract_imdb_id(s))
            .or_else(|| release_info.as_ref().and_then(|r| r.imdb_id.clone()))
            .or_else(|| extract_imdb_id(&stream_url));

        let (is_stremio_local_stream, info_hash, file_index) = parse_stremio_local_url(&stream_url);

        let headers = if pending_headers.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut pending_headers))
        };

        let payload = OpenMediaPayload {
            url: stream_url,
            title: display_title,
            headers,
            subtitles: None,
            imdb_id,
            season: release_info.as_ref().and_then(|r| r.season),
            episode: release_info.as_ref().and_then(|r| r.episode),
            start_time_sec: None,
            source_origin: Some("stremio-m3u".to_string()),
            ..Default::default()
        };

        items.push(StremioPlaylistItem {
            payload,
            duration_sec: pending_duration.take(),
            attributes: std::mem::take(&mut pending_attrs),
            release_info,
            is_stremio_local_stream,
            info_hash,
            file_index,
        });
    }

    if items.is_empty() {
        return Err(MediaIntelError::Parse(
            "playlist contained no stream URLs".to_string(),
        ));
    }

    Ok(items)
}

/// Convenience wrapper returning only the [`OpenMediaPayload`] list from an M3U playlist.
pub fn parse_stremio_m3u_payloads(content: &str) -> Result<Vec<OpenMediaPayload>> {
    Ok(parse_stremio_m3u(content)?
        .into_iter()
        .map(|item| item.payload)
        .collect())
}

fn strip_prefix_ascii_ci<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() >= prefix.len() && input[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&input[prefix.len()..])
    } else {
        None
    }
}

fn parse_extinf_line(rest: &str) -> (Option<f64>, BTreeMap<String, String>, String) {
    let mut in_quotes = false;
    let mut split_idx = None;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                split_idx = Some(idx);
                break;
            }
            _ => {}
        }
    }

    let (meta_part, title_part) = match split_idx {
        Some(idx) => (&rest[..idx], rest[idx + 1..].trim().to_string()),
        None => (rest, String::new()),
    };

    let meta_trimmed = meta_part.trim();
    let duration_token_end = meta_trimmed
        .find(char::is_whitespace)
        .unwrap_or(meta_trimmed.len());
    let duration = meta_trimmed[..duration_token_end]
        .parse::<f64>()
        .ok()
        .filter(|d| d.is_finite() && *d >= 0.0);

    let attrs_str = meta_trimmed[duration_token_end..].trim();
    let attrs = parse_extinf_attributes(attrs_str);

    (duration, attrs, title_part)
}

fn parse_extinf_attributes(attrs_str: &str) -> BTreeMap<String, String> {
    static ATTR_RE: OnceLock<Regex> = OnceLock::new();
    let re = ATTR_RE.get_or_init(|| {
        Regex::new(r#"([A-Za-z0-9_-]+)="([^"]*)""#).expect("valid extinf attr regex")
    });
    let mut map = BTreeMap::new();
    for caps in re.captures_iter(attrs_str) {
        if let (Some(k), Some(v)) = (caps.get(1), caps.get(2)) {
            map.insert(k.as_str().to_ascii_lowercase(), v.as_str().to_string());
        }
    }
    map
}

fn apply_extvlcopt(opt: &str, headers: &mut BTreeMap<String, String>) {
    if let Some((key, val)) = opt.split_once('=') {
        let key_lc = key.trim().to_ascii_lowercase();
        let val_trimmed = val.trim();
        match key_lc.as_str() {
            "http-user-agent" => {
                headers.insert("User-Agent".to_string(), val_trimmed.to_string());
            }
            "http-referrer" | "http-referer" => {
                headers.insert("Referer".to_string(), val_trimmed.to_string());
            }
            "http-cookie" => {
                headers.insert("Cookie".to_string(), val_trimmed.to_string());
            }
            "http-authorization" => {
                headers.insert("Authorization".to_string(), val_trimmed.to_string());
            }
            "http-header" => {
                if let Some((h_name, h_val)) = val_trimmed.split_once(':') {
                    headers.insert(
                        canonical_header_name(h_name.trim()),
                        h_val.trim().to_string(),
                    );
                }
            }
            _ => {}
        }
    }
}

fn split_inline_pipe_headers(raw_line: &str) -> (String, BTreeMap<String, String>) {
    let mut headers = BTreeMap::new();
    let Some((url_part, params_part)) = raw_line.split_once('|') else {
        return (raw_line.to_string(), headers);
    };
    if !params_part.contains('=') {
        return (raw_line.to_string(), headers);
    }

    for (k, v) in url::form_urlencoded::parse(params_part.as_bytes()) {
        let trimmed_k = k.trim();
        if !trimmed_k.is_empty() {
            headers.insert(canonical_header_name(trimmed_k), v.into_owned());
        }
    }
    (url_part.trim().to_string(), headers)
}

fn canonical_header_name(name: &str) -> String {
    match name.trim().to_ascii_lowercase().as_str() {
        "user-agent" => "User-Agent".to_string(),
        "referer" | "referrer" => "Referer".to_string(),
        "cookie" => "Cookie".to_string(),
        "authorization" => "Authorization".to_string(),
        "origin" => "Origin".to_string(),
        other => other
            .split('-')
            .map(|seg| {
                let mut chars = seg.chars();
                match chars.next() {
                    Some(first) => {
                        format!("{}{}", first.to_ascii_uppercase(), chars.as_str())
                    }
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join("-"),
    }
}

fn extract_filename_from_url(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url).ok()?;
    let last_seg = parsed.path_segments()?.rfind(|s| !s.is_empty())?;
    let clean = percent_decode_path(last_seg).unwrap_or_else(|| last_seg.to_string());
    // Avoid returning bare numeric Stremio file index like "0" or "1" as a title.
    if clean.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(clean)
}

fn percent_decode_path(segment: &str) -> Option<String> {
    let mut out = Vec::with_capacity(segment.len());
    let bytes = segment.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(byte) = u8::from_str_radix(hex_str, 16) {
                    out.push(byte);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// Parses a Stremio Desktop local stream URL (`http://127.0.0.1:11470/<infoHash>/<fileIdx>`)
/// returning `(is_stremio_local_stream, info_hash, file_index)`.
pub fn parse_stremio_local_url(raw_url: &str) -> (bool, Option<String>, Option<u32>) {
    let Ok(parsed) = url::Url::parse(raw_url) else {
        return (false, None, None);
    };
    let host_ok = matches!(parsed.host_str(), Some("127.0.0.1" | "localhost"));
    let port_ok = parsed.port() == Some(STREMIO_STREAM_PORT);
    if !(host_ok && port_ok) {
        return (false, None, None);
    }

    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|iter| iter.filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();

    let info_hash = segments.first().and_then(|seg| {
        let is_hex_40 = seg.len() == 40 && seg.chars().all(|c| c.is_ascii_hexdigit());
        let is_b32_32 = seg.len() == 32 && seg.chars().all(|c| c.is_ascii_alphanumeric());
        if is_hex_40 || is_b32_32 {
            Some(seg.to_ascii_lowercase())
        } else {
            None
        }
    });
    let file_index = segments.get(1).and_then(|seg| seg.parse::<u32>().ok());

    (true, info_hash, file_index)
}

fn merge_release_infos(
    primary: Option<ReleaseInfo>,
    fallback: Option<ReleaseInfo>,
) -> Option<ReleaseInfo> {
    match (primary, fallback) {
        (None, None) => None,
        (Some(p), None) => Some(p),
        (None, Some(f)) => Some(f),
        (Some(mut p), Some(f)) => {
            if p.title.is_empty() {
                p.title = f.title;
            }
            p.year = p.year.or(f.year);
            p.season = p.season.or(f.season);
            p.episode = p.episode.or(f.episode);
            p.episode_end = p.episode_end.or(f.episode_end);
            p.resolution = p.resolution.or(f.resolution);
            p.source = p.source.or(f.source);
            p.video_codec = p.video_codec.or(f.video_codec);
            p.audio_codec = p.audio_codec.or(f.audio_codec);
            if p.hdr.is_empty() {
                p.hdr = f.hdr;
            }
            p.release_group = p.release_group.or(f.release_group);
            p.imdb_id = p.imdb_id.or(f.imdb_id);
            p.is_anime = p.is_anime || f.is_anime;
            Some(p)
        }
    }
}

/// Extracts a canonical IMDb ID (`tt1234567`) from arbitrary text or URLs.
pub fn extract_imdb_id(input: &str) -> Option<String> {
    static IMDB_RE: OnceLock<Regex> = OnceLock::new();
    let re = IMDB_RE.get_or_init(|| Regex::new(r"\b(tt\d{7,10})\b").expect("valid imdb regex"));
    re.captures(input)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_ascii_lowercase())
}

/// Extracted series/IMDb identifiers and normalized path candidates from a stream URL.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamUrlHints {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imdb_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_id: Option<String>,
    #[serde(default)]
    pub candidates: Vec<String>,
}

/// Parses a Stremio video identifier (`<series_id>:<season>:<episode>` or `kitsu:<id>:<ep>`)
/// into `(series_id, season, episode)`.
#[must_use]
pub fn parse_stremio_video_id(video_id: &str) -> Option<(String, u32, u32)> {
    let trimmed = video_id.trim();
    if trimmed.is_empty() {
        return None;
    }

    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.len() {
        3 => {
            let p0 = parts[0].trim();
            let p1 = parts[1].trim();
            let p2 = parts[2].trim();
            if p0.is_empty() || p1.is_empty() || p2.is_empty() {
                return None;
            }
            if p0.eq_ignore_ascii_case("kitsu") {
                if !p1.chars().all(|c| c.is_ascii_alphanumeric()) {
                    return None;
                }
                let episode = p2.parse::<u32>().ok()?;
                return Some((format!("kitsu:{p1}"), 1, episode));
            }
            if matches!(
                p0.to_ascii_lowercase().as_str(),
                "tmdb" | "tvdb" | "mal" | "anilist" | "anidb"
            ) {
                return None;
            }
            let season = p1.parse::<u32>().ok()?;
            let episode = p2.parse::<u32>().ok()?;
            let series_id = if p0.len() >= 9
                && p0[..2].eq_ignore_ascii_case("tt")
                && p0[2..].chars().all(|c| c.is_ascii_digit())
            {
                p0.to_ascii_lowercase()
            } else {
                p0.to_string()
            };
            Some((series_id, season, episode))
        }
        4 => {
            let ns = parts[0].trim();
            let id = parts[1].trim();
            let s_str = parts[2].trim();
            let e_str = parts[3].trim();
            if ns.is_empty() || id.is_empty() {
                return None;
            }
            let season = s_str.parse::<u32>().ok()?;
            let episode = e_str.parse::<u32>().ok()?;
            Some((format!("{}:{id}", ns.to_ascii_lowercase()), season, episode))
        }
        _ => None,
    }
}

/// Extracts IMDb/Kitsu IDs and clean multi-segment path/filename release hints from a stream URL
/// for downstream [`parse_release_info`] parsing.
#[must_use]
pub fn extract_stream_url_hints(raw_url: &str) -> StreamUrlHints {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return StreamUrlHints::default();
    }

    let (clean_url, _) = split_inline_pipe_headers(trimmed);
    let Ok(parsed) = url::Url::parse(&clean_url) else {
        let imdb_id = extract_imdb_id_relaxed(&clean_url);
        let kitsu_id = extract_kitsu_id(&clean_url);
        let series_id = imdb_id.clone().or(kitsu_id);
        return StreamUrlHints {
            imdb_id,
            series_id,
            candidates: Vec::new(),
        };
    };

    let decoded_segments: Vec<String> = parsed
        .path_segments()
        .map(|segs| {
            segs.filter(|s| !s.is_empty())
                .map(|s| percent_decode_path(s).unwrap_or_else(|| s.to_string()))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let mut imdb_id: Option<String> = None;
    let mut kitsu_id: Option<String> = None;

    for seg in &decoded_segments {
        if imdb_id.is_none() {
            imdb_id = extract_imdb_id_relaxed(seg);
        }
        if kitsu_id.is_none() {
            kitsu_id = extract_kitsu_id(seg);
        }
    }
    for (k, v) in parsed.query_pairs() {
        if imdb_id.is_none() {
            imdb_id = extract_imdb_id_relaxed(&v).or_else(|| extract_imdb_id_relaxed(&k));
        }
        if kitsu_id.is_none() {
            kitsu_id = extract_kitsu_id(&v).or_else(|| extract_kitsu_id(&k));
        }
    }
    if let Some(raw_q) = parsed.query() {
        let decoded_q = percent_decode_path(raw_q).unwrap_or_else(|| raw_q.to_string());
        if imdb_id.is_none() {
            imdb_id = extract_imdb_id_relaxed(&decoded_q);
        }
        if kitsu_id.is_none() {
            kitsu_id = extract_kitsu_id(&decoded_q);
        }
    }

    let series_id = imdb_id.clone().or(kitsu_id);

    // Collect meaningful decoded path segments, ignoring generic/opaque/numeric noise while
    // preserving season folders and numeric episode filenames (e.g. `02.mkv`) in multi-segment paths.
    let seg_count = decoded_segments.len();
    let mut kept: Vec<String> = Vec::new();
    for (idx, seg) in decoded_segments.iter().enumerate() {
        let is_tail = idx + 1 == seg_count;
        if is_season_url_segment(seg)
            || (is_tail && is_numeric_video_file(seg))
            || (!is_generic_url_segment(seg) && !is_opaque_url_segment(seg))
        {
            kept.push(seg.clone());
        }
    }

    // Drop trailing season-only folders when no file follows them (leave the series folder).
    while kept.len() > 1 && is_season_url_segment(kept.last().map(String::as_str).unwrap_or("")) {
        kept.pop();
    }

    let tail_start = kept.len().saturating_sub(3);
    let tail_slice = &kept[tail_start..];

    let mut candidates = Vec::new();

    if tail_slice.len() == 1 {
        let only = &tail_slice[0];
        if !is_season_url_segment(only) && !is_numeric_video_file(only) {
            push_unique_candidate(&mut candidates, only.clone());
        }
    } else if tail_slice.len() >= 2 {
        let last = tail_slice.last().expect("non-empty tail_slice");
        push_unique_candidate(&mut candidates, tail_slice.join("/"));
        if !is_numeric_video_file(last) && !is_season_url_segment(last) {
            push_unique_candidate(&mut candidates, last.clone());
        }
        let parents = &tail_slice[..tail_slice.len() - 1];
        let has_season_parent = parents.iter().any(|s| is_season_url_segment(s));
        if is_numeric_video_file(last) || has_season_parent {
            if let Some(series_dir) = parents
                .iter()
                .rev()
                .find(|s| !is_season_url_segment(s) && !is_numeric_video_file(s))
            {
                push_unique_candidate(&mut candidates, series_dir.clone());
            }
        }
    }

    // Fallback: inspect explicit filename-bearing query parameters only when the path was opaque.
    if candidates.is_empty() {
        for (k, v) in parsed.query_pairs() {
            if matches!(
                k.trim().to_ascii_lowercase().as_str(),
                "filename" | "file" | "name" | "title"
            ) {
                let val = v.trim();
                if !val.is_empty()
                    && !is_generic_url_segment(val)
                    && !is_opaque_url_segment(val)
                    && !is_numeric_video_file(val)
                    && !is_season_url_segment(val)
                {
                    push_unique_candidate(&mut candidates, val.to_string());
                }
            }
        }
    }

    StreamUrlHints {
        imdb_id,
        series_id,
        candidates,
    }
}

fn push_unique_candidate(candidates: &mut Vec<String>, candidate: String) {
    let trimmed = candidate.trim();
    if !trimmed.is_empty() && !candidates.iter().any(|existing| existing == trimmed) {
        candidates.push(trimmed.to_string());
    }
}

fn extract_imdb_id_relaxed(input: &str) -> Option<String> {
    static IMDB_RELAXED_RE: OnceLock<Regex> = OnceLock::new();
    let re = IMDB_RELAXED_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[^A-Za-z0-9])(tt\d{7,10})(?:$|[^0-9])")
            .expect("valid relaxed imdb regex")
    });
    re.captures(input)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_ascii_lowercase())
}

fn extract_kitsu_id(input: &str) -> Option<String> {
    static KITSU_RE: OnceLock<Regex> = OnceLock::new();
    let re = KITSU_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[^A-Za-z0-9])(kitsu:\d+)(?:$|[^0-9])").expect("valid kitsu regex")
    });
    re.captures(input)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_ascii_lowercase())
}

fn strip_url_media_ext(segment: &str) -> (&str, bool) {
    static MEDIA_EXT_RE: OnceLock<Regex> = OnceLock::new();
    let re = MEDIA_EXT_RE.get_or_init(|| {
        Regex::new(
            r"(?i)\.(mkv|mp4|avi|mov|webm|m4v|ts|wmv|flv|mpg|mpeg|m3u8|m3u|mpd|json|bin|dat|php|html|htm|txt)$",
        )
        .expect("valid media ext regex")
    });
    if let Some(m) = re.find(segment) {
        (&segment[..m.start()], true)
    } else {
        (segment, false)
    }
}

fn is_numeric_video_file(segment: &str) -> bool {
    static VIDEO_EXT_RE: OnceLock<Regex> = OnceLock::new();
    let re = VIDEO_EXT_RE.get_or_init(|| {
        Regex::new(r"(?i)\.(mkv|mp4|avi|mov|webm|m4v|ts|wmv|flv|mpg|mpeg)$")
            .expect("valid video ext regex")
    });
    let Some(m) = re.find(segment.trim()) else {
        return false;
    };
    let stem = segment.trim()[..m.start()].trim();
    !stem.is_empty()
        && stem.len() <= 3
        && stem.chars().all(|c| c.is_ascii_digit())
        && stem.parse::<u32>().is_ok_and(|n| (1..=999).contains(&n))
}

fn is_season_url_segment(segment: &str) -> bool {
    static SEASON_SEG_RE: OnceLock<Regex> = OnceLock::new();
    let re = SEASON_SEG_RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:season|temporada|series|s|t)[\s._-]*\d{1,2}$")
            .expect("valid season segment regex")
    });
    re.is_match(segment.trim())
}

fn is_generic_url_segment(segment: &str) -> bool {
    let (stem, _) = strip_url_media_ext(segment.trim());
    let lower = stem.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "" | "d"
            | "dl"
            | "download"
            | "downloads"
            | "file"
            | "files"
            | "get"
            | "media"
            | "play"
            | "player"
            | "playlist"
            | "master"
            | "manifest"
            | "index"
            | "stream"
            | "streams"
            | "streaming"
            | "video"
            | "videos"
            | "watch"
            | "hls"
            | "dash"
            | "live"
            | "cdn"
            | "proxy"
            | "redirect"
            | "resolve"
            | "api"
            | "v1"
            | "v2"
            | "v3"
            | "torrent"
            | "torrents"
            | "debrid"
            | "rd"
            | "ad"
            | "pm"
            | "tb"
            | "realdebrid"
            | "alldebrid"
            | "series"
            | "movie"
            | "movies"
            | "anime"
            | "tv"
            | "shows"
            | "show"
            | "content"
            | "assets"
            | "static"
            | "public"
            | "private"
            | "chunklist"
            | "segment"
            | "default"
            | "output"
            | "source"
            | "raw"
            | "direct"
            | "link"
            | "links"
            | "item"
            | "items"
            | "object"
            | "blob"
            | "storage"
            | "bucket"
    )
}

fn is_opaque_url_segment(segment: &str) -> bool {
    static ID_ONLY_RE: OnceLock<Regex> = OnceLock::new();
    static UUID_RE: OnceLock<Regex> = OnceLock::new();
    static EP_TOKEN_RE: OnceLock<Regex> = OnceLock::new();

    let (stem_raw, _) = strip_url_media_ext(segment.trim());
    let stem = stem_raw.trim();
    if stem.is_empty() || stem.len() == 1 {
        return true;
    }
    if stem.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let id_only_re = ID_ONLY_RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:tt\d{7,10}|kitsu:\d+|tmdb:\d+)(?::\d+){0,2}$")
            .expect("valid id only regex")
    });
    if id_only_re.is_match(stem) {
        return true;
    }
    let uuid_re = UUID_RE.get_or_init(|| {
        Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
            .expect("valid uuid regex")
    });
    if uuid_re.is_match(stem) {
        return true;
    }
    if stem.len() >= 16 && stem.chars().all(|c| c.is_ascii_hexdigit()) {
        return true;
    }
    if !stem.contains([' ', '.', '_', '-', '(', ')', '[', ']']) {
        let ep_token_re = EP_TOKEN_RE.get_or_init(|| {
            Regex::new(r"(?i)^(?:[ST]\d{1,2}E\d{1,3}|\d{1,2}x\d{2,3}|Ep?\d{1,3})$")
                .expect("valid ep token regex")
        });
        if ep_token_re.is_match(stem) {
            return false;
        }
        if stem.len() >= 24 {
            return true;
        }
        if stem.len() >= 8
            && stem.chars().any(|c| c.is_ascii_alphabetic())
            && stem.chars().any(|c| c.is_ascii_digit())
        {
            return true;
        }
    }
    false
}

/// Parses release metadata (title, year, `SxxExx` or anime episode, resolution,
/// source, codecs, HDR tags, and release group) from a filename or display title.
pub fn parse_release_info(input: &str) -> ReleaseInfo {
    static EXT_RE: OnceLock<Regex> = OnceLock::new();
    static LEADING_GROUP_RE: OnceLock<Regex> = OnceLock::new();
    static TRAILING_CRC_RE: OnceLock<Regex> = OnceLock::new();
    static SXXEXX_RE: OnceLock<Regex> = OnceLock::new();
    static NXNN_RE: OnceLock<Regex> = OnceLock::new();
    static SEASON_EP_WORD_RE: OnceLock<Regex> = OnceLock::new();
    static PAREN_SEASON_RE: OnceLock<Regex> = OnceLock::new();
    static ANIME_DASH_EP_RE: OnceLock<Regex> = OnceLock::new();
    static ANIME_EP_PREFIX_RE: OnceLock<Regex> = OnceLock::new();
    static RESOLUTION_RE: OnceLock<Regex> = OnceLock::new();
    static SOURCE_RE: OnceLock<Regex> = OnceLock::new();
    static VIDEO_CODEC_RE: OnceLock<Regex> = OnceLock::new();
    static AUDIO_CODEC_RE: OnceLock<Regex> = OnceLock::new();
    static HDR_RE: OnceLock<Regex> = OnceLock::new();
    static YEAR_RE: OnceLock<Regex> = OnceLock::new();
    static PAREN_YEAR_RE: OnceLock<Regex> = OnceLock::new();
    static TRAILING_GROUP_RE: OnceLock<Regex> = OnceLock::new();
    static BRACKET_TAG_RE: OnceLock<Regex> = OnceLock::new();

    let raw = input.trim().to_string();
    let prepared = if raw.contains('\n') {
        let lines: Vec<&str> = raw
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let first_line = lines.first().copied().unwrap_or("");
        let release_line = lines
            .iter()
            .copied()
            .find(|l| {
                let lower = l.to_ascii_lowercase();
                [".mkv", ".mp4", ".avi", ".mov", ".webm", ".m4v", ".ts"]
                    .iter()
                    .any(|ext| lower.ends_with(ext))
            })
            .or_else(|| {
                lines.iter().copied().find(|l| {
                    !l.eq_ignore_ascii_case("torrentio")
                        && !l.starts_with('👤')
                        && !l.starts_with('💾')
                })
            })
            .unwrap_or(first_line);
        let segment = release_line
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(release_line)
            .trim();
        let cleaned_first = first_line
            .trim()
            .trim_start_matches(|c: char| !c.is_alphanumeric());
        let cleaned_prefix: String = cleaned_first
            .chars()
            .take(6)
            .collect::<String>()
            .to_ascii_lowercase();
        if segment.to_ascii_lowercase().starts_with('s')
            && segment.len() > 2
            && !cleaned_prefix.is_empty()
            && !cleaned_first.eq_ignore_ascii_case("torrentio")
            && !segment.to_ascii_lowercase().contains(&cleaned_prefix)
        {
            format!("{cleaned_first} {segment}")
        } else {
            segment.to_string()
        }
    } else {
        raw.rsplit(['/', '\\'])
            .next()
            .unwrap_or(&raw)
            .trim()
            .to_string()
    };
    let base_name = percent_decode_path(&prepared).unwrap_or(prepared);

    let ext_re = EXT_RE.get_or_init(|| {
        Regex::new(r"(?i)\.(mkv|mp4|avi|mov|webm|m4v|ts|wmv|flv|mpg|mpeg|srt|ass|vtt)$")
            .expect("valid ext regex")
    });
    let working_owned = ext_re.replace(&base_name, "").into_owned();

    let imdb_id = extract_imdb_id(&working_owned);

    let leading_group_re = LEADING_GROUP_RE
        .get_or_init(|| Regex::new(r"^\[([^\]]{1,40})\]\s*").expect("valid leading group regex"));
    let mut release_group = None;
    let mut is_anime = false;
    let mut working = working_owned.as_str();

    if let Some(caps) = leading_group_re.captures(working) {
        if let Some(grp) = caps.get(1) {
            release_group = Some(grp.as_str().trim().to_string());
        }
        if let Some(full) = caps.get(0) {
            working = &working[full.end()..];
            is_anime = true;
        }
    }

    let trailing_crc_re = TRAILING_CRC_RE
        .get_or_init(|| Regex::new(r"\s*\[[0-9A-Fa-f]{8}\]\s*$").expect("valid crc regex"));
    let working_no_crc = trailing_crc_re.replace(working, "").into_owned();
    let work = working_no_crc.as_str();

    let res_re = RESOLUTION_RE.get_or_init(|| {
        Regex::new(r"(?i)(2160p|4320p|1080p|1080i|720p|576p|480p|4K|UHD)")
            .expect("valid resolution regex")
    });
    let src_re = SOURCE_RE.get_or_init(|| {
        Regex::new(r"(?i)(WEB-DL|WEBRip|WEB|Blu-?Ray|BDRip|BRRip|Remux|HDTV|DVDRip|DVD|BD)")
            .expect("valid source regex")
    });
    let vcodec_re = VIDEO_CODEC_RE.get_or_init(|| {
        Regex::new(r"(?i)(x265|HEVC|H\.?265|x264|H\.?264|AVC|AV1|VP9|XviD|MPEG-?2)")
            .expect("valid video codec regex")
    });
    let acodec_re = AUDIO_CODEC_RE.get_or_init(|| {
        Regex::new(r"(?i)(TrueHD|Atmos|DTS-HD(?:\.?MA)?|DTS|DDP?5\.?1|DD\+?5\.?1|EAC3|AC3|FLAC|AAC|Opus|MP3)")
            .expect("valid audio codec regex")
    });
    let hdr_re = HDR_RE.get_or_init(|| {
        Regex::new(r"(?i)(HDR10\+|HDR10|HDR|DoVi|DV|Dolby\.?Vision|10bit|Hi10P)")
            .expect("valid hdr regex")
    });

    let res_match = find_first_delimited(res_re, work);
    let src_match = find_first_delimited(src_re, work);
    let vcodec_match = find_first_delimited(vcodec_re, work);
    let acodec_match = find_first_delimited(acodec_re, work);
    let hdr_matches = find_all_delimited(hdr_re, work);

    let resolution = res_match.map(|(_, s)| normalize_resolution(s));
    let source = src_match.map(|(_, s)| normalize_source(s));
    let video_codec = vcodec_match.map(|(_, s)| normalize_video_codec(s));
    let audio_codec = acodec_match.map(|(_, s)| s.to_string());
    let mut hdr = Vec::new();
    for &(_, s) in &hdr_matches {
        let tag = s.to_string();
        if !hdr.iter().any(|h: &String| h.eq_ignore_ascii_case(&tag)) {
            hdr.push(tag);
        }
    }

    let mut earliest_tech_idx = work.len();
    for m in [res_match, src_match, vcodec_match, acodec_match]
        .into_iter()
        .flatten()
    {
        earliest_tech_idx = earliest_tech_idx.min(m.0);
    }
    if let Some((idx, _)) = hdr_matches.first() {
        earliest_tech_idx = earliest_tech_idx.min(*idx);
    }

    if release_group.is_none() && earliest_tech_idx < work.len() {
        let trailing_grp_re = TRAILING_GROUP_RE
            .get_or_init(|| Regex::new(r"-([A-Za-z0-9]{2,18})$").expect("valid trailing group"));
        if let Some(caps) = trailing_grp_re.captures(work) {
            if let Some(g) = caps.get(1) {
                let candidate = g.as_str();
                if !candidate.eq_ignore_ascii_case("dl")
                    && !candidate.eq_ignore_ascii_case("ma")
                    && !candidate.eq_ignore_ascii_case("hd")
                {
                    release_group = Some(candidate.to_string());
                }
            }
        }
    }

    // Season & episode extraction.
    let sxxexx_re = SXXEXX_RE.get_or_init(|| {
        Regex::new(r"(?i)[ST](\d{1,2})[\s._-]*E(\d{1,3})(?:(?:[\s._-]*E|-)(\d{1,3}))?")
            .expect("valid SxxExx regex")
    });
    let nxnn_re =
        NXNN_RE.get_or_init(|| Regex::new(r"(?i)(\d{1,2})x(\d{2,3})").expect("valid NxNN regex"));
    let season_ep_word_re = SEASON_EP_WORD_RE.get_or_init(|| {
        Regex::new(r"(?i)\bSeason[\s._-]*(\d{1,2})[\s._-]*(?:Episode|Ep\.?)[\s._-]*(\d{1,3})\b")
            .expect("valid Season Episode regex")
    });
    let paren_season_re = PAREN_SEASON_RE.get_or_init(|| {
        Regex::new(r"(?i)\((?:Season|S)\s*(\d{1,2})\)|(?:^|[\s._])S(\d{1,2})[\s._\-]+-\s*\d")
            .expect("valid paren season regex")
    });
    let anime_dash_ep_re = ANIME_DASH_EP_RE.get_or_init(|| {
        Regex::new(r"\s-\s(\d{1,4})(?:v\d+)?(?:\s*(?:[\[\(\.\-_]|$))")
            .expect("valid anime dash episode regex")
    });
    let anime_ep_prefix_re = ANIME_EP_PREFIX_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:EP?|Episode)[\s._-]?(\d{1,4})(?:v\d+)?")
            .expect("valid anime EP prefix regex")
    });

    let mut season = None;
    let mut episode = None;
    let mut episode_end = None;
    let mut title_cutoff = earliest_tech_idx;

    if let Some(caps) = find_first_delimited_captures(sxxexx_re, work) {
        season = caps.get(1).and_then(|m| m.as_str().parse::<u32>().ok());
        episode = caps.get(2).and_then(|m| m.as_str().parse::<u32>().ok());
        episode_end = caps.get(3).and_then(|m| m.as_str().parse::<u32>().ok());
        if let Some(m) = caps.get(0) {
            title_cutoff = title_cutoff.min(m.start());
        }
    } else if let Some(caps) = season_ep_word_re.captures(work) {
        season = caps.get(1).and_then(|m| m.as_str().parse::<u32>().ok());
        episode = caps.get(2).and_then(|m| m.as_str().parse::<u32>().ok());
        if let Some(m) = caps.get(0) {
            title_cutoff = title_cutoff.min(m.start());
        }
    } else if let Some(caps) = find_first_delimited_captures(nxnn_re, work) {
        let s = caps.get(1).and_then(|m| m.as_str().parse::<u32>().ok());
        let e = caps.get(2).and_then(|m| m.as_str().parse::<u32>().ok());
        if s.is_some() && e.is_some() {
            season = s;
            episode = e;
            if let Some(m) = caps.get(0) {
                title_cutoff = title_cutoff.min(m.start());
            }
        }
    } else if let Some(caps) = anime_dash_ep_re.captures(work) {
        episode = caps.get(1).and_then(|m| m.as_str().parse::<u32>().ok());
        is_anime = true;
        if let Some(m) = caps.get(0) {
            title_cutoff = title_cutoff.min(m.start());
        }
        if let Some(scaps) = paren_season_re.captures(work) {
            if let Some(sm) = scaps.get(0) {
                if sm.start() < title_cutoff {
                    season = scaps
                        .get(1)
                        .or_else(|| scaps.get(2))
                        .and_then(|m| m.as_str().parse::<u32>().ok());
                    title_cutoff = title_cutoff.min(sm.start());
                }
            }
        }
    } else if let Some(caps) = find_first_delimited_captures(anime_ep_prefix_re, work) {
        episode = caps.get(1).and_then(|m| m.as_str().parse::<u32>().ok());
        is_anime = true;
        if let Some(m) = caps.get(0) {
            title_cutoff = title_cutoff.min(m.start());
        }
    }

    // Year extraction on the prefix before episode/tech tags.
    let pre_tag = &work[..title_cutoff];
    let paren_year_re = PAREN_YEAR_RE
        .get_or_init(|| Regex::new(r"\(((?:19|20)\d{2})\)").expect("valid paren year regex"));
    let year_re =
        YEAR_RE.get_or_init(|| Regex::new(r"((?:19|20)\d{2})").expect("valid year regex"));

    let mut year = None;
    if let Some(caps) = paren_year_re.captures(pre_tag) {
        if let (Some(full), Some(y_m)) = (caps.get(0), caps.get(1)) {
            year = y_m.as_str().parse::<u32>().ok();
            title_cutoff = title_cutoff.min(full.start());
        }
    } else {
        let year_matches = find_all_delimited_captures(year_re, pre_tag);
        if year_matches.len() >= 2 {
            // E.g. "Blade.Runner.2049.2017" -> keep 2049 in title, extract 2017 as release year.
            if let Some(last) = year_matches.last() {
                if let (Some(full), Some(y_m)) = (last.get(0), last.get(1)) {
                    year = y_m.as_str().parse::<u32>().ok();
                    title_cutoff = title_cutoff.min(full.start());
                }
            }
        } else if let Some(only) = year_matches.first() {
            if let (Some(full), Some(y_m)) = (only.get(0), only.get(1)) {
                // If the year is right at the start of the string with trailing title words
                // (e.g. "2001.A.Space.Odyssey"), keep it as part of the title unless nothing follows.
                let trailing_after_year = pre_tag[full.end()..]
                    .trim_matches(|c: char| c == '.' || c == '_' || c.is_whitespace());
                if y_m.start() > 0 || trailing_after_year.is_empty() {
                    year = y_m.as_str().parse::<u32>().ok();
                    title_cutoff = title_cutoff.min(full.start());
                }
            }
        }
    }

    let bracket_tag_re = BRACKET_TAG_RE
        .get_or_init(|| Regex::new(r"\[[^\]]*\]|\([^\)]*\)").expect("valid bracket tag regex"));
    let raw_title_slice = bracket_tag_re.replace_all(&work[..title_cutoff], " ");
    let mut cleaned_title = clean_release_title(&raw_title_slice);

    // Inspect parent directory segments when a path like `Show Name/Season 4/12.mkv` was supplied.
    if !raw.contains('\n') && (raw.contains('/') || raw.contains('\\')) {
        static DIR_SEASON_RE: OnceLock<Regex> = OnceLock::new();
        static LEADING_EP_NUM_RE: OnceLock<Regex> = OnceLock::new();
        let dir_season_re = DIR_SEASON_RE.get_or_init(|| {
            Regex::new(r"(?i)(?:^|[\s._\-\(\[])(?:Season|Temporada|Series|S|T)[\s._-]*(\d{1,2})(?:$|[\s._\-\)\]])")
                .expect("valid dir season regex")
        });
        let leading_ep_re = LEADING_EP_NUM_RE.get_or_init(|| {
            Regex::new(r"^(?:Episode|Ep\.?|E)?[\s._-]*(\d{1,3})(?:$|[\s._\-])")
                .expect("valid leading ep regex")
        });

        let segments: Vec<&str> = raw
            .split(['/', '\\'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if segments.len() >= 2 {
            let parent_dirs = &segments[..segments.len() - 1];
            let mut dir_season: Option<u32> = None;
            let mut dir_title_candidate: Option<String> = None;

            for dir_seg in parent_dirs.iter().rev() {
                let decoded_dir =
                    percent_decode_path(dir_seg).unwrap_or_else(|| (*dir_seg).to_string());
                if dir_season.is_none() {
                    if let Some(caps) = dir_season_re.captures(&decoded_dir) {
                        dir_season = caps.get(1).and_then(|m| m.as_str().parse::<u32>().ok());
                    }
                }
                let stripped = strip_series_pack_noise(&decoded_dir);
                if dir_title_candidate.is_none()
                    && stripped.chars().any(|c| c.is_alphabetic())
                    && !is_generic_folder_name(&stripped)
                {
                    dir_title_candidate = Some(stripped);
                }
            }

            if season.is_none() {
                if let Some(ds) = dir_season {
                    season = Some(ds);
                }
            }
            if episode.is_none() && season.is_some() {
                if let Some(caps) = leading_ep_re.captures(work.trim()) {
                    if let Some(ep_num) = caps.get(1).and_then(|m| m.as_str().parse::<u32>().ok()) {
                        if (1..=999).contains(&ep_num) {
                            episode = Some(ep_num);
                        }
                    }
                }
            }
            if !cleaned_title.chars().any(|c| c.is_alphabetic()) {
                if let Some(fallback_title) = dir_title_candidate {
                    cleaned_title = fallback_title;
                }
            }
        }
    }

    ReleaseInfo {
        raw,
        title: cleaned_title,
        year,
        season,
        episode,
        episode_end,
        resolution,
        source,
        video_codec,
        audio_codec,
        hdr,
        release_group,
        imdb_id,
        is_anime,
    }
}

fn is_generic_folder_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "season"
            | "seasons"
            | "temporada"
            | "temporadas"
            | "series"
            | "episodes"
            | "extras"
            | "specials"
            | "videos"
            | "movies"
            | "downloads"
            | "video"
    )
}

fn strip_series_pack_noise(raw: &str) -> String {
    static PACK_NOISE_RE: OnceLock<Regex> = OnceLock::new();
    let re = PACK_NOISE_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\b(?:Complete(?:\s+Series)?|Full\s+Series|Season\s*\d+(?:\s*[-–to]+\s*\d+)?|Temporada\s*\d+|S\d{1,2}(?:\s*[-–]\s*S?\d{1,2})?|T\d{1,2}(?:\s*[-–]\s*T?\d{1,2})?|Dublado|Legendado|Dual\s*Audio|Dual|PT[\s._-]*BR|Multi|2160p|1080p|720p|480p|4K|WEB[\s._-]*DL|WEBRip|Blu[\s._-]*Ray|HDTV|x264|x265|HEVC|H\.?264|H\.?265)\b).*$",
        )
        .expect("valid pack noise regex")
    });
    let trimmed = re.replace(raw, "");
    clean_release_title(&trimmed)
}

fn is_release_delim(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'.' | b'_' | b'-' | b'(' | b')' | b'[' | b']'
    )
}

fn is_delimited_span(haystack: &str, start: usize, end: usize) -> bool {
    let bytes = haystack.as_bytes();
    let before_ok = start == 0 || is_release_delim(bytes[start - 1]);
    let after_ok = end >= bytes.len() || is_release_delim(bytes[end]);
    before_ok && after_ok
}

fn find_first_delimited<'a>(re: &Regex, haystack: &'a str) -> Option<(usize, &'a str)> {
    re.find_iter(haystack)
        .find(|m| is_delimited_span(haystack, m.start(), m.end()))
        .map(|m| (m.start(), m.as_str()))
}

fn find_all_delimited<'a>(re: &Regex, haystack: &'a str) -> Vec<(usize, &'a str)> {
    re.find_iter(haystack)
        .filter(|m| is_delimited_span(haystack, m.start(), m.end()))
        .map(|m| (m.start(), m.as_str()))
        .collect()
}

fn find_first_delimited_captures<'a>(re: &Regex, haystack: &'a str) -> Option<regex::Captures<'a>> {
    re.captures_iter(haystack).find(|caps| {
        caps.get(0)
            .is_some_and(|m| is_delimited_span(haystack, m.start(), m.end()))
    })
}

fn find_all_delimited_captures<'a>(re: &Regex, haystack: &'a str) -> Vec<regex::Captures<'a>> {
    re.captures_iter(haystack)
        .filter(|caps| {
            caps.get(0)
                .is_some_and(|m| is_delimited_span(haystack, m.start(), m.end()))
        })
        .collect()
}

fn clean_release_title(raw: &str) -> String {
    let spaced = raw.replace(['.', '_'], " ");
    let trimmed = spaced.trim_matches(|c: char| c.is_whitespace() || c == '-');
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_space = false;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim_end_matches([' ', '-']).to_string()
}

fn normalize_resolution(raw: &str) -> String {
    if raw.eq_ignore_ascii_case("4k") || raw.eq_ignore_ascii_case("uhd") {
        "2160p".to_string()
    } else {
        raw.to_ascii_lowercase()
    }
}

fn normalize_source(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "web-dl" => "WEB-DL".to_string(),
        "webrip" => "WEBRip".to_string(),
        "web" => "WEB".to_string(),
        "bluray" | "blu-ray" => "BluRay".to_string(),
        "bdrip" => "BDRip".to_string(),
        "brrip" => "BRRip".to_string(),
        "remux" => "Remux".to_string(),
        "hdtv" => "HDTV".to_string(),
        "dvdrip" => "DVDRip".to_string(),
        _ => raw.to_string(),
    }
}

fn normalize_video_codec(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "hevc" => "HEVC".to_string(),
        "x265" => "x265".to_string(),
        "h265" | "h.265" => "H.265".to_string(),
        "x264" => "x264".to_string(),
        "h264" | "h.264" => "H.264".to_string(),
        "avc" => "AVC".to_string(),
        "av1" => "AV1".to_string(),
        "vp9" => "VP9".to_string(),
        "xvid" => "XviD".to_string(),
        _ => raw.to_string(),
    }
}

/// Cinemeta catalog category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CinemetaMediaType {
    Movie,
    Series,
}

impl CinemetaMediaType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Series => "series",
        }
    }
}

/// Episode entry inside a Cinemeta series metadata response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CinemetaVideo {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub season: Option<u32>,
    #[serde(default)]
    pub episode: Option<u32>,
    #[serde(default)]
    pub released: Option<String>,
}

/// Full episode metadata returned by Cinemeta `/meta/series/{imdb_id}.json`.
fn deserialize_null_string<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

fn deserialize_null_u32_opt<'de, D>(deserializer: D) -> std::result::Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match opt {
        Some(serde_json::Value::Number(n)) => n.as_u64().and_then(|v| u32::try_from(v).ok()),
        Some(serde_json::Value::String(s)) => s.trim().parse::<u32>().ok(),
        _ => None,
    })
}

fn non_empty_trimmed(opt: Option<String>) -> Option<String> {
    opt.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCinemetaEpisode {
    #[serde(default, deserialize_with = "deserialize_null_string")]
    id: String,
    #[serde(default, deserialize_with = "deserialize_null_u32_opt")]
    season: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_u32_opt")]
    episode: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_u32_opt")]
    number: Option<u32>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    thumbnail: Option<String>,
    #[serde(default)]
    released: Option<String>,
}

impl From<RawCinemetaEpisode> for CinemetaEpisode {
    fn from(raw: RawCinemetaEpisode) -> Self {
        let mut season = raw.season.unwrap_or(0);
        let mut episode = raw
            .episode
            .filter(|&n| n > 0)
            .or(raw.number)
            .or(raw.episode)
            .unwrap_or(0);

        if season == 0 && episode == 0 {
            if let Some((_, s, e)) = parse_stremio_video_id(&raw.id) {
                season = s;
                episode = e;
            }
        } else if raw.season.is_none() && episode > 0 {
            if let Some((_, s, e)) = parse_stremio_video_id(&raw.id) {
                if e == episode && s > 0 {
                    season = s;
                }
            }
        }

        let title = non_empty_trimmed(raw.title).or_else(|| non_empty_trimmed(raw.name));
        let overview =
            non_empty_trimmed(raw.overview).or_else(|| non_empty_trimmed(raw.description));

        Self {
            id: raw.id,
            season,
            episode,
            title,
            overview,
            thumbnail: non_empty_trimmed(raw.thumbnail),
            released: non_empty_trimmed(raw.released),
        }
    }
}

fn deserialize_resilient_episodes<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<CinemetaEpisode>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw_items =
        Option::<Vec<serde_json::Value>>::deserialize(deserializer)?.unwrap_or_default();
    let mut out = Vec::with_capacity(raw_items.len());
    for item in raw_items {
        if let Ok(raw) = serde_json::from_value::<RawCinemetaEpisode>(item) {
            out.push(CinemetaEpisode::from(raw));
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", from = "RawCinemetaEpisode")]
pub struct CinemetaEpisode {
    pub id: String,
    pub season: u32,
    pub episode: u32,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub thumbnail: Option<String>,
    pub released: Option<String>,
}

/// Full series metadata returned by Cinemeta `/meta/series/{imdb_id}.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CinemetaSeriesMeta {
    pub id: String,
    #[serde(default, alias = "imdb_id", skip_serializing_if = "Option::is_none")]
    pub imdb_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub poster: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default, deserialize_with = "deserialize_resilient_episodes")]
    pub videos: Vec<CinemetaEpisode>,
}

/// Cinemeta catalog or metadata item (`tt...`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CinemetaMeta {
    pub id: String,
    #[serde(default, alias = "imdb_id", skip_serializing_if = "Option::is_none")]
    pub imdb_id: Option<String>,
    #[serde(rename = "type")]
    pub media_type: String,
    pub name: String,
    #[serde(default)]
    pub release_info: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_year")]
    pub year: Option<u32>,
    #[serde(default)]
    pub imdb_rating: Option<String>,
    #[serde(default)]
    pub poster: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub videos: Vec<CinemetaVideo>,
}

fn deserialize_optional_year<'de, D>(deserializer: D) -> std::result::Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum YearWire {
        Num(u32),
        Str(String),
    }

    let opt = Option::<YearWire>::deserialize(deserializer)?;
    Ok(match opt {
        Some(YearWire::Num(n)) => Some(n),
        Some(YearWire::Str(s)) => s.chars().take(4).collect::<String>().parse::<u32>().ok(),
        None => None,
    })
}

#[derive(Debug, Deserialize)]
struct CinemetaCatalogResponse {
    #[serde(default)]
    metas: Vec<CinemetaMeta>,
}

#[derive(Debug, Deserialize)]
struct CinemetaMetaResponse {
    #[serde(default)]
    meta: Option<CinemetaMeta>,
}

#[derive(Debug, Deserialize)]
struct CinemetaSeriesMetaResponse {
    #[serde(default)]
    meta: Option<CinemetaSeriesMeta>,
}

/// Async resolver client for Stremio Cinemeta (`https://v3-cinemeta.strem.io`).
#[derive(Debug, Clone)]
pub struct CinemetaClient {
    base_url: String,
    http: reqwest::Client,
}

impl CinemetaClient {
    /// Creates a new Cinemeta client pointing at `https://v3-cinemeta.strem.io`.
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(format!("FloatPlay/{}", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self::with_client(http))
    }

    /// Creates a Cinemeta client reusing a shared `reqwest::Client`.
    pub fn with_client(client: reqwest::Client) -> Self {
        Self {
            base_url: CINEMETA_BASE_URL.to_string(),
            http: client,
        }
    }

    /// Creates a Cinemeta client with a custom base URL (for tests or mirrors).
    pub fn with_base_url(base_url: impl Into<String>) -> Result<Self> {
        let mut client = Self::new()?;
        client.base_url = base_url.into().trim_end_matches('/').to_string();
        Ok(client)
    }

    /// Creates a Cinemeta client with a custom base URL and shared `reqwest::Client`.
    pub fn with_base_url_and_client(base_url: impl Into<String>, client: reqwest::Client) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            http: client,
        }
    }

    /// Searches Cinemeta catalog (`/catalog/{type}/top/search={query}.json`).
    pub async fn search_catalog(
        &self,
        media_type: CinemetaMediaType,
        query: &str,
    ) -> Result<Vec<CinemetaMeta>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let encoded_query = encode_path_param(trimmed);
        let url = format!(
            "{}/catalog/{}/top/search={}.json",
            self.base_url,
            media_type.as_str(),
            encoded_query
        );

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

        let payload = resp.json::<CinemetaCatalogResponse>().await?;
        Ok(payload.metas)
    }

    /// Fetches canonical metadata by IMDb ID (`/meta/{type}/{imdb_id}.json`).
    pub async fn get_meta(
        &self,
        media_type: CinemetaMediaType,
        imdb_id: &str,
    ) -> Result<Option<CinemetaMeta>> {
        let trimmed = imdb_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let url = format!(
            "{}/meta/{}/{}.json",
            self.base_url,
            media_type.as_str(),
            trimmed
        );

        let resp = self.http.get(&url).send().await?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(MediaIntelError::HttpStatus {
                status: status.as_u16(),
                url,
                body,
            });
        }

        let payload = resp.json::<CinemetaMetaResponse>().await?;
        Ok(payload.meta)
    }

    /// Fetches full series metadata with episode thumbnails and overviews (`/meta/series/{imdb_id}.json`).
    pub async fn fetch_series_meta(&self, imdb_id: &str) -> Result<Option<CinemetaSeriesMeta>> {
        let trimmed = imdb_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let url = format!("{}/meta/series/{}.json", self.base_url, trimmed);

        let resp = self.http.get(&url).send().await?;
        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(MediaIntelError::HttpStatus {
                status: status.as_u16(),
                url,
                body,
            });
        }

        let payload = resp.json::<CinemetaSeriesMetaResponse>().await?;
        Ok(payload.meta)
    }

    /// Resolves the best-matching canonical IMDb entry for a parsed [`ReleaseInfo`].
    pub async fn resolve_imdb_id(&self, info: &ReleaseInfo) -> Result<Option<CinemetaMeta>> {
        let primary_type = if info.season.is_some() || info.episode.is_some() {
            CinemetaMediaType::Series
        } else {
            CinemetaMediaType::Movie
        };

        if let Some(imdb) = &info.imdb_id {
            if let Some(meta) = self.get_meta(primary_type, imdb).await? {
                return Ok(Some(meta));
            }
        }

        let search_title = info.title.trim();
        if search_title.is_empty() || !search_title.chars().any(|c| c.is_alphabetic()) {
            return Ok(None);
        }

        let mut candidates = self.search_catalog(primary_type, search_title).await?;
        if candidates.is_empty() {
            let cleaned = strip_series_pack_noise(search_title);
            if !cleaned.is_empty()
                && cleaned.chars().any(|c| c.is_alphabetic())
                && !cleaned.eq_ignore_ascii_case(search_title)
            {
                candidates = self.search_catalog(primary_type, &cleaned).await?;
            }
        }
        if candidates.is_empty() && info.season.is_none() && info.episode.is_none() {
            candidates = self
                .search_catalog(CinemetaMediaType::Series, search_title)
                .await?;
        }

        Ok(pick_best_cinemeta_match(candidates, info))
    }

    /// Resolves a series explicitly against Cinemeta's `series` catalog by title,
    /// falling back to [`strip_series_pack_noise`] when pack/quality tags pollute the title.
    ///
    /// When `has_episode_hint` is `false`, requires a strong title match (rejecting weak
    /// substring noise) and guards against obvious movies when `year` is provided.
    pub async fn resolve_series_by_name(
        &self,
        raw_title: &str,
        year: Option<u32>,
        has_episode_hint: bool,
    ) -> Result<Option<CinemetaMeta>> {
        Ok(self
            .resolve_series_by_name_with_candidates(raw_title, year, has_episode_hint)
            .await?
            .matched)
    }

    /// Resolves a series via Cinemeta catalog search while also returning raw server-ranked
    /// candidates so downstream alias validators can cross-check romaji vs English titles.
    pub async fn resolve_series_by_name_with_candidates(
        &self,
        raw_title: &str,
        year: Option<u32>,
        has_episode_hint: bool,
    ) -> Result<CinemetaSeriesLookup> {
        let cleaned_input = clean_release_title(raw_title.trim());
        if cleaned_input.is_empty() || !cleaned_input.chars().any(|c| c.is_alphabetic()) {
            return Ok(CinemetaSeriesLookup::default());
        }

        let stripped = strip_series_pack_noise(&cleaned_input);
        let mut target_titles = Vec::new();
        let norm_primary = normalize_title_for_compare(&cleaned_input);
        if !norm_primary.is_empty() {
            target_titles.push(norm_primary);
        }
        let norm_stripped = normalize_title_for_compare(&stripped);
        if !norm_stripped.is_empty() && !target_titles.contains(&norm_stripped) {
            target_titles.push(norm_stripped);
        }
        if target_titles.is_empty() {
            return Ok(CinemetaSeriesLookup::default());
        }

        let mut query_used = cleaned_input.clone();
        let mut candidates = self
            .search_catalog(CinemetaMediaType::Series, &cleaned_input)
            .await?;

        let best_initial = score_best_cinemeta_candidate(&candidates, &target_titles, year);
        let needs_fallback = candidates.is_empty()
            || best_initial
                .as_ref()
                .is_none_or(|scored| scored.title_score < 65);

        if needs_fallback
            && !stripped.is_empty()
            && stripped.chars().any(|c| c.is_alphabetic())
            && !stripped.eq_ignore_ascii_case(&cleaned_input)
        {
            let fallback_candidates = self
                .search_catalog(CinemetaMediaType::Series, &stripped)
                .await?;
            if !fallback_candidates.is_empty() {
                query_used = stripped.clone();
                candidates.extend(fallback_candidates);
            }
        }

        let Some(best_series) = score_best_cinemeta_candidate(&candidates, &target_titles, year)
        else {
            return Ok(CinemetaSeriesLookup::default());
        };

        let min_title_score = if has_episode_hint { 30 } else { 65 };
        if best_series.title_score < min_title_score {
            return Ok(CinemetaSeriesLookup {
                matched: None,
                raw_candidates: candidates,
            });
        }

        if !has_episode_hint {
            if let Some(target_year) = year {
                let movie_candidates = self
                    .search_catalog(CinemetaMediaType::Movie, &query_used)
                    .await?;
                if let Some(best_movie) = score_best_cinemeta_candidate(
                    &movie_candidates,
                    &target_titles,
                    Some(target_year),
                ) {
                    if best_movie.title_score >= 90
                        && best_movie.exact_year_match
                        && best_movie.total_score > best_series.total_score
                    {
                        return Ok(CinemetaSeriesLookup::default());
                    }
                }
            }
        }

        Ok(CinemetaSeriesLookup {
            matched: Some(best_series.meta),
            raw_candidates: candidates,
        })
    }

    /// Resolves a movie against Cinemeta's `movie` catalog by title and optional year,
    /// guarding against weak substring noise before selecting the best match.
    pub async fn resolve_movie_by_name(
        &self,
        raw_title: &str,
        year: Option<u32>,
    ) -> Result<Option<CinemetaMeta>> {
        let trimmed = raw_title.trim();
        let parsed = parse_release_info(trimmed);
        let eff_year = year.or(parsed.year);
        let cleaned_input = {
            let from_parsed = clean_release_title(&parsed.title);
            if !from_parsed.is_empty() && from_parsed.chars().any(|c| c.is_alphabetic()) {
                from_parsed
            } else {
                clean_release_title(trimmed)
            }
        };
        if cleaned_input.is_empty() || !cleaned_input.chars().any(|c| c.is_alphabetic()) {
            return Ok(None);
        }
        let norm_primary = normalize_title_for_compare(&cleaned_input);
        if norm_primary.is_empty() {
            return Ok(None);
        }
        let target_titles = vec![norm_primary];
        let candidates = self
            .search_catalog(CinemetaMediaType::Movie, &cleaned_input)
            .await?;
        let Some(best_scored) =
            score_best_cinemeta_candidate(&candidates, &target_titles, eff_year)
        else {
            return Ok(None);
        };
        if best_scored.title_score < 65 {
            return Ok(None);
        }
        let info = ReleaseInfo {
            raw: trimmed.to_string(),
            title: cleaned_input,
            year: eff_year,
            season: None,
            episode: None,
            episode_end: None,
            resolution: None,
            source: None,
            video_codec: None,
            audio_codec: None,
            hdr: Vec::new(),
            release_group: None,
            imdb_id: None,
            is_anime: false,
        };
        Ok(pick_best_cinemeta_match(candidates, &info))
    }
}

/// Result of [`CinemetaClient::resolve_series_by_name_with_candidates`].
#[derive(Debug, Clone, Default)]
pub struct CinemetaSeriesLookup {
    pub matched: Option<CinemetaMeta>,
    pub raw_candidates: Vec<CinemetaMeta>,
}

struct ScoredCinemetaCandidate {
    meta: CinemetaMeta,
    title_score: i32,
    total_score: i32,
    exact_year_match: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum YearMatchKind {
    None,
    InRange,
    Exact,
}

fn score_best_cinemeta_candidate(
    candidates: &[CinemetaMeta],
    target_titles: &[String],
    target_year: Option<u32>,
) -> Option<ScoredCinemetaCandidate> {
    use std::cmp::Reverse;

    candidates
        .iter()
        .enumerate()
        .map(|(idx, meta)| {
            let meta_norm = normalize_title_for_compare(&meta.name);
            let title_score = target_titles
                .iter()
                .map(|target| score_normalized_title(&meta_norm, target))
                .max()
                .unwrap_or(0);

            let year_kind = target_year
                .map(|y| meta_year_match_kind(meta, y))
                .unwrap_or(YearMatchKind::None);
            let year_bonus = match year_kind {
                YearMatchKind::Exact => 60,
                YearMatchKind::InRange => 40,
                YearMatchKind::None => 0,
            };
            let imdb_bonus = if meta.id.starts_with("tt") { 10 } else { 0 };
            let total_score = title_score + year_bonus + imdb_bonus;

            (
                idx,
                ScoredCinemetaCandidate {
                    meta: meta.clone(),
                    title_score,
                    total_score,
                    exact_year_match: year_kind == YearMatchKind::Exact,
                },
            )
        })
        .max_by_key(|(idx, scored)| (scored.total_score, scored.title_score, Reverse(*idx)))
        .map(|(_, scored)| scored)
}

fn score_normalized_title(meta_norm: &str, target_norm: &str) -> i32 {
    if meta_norm.is_empty() || target_norm.is_empty() {
        return 0;
    }
    if meta_norm == target_norm {
        return 100;
    }
    let meta_no_art = strip_leading_article(meta_norm);
    let target_no_art = strip_leading_article(target_norm);
    if !meta_no_art.is_empty() && meta_no_art == target_no_art {
        return 90;
    }

    let (shorter, longer) = if meta_norm.len() <= target_norm.len() {
        (meta_norm, target_norm)
    } else {
        (target_norm, meta_norm)
    };

    if is_word_bounded_substring(shorter, longer) {
        let ratio_pct = shorter.len().saturating_mul(100) / longer.len().max(1);
        if ratio_pct >= 65 {
            return 70;
        }
        if ratio_pct >= 45 {
            return 45;
        }
        return 35;
    }

    if longer.contains(shorter) {
        return 15;
    }
    0
}

fn strip_leading_article(s: &str) -> &str {
    for prefix in ["the ", "a ", "an "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    s
}

fn is_word_bounded_substring(needle: &str, haystack: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(needle) {
        let start = offset + pos;
        let end = start + needle.len();
        let before_ok = start == 0 || bytes[start - 1] == b' ';
        let after_ok = end == bytes.len() || bytes[end] == b' ';
        if before_ok && after_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn meta_year_match_kind(meta: &CinemetaMeta, target_year: u32) -> YearMatchKind {
    if meta.year == Some(target_year) {
        return YearMatchKind::Exact;
    }
    let Some(rel) = &meta.release_info else {
        return YearMatchKind::None;
    };

    static FOUR_DIGIT_YEAR_RE: OnceLock<Regex> = OnceLock::new();
    let re = FOUR_DIGIT_YEAR_RE
        .get_or_init(|| Regex::new(r"\b((?:19|20)\d{2})\b").expect("valid 4-digit year regex"));
    let years: Vec<u32> = re
        .captures_iter(rel)
        .filter_map(|c| c.get(1)?.as_str().parse::<u32>().ok())
        .collect();

    if let Some(&first_year) = years.first() {
        if first_year == target_year {
            return YearMatchKind::Exact;
        }
        if let Some(&second_year) = years.get(1) {
            if target_year >= first_year && target_year <= second_year {
                return YearMatchKind::InRange;
            }
        } else if (rel.trim_end().ends_with('-') || rel.trim_end().ends_with('–'))
            && target_year >= first_year
        {
            return YearMatchKind::InRange;
        }
    }
    YearMatchKind::None
}

pub(crate) fn encode_path_param(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            b' ' => out.push_str("%20"),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn pick_best_cinemeta_match(
    candidates: Vec<CinemetaMeta>,
    info: &ReleaseInfo,
) -> Option<CinemetaMeta> {
    use std::cmp::Reverse;

    let target_title = normalize_title_for_compare(&info.title);

    candidates
        .into_iter()
        .enumerate()
        .max_by_key(|(idx, meta)| {
            let mut score: i32 = 0;
            let meta_title = normalize_title_for_compare(&meta.name);
            if meta_title == target_title {
                score += 100;
            } else if meta_title.contains(&target_title) || target_title.contains(&meta_title) {
                score += 40;
            }

            if let Some(target_year) = info.year {
                if meta_matches_year(meta, target_year) {
                    score += 60;
                }
            }

            if meta.id.starts_with("tt") {
                score += 10;
            }
            (score, Reverse(*idx))
        })
        .map(|(_, meta)| meta)
}

fn normalize_title_for_compare(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn normalize_fuzzy_title(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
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

fn edit_distance(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.is_empty() {
        return b_chars.len();
    }
    if b_chars.is_empty() {
        return a_chars.len();
    }
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0usize; b_chars.len() + 1];
    for (i, ca) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b_chars.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b_chars.len()]
}

fn fuzzy_tokens_match(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let a_len = a.chars().count();
    let b_len = b.chars().count();
    if a_len >= 5 && b_len >= 5 {
        let prefix = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
        if prefix >= 5 {
            return true;
        }
    }
    if a_len >= 4 && b_len >= 4 {
        let max_len = a_len.max(b_len);
        let min_len = a_len.min(b_len);
        if max_len.saturating_sub(min_len) <= 2 {
            let dist = edit_distance(a, b);
            let allowed = if max_len >= 8 { 2 } else { 1 };
            if dist <= allowed {
                return true;
            }
        }
    }
    false
}

/// Scores two series/anime titles using normalized comparison plus bounded edit-distance
/// token matching (handling romaji spelling variants like `Tempal` vs `Temppal`).
#[must_use]
pub fn fuzzy_series_title_score(candidate_name: &str, query_title: &str) -> i32 {
    let cand_norm = normalize_fuzzy_title(candidate_name);
    let query_norm = normalize_fuzzy_title(query_title);
    if cand_norm.is_empty() || query_norm.is_empty() {
        return 0;
    }

    let base = score_normalized_title(&cand_norm, &query_norm);
    if base >= 70 {
        return base;
    }

    let q_tokens: Vec<&str> = query_norm.split_whitespace().collect();
    let c_tokens: Vec<&str> = cand_norm.split_whitespace().collect();
    if q_tokens.is_empty() || c_tokens.is_empty() {
        return 0;
    }

    let mut matched_q_chars = 0usize;
    let mut total_q_chars = 0usize;
    let mut matched_content_tokens = 0usize;
    for qt in &q_tokens {
        let q_len = qt.chars().count();
        total_q_chars += q_len;
        if c_tokens.iter().any(|ct| fuzzy_tokens_match(qt, ct)) {
            matched_q_chars += q_len;
            if q_len >= 4 {
                matched_content_tokens += 1;
            }
        }
    }

    let mut matched_c_chars = 0usize;
    let mut total_c_chars = 0usize;
    for ct in &c_tokens {
        let c_len = ct.chars().count();
        total_c_chars += c_len;
        if q_tokens.iter().any(|qt| fuzzy_tokens_match(ct, qt)) {
            matched_c_chars += c_len;
        }
    }

    let has_content_tokens = q_tokens.iter().any(|t| t.chars().count() >= 4)
        || c_tokens.iter().any(|t| t.chars().count() >= 4);
    if has_content_tokens && matched_content_tokens == 0 {
        return 0;
    }

    let q_cov = matched_q_chars.saturating_mul(100) / total_q_chars.max(1);
    let c_cov = matched_c_chars.saturating_mul(100) / total_c_chars.max(1);

    if q_cov >= 80 && c_cov >= 80 {
        85.max(base)
    } else if q_cov >= 68 && c_cov >= 68 {
        70.max(base)
    } else if q_cov >= 55 && c_cov >= 55 && matched_content_tokens >= 2 {
        60.max(base)
    } else {
        0
    }
}

fn meta_matches_year(meta: &CinemetaMeta, target_year: u32) -> bool {
    if meta.year == Some(target_year) {
        return true;
    }
    if let Some(rel) = &meta.release_info {
        let target_str = target_year.to_string();
        if rel.contains(&target_str) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn parses_stremio_m3u_with_local_and_debrid_streams_and_headers() {
        let m3u = r#"#EXTM3U
#EXTINF:-1 imdb-id="tt0903747" group-title="Series",Breaking.Bad.S01E05.1080p.BluRay.x264-GROUP
#EXTVLCOPT:http-user-agent=Stremio/5.0
#EXTVLCOPT:http-referrer=https://web.stremio.com/
#EXTHTTP:{"Cookie":"session=abc123","Authorization":"Bearer tok"}
http://127.0.0.1:11470/0123456789abcdef0123456789abcdef01234567/2
#EXTINF:7320,Dune Part Two (2024)
https://download.real-debrid.com/d/XYZ/Dune.Part.Two.2024.2160p.WEB-DL.DDP5.1.Atmos.DV.HEVC-FLUX.mkv|User-Agent=FloatPlay%2F1.0&Referer=https%3A%2F%2Freal-debrid.com%2F
"#;

        let items = parse_stremio_m3u(m3u).unwrap();
        assert_eq!(items.len(), 2);

        let first = &items[0];
        assert!(first.is_stremio_local_stream);
        assert_eq!(
            first.info_hash.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        assert_eq!(first.file_index, Some(2));
        assert_eq!(first.payload.imdb_id.as_deref(), Some("tt0903747"));
        assert_eq!(first.payload.season, Some(1));
        assert_eq!(first.payload.episode, Some(5));
        assert_eq!(first.payload.source_origin.as_deref(), Some("stremio-m3u"));
        let hdrs = first.payload.headers.as_ref().unwrap();
        assert_eq!(
            hdrs.get("User-Agent").map(String::as_str),
            Some("Stremio/5.0")
        );
        assert_eq!(
            hdrs.get("Referer").map(String::as_str),
            Some("https://web.stremio.com/")
        );
        assert_eq!(
            hdrs.get("Cookie").map(String::as_str),
            Some("session=abc123")
        );
        assert_eq!(
            hdrs.get("Authorization").map(String::as_str),
            Some("Bearer tok")
        );

        let second = &items[1];
        assert!(!second.is_stremio_local_stream);
        assert_eq!(second.duration_sec, Some(7320.0));
        assert_eq!(
            second.payload.url,
            "https://download.real-debrid.com/d/XYZ/Dune.Part.Two.2024.2160p.WEB-DL.DDP5.1.Atmos.DV.HEVC-FLUX.mkv"
        );
        let second_hdrs = second.payload.headers.as_ref().unwrap();
        assert_eq!(
            second_hdrs.get("User-Agent").map(String::as_str),
            Some("FloatPlay/1.0")
        );
        assert_eq!(
            second_hdrs.get("Referer").map(String::as_str),
            Some("https://real-debrid.com/")
        );
        let rel = second.release_info.as_ref().unwrap();
        assert_eq!(rel.year, Some(2024));
        assert_eq!(rel.resolution.as_deref(), Some("2160p"));
        assert_eq!(rel.video_codec.as_deref(), Some("HEVC"));
    }

    #[test]
    fn rejects_hls_media_playlist() {
        let hls = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:6\n#EXTINF:6.0,\nseg0.ts\n";
        assert!(is_hls_media_playlist(hls));
        assert!(parse_stremio_m3u(hls).is_err());
    }

    #[test]
    fn parses_tv_movie_anime_and_year_in_title_releases() {
        let tv = parse_release_info("Breaking.Bad.S01E05.1080p.BluRay.x264-GROUP.mkv");
        assert_eq!(tv.title, "Breaking Bad");
        assert_eq!(tv.season, Some(1));
        assert_eq!(tv.episode, Some(5));
        assert_eq!(tv.resolution.as_deref(), Some("1080p"));
        assert_eq!(tv.source.as_deref(), Some("BluRay"));
        assert_eq!(tv.video_codec.as_deref(), Some("x264"));
        assert_eq!(tv.release_group.as_deref(), Some("GROUP"));
        assert!(!tv.is_anime);

        let movie =
            parse_release_info("Blade.Runner.2049.2017.2160p.UHD.BluRay.x265.10bit.HDR.mkv");
        assert_eq!(movie.title, "Blade Runner 2049");
        assert_eq!(movie.year, Some(2017));
        assert_eq!(movie.resolution.as_deref(), Some("2160p"));
        assert_eq!(movie.video_codec.as_deref(), Some("x265"));
        assert!(movie.hdr.iter().any(|h| h == "HDR"));

        let anime =
            parse_release_info("[SubsPlease] Sousou no Frieren - 28 (1080p) [ABCDEF12].mkv");
        assert_eq!(anime.title, "Sousou no Frieren");
        assert_eq!(anime.episode, Some(28));
        assert_eq!(anime.season, None);
        assert_eq!(anime.resolution.as_deref(), Some("1080p"));
        assert_eq!(anime.release_group.as_deref(), Some("SubsPlease"));
        assert!(anime.is_anime);

        let anime_s2 =
            parse_release_info("[Judas] Jujutsu Kaisen (Season 2) - 17 [1080p][HEVC].mkv");
        assert_eq!(anime_s2.title, "Jujutsu Kaisen");
        assert_eq!(anime_s2.season, Some(2));
        assert_eq!(anime_s2.episode, Some(17));
        assert_eq!(anime_s2.video_codec.as_deref(), Some("HEVC"));
    }

    #[tokio::test]
    async fn cinemeta_resolves_imdb_id_for_series_and_movies() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if idx == 0 {
                    assert!(req.contains("/catalog/series/top/search=Breaking%20Bad.json"));
                    r#"{"metas":[{"id":"tt0903747","type":"series","name":"Breaking Bad","releaseInfo":"2008-2013","imdbRating":"9.5"}]}"#
                } else {
                    assert!(req.contains("/meta/movie/tt15239678.json"));
                    r#"{"meta":{"id":"tt15239678","type":"movie","name":"Dune: Part Two","releaseInfo":"2024","year":2024}}"#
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

        let client = CinemetaClient::with_base_url(format!("http://{addr}")).unwrap();
        let tv = parse_release_info("Breaking.Bad.S01E01.1080p.mkv");
        let resolved = client.resolve_imdb_id(&tv).await.unwrap().unwrap();
        assert_eq!(resolved.id, "tt0903747");
        assert_eq!(resolved.name, "Breaking Bad");

        let meta = client
            .get_meta(CinemetaMediaType::Movie, "tt15239678")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(meta.year, Some(2024));
    }

    #[test]
    fn parse_stremio_local_url_extracts_hash_and_file_index() {
        let (is_local, hash, idx) = parse_stremio_local_url(
            "http://127.0.0.1:11470/0123456789abcdef0123456789abcdef01234567/3",
        );
        assert!(is_local);
        assert_eq!(
            hash.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        assert_eq!(idx, Some(3));

        let (not_local, _, _) = parse_stremio_local_url("https://example.com/video.mp4");
        assert!(!not_local);
    }

    #[tokio::test]
    async fn cinemeta_fetch_series_meta_parses_episodes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.contains("/meta/series/tt0944947.json"));
            let body = r#"{"meta":{"id":"tt0944947","name":"Game of Thrones","poster":"https://img.example/poster.jpg","videos":[{"id":"tt0944947:1:1","season":1,"episode":1,"name":"Winter Is Coming","overview":"Pilot","thumbnail":"https://img.example/s01e01.jpg","released":"2011-04-17T00:00:00.000Z"}]}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        });

        let client = CinemetaClient::with_base_url(format!("http://{addr}")).unwrap();
        let meta = client
            .fetch_series_meta("tt0944947")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(meta.id, "tt0944947");
        assert_eq!(meta.name, "Game of Thrones");
        assert_eq!(meta.videos.len(), 1);
        assert_eq!(meta.videos[0].season, 1);
        assert_eq!(meta.videos[0].episode, 1);
        assert_eq!(meta.videos[0].title.as_deref(), Some("Winter Is Coming"));
        assert_eq!(meta.videos[0].overview.as_deref(), Some("Pilot"));
    }

    #[test]
    fn parses_multiline_torrentio_stream_titles() {
        let info = parse_release_info(
            "Torrentio\n4k DV | HDR\nGame.of.Thrones.S01E02.1080p.WEB-DL.mkv\n👤 118 💾 4.2 GB",
        );
        assert_eq!(info.season, Some(1));
        assert_eq!(info.episode, Some(2));
        assert_eq!(info.title, "Game of Thrones");

        let pack_info = parse_release_info(
            "Game Of Thrones Seasons 1+2\nSeason 1/1/S01E01 - Winter Is Coming.avi\n👤 9 💾 550 MB",
        );
        assert_eq!(pack_info.season, Some(1));
        assert_eq!(pack_info.episode, Some(1));
        assert!(pack_info.title.contains("Game Of Thrones"));

        let folder_ep = parse_release_info("Breaking Bad Complete/Season 4/12.mkv");
        assert_eq!(folder_ep.title, "Breaking Bad");
        assert_eq!(folder_ep.season, Some(4));
        assert_eq!(folder_ep.episode, Some(12));

        let pt_ep = parse_release_info("Game.of.Thrones.T04E12.1080p.Dublado.mkv");
        assert_eq!(pt_ep.title, "Game of Thrones");
        assert_eq!(pt_ep.season, Some(4));
        assert_eq!(pt_ep.episode, Some(12));
    }

    #[tokio::test]
    async fn cinemeta_ignores_numeric_only_file_index_hints() {
        let client = CinemetaClient::with_base_url("http://127.0.0.1:9").unwrap();
        let numeric = parse_release_info("64");
        let resolved = client.resolve_imdb_id(&numeric).await.unwrap();
        assert!(resolved.is_none());
    }

    #[test]
    fn cinemeta_series_meta_preserves_episodes_with_both_episode_and_number_and_title_and_name() {
        let payload = r#"{
            "id": "tt0944947",
            "name": "Game of Thrones",
            "poster": "https://img.example/poster.jpg",
            "videos": [
                {
                    "id": "tt0944947:1:1",
                    "season": 1,
                    "episode": 1,
                    "number": 1,
                    "title": "Winter Is Coming",
                    "name": "Winter Is Coming (Alt)",
                    "overview": "Primary overview",
                    "description": "Secondary description",
                    "thumbnail": "https://img.example/s01e01.jpg",
                    "released": "2011-04-17T00:00:00.000Z"
                },
                {
                    "id": "tt0944947:1:2",
                    "season": 1,
                    "episode": null,
                    "number": 2,
                    "title": "",
                    "name": "The Kingsroad",
                    "overview": "",
                    "description": "Journey south"
                },
                {
                    "id": "tt0944947:1:3",
                    "season": 0,
                    "episode": 0,
                    "name": "Lord Snow"
                },
                {
                    "id": "kitsu:12345:7",
                    "name": "Kitsu Ep 7"
                },
                {
                    "id": "tt0944947:0:1",
                    "season": 0,
                    "episode": 1,
                    "name": "Special Feature"
                },
                null
            ]
        }"#;

        let meta: CinemetaSeriesMeta = serde_json::from_str(payload).unwrap();
        assert_eq!(meta.videos.len(), 5);

        assert_eq!(meta.videos[0].season, 1);
        assert_eq!(meta.videos[0].episode, 1);
        assert_eq!(meta.videos[0].title.as_deref(), Some("Winter Is Coming"));
        assert_eq!(meta.videos[0].overview.as_deref(), Some("Primary overview"));

        assert_eq!(meta.videos[1].season, 1);
        assert_eq!(meta.videos[1].episode, 2);
        assert_eq!(meta.videos[1].title.as_deref(), Some("The Kingsroad"));
        assert_eq!(meta.videos[1].overview.as_deref(), Some("Journey south"));

        assert_eq!(meta.videos[2].season, 1);
        assert_eq!(meta.videos[2].episode, 3);
        assert_eq!(meta.videos[2].title.as_deref(), Some("Lord Snow"));

        assert_eq!(meta.videos[3].season, 1);
        assert_eq!(meta.videos[3].episode, 7);
        assert_eq!(meta.videos[3].title.as_deref(), Some("Kitsu Ep 7"));

        assert_eq!(meta.videos[4].season, 0);
        assert_eq!(meta.videos[4].episode, 1);
        assert_eq!(meta.videos[4].title.as_deref(), Some("Special Feature"));

        // Direct CinemetaEpisode serialize -> deserialize round-trip.
        let serialized = serde_json::to_string(&meta.videos[0]).unwrap();
        let roundtripped: CinemetaEpisode = serde_json::from_str(&serialized).unwrap();
        assert_eq!(roundtripped, meta.videos[0]);
    }

    #[test]
    fn cinemeta_meta_and_series_meta_deserialize_optional_background() {
        let series_with_bg: CinemetaSeriesMeta = serde_json::from_str(
            r#"{
                "id": "tt0903747",
                "name": "Breaking Bad",
                "poster": "https://images.metahub.space/poster/medium/tt0903747/img",
                "background": "https://images.metahub.space/background/medium/tt0903747/img",
                "videos": []
            }"#,
        )
        .unwrap();
        assert_eq!(
            series_with_bg.background.as_deref(),
            Some("https://images.metahub.space/background/medium/tt0903747/img")
        );

        let series_without_bg: CinemetaSeriesMeta =
            serde_json::from_str(r#"{"id":"tt0903747","name":"Breaking Bad"}"#).unwrap();
        assert_eq!(series_without_bg.background, None);

        let movie_with_bg: CinemetaMeta = serde_json::from_str(
            r#"{
                "id": "tt15239678",
                "type": "movie",
                "name": "Dune: Part Two",
                "poster": "https://images.metahub.space/poster/medium/tt15239678/img",
                "background": "https://images.metahub.space/background/medium/tt15239678/img"
            }"#,
        )
        .unwrap();
        assert_eq!(
            movie_with_bg.background.as_deref(),
            Some("https://images.metahub.space/background/medium/tt15239678/img")
        );

        let movie_without_bg: CinemetaMeta =
            serde_json::from_str(r#"{"id":"tt15239678","type":"movie","name":"Dune: Part Two"}"#)
                .unwrap();
        assert_eq!(movie_without_bg.background, None);
    }

    #[test]
    fn parse_stremio_video_id_supports_imdb_kitsu_tmdb_and_rejects_invalid() {
        assert_eq!(
            parse_stremio_video_id("tt1234567:1:2"),
            Some(("tt1234567".to_string(), 1, 2))
        );
        assert_eq!(
            parse_stremio_video_id("TT0903747:02:10"),
            Some(("tt0903747".to_string(), 2, 10))
        );
        assert_eq!(
            parse_stremio_video_id("kitsu:12345:1:2"),
            Some(("kitsu:12345".to_string(), 1, 2))
        );
        assert_eq!(
            parse_stremio_video_id("kitsu:12345:2"),
            Some(("kitsu:12345".to_string(), 1, 2))
        );
        assert_eq!(
            parse_stremio_video_id("KITSU:999:14"),
            Some(("kitsu:999".to_string(), 1, 14))
        );
        assert_eq!(
            parse_stremio_video_id("tmdb:1396:3:4"),
            Some(("tmdb:1396".to_string(), 3, 4))
        );
        assert_eq!(
            parse_stremio_video_id("tt0944947:0:1"),
            Some(("tt0944947".to_string(), 0, 1))
        );

        assert_eq!(parse_stremio_video_id(""), None);
        assert_eq!(parse_stremio_video_id("tt1234567"), None);
        assert_eq!(parse_stremio_video_id("kitsu:12345"), None);
        assert_eq!(parse_stremio_video_id("tmdb:1396:4"), None);
        assert_eq!(parse_stremio_video_id("kitsu::2"), None);
        assert_eq!(parse_stremio_video_id(":1:2"), None);
        assert_eq!(parse_stremio_video_id("tt1234567:a:b"), None);
    }

    #[test]
    fn extract_stream_url_hints_extracts_ids_and_clean_candidates() {
        let debrid = extract_stream_url_hints(
            "https://download.real-debrid.com/d/XY7Z98AB12CD/Game.of.Thrones.S01E02.1080p.WEB-DL.mkv?token=secret#t=15",
        );
        assert_eq!(debrid.imdb_id, None);
        assert_eq!(debrid.series_id, None);
        assert_eq!(
            debrid.candidates,
            vec!["Game.of.Thrones.S01E02.1080p.WEB-DL.mkv"]
        );
        let parsed = parse_release_info(&debrid.candidates[0]);
        assert_eq!(parsed.title, "Game of Thrones");
        assert_eq!(parsed.season, Some(1));
        assert_eq!(parsed.episode, Some(2));

        let nested = extract_stream_url_hints(
            "https://cdn.example/dl/A1B2C3D4E5F6/Breaking%20Bad/Season%201/02.mkv?expires=999",
        );
        assert_eq!(nested.candidates[0], "Breaking Bad/Season 1/02.mkv");
        assert!(nested.candidates.iter().any(|c| c == "Breaking Bad"));
        let nested_rel = parse_release_info(&nested.candidates[0]);
        assert_eq!(nested_rel.title, "Breaking Bad");
        assert_eq!(nested_rel.season, Some(1));
        assert_eq!(nested_rel.episode, Some(2));

        let with_imdb = extract_stream_url_hints(
            "https://cdn.example/stream/tt0903747/Breaking%20Bad/Season%201/03.mkv?sig=1",
        );
        assert_eq!(with_imdb.imdb_id.as_deref(), Some("tt0903747"));
        assert_eq!(with_imdb.series_id.as_deref(), Some("tt0903747"));
        assert_eq!(with_imdb.candidates[0], "Breaking Bad/Season 1/03.mkv");

        let with_kitsu_path = extract_stream_url_hints(
            "https://cdn.example/anime/kitsu%3A12345/Frieren.S01E05.1080p.mkv",
        );
        assert_eq!(with_kitsu_path.imdb_id, None);
        assert_eq!(with_kitsu_path.series_id.as_deref(), Some("kitsu:12345"));
        assert_eq!(with_kitsu_path.candidates, vec!["Frieren.S01E05.1080p.mkv"]);

        let with_kitsu_query =
            extract_stream_url_hints("https://cdn.example/play?id=kitsu:5555:4&token=abc");
        assert_eq!(with_kitsu_query.imdb_id, None);
        assert_eq!(with_kitsu_query.series_id.as_deref(), Some("kitsu:5555"));
        assert!(with_kitsu_query.candidates.is_empty());

        let generic_tail =
            extract_stream_url_hints("https://cdn.example/watch/Dark/index.m3u8?auth=xyz");
        assert_eq!(generic_tail.candidates, vec!["Dark"]);

        let numeric_tail = extract_stream_url_hints("https://cdn.example/series/The.Bear/123456");
        assert_eq!(numeric_tail.candidates, vec!["The.Bear"]);

        let opaque_local = extract_stream_url_hints(
            "http://127.0.0.1:11470/0123456789abcdef0123456789abcdef01234567/0",
        );
        assert!(opaque_local.candidates.is_empty());

        let opaque_cdn =
            extract_stream_url_hints("https://cdn.example/stream/987654/video.mp4?token=abc");
        assert!(opaque_cdn.candidates.is_empty());
    }

    #[tokio::test]
    async fn cinemeta_resolve_series_by_name_resolves_pack_titles_and_guards_movies() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);

                let body = if req.contains(
                    "/catalog/series/top/search=Breaking%20Bad%20Complete%20Series%201080p.json",
                ) {
                    r#"{"metas":[]}"#
                } else if req.contains("/catalog/series/top/search=Breaking%20Bad.json") {
                    r#"{"metas":[{"id":"tt0903747","type":"series","name":"Breaking Bad","releaseInfo":"2008-2013"}]}"#
                } else if req.contains("/catalog/series/top/search=Dune%20Part%20Two.json") {
                    r#"{"metas":[{"id":"tt9999991","type":"series","name":"Dune: Part Two","releaseInfo":"2019"}]}"#
                } else if req.contains("/catalog/movie/top/search=Dune%20Part%20Two.json") {
                    r#"{"metas":[{"id":"tt15239678","type":"movie","name":"Dune: Part Two","releaseInfo":"2024","year":2024}]}"#
                } else if req.contains("/catalog/series/top/search=Dark.json") {
                    r#"{"metas":[{"id":"tt4159076","type":"series","name":"Dark Matter","releaseInfo":"2015-2017"}]}"#
                } else if req.contains("/catalog/series/top/search=The%20Last%20of%20Us.json") {
                    r#"{"metas":[{"id":"tt3581920","type":"series","name":"The Last of Us","releaseInfo":"2023-"}]}"#
                } else {
                    r#"{"metas":[]}"#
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

        let client = CinemetaClient::with_base_url(format!("http://{addr}")).unwrap();

        // 1. Direct name resolution without episode hint.
        let bb = client
            .resolve_series_by_name("Breaking Bad", None, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(bb.id, "tt0903747");

        // 2. Pack-noise stripping fallback.
        let bb_pack = client
            .resolve_series_by_name("Breaking Bad Complete Series 1080p", None, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(bb_pack.id, "tt0903747");

        // 3. Movie guard: exact movie match with year outscores series when !has_episode_hint.
        let movie_guarded = client
            .resolve_series_by_name("Dune Part Two", Some(2024), false)
            .await
            .unwrap();
        assert!(movie_guarded.is_none());

        // 4. Rejects weak substring noise ("Dark" vs "Dark Matter") when !has_episode_hint.
        let noisy = client
            .resolve_series_by_name("Dark", None, false)
            .await
            .unwrap();
        assert!(noisy.is_none());

        // 5. Series with exact title + year passes movie guard.
        let tlou = client
            .resolve_series_by_name("The Last of Us", Some(2023), false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tlou.id, "tt3581920");
    }

    #[tokio::test]
    async fn cinemeta_resolve_movie_by_name_matches_year_and_rejects_noise() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);

                let body = if req.contains("/catalog/movie/top/search=Dune%20Part%20Two.json") {
                    r#"{"metas":[{"id":"tt9990001","type":"movie","name":"Dune Part Two","releaseInfo":"2020"},{"id":"tt15239678","type":"movie","name":"Dune: Part Two","releaseInfo":"2024","year":2024}]}"#
                } else if req.contains("/catalog/movie/top/search=Dark.json") {
                    r#"{"metas":[{"id":"tt4159076","type":"movie","name":"Dark Phoenix","releaseInfo":"2019"}]}"#
                } else {
                    r#"{"metas":[]}"#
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

        let client = CinemetaClient::with_base_url(format!("http://{addr}")).unwrap();
        let matched = client
            .resolve_movie_by_name("Dune Part Two 2024 1080p BluRay", Some(2024))
            .await
            .unwrap()
            .expect("expected Dune: Part Two");
        assert_eq!(matched.id, "tt15239678");

        let noisy = client.resolve_movie_by_name("Dark", None).await.unwrap();
        assert!(noisy.is_none());
    }

    #[tokio::test]
    async fn fuzzy_title_and_cinemeta_candidates_expose_romaji_mismatch_without_breaking_guards() {
        assert!(
            fuzzy_series_title_score("Temppal: Item no Chikara", "Tempal - Item no Chikara") >= 80
        );
        assert_eq!(fuzzy_series_title_score("Dark Matter", "Dark"), 0);
        assert_eq!(
            fuzzy_series_title_score("Chikara Bashi", "Tempal - Item no Chikara"),
            0
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.contains("/catalog/series/top/search=Tempal"));
            let body = r#"{"metas":[{"id":"tt43691353","imdb_id":"tt43691353","type":"series","name":"Overgeared","releaseInfo":"2026"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        });

        let client = CinemetaClient::with_base_url(format!("http://{addr}")).unwrap();
        let lookup = client
            .resolve_series_by_name_with_candidates("Tempal - Item no Chikara", None, true)
            .await
            .unwrap();
        assert!(lookup.matched.is_none());
        assert_eq!(lookup.raw_candidates.len(), 1);
        assert_eq!(lookup.raw_candidates[0].id, "tt43691353");
        assert_eq!(lookup.raw_candidates[0].name, "Overgeared");
    }
}
