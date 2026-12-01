use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use mpv_bridge::types::{ChapterInfo, OpenMediaPayload, SubtitleInput, SubtitleSource};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use url::Url;
use uuid::Uuid;

use crate::error::LocalRpcError;

/// Official GitHub REST API endpoint for the latest `yt-dlp` release.
pub const YTDLP_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest";

const DEFAULT_EXTRACT_TIMEOUT_SECS: u64 = 30;
const SUBTITLE_EXT_PRIORITY: &[&str] = &["ass", "ssa", "srt", "vtt", "lrc", "ttml"];
const SKIPPED_SUBTITLE_EXTS: &[&str] = &["json3", "srv1", "srv2", "srv3"];

/// Platform-specific `yt-dlp` binary filename (`yt-dlp.exe` on Windows, `yt-dlp` elsewhere).
pub fn ytdlp_binary_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "yt-dlp.exe"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "yt-dlp"
    }
}

/// Returns the managed binary destination path `<app_data>/bin/yt-dlp(.exe)`.
pub fn managed_ytdlp_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("bin").join(ytdlp_binary_name())
}

/// Preferred GitHub release asset names for the current target OS/architecture.
pub fn preferred_release_asset_names() -> &'static [&'static str] {
    #[cfg(all(target_os = "windows", target_arch = "x86"))]
    {
        &["yt-dlp_x86.exe", "yt-dlp.exe"]
    }
    #[cfg(all(target_os = "windows", not(target_arch = "x86")))]
    {
        &["yt-dlp.exe"]
    }
    #[cfg(target_os = "macos")]
    {
        &["yt-dlp_macos", "yt-dlp"]
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        &["yt-dlp_linux_aarch64", "yt-dlp_linux", "yt-dlp"]
    }
    #[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
    {
        &["yt-dlp_linux", "yt-dlp"]
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        &["yt-dlp"]
    }
}

/// Locates `yt-dlp` across an explicit override path, `<app_data>/bin`, executable dir, and `PATH`.
pub fn find_ytdlp_binary(
    explicit_path: Option<&Path>,
    app_data_dir: Option<&Path>,
) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(explicit) = explicit_path {
        if explicit.is_file() {
            return Some(explicit.to_path_buf());
        }
    }
    if let Some(app_data) = app_data_dir {
        candidates.push(app_data.join("bin"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.to_path_buf());
            candidates.push(parent.join("bin"));
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path_var));
    }

    find_ytdlp_in_dirs(&candidates)
}

/// Searches `dirs` in priority order for `yt-dlp(.exe)`.
pub fn find_ytdlp_in_dirs(dirs: &[PathBuf]) -> Option<PathBuf> {
    let primary_name = ytdlp_binary_name();
    for dir in dirs {
        let candidate = dir.join(primary_name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(target_os = "windows")]
        {
            let fallback = dir.join("yt-dlp.cmd");
            if fallback.is_file() {
                return Some(fallback);
            }
        }
    }
    None
}

/// Metadata describing a completed `yt-dlp` binary download/update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtDlpUpdateInfo {
    pub binary_path: PathBuf,
    pub tag_name: String,
    pub asset_name: String,
    pub download_url: String,
    pub bytes_written: u64,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubReleaseAsset {
    name: String,
    browser_download_url: String,
}

fn select_release_asset(release: &GitHubRelease) -> Option<&GitHubReleaseAsset> {
    for preferred in preferred_release_asset_names() {
        if let Some(asset) = release.assets.iter().find(|a| a.name == *preferred) {
            return Some(asset);
        }
    }
    None
}

/// Extracted stream URLs, headers, chapters, subtitles, and metadata from `yt-dlp --dump-single-json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YtDlpMediaInfo {
    pub video_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_url: Option<String>,
    #[serde(default)]
    pub http_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub chapters: Vec<ChapterInfo>,
    #[serde(default)]
    pub subtitles: Vec<SubtitleInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub youtube_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_sec: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webpage_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extractor_key: Option<String>,
    #[serde(default)]
    pub is_live: bool,
}

