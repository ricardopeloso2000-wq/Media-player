use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use mpv_bridge::types::{OpenMediaPayload, PlaybackBackend, SubtitleInput};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::auth::validate_media_url;
use crate::error::LocalRpcError;

/// Localhost HTTP/WebSocket RPC port used by `@floatplay/web-sdk` and the MV3 extension.
pub const FLOATPLAY_RPC_PORT: u16 = 21470;

/// Default local torrent streaming port exposed by Stremio Desktop.
pub const STREMIO_STREAM_PORT: u16 = 11470;

/// Loopback IPv4 host bound by the local RPC server.
pub const FLOATPLAY_RPC_HOST: &str = "127.0.0.1";

/// Custom OS deep-link URI scheme registered by FloatPlay.
pub const FLOATPLAY_URI_SCHEME: &str = "floatplay";

/// URI prefix for custom deep links.
pub const FLOATPLAY_URI_PREFIX: &str = "floatplay://";

/// Canonical wake URI used to launch or focus a single-instance FloatPlay window.
pub const FLOATPLAY_URI_WAKE: &str = "floatplay://wake";

/// Hard upper bound on `floatplay://` deep-link URI length accepted by [`parse_floatplay_uri`].
pub const MAX_FLOATPLAY_URI_LEN: usize = 16 * 1024;

/// Maximum length accepted for persisted HTTP(S) queue thumbnail URLs.
pub const MAX_THUMBNAIL_URL_LEN: usize = 2048;

/// Sanitizes an optional thumbnail URL to a safe `http://` or `https://` URL without
/// control characters, credentials, or fragments, capped at [`MAX_THUMBNAIL_URL_LEN`] bytes.
pub(crate) fn sanitize_http_thumbnail_url(raw: &str) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_THUMBNAIL_URL_LEN {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if parsed.host_str().is_none_or(|h| h.trim().is_empty()) {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if parsed.fragment().is_some() {
        return None;
    }
    Some(parsed.to_string())
}

/// Sanitizes an optional media duration in seconds to a finite value strictly greater than `0.0`.
pub(crate) fn sanitize_duration_sec(val: f64) -> Option<f64> {
    (val.is_finite() && val > 0.0).then_some(val)
}

const PLAYLIST_EXTENSIONS: &[&str] = &["m3u", "m3u8"];
const SUBTITLE_EXTENSIONS: &[&str] = &["srt", "vtt", "ass", "ssa", "sub", "idx", "smi"];

const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "webm", "avi", "mov", "wmv", "flv", "m4v", "ts", "mts", "m2ts", "mpg", "mpeg",
    "vob", "ogv", "3gp", "3g2", "divx", "asf", "rm", "rmvb", "f4v", "iso",
];

const STREAM_PROTOCOLS: &[&str] = &[
    "http", "https", "rtsp", "rtmp", "rtmps", "srt", "udp", "mms", "mmsh",
];

/// Parsed `floatplay://` deep-link invocation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum ParsedFloatPlayUri {
    Wake {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client: Option<String>,
    },
    Play {
        payload: OpenMediaPayload,
    },
    Open {
        payload: OpenMediaPayload,
    },
    Queue {
        payload: OpenMediaPayload,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolve_with_ytdlp: Option<bool>,
        #[serde(default)]
        play_next: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thumbnail_url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_sec: Option<f64>,
    },
    Room(crate::watch_together::WatchTogetherInvite),
}

/// Classification of a CLI / OS file-association argument passed to the desktop executable.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum CliTarget {
    /// `floatplay://wake`, `floatplay://play?...`, or `floatplay://open?...`
    DeepLink(ParsedFloatPlayUri),
    /// Local `.m3u` or `.m3u8` playlist file (e.g., Stremio external player playlist).
    PlaylistFile(PathBuf),
    /// Local video file path or `file://` local URI.
    VideoFile(PathBuf),
    /// Network stream URL (`http(s)://`, `rtsp://`, `rtmp://`, etc.).
    StreamUrl { url: String, is_hls_playlist: bool },
    /// Flag (e.g., `--minimized`) or non-media argument.
    Ignored(String),
}

/// Validates an [`OpenMediaPayload`] against protocol, header, subtitle, and `file://` policy.
pub fn validate_open_media_payload(
    payload: &OpenMediaPayload,
    allow_file_url: bool,
) -> Result<(), LocalRpcError> {
    validate_media_url(&payload.url, "url", allow_file_url)?;
    if let Some(audio_url) = &payload.audio_url {
        validate_media_url(audio_url, "audioUrl", allow_file_url)?;
    }

    if let Some(headers) = &payload.headers {
        for (key, value) in headers {
            if key.trim().is_empty() {
                return Err(LocalRpcError::InvalidPayload(
                    "headers keys must be non-empty strings".to_string(),
                ));
            }
            if key.contains(['\r', '\n', '\0']) || value.contains(['\r', '\n', '\0']) {
                return Err(LocalRpcError::InvalidPayload(
                    "headers must not contain CR, LF, or NUL characters".to_string(),
                ));
            }
        }
    }

    if let Some(subtitles) = &payload.subtitles {
        for (idx, sub) in subtitles.iter().enumerate() {
            validate_subtitle_input(sub, idx, allow_file_url)?;
        }
    }

    if let Some(imdb_id) = &payload.imdb_id {
        if imdb_id.trim().is_empty() {
            return Err(LocalRpcError::InvalidPayload(
                "imdbId must be a non-empty string".to_string(),
            ));
        }
    }

    if let Some(media_type) = &payload.media_type {
        if media_type != "movie" && media_type != "series" {
            return Err(LocalRpcError::InvalidPayload(
                "mediaType must be \"movie\" or \"series\"".to_string(),
            ));
        }
    }

    if let Some(start_time_sec) = payload.start_time_sec {
        if !start_time_sec.is_finite() || start_time_sec < 0.0 {
            return Err(LocalRpcError::InvalidPayload(
                "startTimeSec must be a non-negative finite number".to_string(),
            ));
        }
    }

    Ok(())
}

