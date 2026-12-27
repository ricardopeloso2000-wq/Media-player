//! Subtitle text decoding, cue parsing (`.srt`, `.vtt`, `.ass`/`.ssa`), and dialogue search.

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// Default maximum number of matching dialogue hits returned by [`search_subtitle_cues`].
pub const MAX_SUBTITLE_SEARCH_HITS: usize = 50;

/// Maximum accepted raw subtitle payload size in bytes (20 MiB).
pub const MAX_SUBTITLE_BYTES: usize = 20 * 1024 * 1024;

/// Maximum number of timed cues extracted from a single subtitle file.
pub const MAX_SUBTITLE_CUES: usize = 50_000;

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
/// Returns an empty string if `bytes.len() > MAX_SUBTITLE_BYTES`.
#[must_use]
pub fn decode_subtitle_bytes_to_utf8(bytes: &[u8]) -> String {
    if bytes.is_empty() || bytes.len() > MAX_SUBTITLE_BYTES {
        return String::new();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, false);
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

fn iter_subtitle_lines(content: &str) -> impl Iterator<Item = &str> {
    content
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .flat_map(|line| line.split('\r'))
}

fn strip_ascii_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let len = prefix.len();
    if s.len() >= len && s.is_char_boundary(len) && s[..len].eq_ignore_ascii_case(prefix) {
        Some(&s[len..])
    } else {
        None
    }
}

fn update_ass_drawing_mode(tag_block: &str, drawing_mode: &mut bool) {
    let bytes = tag_block.as_bytes();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] == b'\\' && bytes[i + 1] == b'p' && bytes[i + 2].is_ascii_digit() {
            let mut j = i + 2;
            let mut scale: u32 = 0;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                scale = scale
                    .saturating_mul(10)
                    .saturating_add(u32::from(bytes[j] - b'0'));
                j += 1;
            }
            *drawing_mode = scale > 0;
            i = j;
        } else {
            i += 1;
        }
    }
}

fn strip_ass_override_and_drawings(raw: &str) -> String {
    static ASS_TAG_RE: OnceLock<Regex> = OnceLock::new();
    let ass_re = ASS_TAG_RE
        .get_or_init(|| Regex::new(r"\{[^}]*\}|\{\\[^}]*$").expect("valid ass tag regex"));

    let mut out = String::with_capacity(raw.len());
    let mut drawing_mode = false;
    let mut last_end = 0usize;

    for m in ass_re.find_iter(raw) {
        if !drawing_mode {
            out.push_str(&raw[last_end..m.start()]);
        }
        update_ass_drawing_mode(m.as_str(), &mut drawing_mode);
        last_end = m.end();
    }
    if !drawing_mode {
        out.push_str(&raw[last_end..]);
    }
    out
}