impl YtDlpMediaInfo {
    /// Converts the extracted media into an [`OpenMediaPayload`] ready for `mpv-bridge`.
    pub fn to_open_media_payload(
        &self,
        caller_headers: Option<&BTreeMap<String, String>>,
        start_time_sec: Option<f64>,
        source_origin: Option<String>,
    ) -> OpenMediaPayload {
        let mut merged_headers = self.http_headers.clone();
        if let Some(extra) = caller_headers {
            for (k, v) in extra {
                merged_headers.insert(k.clone(), v.clone());
            }
        }

        OpenMediaPayload {
            url: self.video_url.clone(),
            title: self.title.clone(),
            headers: if merged_headers.is_empty() {
                None
            } else {
                Some(merged_headers)
            },
            subtitles: if self.subtitles.is_empty() {
                None
            } else {
                Some(self.subtitles.clone())
            },
            imdb_id: None,
            season: None,
            episode: None,
            start_time_sec,
            source_origin,
        }
    }
}

/// Manages `yt-dlp` discovery, GitHub updates in `<app_data>/bin`, and single-item extraction.
#[derive(Debug, Clone)]
pub struct YtDlpManager {
    app_data_dir: Option<PathBuf>,
    explicit_binary_path: Option<PathBuf>,
    release_api_url: String,
    extract_timeout: Duration,
}

impl Default for YtDlpManager {
    fn default() -> Self {
        Self {
            app_data_dir: None,
            explicit_binary_path: None,
            release_api_url: YTDLP_LATEST_RELEASE_API.to_string(),
            extract_timeout: Duration::from_secs(DEFAULT_EXTRACT_TIMEOUT_SECS),
        }
    }
}

impl YtDlpManager {
    /// Creates a [`YtDlpManager`] storing managed binaries under `<app_data>/bin`.
    pub fn new(app_data_dir: impl Into<PathBuf>) -> Self {
        Self {
            app_data_dir: Some(app_data_dir.into()),
            ..Self::default()
        }
    }

    /// Creates a manager without an app-data directory (searches exe dir and `PATH`).
    pub fn system_only() -> Self {
        Self::default()
    }

