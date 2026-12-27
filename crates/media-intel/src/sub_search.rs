//! Subtitle text decoding, cue parsing (`.srt`, `.vtt`, `.ass`/`.ssa`), and dialogue search.

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// Default maximum number of matching dialogue hits returned by [`search_subtitle_cues`].
pub const MAX_SUBTITLE_SEARCH_HITS: usize = 50;

/// Single timed dialogue cue extracted from a subtitle file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleCue {
    pub start_sec: f64,
    pub end_sec: f64,
    pub text: String,
}

/// Matching dialogue search result ready for UI display and click-to-seek.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleSearchHit {
    pub index: usize,
    pub start_sec: f64,
    pub end_sec: f64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_label: Option<String>,
}

/// Response returned to the desktop UI for subtitle dialogue search.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleSearchResult {
    pub searchable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_label: Option<String>,
    pub total_cues: usize,
    pub hits: Vec<SubtitleSearchHit>,
}

impl SubtitleSearchResult {
    /// Builds a non-searchable result explaining why dialogue search is unavailable.
    #[must_use]
    pub fn unavailable(reason: impl Into<String>, track_label: Option<String>) -> Self {
        Self {
            searchable: false,
            reason: Some(reason.into()),
            track_label,
            total_cues: 0,
            hits: Vec::new(),
        }
    }
}

#[inline]
fn cp1252_byte_to_char(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        0x81 | 0x8D | 0x8F | 0x90 | 0x9D => '\u{FFFD}',
        other => char::from(other),
    }
}

fn decode_cp1252(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        out.push(cp1252_byte_to_char(b));
    }
    out
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    let (chunks, _) = bytes.as_chunks::<2>();
    for pair in chunks {
        let u = if little_endian {
            u16::from_le_bytes(*pair)
        } else {
            u16::from_be_bytes(*pair)
        };
        units.push(u);
    }
    let decoded = String::from_utf16_lossy(&units);
    decoded.trim_start_matches('\u{FEFF}').to_string()
}

/// Decodes raw subtitle bytes (UTF-8, UTF-8 BOM, UTF-16 LE/BE, or CP1252/Latin-1) into UTF-8.
#[must_use]
pub fn decode_subtitle_bytes_to_utf8(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        let rest = &bytes[3..];
        return match std::str::from_utf8(rest) {
            Ok(s) => s.to_string(),
            Err(_) => decode_cp1252(rest),
        };
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&bytes[2..], true);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&bytes[2..], false);
    }
    // Heuristic for BOM-less UTF-16 when alternating NUL bytes clearly dominate.
    if bytes.len() >= 4 && bytes.len().is_multiple_of(2) {
        let sample_len = bytes.len().min(64);
        let pairs = sample_len / 2;
        let even_zeros = (0..pairs).filter(|&i| bytes[i * 2] == 0).count();
        let odd_zeros = (0..pairs).filter(|&i| bytes[i * 2 + 1] == 0).count();
        if odd_zeros * 4 >= pairs && even_zeros == 0 {
            return decode_utf16(bytes, true);
        }
        if even_zeros * 4 >= pairs && odd_zeros == 0 {
            return decode_utf16(bytes, false);
        }
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.trim_start_matches('\u{FEFF}').to_string(),
        Err(_) => decode_cp1252(bytes),
    }
}