/// Strips ASS override blocks (`{\...}`), vector drawing segments (`\p1`..`\p9+` until `\p0`),
/// HTML/VTT tags (`<i>`, `<c.yellow>`), YouTube VTT inline timestamps (`<00:00:01.200>`), and
/// normalizes line breaks (`\N`, `\n`, `\h`) into single spaces for clean dialogue display/matching.
#[must_use]
pub fn clean_subtitle_cue_text(raw: &str) -> String {
    static HTML_TAG_RE: OnceLock<Regex> = OnceLock::new();
    let html_re = HTML_TAG_RE.get_or_init(|| {
        Regex::new(r"</?(?:[A-Za-z][^>]*|\d{1,2}:\d{2}(?::\d{2})?(?:[.,]\d{1,6})?)>")
            .expect("valid html tag regex")
    });

    let no_ass = strip_ass_override_and_drawings(raw);
    let replaced_esc = no_ass
        .replace("\\N", " ")
        .replace("\\n", " ")
        .replace("\\h", " ");
    let no_html = html_re.replace_all(&replaced_esc, "");
    no_html
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&#X27;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_ascii_uint(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

fn parse_seconds_component(s: &str) -> Option<f64> {
    if s.is_empty() {
        return None;
    }
    let (int_part, frac_part) = match s.split_once('.').or_else(|| s.split_once(',')) {
        Some((i, f)) => {
            if f.is_empty() || f.len() > 9 || !f.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (i, Some(f))
        }
        None => (s, None),
    };
    let whole = parse_ascii_uint(int_part)?;
    if whole >= 60 {
        return None;
    }
    let frac = match frac_part {
        Some(f) => {
            let val = f.parse::<u64>().ok()? as f64;
            val / 10_f64.powi(f.len() as i32)
        }
        None => 0.0,
    };
    Some(whole as f64 + frac)
}

fn parse_timestamp_sec(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    let mut iter = trimmed.split(':');
    let first = iter.next()?;
    let second = iter.next()?;
    let (h, m, s) = match (iter.next(), iter.next()) {
        (None, None) => (
            0_u64,
            parse_ascii_uint(first)?,
            parse_seconds_component(second)?,
        ),
        (Some(third), None) => (
            parse_ascii_uint(first)?,
            parse_ascii_uint(second)?,
            parse_seconds_component(third)?,
        ),
        _ => return None,
    };
    if m >= 60 || s >= 60.0 {
        return None;
    }
    let total = (h as f64) * 3600.0 + (m as f64) * 60.0 + s;
    (total.is_finite() && total >= 0.0).then_some(total)
}

fn parse_timing_arrow_line(line: &str) -> Option<(f64, f64)> {
    let (start_raw, rest) = line.split_once("-->")?;
    let start_sec = parse_timestamp_sec(start_raw)?;
    let end_token = rest.split_whitespace().next()?;
    let end_sec = parse_timestamp_sec(end_token)?;
    Some((start_sec, end_sec.max(start_sec)))
}

fn is_vtt_metadata_block_header(line: &str) -> bool {
    line == "STYLE"
        || line == "REGION"
        || line == "NOTE"
        || line.starts_with("NOTE ")
        || line.starts_with("NOTE\t")
}

fn parse_srt_or_vtt_cues(content: &str) -> Vec<SubtitleCue> {
    let mut lines = iter_subtitle_lines(content).peekable();
    let mut cues = Vec::new();

    while let Some(raw_line) = lines.next() {
        if cues.len() >= MAX_SUBTITLE_CUES {
            break;
        }
        let line = raw_line.trim();
        if is_vtt_metadata_block_header(line) {
            for meta_line in lines.by_ref() {
                if meta_line.trim().is_empty() {
                    break;
                }
            }
            continue;
        }
        if let Some((start_sec, end_sec)) = parse_timing_arrow_line(line) {
            let mut text_parts = Vec::new();
            while let Some(&next_raw) = lines.peek() {
                let body_line = next_raw.trim();
                if body_line.is_empty() {
                    lines.next();
                    break;
                }
                // Guard against malformed files missing blank lines between cues.
                if parse_timing_arrow_line(body_line).is_some() {
                    break;
                }
                // Skip stray numeric cue index lines immediately before another timing arrow.
                if body_line.bytes().all(|b| b.is_ascii_digit()) {
                    let consumed = lines.next();
                    let next_is_timing = lines
                        .peek()
                        .is_some_and(|after| parse_timing_arrow_line(after.trim()).is_some());
                    if next_is_timing {
                        break;
                    }
                    if let Some(val) = consumed {
                        text_parts.push(val.trim());
                    }
                    continue;
                }
                lines.next();
                text_parts.push(body_line);
            }
            let text = clean_subtitle_cue_text(&text_parts.join(" "));
            if !text.is_empty() {
                cues.push(SubtitleCue {
                    start_sec,
                    end_sec,
                    text,
                });
            }
        }
    }

    cues.sort_by(|a, b| a.start_sec.total_cmp(&b.start_sec));
    cues
}

fn parse_ass_or_ssa_cues(content: &str) -> Vec<SubtitleCue> {
    let mut in_events = false;
    let mut format_cols: Option<(usize, usize, usize, usize)> = None;
    let mut cues = Vec::new();

    for raw_line in iter_subtitle_lines(content) {
        if cues.len() >= MAX_SUBTITLE_CUES {
            break;
        }
        let line = raw_line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_events = line.eq_ignore_ascii_case("[Events]");
            if in_events {
                format_cols = None;
            }
            continue;
        }
        if !in_events {
            continue;
        }
        if let Some(fmt_rest) = strip_ascii_prefix_ignore_case(line, "Format:") {
            let cols: Vec<String> = fmt_rest
                .split(',')
                .map(|c| c.trim().to_ascii_lowercase())
                .collect();
            let start_idx = cols.iter().position(|c| c == "start");
            let end_idx = cols.iter().position(|c| c == "end");
            let text_idx = cols.iter().position(|c| c == "text");
            format_cols = match (start_idx, end_idx, text_idx) {
                (Some(s), Some(e), Some(t)) => Some((cols.len(), s, e, t)),
                _ => None,
            };
            continue;
        }
        let Some(rest) = strip_ascii_prefix_ignore_case(line, "Dialogue:") else {
            continue;
        };
        let Some((field_count, start_idx, end_idx, text_idx)) = format_cols else {
            continue;
        };
        let max_idx = start_idx.max(end_idx).max(text_idx);
        let fields: Vec<&str> = rest.splitn(field_count.max(max_idx + 1), ',').collect();
        let (Some(start_raw), Some(end_raw), Some(raw_text)) = (
            fields.get(start_idx),
            fields.get(end_idx),
            fields.get(text_idx),
        ) else {
            continue;
        };
        let (Some(start_sec), Some(end_sec)) =
            (parse_timestamp_sec(start_raw), parse_timestamp_sec(end_raw))
        else {
            continue;
        };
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
/// Returns an empty vector if `content.len() > MAX_SUBTITLE_BYTES`.
#[must_use]
pub fn parse_subtitle_cues(content: &str, path_or_ext_hint: Option<&str>) -> Vec<SubtitleCue> {
    if content.len() > MAX_SUBTITLE_BYTES {
        return Vec::new();
    }
    let trimmed = content.trim_start_matches('\u{FEFF}');
    let ext_lower = path_or_ext_hint
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let is_explicit_srt_or_vtt = ext_lower.ends_with(".srt") || ext_lower.ends_with(".vtt");
    let is_ass = if is_explicit_srt_or_vtt {
        false
    } else {
        ext_lower.ends_with(".ass")
            || ext_lower.ends_with(".ssa")
            || trimmed.contains("[Script Info]")
            || trimmed.contains("[Events]")
    };
    if is_ass {
        parse_ass_or_ssa_cues(trimmed)
    } else {
        parse_srt_or_vtt_cues(trimmed)
    }
}

/// Performs a case-insensitive substring search over `cues`, returning up to `max_hits` hits.
/// An empty/whitespace query or `max_hits == 0` returns `hits: []` alongside `total_cues`.
#[must_use]
pub fn search_subtitle_cues(
    cues: &[SubtitleCue],
    query: &str,
    track_id: Option<u64>,
    track_label: Option<String>,
    max_hits: usize,
) -> SubtitleSearchResult {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() || max_hits == 0 {
        return SubtitleSearchResult {
            searchable: true,
            reason: None,
            track_label,
            total_cues: cues.len(),
            hits: Vec::new(),
        };
    }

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
            if hits.len() >= max_hits {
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

        // Explicit UTF-8 BOM with an invalid byte preserves valid UTF-8 via lossy decoding.
        let utf8_bom_invalid: Vec<u8> =
            [0xEF, 0xBB, 0xBF, b'O', b'l', 0xC3, 0xA1, b' ', 0xFF].to_vec();
        assert_eq!(
            decode_subtitle_bytes_to_utf8(&utf8_bom_invalid),
            "Olá \u{FFFD}"
        );
    }

    #[test]
    fn rejects_oversized_subtitle_payloads_and_caps_cues() {
        let oversized_bytes = vec![b'a'; MAX_SUBTITLE_BYTES + 1];
        assert!(decode_subtitle_bytes_to_utf8(&oversized_bytes).is_empty());

        let oversized_str = "a".repeat(MAX_SUBTITLE_BYTES + 1);
        assert!(parse_subtitle_cues(&oversized_str, Some("huge.srt")).is_empty());

        let mut many = String::new();
        for i in 0..(MAX_SUBTITLE_CUES + 5) {
            many.push_str(&format!(
                "{}\n00:00:01,000 --> 00:00:02,000\nline {i}\n\n",
                i + 1
            ));
        }
        assert_eq!(
            parse_subtitle_cues(&many, Some("many.srt")).len(),
            MAX_SUBTITLE_CUES
        );
    }

    #[test]
    fn ass_parser_handles_malformed_formats_case_and_drawings_without_panicking() {
        let malformed =
            "[Events]\nFormat: Text, Start, End\nDialogue: hello\nFormat: Text\nDialogue: hi\n";
        assert!(parse_subtitle_cues(malformed, Some("bad.ass")).is_empty());

        // Missing required column in Format skips subsequent Dialogue lines.
        let missing_col = "[Events]\nFormat: Layer, Start, Text\nDialogue: 0,0:00:01.00,Hello\n";
        assert!(parse_subtitle_cues(missing_col, Some("missing.ass")).is_empty());

        // Case-insensitive prefixes, \p2 drawing skipped, dialogue after {\p0} preserved, unclosed tag safe.
        let ass = concat!(
            "[Events]\r",
            "format: Layer, Start, End, Text\r",
            "dialogue: 0,0:00:02.00,0:00:04.00,{\\p2}m 0 0 b 1 2 3 4{\\p0}Keep me\r",
            "DIALOGUE: 0,0:00:01.00,0:00:02.00,{\\an8}First line\r",
            "Dialogue: 0,0:00:05.00,0:00:06.00,Safe {unclosed and {\\pos(1,2)\r",
        );
        let cues = parse_subtitle_cues(ass, Some("show.ass"));
        assert_eq!(cues.len(), 3);
        assert_eq!(cues[0].text, "First line");
        assert_eq!(cues[1].text, "Keep me");
        assert_eq!(cues[2].text, "Safe {unclosed and");
    }

    #[test]
    fn cleans_entities_vtt_blocks_inline_timestamps_and_srt_heuristics() {
        assert_eq!(
            clean_subtitle_cue_text("&amp;lt;tag&amp;gt; &#x27;hi&#x27; &apos;ok&apos; &#34;q&#34; <00:00:01.200><c>word</c>"),
            "&lt;tag&gt; 'hi' 'ok' \"q\" word"
        );

        let srt_with_events = "1\n00:00:02,000 --> 00:00:03,000\nSecond [Events]\n\n2\n00:00:01,000 --> 00:00:01,500\nFirst\n3\n00:00:04,000 --> 00:00:05,000\nThird\n";
        let cues = parse_subtitle_cues(srt_with_events, Some("dialogue.srt"));
        assert_eq!(cues.len(), 3);
        assert_eq!(cues[0].text, "First");
        assert_eq!(cues[1].text, "Second [Events]");
        assert_eq!(cues[2].text, "Third");

        let vtt = concat!(
            "WEBVTT\n\n",
            "NOTE\n00:00:01.000 --> 00:00:02.000\nignored note\n\n",
            "STYLE\n::cue { color: red; }\n00:00:02.000 --> 00:00:03.000\nignored style\n\n",
            "REGION\nid:r1\n00:00:03.000 --> 00:00:04.000\nignored region\n\n",
            "00:00:05.000 --> 00:00:06.000\nReal cue\n",
        );
        let vtt_cues = parse_subtitle_cues(vtt, Some("track.vtt"));
        assert_eq!(vtt_cues.len(), 1);
        assert_eq!(vtt_cues[0].text, "Real cue");

        // Malformed timestamps are rejected.
        for bad in [
            "-1:90:00",
            "00:99:99.999",
            "00:01,02:03",
            "+1:+2:+3",
            "1e2:00:00",
        ] {
            assert_eq!(
                parse_timestamp_sec(bad),
                None,
                "expected `{bad}` to be rejected"
            );
        }

        // max_hits == 0 returns empty hits cleanly.
        let zero_hits = search_subtitle_cues(&vtt_cues, "real", Some(1), None, 0);
        assert!(zero_hits.searchable);
        assert_eq!(zero_hits.total_cues, 1);
        assert!(zero_hits.hits.is_empty());
    }
}