    /// Overrides the `yt-dlp` executable path explicitly.
    pub fn with_binary_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.explicit_binary_path = Some(path.into());
        self
    }

    /// Overrides the GitHub release API URL (useful for testing against a local mock server).
    pub fn with_release_api_url(mut self, url: impl Into<String>) -> Self {
        self.release_api_url = url.into();
        self
    }

    /// Sets the extraction subprocess timeout.
    pub fn with_extract_timeout(mut self, timeout: Duration) -> Self {
        self.extract_timeout = timeout;
        self
    }

    /// Resolves the active `yt-dlp` binary path, if present on disk.
    pub fn locate_binary(&self) -> Option<PathBuf> {
        find_ytdlp_binary(
            self.explicit_binary_path.as_deref(),
            self.app_data_dir.as_deref(),
        )
    }

    /// Downloads/updates `yt-dlp` from GitHub Releases into `<app_data>/bin/yt-dlp(.exe)`.
    pub async fn update_binary(&self) -> Result<YtDlpUpdateInfo, LocalRpcError> {
        let app_data = self.app_data_dir.as_deref().ok_or_else(|| {
            LocalRpcError::YtDlpUpdateError(
                "app_data_dir is required to install yt-dlp".to_string(),
            )
        })?;
        let dest_path = managed_ytdlp_path(app_data);
        let bin_dir = dest_path
            .parent()
            .expect("managed_ytdlp_path always has a bin parent");

        let client = reqwest::Client::builder()
            .user_agent("FloatPlay/0.1.0")
            .timeout(Duration::from_secs(120))
            .build()?;

        let release: GitHubRelease = client
            .get(&self.release_api_url)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .send()
            .await?
            .error_for_status()
            .map_err(|err| {
                LocalRpcError::YtDlpUpdateError(format!("release lookup failed: {err}"))
            })?
            .json()
            .await
            .map_err(|err| {
                LocalRpcError::YtDlpUpdateError(format!("invalid release metadata JSON: {err}"))
            })?;

        let asset = select_release_asset(&release).ok_or_else(|| {
            LocalRpcError::YtDlpUpdateError(format!(
                "no matching asset in release `{}` for {:?}",
                release.tag_name,
                preferred_release_asset_names()
            ))
        })?;
        let asset_name = asset.name.clone();
        let download_url = asset.browser_download_url.clone();

        let bytes = client
            .get(&download_url)
            .send()
            .await?
            .error_for_status()
            .map_err(|err| {
                LocalRpcError::YtDlpUpdateError(format!("asset download failed: {err}"))
            })?
            .bytes()
            .await
            .map_err(|err| LocalRpcError::YtDlpUpdateError(format!("asset read failed: {err}")))?;

        if bytes.is_empty() {
            return Err(LocalRpcError::YtDlpUpdateError(
                "downloaded yt-dlp asset was empty".to_string(),
            ));
        }

        tokio::fs::create_dir_all(bin_dir).await?;
        let tmp_path = bin_dir.join(format!(".yt-dlp.{}.tmp", Uuid::new_v4().simple()));
        tokio::fs::write(&tmp_path, &bytes).await?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = tokio::fs::metadata(&tmp_path).await?.permissions();
            perms.set_mode(0o755);
            tokio::fs::set_permissions(&tmp_path, perms).await?;
        }

        tokio::fs::rename(&tmp_path, &dest_path).await?;

        Ok(YtDlpUpdateInfo {
            binary_path: dest_path,
            tag_name: release.tag_name,
            asset_name,
            download_url,
            bytes_written: bytes.len() as u64,
        })
    }

    /// Invokes `yt-dlp --dump-single-json --no-playlist` to extract playable stream URLs and metadata.
    pub async fn extract(
        &self,
        url: &str,
        headers: Option<&BTreeMap<String, String>>,
    ) -> Result<YtDlpMediaInfo, LocalRpcError> {
        let bin_path = self.locate_binary().ok_or_else(|| {
            LocalRpcError::YtDlpNotFound(
                "install or update yt-dlp into <app_data>/bin or add it to PATH".to_string(),
            )
        })?;

        let mut cmd = Command::new(&bin_path);
        cmd.arg("--dump-single-json")
            .arg("--no-playlist")
            .arg("--no-warnings")
            .arg("--format")
            .arg("bv*+ba/b");

        if let Some(headers) = headers {
            for (k, v) in headers {
                if k.contains(['\r', '\n']) || v.contains(['\r', '\n']) {
                    continue;
                }
                cmd.arg("--add-header").arg(format!("{k}: {v}"));
            }
        }

        cmd.arg("--").arg(url);
        cmd.kill_on_drop(true);

        #[cfg(windows)]
        {
            // CREATE_NO_WINDOW prevents flashing a console window when launched from the GUI host.
            cmd.creation_flags(0x0800_0000);
        }

        let output = tokio::time::timeout(self.extract_timeout, cmd.output())
            .await
            .map_err(|_| LocalRpcError::YtDlpExecutionFailed {
                code: None,
                stderr: format!("yt-dlp timed out after {:?}", self.extract_timeout),
            })??;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(LocalRpcError::YtDlpExecutionFailed {
                code: output.status.code(),
                stderr,
            });
        }

        let stdout = String::from_utf8(output.stdout).map_err(|err| {
            LocalRpcError::YtDlpParseError(format!("yt-dlp stdout was not valid UTF-8: {err}"))
        })?;

        parse_ytdlp_json(&stdout)
    }
}