fn validate_subtitle_input(
    sub: &SubtitleInput,
    idx: usize,
    allow_file_url: bool,
) -> Result<(), LocalRpcError> {
    validate_media_url(&sub.url, &format!("subtitles[{idx}].url"), allow_file_url)?;
    if sub.lang.trim().is_empty() {
        return Err(LocalRpcError::InvalidPayload(format!(
            "subtitles[{idx}].lang must be non-empty"
        )));
    }
    if sub.label.trim().is_empty() {
        return Err(LocalRpcError::InvalidPayload(format!(
            "subtitles[{idx}].label must be non-empty"
        )));
    }
    Ok(())
}

/// Builds a `floatplay://wake` URI with optional caller metadata.
pub fn build_wake_uri(origin: Option<&str>, client: Option<&str>) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    let mut count = 0usize;

    if let Some(origin) = origin.filter(|s| !s.is_empty()) {
        serializer.append_pair("origin", origin);
        count += 1;
    }
    if let Some(client) = client.filter(|s| !s.is_empty()) {
        serializer.append_pair("client", client);
        count += 1;
    }

    if count == 0 {
        FLOATPLAY_URI_WAKE.to_string()
    } else {
        format!("{FLOATPLAY_URI_WAKE}?{}", serializer.finish())
    }
}

/// Builds a `floatplay://play?...` URI encoding an [`OpenMediaPayload`].
pub fn build_play_uri(payload: &OpenMediaPayload) -> Result<String, LocalRpcError> {
    build_media_action_uri("play", payload, true)
}

/// Builds a `floatplay://open?...` URI encoding an [`OpenMediaPayload`].
pub fn build_open_uri(payload: &OpenMediaPayload) -> Result<String, LocalRpcError> {
    build_media_action_uri("open", payload, true)
}

/// Builds a `floatplay://queue?...` URI encoding an [`OpenMediaPayload`] plus optional queue flags
/// and sanitized metadata (`thumbnailUrl`, `durationSec`).
///
/// Always forbids `file://` URLs since `floatplay://queue` is strictly for non-local media.
pub fn build_queue_uri(
    payload: &OpenMediaPayload,
    resolve_with_ytdlp: Option<bool>,
    play_next: bool,
    thumbnail_url: Option<&str>,
    duration_sec: Option<f64>,
) -> Result<String, LocalRpcError> {
    let base = build_media_action_uri("queue", payload, false)?;
    let mut extras = url::form_urlencoded::Serializer::new(String::new());
    let mut count = 0usize;
    if let Some(resolve) = resolve_with_ytdlp {
        extras.append_pair("resolveWithYtdlp", if resolve { "true" } else { "false" });
        count += 1;
    }
    if play_next {
        extras.append_pair("playNext", "true");
        count += 1;
    }
    if let Some(clean_thumb) = thumbnail_url.and_then(sanitize_http_thumbnail_url) {
        extras.append_pair("thumbnailUrl", &clean_thumb);
        count += 1;
    }
    if let Some(clean_dur) = duration_sec.and_then(sanitize_duration_sec) {
        extras.append_pair("durationSec", &clean_dur.to_string());
        count += 1;
    }
    if count == 0 {
        Ok(base)
    } else {
        Ok(format!("{base}&{}", extras.finish()))
    }
}

fn build_media_action_uri(
    action: &str,
    payload: &OpenMediaPayload,
    allow_file_url: bool,
) -> Result<String, LocalRpcError> {
    validate_open_media_payload(payload, allow_file_url)?;

    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("url", &payload.url);

    if let Some(title) = &payload.title {
        serializer.append_pair("title", title);
    }
    if let Some(start_time_sec) = payload.start_time_sec {
        serializer.append_pair("startTimeSec", &start_time_sec.to_string());
    }
    if payload.is_live {
        serializer.append_pair("isLive", "true");
    }
    if let Some(imdb_id) = &payload.imdb_id {
        serializer.append_pair("imdbId", imdb_id);
    }
    if let Some(media_type) = &payload.media_type {
        serializer.append_pair("mediaType", media_type);
    }
    if let Some(season) = payload.season {
        serializer.append_pair("season", &season.to_string());
    }
    if let Some(episode) = payload.episode {
        serializer.append_pair("episode", &episode.to_string());
    }
    if let Some(source_origin) = &payload.source_origin {
        serializer.append_pair("sourceOrigin", source_origin);
    }
    if payload.playback_backend == PlaybackBackend::Webview {
        serializer.append_pair("playbackBackend", "webview");
    }
    if let Some(headers) = &payload.headers {
        if !headers.is_empty() {
            serializer.append_pair("headers", &serde_json::to_string(headers)?);
        }
    }
    if let Some(subtitles) = &payload.subtitles {
        if !subtitles.is_empty() {
            serializer.append_pair("subtitles", &serde_json::to_string(subtitles)?);
        }
    }

    Ok(format!(
        "{FLOATPLAY_URI_PREFIX}{action}?{}",
        serializer.finish()
    ))
}