/// Strips ASS override blocks (`{\...}`), HTML/VTT tags (`<i>`, `<c.yellow>`), and normalizes
/// line breaks (`\N`, `\n`, `\h`) into single spaces for clean dialogue display/matching.
#[must_use]
pub fn clean_subtitle_cue_text(raw: &str) -> String {
    static ASS_TAG_RE: OnceLock<Regex> = OnceLock::new();
    static HTML_TAG_RE: OnceLock<Regex> = OnceLock::new();
    let ass_re = ASS_TAG_RE.get_or_init(|| Regex::new(r"\{[^}]*\}").expect("valid ass tag regex"));
    let html_re =
        HTML_TAG_RE.get_or_init(|| Regex::new(r"</?[A-Za-z][^>]*>").expect("valid html tag regex"));

    let no_ass = ass_re.replace_all(raw, "");
    let replaced_esc = no_ass
        .replace("\\N", " ")
        .replace("\\n", " ")
        .replace("\\h", " ");
    let no_html = html_re.replace_all(&replaced_esc, "");
    no_html
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_timestamp_sec(raw: &str) -> Option<f64> {
    let cleaned = raw.trim().replace(',', ".");
    let parts: Vec<&str> = cleaned.split(':').collect();
    let (h, m, s) = match parts.as_slice() {
        [hh, mm, ss] => (
            hh.parse::<f64>().ok()?,
            mm.parse::<f64>().ok()?,
            ss.parse::<f64>().ok()?,
        ),
        [mm, ss] => (0.0, mm.parse::<f64>().ok()?, ss.parse::<f64>().ok()?),
        _ => return None,
    };
    let total = h * 3600.0 + m * 60.0 + s;
    (total.is_finite() && total >= 0.0).then_some(total)
}

fn parse_timing_arrow_line(line: &str) -> Option<(f64, f64)> {
    let (start_raw, rest) = line.split_once("-->")?;
    let start_sec = parse_timestamp_sec(start_raw)?;
    let end_token = rest.split_whitespace().next()?;
    let end_sec = parse_timestamp_sec(end_token)?;
    Some((start_sec, end_sec.max(start_sec)))
}

fn parse_srt_or_vtt_cues(content: &str) -> Vec<SubtitleCue> {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let mut cues = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i].trim();
        if let Some((start_sec, end_sec)) = parse_timing_arrow_line(line) {
            i += 1;
            let mut text_parts = Vec::new();
            while i < lines.len() {
                let body_line = lines[i].trim();
                if body_line.is_empty() {
                    break;
                }
                // Guard against malformed files missing blank lines between cues.
                if parse_timing_arrow_line(body_line).is_some() {
                    break;
                }
                text_parts.push(body_line);
                i += 1;
            }
            let text = clean_subtitle_cue_text(&text_parts.join(" "));
            if !text.is_empty() {
                cues.push(SubtitleCue {
                    start_sec,
                    end_sec,
                    text,
                });
            }
        } else {
            i += 1;
        }
    }

    cues
}

fn parse_ass_or_ssa_cues(content: &str) -> Vec<SubtitleCue> {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let mut in_events = false;
    let mut start_idx: usize = 1;
    let mut end_idx: usize = 2;
    let mut text_idx: usize = 9;
    let mut field_count: usize = 10;
    let mut cues = Vec::new();

    for raw_line in normalized.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_events = line.eq_ignore_ascii_case("[Events]");
            continue;
        }
        if !in_events {
            continue;
        }
        if let Some(fmt_rest) = line.strip_prefix("Format:") {
            let cols: Vec<String> = fmt_rest
                .split(',')
                .map(|c| c.trim().to_ascii_lowercase())
                .collect();
            if !cols.is_empty() {
                field_count = cols.len();
                if let Some(idx) = cols.iter().position(|c| c == "start") {
                    start_idx = idx;
                }
                if let Some(idx) = cols.iter().position(|c| c == "end") {
                    end_idx = idx;
                }
                if let Some(idx) = cols.iter().position(|c| c == "text") {
                    text_idx = idx;
                }
            }
            continue;
        }
        let Some(rest) = line.strip_prefix("Dialogue:") else {
            continue;
        };
        let fields: Vec<&str> = rest.splitn(field_count.max(text_idx + 1), ',').collect();
        if fields.len() <= text_idx {
            continue;
        }
        let (Some(start_sec), Some(end_sec)) = (
            parse_timestamp_sec(fields[start_idx]),
            parse_timestamp_sec(fields[end_idx]),
        ) else {
            continue;
        };
        // Skip vector drawing lines (`{\p1}...`) which contain coordinate commands instead of dialogue.
        let raw_text = fields[text_idx];
        if raw_text.contains("\\p1") {
            continue;
        }
        let text = clean_subtitle_cue_text(raw_text);
        if !text.is_empty() {
            cues.push(SubtitleCue {
                start_sec,
                end_sec: end_sec.max(start_sec),
                text,
            });
        }
    }

    cues.sort_by(|a, b| a.start_sec.total_cmp(&b.start_sec));
    cues
}

/// Parses `.srt`, `.vtt`, or `.ass`/`.ssa` subtitle text into clean timed [`SubtitleCue`] entries.
#[must_use]
pub fn parse_subtitle_cues(content: &str, path_or_ext_hint: Option<&str>) -> Vec<SubtitleCue> {
    let trimmed = content.trim_start_matches('\u{FEFF}');
    let ext_lower = path_or_ext_hint
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let is_ass = ext_lower.ends_with(".ass")
        || ext_lower.ends_with(".ssa")
        || trimmed.contains("[Script Info]")
        || trimmed.contains("[Events]");
    if is_ass {
        parse_ass_or_ssa_cues(trimmed)
    } else {
        parse_srt_or_vtt_cues(trimmed)
    }
}