#[derive(Debug, Deserialize)]
struct RawYtDlpRoot {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    webpage_url: Option<String>,
    #[serde(default)]
    original_url: Option<String>,
    #[serde(default)]
    extractor: Option<String>,
    #[serde(default)]
    extractor_key: Option<String>,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    is_live: Option<bool>,
    #[serde(default)]
    http_headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    requested_formats: Option<Vec<RawYtDlpFormat>>,
    #[serde(default)]
    formats: Option<Vec<RawYtDlpFormat>>,
    #[serde(default)]
    chapters: Option<Vec<RawYtDlpChapter>>,
    #[serde(default)]
    subtitles: Option<BTreeMap<String, Vec<RawYtDlpSubtitle>>>,
    #[serde(default)]
    automatic_captions: Option<BTreeMap<String, Vec<RawYtDlpSubtitle>>>,
    #[serde(default)]
    entries: Option<Vec<RawYtDlpRoot>>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawYtDlpFormat {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    vcodec: Option<String>,
    #[serde(default)]
    acodec: Option<String>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    tbr: Option<f64>,
    #[serde(default)]
    vbr: Option<f64>,
    #[serde(default)]
    abr: Option<f64>,
    #[serde(default)]
    http_headers: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Deserialize)]
struct RawYtDlpChapter {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    start_time: Option<f64>,
    #[serde(default)]
    end_time: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct RawYtDlpSubtitle {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    ext: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

/// Parses `yt-dlp --dump-single-json --no-playlist` stdout into [`YtDlpMediaInfo`].
pub fn parse_ytdlp_json(raw_json: &str) -> Result<YtDlpMediaInfo, LocalRpcError> {
    let mut root: RawYtDlpRoot = serde_json::from_str(raw_json)
        .map_err(|err| LocalRpcError::YtDlpParseError(format!("invalid JSON: {err}")))?;

    // If `--dump-single-json` returned a single-entry wrapper without top-level stream URLs,
    // unwrap the first entry cleanly.
    if root.url.is_none()
        && root.requested_formats.is_none()
        && root.formats.is_none()
        && root
            .entries
            .as_ref()
            .map(|e| !e.is_empty())
            .unwrap_or(false)
    {
        if let Some(mut entries) = root.entries.take() {
            if !entries.is_empty() {
                root = entries.remove(0);
            }
        }
    }

    let mut http_headers = root.http_headers.unwrap_or_default();
    let (video_url, audio_url) = select_streams(
        root.requested_formats.as_deref(),
        root.url.as_deref(),
        root.formats.as_deref(),
        &mut http_headers,
    )?;

    let chapters = parse_chapters(root.chapters.unwrap_or_default());
    let subtitles = parse_subtitles(
        root.subtitles.unwrap_or_default(),
        root.automatic_captions.unwrap_or_default(),
    );

    let extractor_key = root.extractor_key.or(root.extractor);
    let youtube_id = resolve_youtube_id(
        extractor_key.as_deref(),
        root.id.as_deref(),
        root.webpage_url.as_deref(),
        root.original_url.as_deref(),
    );

    Ok(YtDlpMediaInfo {
        video_url,
        audio_url,
        http_headers,
        chapters,
        subtitles,
        youtube_id,
        title: root.title,
        duration_sec: root.duration.filter(|d| d.is_finite() && *d >= 0.0),
        webpage_url: root.webpage_url.or(root.original_url),
        extractor_key,
        is_live: root.is_live.unwrap_or(false),
    })
}

fn format_has_video(fmt: &RawYtDlpFormat) -> bool {
    fmt.vcodec
        .as_deref()
        .map(|v| !v.eq_ignore_ascii_case("none"))
        .unwrap_or(true)
}

fn format_has_audio(fmt: &RawYtDlpFormat) -> bool {
    fmt.acodec
        .as_deref()
        .map(|a| !a.eq_ignore_ascii_case("none"))
        .unwrap_or(false)
}

fn is_usable_format(fmt: &RawYtDlpFormat) -> bool {
    let Some(url) = fmt.url.as_deref() else {
        return false;
    };
    if url.trim().is_empty() {
        return false;
    }
    !matches!(fmt.protocol.as_deref(), Some("mhtml"))
}

fn merge_headers(dst: &mut BTreeMap<String, String>, src: Option<&BTreeMap<String, String>>) {
    if let Some(src) = src {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
}

fn select_streams(
    requested_formats: Option<&[RawYtDlpFormat]>,
    top_level_url: Option<&str>,
    formats: Option<&[RawYtDlpFormat]>,
    http_headers: &mut BTreeMap<String, String>,
) -> Result<(String, Option<String>), LocalRpcError> {
    if let Some(req) = requested_formats {
        let usable: Vec<&RawYtDlpFormat> = req.iter().filter(|f| is_usable_format(f)).collect();
        if !usable.is_empty() {
            let video_fmt = usable
                .iter()
                .copied()
                .find(|f| format_has_video(f))
                .or_else(|| usable.first().copied());

            if let Some(vf) = video_fmt {
                merge_headers(http_headers, vf.http_headers.as_ref());
                let video_url = vf.url.clone().expect("usable format has url");

                let audio_url = if !format_has_audio(vf) {
                    usable
                        .iter()
                        .copied()
                        .find(|f| format_has_audio(f) && !std::ptr::eq(*f, vf))
                        .and_then(|af| {
                            if let Some(ah) = &af.http_headers {
                                for (k, v) in ah {
                                    http_headers.entry(k.clone()).or_insert_with(|| v.clone());
                                }
                            }
                            af.url.clone()
                        })
                } else {
                    None
                };

                return Ok((video_url, audio_url));
            }
        }
    }

    if let Some(url) = top_level_url.filter(|u| !u.trim().is_empty()) {
        return Ok((url.to_string(), None));
    }

    if let Some(all_formats) = formats {
        let usable: Vec<&RawYtDlpFormat> =
            all_formats.iter().filter(|f| is_usable_format(f)).collect();
        let best_video = usable
            .iter()
            .copied()
            .filter(|f| format_has_video(f))
            .max_by(|a, b| {
                a.height
                    .unwrap_or(0)
                    .cmp(&b.height.unwrap_or(0))
                    .then_with(|| {
                        a.tbr
                            .or(a.vbr)
                            .unwrap_or(0.0)
                            .total_cmp(&b.tbr.or(b.vbr).unwrap_or(0.0))
                    })
            });

        if let Some(vf) = best_video {
            merge_headers(http_headers, vf.http_headers.as_ref());
            let video_url = vf.url.clone().expect("usable format has url");
            let audio_url = if !format_has_audio(vf) {
                usable
                    .iter()
                    .copied()
                    .filter(|f| format_has_audio(f) && !format_has_video(f))
                    .max_by(|a, b| {
                        a.abr
                            .or(a.tbr)
                            .unwrap_or(0.0)
                            .total_cmp(&b.abr.or(b.tbr).unwrap_or(0.0))
                    })
                    .or_else(|| usable.iter().copied().find(|f| format_has_audio(f)))
                    .and_then(|af| af.url.clone())
            } else {
                None
            };
            return Ok((video_url, audio_url));
        }

        // Audio-only stream fallback (e.g., podcasts/music).
        if let Some(af) = usable
            .iter()
            .copied()
            .filter(|f| format_has_audio(f))
            .max_by(|a, b| {
                a.abr
                    .or(a.tbr)
                    .unwrap_or(0.0)
                    .total_cmp(&b.abr.or(b.tbr).unwrap_or(0.0))
            })
        {
            merge_headers(http_headers, af.http_headers.as_ref());
            return Ok((af.url.clone().expect("usable format has url"), None));
        }
    }

    Err(LocalRpcError::YtDlpParseError(
        "yt-dlp JSON contained no playable stream URL".to_string(),
    ))
}

fn parse_chapters(raw_chapters: Vec<RawYtDlpChapter>) -> Vec<ChapterInfo> {
    raw_chapters
        .into_iter()
        .enumerate()
        .filter_map(|(idx, ch)| {
            let start = ch.start_time?;
            if !start.is_finite() || start < 0.0 {
                return None;
            }
            let end_sec = ch.end_time.filter(|e| e.is_finite() && *e >= start);
            Some(ChapterInfo {
                index: idx as u32,
                title: ch
                    .title
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| format!("Chapter {}", idx + 1)),
                start_sec: start,
                end_sec,
            })
        })
        .collect()
}

fn subtitle_rank(ext: Option<&str>) -> Option<usize> {
    let ext = ext?.to_ascii_lowercase();
    if SKIPPED_SUBTITLE_EXTS.contains(&ext.as_str()) {
        return None;
    }
    Some(
        SUBTITLE_EXT_PRIORITY
            .iter()
            .position(|p| *p == ext)
            .unwrap_or(SUBTITLE_EXT_PRIORITY.len()),
    )
}

fn pick_best_subtitle(entries: &[RawYtDlpSubtitle]) -> Option<&RawYtDlpSubtitle> {
    entries
        .iter()
        .filter(|s| {
            s.url
                .as_deref()
                .map(|u| !u.trim().is_empty())
                .unwrap_or(false)
        })
        .filter_map(|s| subtitle_rank(s.ext.as_deref()).map(|rank| (rank, s)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, s)| s)
}

fn parse_subtitles(
    manual: BTreeMap<String, Vec<RawYtDlpSubtitle>>,
    auto_captions: BTreeMap<String, Vec<RawYtDlpSubtitle>>,
) -> Vec<SubtitleInput> {
    let mut out = Vec::new();
    let mut seen_langs = HashSet::new();

    for (lang, entries) in manual {
        if let Some(best) = pick_best_subtitle(&entries) {
            let label = best
                .name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| lang.clone());
            seen_langs.insert(lang.to_ascii_lowercase());
            out.push(SubtitleInput {
                url: best.url.clone().expect("checked non-empty"),
                lang,
                label,
                is_default: None,
                source: Some(SubtitleSource::Ytdlp),
            });
        }
    }

    for (lang, entries) in auto_captions {
        if seen_langs.contains(&lang.to_ascii_lowercase()) {
            continue;
        }
        if let Some(best) = pick_best_subtitle(&entries) {
            let base_label = best
                .name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| lang.clone());
            out.push(SubtitleInput {
                url: best.url.clone().expect("checked non-empty"),
                lang,
                label: format!("{base_label} (Auto)"),
                is_default: None,
                source: Some(SubtitleSource::Ytdlp),
            });
        }
    }