/// Parses and validates a `floatplay://` deep-link URI.
///
/// Mirrors `parseFloatPlayUri` in `packages/protocol/src/index.ts`.
pub fn parse_floatplay_uri(
    uri: &str,
    allow_file_url: bool,
) -> Result<ParsedFloatPlayUri, LocalRpcError> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return Err(LocalRpcError::InvalidUri(
            "URI must be a non-empty string".to_string(),
        ));
    }
    if trimmed.len() > MAX_FLOATPLAY_URI_LEN {
        return Err(LocalRpcError::InvalidUri(format!(
            "URI exceeds maximum length of {MAX_FLOATPLAY_URI_LEN} bytes"
        )));
    }

    let parsed = Url::parse(trimmed)?;
    if !parsed.scheme().eq_ignore_ascii_case(FLOATPLAY_URI_SCHEME) {
        return Err(LocalRpcError::UnsupportedScheme(
            parsed.scheme().to_string(),
        ));
    }

    let raw_action = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| parsed.path().trim_start_matches('/'))
        .to_ascii_lowercase();

    // Preserve the first occurrence of each query parameter, matching URLSearchParams.get().
    let mut params: HashMap<String, String> = HashMap::new();
    for (k, v) in parsed.query_pairs() {
        params
            .entry(k.into_owned())
            .or_insert_with(|| v.into_owned());
    }

    match raw_action.as_str() {
        "wake" => Ok(ParsedFloatPlayUri::Wake {
            origin: params.remove("origin"),
            client: params.remove("client"),
        }),
        "room" => {
            let invite = crate::watch_together::parse_room_invite_uri(trimmed)?;
            Ok(ParsedFloatPlayUri::Room(invite))
        }
        "play" | "open" | "queue" => {
            let url_param = params
                .remove("url")
                .filter(|u| !u.trim().is_empty())
                .ok_or(LocalRpcError::MissingQueryParam("url"))?;

            let start_time_sec =
                if let Some(raw) = params.remove("startTimeSec").or_else(|| params.remove("t")) {
                    let num: f64 = raw.parse().map_err(|_| LocalRpcError::InvalidQueryParam {
                        name: "startTimeSec",
                        reason: format!("expected finite number, got `{raw}`"),
                    })?;
                    if !num.is_finite() || num < 0.0 {
                        return Err(LocalRpcError::InvalidQueryParam {
                            name: "startTimeSec",
                            reason: "must be a non-negative finite number".to_string(),
                        });
                    }
                    Some(num)
                } else {
                    None
                };

            let season = if let Some(raw) = params.remove("season") {
                Some(
                    raw.parse::<u32>()
                        .map_err(|_| LocalRpcError::InvalidQueryParam {
                            name: "season",
                            reason: format!("expected non-negative integer, got `{raw}`"),
                        })?,
                )
            } else {
                None
            };

            let episode = if let Some(raw) = params.remove("episode") {
                Some(
                    raw.parse::<u32>()
                        .map_err(|_| LocalRpcError::InvalidQueryParam {
                            name: "episode",
                            reason: format!("expected non-negative integer, got `{raw}`"),
                        })?,
                )
            } else {
                None
            };

            let headers = if let Some(raw) = params.remove("headers") {
                let map: BTreeMap<String, String> =
                    serde_json::from_str(&raw).map_err(|err| LocalRpcError::InvalidQueryParam {
                        name: "headers",
                        reason: format!("must be a valid JSON string map: {err}"),
                    })?;
                Some(map)
            } else {
                None
            };

            let subtitles = if let Some(raw) = params.remove("subtitles") {
                let subs: Vec<SubtitleInput> =
                    serde_json::from_str(&raw).map_err(|err| LocalRpcError::InvalidQueryParam {
                        name: "subtitles",
                        reason: format!("must be valid JSON array of SubtitleInput: {err}"),
                    })?;
                Some(subs)
            } else {
                None
            };

            let playback_backend = match params.remove("playbackBackend").as_deref() {
                None | Some("mpv") => PlaybackBackend::Mpv,
                Some("webview") => PlaybackBackend::Webview,
                Some(other) => {
                    return Err(LocalRpcError::InvalidQueryParam {
                        name: "playbackBackend",
                        reason: format!("expected \"mpv\" or \"webview\", got `{other}`"),
                    });
                }
            };

            let is_live = match params.remove("isLive").as_deref() {
                None => false,
                Some("true") | Some("1") => true,
                Some("false") | Some("0") => false,
                Some(other) => {
                    return Err(LocalRpcError::InvalidQueryParam {
                        name: "isLive",
                        reason: format!(
                            "expected boolean (`true`, `false`, `1`, or `0`), got `{other}`"
                        ),
                    });
                }
            };

            let media_type = match params.remove("mediaType") {
                None => None,
                Some(mt) if mt == "movie" || mt == "series" => Some(mt),
                Some(other) => {
                    return Err(LocalRpcError::InvalidQueryParam {
                        name: "mediaType",
                        reason: format!("expected \"movie\" or \"series\", got `{other}`"),
                    });
                }
            };

            let payload = OpenMediaPayload {
                url: url_param,
                audio_url: params.remove("audioUrl").filter(|u| !u.trim().is_empty()),
                title: params.remove("title"),
                headers,
                subtitles,
                imdb_id: params.remove("imdbId"),
                media_type,
                season,
                episode,
                start_time_sec,
                is_live,
                source_origin: params.remove("sourceOrigin"),
                playback_backend,
            };

            let effective_allow_file_url = allow_file_url && raw_action != "queue";
            validate_open_media_payload(&payload, effective_allow_file_url)?;

            if raw_action == "play" {
                Ok(ParsedFloatPlayUri::Play { payload })
            } else if raw_action == "queue" {
                let resolve_with_ytdlp = match params.remove("resolveWithYtdlp").as_deref() {
                    None => None,
                    Some("true") | Some("1") => Some(true),
                    Some("false") | Some("0") => Some(false),
                    Some(other) => {
                        return Err(LocalRpcError::InvalidQueryParam {
                            name: "resolveWithYtdlp",
                            reason: format!(
                                "expected boolean (`true`, `false`, `1`, or `0`), got `{other}`"
                            ),
                        });
                    }
                };
                let play_next = match params.remove("playNext").as_deref() {
                    None | Some("false") | Some("0") => false,
                    Some("true") | Some("1") => true,
                    Some(other) => {
                        return Err(LocalRpcError::InvalidQueryParam {
                            name: "playNext",
                            reason: format!(
                                "expected boolean (`true`, `false`, `1`, or `0`), got `{other}`"
                            ),
                        });
                    }
                };
                let thumbnail_url = params
                    .remove("thumbnailUrl")
                    .or_else(|| params.remove("thumbnail_url"))
                    .as_deref()
                    .and_then(sanitize_http_thumbnail_url);
                let duration_sec = params
                    .remove("durationSec")
                    .or_else(|| params.remove("duration_sec"))
                    .and_then(|raw| raw.trim().parse::<f64>().ok())
                    .and_then(sanitize_duration_sec);
                Ok(ParsedFloatPlayUri::Queue {
                    payload,
                    resolve_with_ytdlp,
                    play_next,
                    thumbnail_url,
                    duration_sec,
                })
            } else {
                Ok(ParsedFloatPlayUri::Open { payload })
            }
        }
        other => Err(LocalRpcError::InvalidUri(format!(
            "unsupported floatplay:// action `{other}`"
        ))),
    }
}