/// Performs a case-insensitive substring search over `cues`, returning up to `max_hits` hits.
/// An empty/whitespace query returns `hits: []` alongside `total_cues`.
#[must_use]
pub fn search_subtitle_cues(
    cues: &[SubtitleCue],
    query: &str,
    track_id: Option<u64>,
    track_label: Option<String>,
    max_hits: usize,
) -> SubtitleSearchResult {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return SubtitleSearchResult {
            searchable: true,
            reason: None,
            track_label,
            total_cues: cues.len(),
            hits: Vec::new(),
        };
    }

    let cap = max_hits.max(1);
    let mut hits = Vec::new();
    for (index, cue) in cues.iter().enumerate() {
        if cue.text.to_lowercase().contains(&needle) {
            hits.push(SubtitleSearchHit {
                index,
                start_sec: cue.start_sec,
                end_sec: cue.end_sec,
                text: cue.text.clone(),
                track_id,
                track_label: track_label.clone(),
            });
            if hits.len() >= cap {
                break;
            }
        }
    }

    SubtitleSearchResult {
        searchable: true,
        reason: None,
        track_label,
        total_cues: cues.len(),
        hits,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_srt_vtt_and_ass_and_strips_tags() {
        let srt = "\u{FEFF}1\r\n00:00:01,500 --> 00:00:04,200\r\n<i>Hello</i>\r\nWorld!\r\n\r\n2\r\n00:01:05,000 --> 00:01:08,000\r\nSecond &amp; final line\r\n";
        let srt_cues = parse_subtitle_cues(srt, Some("movie.srt"));
        assert_eq!(srt_cues.len(), 2);
        assert!((srt_cues[0].start_sec - 1.5).abs() < 1e-6);
        assert!((srt_cues[0].end_sec - 4.2).abs() < 1e-6);
        assert_eq!(srt_cues[0].text, "Hello World!");
        assert!((srt_cues[1].start_sec - 65.0).abs() < 1e-6);
        assert_eq!(srt_cues[1].text, "Second & final line");

        let vtt = "WEBVTT\n\n00:10.500 --> 00:13.000 align:middle\n<c.yellow>Quick</c> jump\n";
        let vtt_cues = parse_subtitle_cues(vtt, Some("track.vtt"));
        assert_eq!(vtt_cues.len(), 1);
        assert!((vtt_cues[0].start_sec - 10.5).abs() < 1e-6);
        assert_eq!(vtt_cues[0].text, "Quick jump");

        let ass = r#"[Script Info]
Title: Test

[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Dialogue: 0,0:02:03.45,0:02:06.10,Default,,0,0,0,,{\an8\pos(100,20)}Say my\Nname, Walter.
Dialogue: 0,0:02:10.00,0:02:12.00,Drawing,,0,0,0,,{\p1}m 0 0 l 100 100
"#;
        let ass_cues = parse_subtitle_cues(ass, Some("show.ass"));
        assert_eq!(ass_cues.len(), 1);
        assert!((ass_cues[0].start_sec - 123.45).abs() < 1e-2);
        assert_eq!(ass_cues[0].text, "Say my name, Walter.");
    }

    #[test]
    fn searches_case_insensitively_and_caps_hits() {
        let cues = vec![
            SubtitleCue {
                start_sec: 1.0,
                end_sec: 2.0,
                text: "First line with Café".to_string(),
            },
            SubtitleCue {
                start_sec: 5.0,
                end_sec: 6.0,
                text: "Another café moment".to_string(),
            },
            SubtitleCue {
                start_sec: 9.0,
                end_sec: 10.0,
                text: "Third CAFÉ line".to_string(),
            },
        ];

        let blank = search_subtitle_cues(&cues, "   ", Some(1), Some("EN".to_string()), 50);
        assert!(blank.searchable);
        assert_eq!(blank.total_cues, 3);
        assert!(blank.hits.is_empty());

        let found = search_subtitle_cues(&cues, "café", Some(2), Some("EN".to_string()), 2);
        assert_eq!(found.hits.len(), 2);
        assert_eq!(found.hits[0].index, 0);
        assert_eq!(found.hits[1].index, 1);
        assert_eq!(found.hits[0].track_id, Some(2));
        assert_eq!(found.hits[0].track_label.as_deref(), Some("EN"));
    }

    #[test]
    fn decodes_utf16_and_cp1252_subtitle_bytes() {
        let cp1252: Vec<u8> = b"Caf\xe9 \x93hello\x94".to_vec();
        assert_eq!(decode_subtitle_bytes_to_utf8(&cp1252), "Café “hello”");

        let mut utf16_le = vec![0xFF, 0xFE];
        for unit in "Ol\u{00E1}".encode_utf16() {
            utf16_le.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode_subtitle_bytes_to_utf8(&utf16_le), "Olá");
    }
}