    out
}

fn is_valid_youtube_id(candidate: &str) -> bool {
    candidate.len() == 11
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Extracts an 11-character YouTube video ID from common YouTube URL shapes.
pub fn extract_youtube_id_from_url(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();

    if host == "youtu.be" {
        let seg = parsed.path_segments()?.next()?;
        return is_valid_youtube_id(seg).then(|| seg.to_string());
    }

    if host == "youtube.com" || host.ends_with(".youtube.com") || host == "youtube-nocookie.com" {
        if let Some((_, v)) = parsed.query_pairs().find(|(k, _)| k == "v") {
            let id = v.into_owned();
            if is_valid_youtube_id(&id) {
                return Some(id);
            }
        }
        let segments: Vec<&str> = parsed.path_segments()?.collect();
        if segments.len() >= 2
            && matches!(segments[0], "shorts" | "embed" | "live" | "v")
            && is_valid_youtube_id(segments[1])
        {
            return Some(segments[1].to_string());
        }
    }

    None
}

fn resolve_youtube_id(
    extractor_key: Option<&str>,
    id: Option<&str>,
    webpage_url: Option<&str>,
    original_url: Option<&str>,
) -> Option<String> {
    if let Some(key) = extractor_key {
        if key.to_ascii_lowercase().contains("youtube") {
            if let Some(id) = id.filter(|id| is_valid_youtube_id(id)) {
                return Some(id.to_string());
            }
        }
    }

    webpage_url
        .and_then(extract_youtube_id_from_url)
        .or_else(|| original_url.and_then(extract_youtube_id_from_url))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Json, Router};

    #[test]
    fn locates_managed_ytdlp_binary_in_app_data_bin() {
        let root =
            std::env::temp_dir().join(format!("floatplay_ytdlp_{}", Uuid::new_v4().simple()));
        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let bin_path = managed_ytdlp_path(&root);
        std::fs::write(&bin_path, b"stub-binary").unwrap();

        let located = find_ytdlp_binary(None, Some(&root));
        assert_eq!(located.as_deref(), Some(bin_path.as_path()));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_youtube_requested_formats_headers_chapters_subs_and_id() {
        let fixture = r#"{
            "id": "dQw4w9WgXcQ",
            "title": "Sample Video Title",
            "webpage_url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "extractor_key": "Youtube",
            "duration": 212.4,
            "is_live": false,
            "http_headers": {
                "User-Agent": "Mozilla/5.0",
                "Accept-Language": "en-US,en;q=0.9"
            },
            "requested_formats": [
                {
                    "format_id": "248",
                    "url": "https://rr1---sn.googlevideo.com/videoplayback?itag=248",
                    "vcodec": "vp9",
                    "acodec": "none",
                    "height": 1080,
                    "http_headers": {
                        "Referer": "https://www.youtube.com/"
                    }
                },
                {
                    "format_id": "251",
                    "url": "https://rr1---sn.googlevideo.com/videoplayback?itag=251",
                    "vcodec": "none",
                    "acodec": "opus"
                }
            ],
            "chapters": [
                { "title": "Intro", "start_time": 0.0, "end_time": 18.5 },
                { "title": "Main Segment", "start_time": 18.5, "end_time": 212.4 }
            ],
            "subtitles": {
                "en": [
                    { "ext": "json3", "url": "https://www.youtube.com/api/timedtext?fmt=json3", "name": "English" },
                    { "ext": "vtt", "url": "https://www.youtube.com/api/timedtext?fmt=vtt", "name": "English" }
                ]
            },
            "automatic_captions": {
                "en": [
                    { "ext": "vtt", "url": "https://www.youtube.com/api/timedtext?kind=asr", "name": "English (auto)" }
                ],
                "ja": [
                    { "ext": "srt", "url": "https://www.youtube.com/api/timedtext?lang=ja&fmt=srt", "name": "Japanese" }
                ]
            }
        }"#;

        let parsed = parse_ytdlp_json(fixture).unwrap();
        assert_eq!(
            parsed.video_url,
            "https://rr1---sn.googlevideo.com/videoplayback?itag=248"
        );
        assert_eq!(
            parsed.audio_url.as_deref(),
            Some("https://rr1---sn.googlevideo.com/videoplayback?itag=251")
        );
        assert_eq!(parsed.youtube_id.as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(parsed.title.as_deref(), Some("Sample Video Title"));
        assert_eq!(parsed.duration_sec, Some(212.4));
        assert_eq!(
            parsed.http_headers.get("User-Agent").map(String::as_str),
            Some("Mozilla/5.0")
        );
        assert_eq!(
            parsed.http_headers.get("Referer").map(String::as_str),
            Some("https://www.youtube.com/")
        );
        assert_eq!(parsed.chapters.len(), 2);
        assert_eq!(parsed.chapters[0].title, "Intro");
        assert_eq!(parsed.chapters[0].end_sec, Some(18.5));

        // Manual `en` picks `.vtt` over skipped `json3`, and auto `ja` is included while auto `en` is deduplicated.
        assert_eq!(parsed.subtitles.len(), 2);
        assert_eq!(parsed.subtitles[0].lang, "en");
        assert!(parsed.subtitles[0].url.ends_with("fmt=vtt"));
        assert_eq!(parsed.subtitles[0].source, Some(SubtitleSource::Ytdlp));
        assert_eq!(parsed.subtitles[1].lang, "ja");
        assert_eq!(parsed.subtitles[1].label, "Japanese (Auto)");
    }

    #[test]
    fn parses_top_level_single_url_and_formats_fallback() {
        let direct = r#"{
            "id": "998877",
            "title": "Direct Stream",
            "extractor_key": "Vimeo",
            "webpage_url": "https://vimeo.com/998877",
            "url": "https://cdn.vimeo.example/video.mp4",
            "http_headers": { "Referer": "https://vimeo.com/" }
        }"#;
        let parsed = parse_ytdlp_json(direct).unwrap();
        assert_eq!(parsed.video_url, "https://cdn.vimeo.example/video.mp4");
        assert_eq!(parsed.audio_url, None);
        assert_eq!(parsed.youtube_id, None);

        let formats_only = r#"{
            "id": "abc",
            "extractor_key": "Generic",
            "formats": [
                { "url": "https://cdn.example/story.mhtml", "protocol": "mhtml", "vcodec": "none", "acodec": "none" },
                { "url": "https://cdn.example/720p.mp4", "vcodec": "avc1", "acodec": "none", "height": 720, "tbr": 1500.0 },
                { "url": "https://cdn.example/1080p.mp4", "vcodec": "avc1", "acodec": "none", "height": 1080, "tbr": 3200.0 },
                { "url": "https://cdn.example/audio.m4a", "vcodec": "none", "acodec": "mp4a", "abr": 128.0 }
            ]
        }"#;
        let fallback = parse_ytdlp_json(formats_only).unwrap();
        assert_eq!(fallback.video_url, "https://cdn.example/1080p.mp4");
        assert_eq!(
            fallback.audio_url.as_deref(),
            Some("https://cdn.example/audio.m4a")
        );
    }

    #[test]
    fn extracts_youtube_ids_from_various_url_shapes() {
        assert_eq!(
            extract_youtube_id_from_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42")
                .as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_youtube_id_from_url("https://youtu.be/dQw4w9WgXcQ?si=test").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_youtube_id_from_url("https://www.youtube.com/shorts/dQw4w9WgXcQ").as_deref(),
            Some("dQw4w9WgXcQ")
        );
        assert_eq!(
            extract_youtube_id_from_url("https://vimeo.com/123456"),
            None
        );
    }

    #[tokio::test]
    async fn updates_ytdlp_from_github_release_api_into_app_data_bin() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let asset_name = preferred_release_asset_names()[0].to_string();
        let asset_url = format!("http://{addr}/download/{asset_name}");

        let app = Router::new()
            .route(
                "/repos/yt-dlp/yt-dlp/releases/latest",
                get({
                    let asset_name = asset_name.clone();
                    let asset_url = asset_url.clone();
                    move || async move {
                        Json(serde_json::json!({
                            "tag_name": "2026.11.30",
                            "assets": [
                                {
                                    "name": asset_name,
                                    "browser_download_url": asset_url
                                }
                            ]
                        }))
                    }
                }),
            )
            .route(
                &format!("/download/{asset_name}"),
                get(|| async { b"MZ-MOCK-YTDLP-BINARY".to_vec() }),
            );

        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let app_data =
            std::env::temp_dir().join(format!("floatplay_ytdlp_upd_{}", Uuid::new_v4().simple()));
        let manager = YtDlpManager::new(&app_data)
            .with_release_api_url(format!("http://{addr}/repos/yt-dlp/yt-dlp/releases/latest"));

        let info = manager.update_binary().await.unwrap();
        assert_eq!(info.tag_name, "2026.11.30");
        assert_eq!(info.asset_name, asset_name);
        assert_eq!(info.binary_path, managed_ytdlp_path(&app_data));
        assert_eq!(
            std::fs::read(&info.binary_path).unwrap(),
            b"MZ-MOCK-YTDLP-BINARY"
        );
        assert_eq!(manager.locate_binary(), Some(info.binary_path));

        server_task.abort();
        let _ = std::fs::remove_dir_all(&app_data);
    }
}