/// Converts a local filesystem path into a canonical `file://` URL string.
pub fn path_to_file_url(path: &Path) -> Result<String, LocalRpcError> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    Url::from_file_path(&abs).map(|u| u.into()).map_err(|_| {
        LocalRpcError::InvalidUri(format!(
            "cannot convert path `{}` to file:// URL",
            abs.display()
        ))
    })
}

/// Extracts a lowercased file extension across both `/` and `\` path separators.
fn extract_extension_cross_platform(raw: &str) -> Option<String> {
    let cleaned = raw.split(['?', '#']).next().unwrap_or(raw);
    let file_name = cleaned.rsplit(['/', '\\']).next()?;
    let (_, ext) = file_name.rsplit_once('.')?;
    if ext.is_empty() {
        None
    } else {
        Some(ext.to_ascii_lowercase())
    }
}

fn strip_matching_quotes(raw: &str) -> &str {
    let mut current = raw.trim();
    while current.len() >= 2 && current.starts_with('"') && current.ends_with('"') {
        current = current[1..current.len() - 1].trim();
    }
    current
}

fn has_subtitle_extension(raw: &str) -> bool {
    extract_extension_cross_platform(raw)
        .is_some_and(|ext| SUBTITLE_EXTENSIONS.contains(&ext.as_str()))
}

fn is_cli_flag_or_uri_boundary(raw: &str) -> bool {
    let cleaned = strip_matching_quotes(raw);
    if cleaned.is_empty() || cleaned.starts_with('-') {
        return true;
    }
    if cleaned
        .get(..FLOATPLAY_URI_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(FLOATPLAY_URI_PREFIX))
    {
        return true;
    }
    if let Ok(url) = Url::parse(cleaned) {
        let scheme = url.scheme().to_ascii_lowercase();
        if scheme == "file" || scheme.len() > 1 {
            return true;
        }
    }
    false
}

/// Reconstructs an unquoted subtitle path that `cmd.exe` split across spaces
/// (e.g., `server.js` passing `--sub-file=C:\Users\First Last\...\subtitles.srt`).
fn try_rejoin_split_subtitle_path(initial_val: &str, remaining: &[String]) -> (String, usize) {
    if initial_val.is_empty()
        || initial_val.contains("://")
        || has_subtitle_extension(initial_val)
        || Path::new(initial_val).is_file()
    {
        return (initial_val.to_string(), 0);
    }
    let mut joined = initial_val.to_string();
    for (offset, next_raw) in remaining.iter().enumerate() {
        let part = strip_matching_quotes(next_raw);
        if is_cli_flag_or_uri_boundary(part) {
            break;
        }
        joined.push(' ');
        joined.push_str(part);
        if has_subtitle_extension(&joined) || Path::new(&joined).is_file() {
            return (joined, offset + 1);
        }
    }
    (initial_val.to_string(), 0)
}

/// Classifies a single CLI / OS file-association argument.
pub fn classify_cli_arg(
    raw_arg: &str,
    allow_file_url_in_deep_link: bool,
) -> Result<CliTarget, LocalRpcError> {
    let trimmed = strip_matching_quotes(raw_arg);
    if trimmed.is_empty() {
        return Ok(CliTarget::Ignored(raw_arg.to_string()));
    }

    // URI schemes
    if trimmed
        .get(..FLOATPLAY_URI_PREFIX.len())
        .map(|p| p.eq_ignore_ascii_case(FLOATPLAY_URI_PREFIX))
        .unwrap_or(false)
    {
        let parsed = parse_floatplay_uri(trimmed, allow_file_url_in_deep_link)?;
        return Ok(CliTarget::DeepLink(parsed));
    }

    if let Ok(url) = Url::parse(trimmed) {
        let scheme = url.scheme().to_ascii_lowercase();
        if scheme == "file" {
            let path = url.to_file_path().map_err(|_| {
                LocalRpcError::InvalidUri(format!("invalid local file:// URI `{trimmed}`"))
            })?;
            return Ok(classify_local_path_by_ext(path, trimmed));
        }
        if STREAM_PROTOCOLS.contains(&scheme.as_str()) {
            let is_hls_playlist = extract_extension_cross_platform(url.path())
                .map(|ext| PLAYLIST_EXTENSIONS.contains(&ext.as_str()))
                .unwrap_or(false);
            return Ok(CliTarget::StreamUrl {
                url: url.into(),
                is_hls_playlist,
            });
        }
        // Note: On Windows, `C:\path\video.mkv` parses as scheme `"c"` in `url::Url::parse`.
        // Only treat multi-character unknown schemes as unsupported URIs, while single-letter
        // schemes fall through to local path classification.
        if scheme.len() > 1 {
            return Err(LocalRpcError::UnsupportedScheme(scheme));
        }
    }

    if trimmed.starts_with('-') {
        return Ok(CliTarget::Ignored(trimmed.to_string()));
    }

    let target = classify_local_path_by_ext(PathBuf::from(trimmed), trimmed);
    match target {
        CliTarget::Ignored(_) if Path::new(trimmed).is_file() => {
            Ok(CliTarget::VideoFile(PathBuf::from(trimmed)))
        }
        other => Ok(other),
    }
}

fn classify_local_path_by_ext(path: PathBuf, raw_hint: &str) -> CliTarget {
    match extract_extension_cross_platform(raw_hint).as_deref() {
        Some(ext) if PLAYLIST_EXTENSIONS.contains(&ext) => CliTarget::PlaylistFile(path),
        Some(ext) if VIDEO_EXTENSIONS.contains(&ext) => CliTarget::VideoFile(path),
        _ => CliTarget::Ignored(raw_hint.to_string()),
    }
}

/// Classifies an argument vector (optionally skipping `argv[0]`).
pub fn classify_cli_args<I, S>(
    args: I,
    skip_executable_name: bool,
    allow_file_url_in_deep_link: bool,
) -> Vec<Result<CliTarget, LocalRpcError>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let skip = usize::from(skip_executable_name);
    args.into_iter()
        .skip(skip)
        .map(|arg| classify_cli_arg(arg.as_ref(), allow_file_url_in_deep_link))
        .collect()
}

/// Optional launch overrides parsed from external player CLI flags (e.g., when launched
/// from Stremio Desktop's `"Watch in FloatPlay"` external-player menu).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPlayerCliOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time_sec: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtitle_urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub from_stremio_desktop: bool,
}

fn parse_cli_start_time_sec(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_s = trimmed
        .strip_suffix('s')
        .or_else(|| trimmed.strip_suffix('S'))
        .unwrap_or(trimmed)
        .trim();
    if let Ok(val) = without_s.parse::<f64>() {
        return (val.is_finite() && val >= 0.0).then_some(val);
    }
    let parts: Vec<&str> = without_s.split(':').collect();
    if parts.len() == 2 || parts.len() == 3 {
        let mut total = 0.0f64;
        for (idx, part) in parts.iter().enumerate() {
            let num: f64 = part.trim().parse().ok()?;
            if !num.is_finite() || num < 0.0 {
                return None;
            }
            let mult = match parts.len() - 1 - idx {
                0 => 1.0,
                1 => 60.0,
                2 => 3600.0,
                _ => return None,
            };
            total += num * mult;
        }
        return total.is_finite().then_some(total);
    }
    None
}

/// Extracts external player launch flags (`--start-time`/`--start`, `--sub-file`/`--sub`,
/// `--title`/`--meta-title`, `--stremio-desktop`) from CLI arguments.
#[must_use]
pub fn parse_external_player_cli_options<I, S>(
    args: I,
    skip_executable_name: bool,
) -> ExternalPlayerCliOptions
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut opts = ExternalPlayerCliOptions::default();
    let collected: Vec<String> = args
        .into_iter()
        .skip(usize::from(skip_executable_name))
        .map(|s| s.as_ref().to_string())
        .collect();

    let mut idx = 0usize;
    while idx < collected.len() {
        let trimmed = strip_matching_quotes(&collected[idx]);
        if trimmed.is_empty() {
            idx += 1;
            continue;
        }

        if trimmed.eq_ignore_ascii_case("--stremio-desktop") {
            opts.from_stremio_desktop = true;
            idx += 1;
            continue;
        }

        if let Some((flag, value)) = trimmed.split_once('=') {
            let flag_lower = flag.trim().to_ascii_lowercase();
            let val = strip_matching_quotes(value);
            let mut extra_consumed = 0usize;
            match flag_lower.as_str() {
                "--start-time" | "--start" => {
                    if let Some(sec) = parse_cli_start_time_sec(val) {
                        opts.start_time_sec = Some(sec);
                    }
                }
                "--sub-file" | "--sub" => {
                    let (resolved, consumed) =
                        try_rejoin_split_subtitle_path(val, &collected[idx + 1..]);
                    extra_consumed = consumed;
                    if !resolved.is_empty() && !opts.subtitle_urls.iter().any(|s| s == &resolved) {
                        opts.subtitle_urls.push(resolved);
                    }
                }
                "--title" | "--meta-title" if !val.is_empty() => {
                    opts.title = Some(val.to_string());
                }
                _ => {}
            }
            idx += 1 + extra_consumed;
            continue;
        }

        let flag_lower = trimmed.to_ascii_lowercase();
        if matches!(
            flag_lower.as_str(),
            "--start-time" | "--start" | "--sub-file" | "--sub" | "--title" | "--meta-title"
        ) {
            if let Some(next_raw) = collected.get(idx + 1) {
                let next_val = strip_matching_quotes(next_raw);
                if !next_val.is_empty() && !next_val.starts_with('-') {
                    match flag_lower.as_str() {
                        "--start-time" | "--start" => {
                            if let Some(sec) = parse_cli_start_time_sec(next_val) {
                                opts.start_time_sec = Some(sec);
                                idx += 2;
                                continue;
                            }
                        }
                        "--sub-file" | "--sub" => {
                            let (resolved, consumed) =
                                try_rejoin_split_subtitle_path(next_val, &collected[idx + 2..]);
                            if !resolved.is_empty()
                                && !opts.subtitle_urls.iter().any(|s| s == &resolved)
                            {
                                opts.subtitle_urls.push(resolved);
                            }
                            idx += 2 + consumed;
                            continue;
                        }
                        "--title" | "--meta-title" => {
                            opts.title = Some(next_val.to_string());
                            idx += 2;
                            continue;
                        }
                        _ => {}
                    }
                }
            }
        }

        idx += 1;
    }

    opts
}

#[cfg(test)]
mod tests {
    use super::*;
    use mpv_bridge::types::SubtitleSource;

    #[test]
    fn builds_and_parses_wake_uris() {
        assert_eq!(build_wake_uri(None, None), "floatplay://wake");

        let wake = build_wake_uri(Some("https://web.stremio.com"), Some("browser-extension"));
        let parsed = parse_floatplay_uri(&wake, false).unwrap();
        assert_eq!(
            parsed,
            ParsedFloatPlayUri::Wake {
                origin: Some("https://web.stremio.com".to_string()),
                client: Some("browser-extension".to_string()),
            }
        );
    }

    #[test]
    fn round_trips_full_open_media_payload_via_play_uri() {
        let mut headers = BTreeMap::new();
        headers.insert("Cookie".to_string(), "session=abc".to_string());
        headers.insert(
            "Referer".to_string(),
            "https://web.stremio.com/".to_string(),
        );

        let payload = OpenMediaPayload {
            url: "http://127.0.0.1:11470/hash/0".to_string(),
            audio_url: None,
            title: Some("Example Show S01E02".to_string()),
            headers: Some(headers.clone()),
            subtitles: Some(vec![SubtitleInput {
                url: "https://subs.example/en.srt".to_string(),
                lang: "eng".to_string(),
                label: "English".to_string(),
                is_default: Some(true),
                source: Some(SubtitleSource::Stremio),
            }]),
            imdb_id: Some("tt0944947".to_string()),
            media_type: Some("series".to_string()),
            season: Some(1),
            episode: Some(2),
            start_time_sec: Some(142.5),
            is_live: false,
            source_origin: Some("stremio-web".to_string()),
            playback_backend: PlaybackBackend::Webview,
        };

        let uri = build_play_uri(&payload).unwrap();
        assert!(uri.contains("playbackBackend=webview"));
        assert!(!uri.contains("isLive="));
        let parsed = parse_floatplay_uri(&uri, false).unwrap();
        assert_eq!(parsed, ParsedFloatPlayUri::Play { payload });

        let live_payload = OpenMediaPayload {
            url: "https://www.twitch.tv/shroud".to_string(),
            title: Some("Live Stream".to_string()),
            is_live: true,
            ..Default::default()
        };
        let live_uri = build_play_uri(&live_payload).unwrap();
        assert!(live_uri.contains("isLive=true"));
        assert_eq!(
            parse_floatplay_uri(&live_uri, false).unwrap(),
            ParsedFloatPlayUri::Play {
                payload: live_payload
            }
        );

        assert!(matches!(
            parse_floatplay_uri(
                "floatplay://open?url=https%3A%2F%2Fexample.com%2Flive.m3u8&isLive=1",
                false
            )
            .unwrap(),
            ParsedFloatPlayUri::Open { payload } if payload.is_live
        ));
        assert!(matches!(
            parse_floatplay_uri(
                "floatplay://open?url=https%3A%2F%2Fexample.com%2Fvod.mp4&isLive=0",
                false
            )
            .unwrap(),
            ParsedFloatPlayUri::Open { payload } if !payload.is_live
        ));
        assert!(matches!(
            parse_floatplay_uri(
                "floatplay://open?url=https%3A%2F%2Fexample.com%2Fvod.mp4&isLive=false",
                false
            )
            .unwrap(),
            ParsedFloatPlayUri::Open { payload } if !payload.is_live
        ));
        assert!(parse_floatplay_uri(
            "floatplay://play?url=https%3A%2F%2Fexample.com%2Fv.mp4&isLive=maybe",
            false
        )
        .is_err());

        assert!(parse_floatplay_uri(
            "floatplay://play?url=https%3A%2F%2Fexample.com%2Fv.mp4&playbackBackend=invalid",
            false
        )
        .is_err());

        let movie_payload = OpenMediaPayload {
            url: "https://example.com/dune.mp4".to_string(),
            title: Some("Dune Part 2".to_string()),
            imdb_id: Some("tt15239678".to_string()),
            media_type: Some("movie".to_string()),
            ..Default::default()
        };
        let movie_uri = build_play_uri(&movie_payload).unwrap();
        assert!(movie_uri.contains("mediaType=movie"));
        assert_eq!(
            parse_floatplay_uri(&movie_uri, false).unwrap(),
            ParsedFloatPlayUri::Play {
                payload: movie_payload
            }
        );

        assert!(matches!(
            parse_floatplay_uri(
                "floatplay://play?url=https%3A%2F%2Fexample.com%2Fv.mp4&mediaType=anime",
                false
            ),
            Err(LocalRpcError::InvalidQueryParam {
                name: "mediaType",
                ..
            })
        ));
        let invalid_mt_payload = OpenMediaPayload {
            url: "https://example.com/v.mp4".to_string(),
            media_type: Some("Movie".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            validate_open_media_payload(&invalid_mt_payload, false),
            Err(LocalRpcError::InvalidPayload(_))
        ));
    }

    #[test]
    fn supports_open_action_t_alias_and_blocks_file_url_when_disallowed() {
        let parsed = parse_floatplay_uri(
            "floatplay://open?url=https%3A%2F%2Fexample.com%2Fvideo.m3u8&t=35",
            false,
        )
        .unwrap();
        match parsed {
            ParsedFloatPlayUri::Open { payload } => {
                assert_eq!(payload.start_time_sec, Some(35.0));
                assert_eq!(payload.url, "https://example.com/video.m3u8");
            }
            other => panic!("expected Open, got {other:?}"),
        }

        let blocked = parse_floatplay_uri(
            "floatplay://play?url=file%3A%2F%2F%2FC%3A%2Fmovie.mkv",
            false,
        )
        .unwrap_err();
        assert!(matches!(blocked, LocalRpcError::FileUrlForbidden(_)));

        let allowed = parse_floatplay_uri(
            "floatplay://play?url=file%3A%2F%2F%2FC%3A%2Fmovie.mkv",
            true,
        );
        assert!(allowed.is_ok());
    }

    #[test]
    fn rejects_malformed_and_invalid_uris() {
        assert!(parse_floatplay_uri("", false).is_err());
        assert!(parse_floatplay_uri("https://example.com/watch", false).is_err());
        assert!(parse_floatplay_uri("floatplay://play", false).is_err());
        assert!(parse_floatplay_uri("floatplay://unknown?url=https://a.b/v.mp4", false).is_err());
        assert!(parse_floatplay_uri(
            "floatplay://play?url=https://a.b/v.mp4&headers=not-json",
            false
        )
        .is_err());
        assert!(parse_floatplay_uri("floatplay://play?url=javascript:alert(1)", true).is_err());

        // Oversized URI rejected.
        let huge_uri = format!(
            "floatplay://open?url=https://example.com/{}",
            "a".repeat(MAX_FLOATPLAY_URI_LEN)
        );
        assert!(matches!(
            parse_floatplay_uri(&huge_uri, false),
            Err(LocalRpcError::InvalidUri(_))
        ));
    }

    #[test]
    fn queue_uri_always_forbids_file_urls_and_headers_reject_crlf() {
        assert!(matches!(
            parse_floatplay_uri(
                "floatplay://queue?url=file%3A%2F%2F%2FC%3A%2Fsecret.mkv",
                true
            ),
            Err(LocalRpcError::FileUrlForbidden(_))
        ));
        let file_payload = OpenMediaPayload {
            url: "file:///C:/secret.mkv".to_string(),
            ..Default::default()
        };
        assert!(matches!(
            build_queue_uri(&file_payload, None, false, None, None),
            Err(LocalRpcError::FileUrlForbidden(_))
        ));

        let mut bad_headers = BTreeMap::new();
        bad_headers.insert("X-Test".to_string(), "ok\r\nInjected: yes".to_string());
        let crlf_payload = OpenMediaPayload {
            url: "https://example.com/v.mp4".to_string(),
            headers: Some(bad_headers),
            ..Default::default()
        };
        assert!(matches!(
            validate_open_media_payload(&crlf_payload, false),
            Err(LocalRpcError::InvalidPayload(_))
        ));
    }

    #[test]
    fn classifies_cli_arguments_for_playlists_videos_streams_and_deep_links() {
        let args = [
            "floatplay.exe",
            "--minimized",
            r"C:\Users\Rick\AppData\Local\Temp\stremio-export.m3u",
            "/tmp/live-stream.m3u8",
            r"D:\Movies\Anime.Episode.01.MKV",
            "file:///C:/Movies/local-clip.mp4",
            "https://cdn.example.com/master.m3u8?token=xyz",
            "http://127.0.0.1:11470/hash/0",
            "floatplay://wake?client=extension",
        ];

        let classified = classify_cli_args(args, true, false);
        assert_eq!(classified.len(), 8);

        assert!(matches!(classified[0], Ok(CliTarget::Ignored(_))));
        assert!(matches!(classified[1], Ok(CliTarget::PlaylistFile(_))));
        assert!(matches!(classified[2], Ok(CliTarget::PlaylistFile(_))));
        assert!(matches!(classified[3], Ok(CliTarget::VideoFile(_))));
        assert!(matches!(classified[4], Ok(CliTarget::VideoFile(_))));
        assert!(matches!(
            classified[5],
            Ok(CliTarget::StreamUrl {
                is_hls_playlist: true,
                ..
            })
        ));
        assert!(matches!(
            classified[6],
            Ok(CliTarget::StreamUrl {
                is_hls_playlist: false,
                ..
            })
        ));
        assert!(matches!(
            classified[7],
            Ok(CliTarget::DeepLink(ParsedFloatPlayUri::Wake { .. }))
        ));

        // Webpage deep link trying to sneak file:// is rejected when allow_file_url_in_deep_link = false
        let sneaky = classify_cli_arg("floatplay://play?url=file:///C:/secret.mp4", false);
        assert!(matches!(sneaky, Err(LocalRpcError::FileUrlForbidden(_))));
    }

    #[test]
    fn parses_external_player_cli_options_for_stremio_desktop_and_standard_flags() {
        let opts = parse_external_player_cli_options(
            [
                "floatplay.exe",
                "--stremio-desktop",
                "--start-time=142.5",
                "--sub-file=https://subs.strem.io/en.vtt",
                "--sub-file=C:\\Subs\\movie.pt-br.srt",
                "--title=Breaking Bad S01E01",
                "http://127.0.0.1:11470/0123456789abcdef/0",
            ],
            true,
        );
        assert!(opts.from_stremio_desktop);
        assert_eq!(opts.start_time_sec, Some(142.5));
        assert_eq!(
            opts.subtitle_urls,
            vec![
                "https://subs.strem.io/en.vtt".to_string(),
                "C:\\Subs\\movie.pt-br.srt".to_string(),
            ]
        );
        assert_eq!(opts.title.as_deref(), Some("Breaking Bad S01E01"));

        let spaced = parse_external_player_cli_options(
            [
                "--start",
                "01:02:03.5",
                "--sub",
                "https://subs.example/es.srt",
                "--sub",
                "https://subs.example/es.srt",
                "--meta-title",
                "Frieren E05",
                "--start-time=-10",
                "--start-time=NaN",
            ],
            false,
        );
        assert!(!spaced.from_stremio_desktop);
        assert_eq!(spaced.start_time_sec, Some(3723.5));
        assert_eq!(
            spaced.subtitle_urls,
            vec!["https://subs.example/es.srt".to_string()]
        );
        assert_eq!(spaced.title.as_deref(), Some("Frieren E05"));

        let empty = parse_external_player_cli_options(["floatplay.exe", "D:\\video.mkv"], true);
        assert_eq!(empty, ExternalPlayerCliOptions::default());

        let quoted_and_split = parse_external_player_cli_options(
            [
                "floatplay.exe",
                "\"--stremio-desktop\"",
                "--start-time=\"45\"",
                "--sub-file=C:\\Users\\First",
                "Last\\AppData\\Local\\Temp\\stremio-floatplay-subtitles.srt",
                "--title=\"Frieren E01\"",
                "http://127.0.0.1:11470/abcdef0123456789/0",
            ],
            true,
        );
        assert!(quoted_and_split.from_stremio_desktop);
        assert_eq!(quoted_and_split.start_time_sec, Some(45.0));
        assert_eq!(
            quoted_and_split.subtitle_urls,
            vec![
                r"C:\Users\First Last\AppData\Local\Temp\stremio-floatplay-subtitles.srt"
                    .to_string()
            ]
        );
        assert_eq!(quoted_and_split.title.as_deref(), Some("Frieren E01"));

        let quoted_sub_val =
            parse_external_player_cli_options(["--sub-file=\"C:\\Subs\\My Show\\sub.vtt\""], false);
        assert_eq!(
            quoted_sub_val.subtitle_urls,
            vec![r"C:\Subs\My Show\sub.vtt".to_string()]
        );
        assert!(matches!(
            classify_cli_arg("\"http://127.0.0.1:11470/hash/0\"", false),
            Ok(CliTarget::StreamUrl { ref url, .. }) if url == "http://127.0.0.1:11470/hash/0"
        ));
    }

    #[test]
    fn queue_uri_round_trips_and_sanitizes_thumbnail_and_duration() {
        let payload = OpenMediaPayload {
            url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
            title: Some("Rick Astley".to_string()),
            ..Default::default()
        };

        // Backwards-compatible URI without thumbnail/duration still parses cleanly.
        let legacy = parse_floatplay_uri(
            "floatplay://queue?url=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3DdQw4w9WgXcQ&playNext=true",
            false,
        )
        .unwrap();
        assert_eq!(
            legacy,
            ParsedFloatPlayUri::Queue {
                payload: OpenMediaPayload {
                    url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
                    ..Default::default()
                },
                resolve_with_ytdlp: None,
                play_next: true,
                thumbnail_url: None,
                duration_sec: None,
            }
        );

        // Full round-trip preserves valid http(s) thumbnail and finite positive duration.
        let thumb = "https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg";
        let uri = build_queue_uri(&payload, Some(true), true, Some(thumb), Some(212.5)).unwrap();
        assert!(uri.contains("thumbnailUrl="));
        assert!(uri.contains("durationSec=212.5"));
        let parsed = parse_floatplay_uri(&uri, false).unwrap();
        assert_eq!(
            parsed,
            ParsedFloatPlayUri::Queue {
                payload: payload.clone(),
                resolve_with_ytdlp: Some(true),
                play_next: true,
                thumbnail_url: Some(thumb.to_string()),
                duration_sec: Some(212.5),
            }
        );

        // Invalid thumbnails and non-positive/non-finite durations are sanitized away.
        let oversized = format!(
            "https://img.example/{}.jpg",
            "a".repeat(MAX_THUMBNAIL_URL_LEN)
        );
        for bad_thumb in [
            "javascript:alert(1)",
            "data:image/png;base64,AAAA",
            "https://user:pass@img.example/t.jpg",
            "https://img.example/t.jpg#frag",
            oversized.as_str(),
        ] {
            let built = build_queue_uri(&payload, None, false, Some(bad_thumb), Some(0.0)).unwrap();
            assert!(!built.contains("thumbnailUrl="), "should drop {bad_thumb}");
            assert!(!built.contains("durationSec="));
        }

        let bad_parsed = parse_floatplay_uri(
            "floatplay://queue?url=https%3A%2F%2Fexample.com%2Fv.mp4&thumbnailUrl=javascript%3Aalert(1)&durationSec=-5",
            false,
        )
        .unwrap();
        assert!(matches!(
            bad_parsed,
            ParsedFloatPlayUri::Queue {
                thumbnail_url: None,
                duration_sec: None,
                ..
            }
        ));
    }
}
