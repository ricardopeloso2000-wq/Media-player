//! Pure `libmpv` option builders, header translators, labeled filter graph
//! commands, cursor-focal zoom/pan math, and GLSL shader path resolution.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::types::{
    BufferPreset, CropRect, CropSetting, EngineError, EqBandsDb, OpenMediaPayload,
    PitchCorrectionMode, ShaderPreset, SilenceSkipConfig, VideoModifiers, EQ_BAND_FREQUENCIES_HZ,
};

/// Center frequencies (Hz) for FFmpeg `superequalizer` bands `1b`..`18b`.
const SUPEREQUALIZER_BAND_FREQS_HZ: [f64; 18] = [
    65.0, 92.0, 131.0, 185.0, 262.0, 370.0, 523.0, 740.0, 1047.0, 1480.0, 2093.0, 2960.0, 4186.0,
    5920.0, 8372.0, 11840.0, 16744.0, 20000.0,
];

/// Abstract `libmpv` operation emitted by pure filter/modifier planners.
#[derive(Debug, Clone, PartialEq)]
pub enum MpvOp {
    SetPropertyString { name: String, value: String },
    SetPropertyF64 { name: String, value: f64 },
    SetPropertyI64 { name: String, value: i64 },
    Command(Vec<String>),
}

/// Translated HTTP header fields for `libmpv` (`referrer`, `user-agent`, `http-header-fields`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TranslatedHeaders {
    pub referrer: Option<String>,
    pub user_agent: Option<String>,
    pub http_header_fields: Vec<String>,
}

impl TranslatedHeaders {
    /// Returns `true` when no `referrer`, `user-agent`, or custom HTTP headers are present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.referrer.is_none() && self.user_agent.is_none() && self.http_header_fields.is_empty()
    }

    /// Formats `http_header_fields` into an `mpv` `OPT_STRINGLIST`-safe string.
    #[must_use]
    pub fn format_http_header_fields(&self) -> String {
        self.http_header_fields
            .iter()
            .map(|entry| escape_mpv_list_item(entry))
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Converts translated headers into `mpv` property assignments, clearing
    /// stale header properties when absent on the new payload.
    #[must_use]
    pub fn to_mpv_ops(&self) -> Vec<MpvOp> {
        vec![
            MpvOp::SetPropertyString {
                name: "referrer".to_string(),
                value: self.referrer.clone().unwrap_or_default(),
            },
            MpvOp::SetPropertyString {
                name: "user-agent".to_string(),
                value: self.user_agent.clone().unwrap_or_default(),
            },
            MpvOp::SetPropertyString {
                name: "http-header-fields".to_string(),
                value: self.format_http_header_fields(),
            },
        ]
    }
}

/// Target operating system for `libmpv` initialization option selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MpvTargetOs {
    Windows,
    MacOs,
    Linux,
}

impl MpvTargetOs {
    /// Returns the compile-time target OS.
    #[must_use]
    pub const fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            Self::Linux
        }
    }
}

/// Builds pre-initialization `libmpv` options for hardware decoding and window embedding.
#[must_use]
pub fn build_init_options(wid: Option<i64>) -> Vec<(&'static str, String)> {
    build_init_options_for_platform(wid, MpvTargetOs::current())
}

/// Builds `libmpv` demuxer/cache options for the requested [`BufferPreset`] and stream type.
#[must_use]
pub fn build_buffer_options(preset: BufferPreset, is_live: bool) -> Vec<(&'static str, String)> {
    let (readahead_secs, max_bytes, max_back_bytes, pause_wait, probesize, analyzeduration) =
        if is_live {
            let (readahead, wait) = match preset {
                BufferPreset::LowInternet => ("25", "2.0"),
                BufferPreset::FastStart | BufferPreset::Balanced => ("15", "1.0"),
            };
            (readahead, "67108864", "16777216", wait, "1048576", "2.0")
        } else {
            match preset {
                BufferPreset::FastStart => ("20", "67108864", "16777216", "2.0", "262144", "0.5"),
                BufferPreset::Balanced => ("60", "134217728", "33554432", "3.0", "262144", "0.5"),
                BufferPreset::LowInternet => {
                    ("120", "268435456", "67108864", "5.0", "524288", "1.0")
                }
            }
        };

    vec![
        ("demuxer-readahead-secs", readahead_secs.to_string()),
        ("demuxer-max-bytes", max_bytes.to_string()),
        ("demuxer-max-back-bytes", max_back_bytes.to_string()),
        ("demuxer-donate-buffer", "no".to_string()),
        ("cache-pause", "yes".to_string()),
        // Wait at start and after underruns until `cache-pause-wait` (`2.0`–`5.0s`) fills
        // both video and audio demuxers so playback never progresses silently on a single track.
        ("cache-pause-initial", "yes".to_string()),
        ("cache-pause-wait", pause_wait.to_string()),
        ("demuxer-lavf-probesize", probesize.to_string()),
        ("demuxer-lavf-analyzeduration", analyzeduration.to_string()),
        ("hls-bitrate", "max".to_string()),
    ]
}

/// Returns `true` when `url` is an HTTP(S) URL targeting loopback (`127.0.0.1`, `localhost`, `[::1]`).
#[must_use]
pub fn is_loopback_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(s) = lower.strip_prefix("http://") {
        s
    } else if let Some(s) = lower.strip_prefix("https://") {
        s
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// Builds bounded FFmpeg `stream-lavf-o` reconnect options for `libmpv`.
/// Loopback proxy URLs omit `reconnect_streamed=1` so explicit HTTP 403/410/416 responses
/// from the local proxy terminate promptly instead of looping indefinitely.
#[must_use]
pub fn build_stream_lavf_options(media_url: Option<&str>) -> String {
    if media_url.is_some_and(is_loopback_http_url) {
        "reconnect=1,reconnect_on_network_error=1,reconnect_delay_max=2,reconnect_max_retries=3,http_persistent=1"
            .to_string()
    } else {
        "reconnect=1,reconnect_streamed=1,reconnect_on_network_error=1,reconnect_delay_max=5,reconnect_max_retries=3,http_persistent=1"
            .to_string()
    }
}

/// Platform-parameterized variant of [`build_init_options`] for deterministic tests.
#[must_use]
pub fn build_init_options_for_platform(
    wid: Option<i64>,
    target_os: MpvTargetOs,
) -> Vec<(&'static str, String)> {
    let mut opts = Vec::with_capacity(28);
    if let Some(hwnd) = wid {
        opts.push(("wid", hwnd.to_string()));
    }
    opts.push(("config", "no".to_string()));
    opts.push(("load-scripts", "no".to_string()));
    opts.push(("ytdl", "no".to_string()));
    opts.push(("vo", "gpu-next".to_string()));
    match target_os {
        MpvTargetOs::Windows => {
            opts.push(("gpu-api", "d3d11".to_string()));
        }
        MpvTargetOs::MacOs => {
            opts.push(("gpu-api", "auto".to_string()));
            opts.push(("macos-fs-animation-duration", "0".to_string()));
        }
        MpvTargetOs::Linux => {
            let gpu_context = if wid.is_some() { "x11egl" } else { "auto" };
            opts.push(("gpu-context", gpu_context.to_string()));
        }
    }
    opts.push(("hwdec", "auto-safe".to_string()));
    opts.push(("keep-open", "yes".to_string()));
    opts.push(("volume-max", "300".to_string()));
    opts.push(("sub-ass-override", "scale".to_string()));
    opts.push(("secondary-sub-ass-override", "scale".to_string()));
    opts.push(("sub-codepage", "auto".to_string()));
    opts.push(("sub-visibility", "yes".to_string()));
    opts.push(("idle", "yes".to_string()));
    opts.push(("osc", "no".to_string()));
    opts.push(("input-default-bindings", "no".to_string()));
    opts.push(("input-vo-keyboard", "no".to_string()));
    opts.push(("cache", "yes".to_string()));
    opts.push(("cache-pause", "yes".to_string()));
    opts.push(("cache-pause-initial", "yes".to_string()));
    opts.push(("cache-pause-wait", "3.0".to_string()));
    // Note: `demuxer-donate-buffer` requires mpv >= 0.38 and is applied soft-fail in `build_buffer_options`.
    opts.push(("demuxer-max-bytes", "134217728".to_string()));
    opts.push(("demuxer-max-back-bytes", "33554432".to_string()));
    opts.push(("demuxer-readahead-secs", "60".to_string()));
    opts.push(("network-timeout", "20".to_string()));
    opts.push(("stream-lavf-o", build_stream_lavf_options(None)));
    opts
}

/// Sanitizes an HTTP header name or value by stripping CR/LF/NUL characters.
fn sanitize_header_text(input: &str) -> String {
    input
        .chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '\0')
        .collect()
}

/// Escapes a single item for an `mpv` comma-separated string list (`OPT_STRINGLIST`).
///
/// When the value contains commas, quotes, backslashes, percent signs, or
/// leading/trailing whitespace, `mpv`'s length-prefixed `%<bytes>%<text>` form
/// preserves every character verbatim.
#[must_use]
pub fn escape_mpv_list_item(item: &str) -> String {
    let needs_len_prefix = item.is_empty()
        || item.contains([',', '"', '\\', '%'])
        || item.starts_with(char::is_whitespace)
        || item.ends_with(char::is_whitespace);

    if needs_len_prefix {
        format!("%{}%{}", item.len(), item)
    } else {
        item.to_string()
    }
}

/// Translates `OpenMediaPayload.headers` into `mpv` `referrer`, `user-agent`,
/// and `http-header-fields` entries while safely escaping commas and quotes.
#[must_use]
pub fn translate_http_headers(headers: Option<&BTreeMap<String, String>>) -> TranslatedHeaders {
    let mut out = TranslatedHeaders::default();
    let Some(map) = headers else {
        return out;
    };

    for (raw_key, raw_val) in map {
        let key = sanitize_header_text(raw_key.trim());
        if key.is_empty() {
            continue;
        }
        let val = sanitize_header_text(raw_val);
        let lower = key.to_ascii_lowercase();
        if lower == "referer" || lower == "referrer" {
            out.referrer = Some(val);
        } else if lower == "user-agent" {
            out.user_agent = Some(val);
        } else {
            out.http_header_fields.push(format!("{key}: {val}"));
        }
    }

    out
}

/// Convenience helper translating headers directly from an [`OpenMediaPayload`].
#[must_use]
pub fn translate_payload_headers(payload: &OpenMediaPayload) -> TranslatedHeaders {
    translate_http_headers(payload.headers.as_ref())
}

/// Builds the `af add @pitch:...` command arguments for the selected mode.
#[must_use]
pub fn build_pitch_filter_command(mode: PitchCorrectionMode) -> Vec<String> {
    let spec = match mode {
        PitchCorrectionMode::Scaletempo2 => "@pitch:scaletempo2=max-speed=8.0:min-speed=0.1",
        PitchCorrectionMode::Rubberband => "@pitch:rubberband=pitch=quality",
    };
    vec!["af".to_string(), "add".to_string(), spec.to_string()]
}

/// Builds the `af add @silence:...` or `af remove @silence` command arguments.
#[must_use]
pub fn build_silence_filter_command(config: &SilenceSkipConfig) -> Vec<String> {
    if config.enabled {
        let clamped = config.clamp();
        let spec = format!(
            "@silence:lavfi=[silencedetect=n={:.1}dB:d={:.3}]",
            clamped.threshold_db, clamped.min_silence_sec
        );
        vec!["af".to_string(), "add".to_string(), spec]
    } else {
        vec![
            "af".to_string(),
            "remove".to_string(),
            "@silence".to_string(),
        ]
    }
}

/// Builds the `af add @nightmode:...` or `af remove @nightmode` command arguments.
#[must_use]
pub fn build_night_mode_filter_command(enabled: bool) -> Vec<String> {
    if enabled {
        vec![
            "af".to_string(),
            "add".to_string(),
            "@nightmode:lavfi=[dynaudnorm=f=150:g=15:p=0.95]".to_string(),
        ]
    } else {
        vec![
            "af".to_string(),
            "remove".to_string(),
            "@nightmode".to_string(),
        ]
    }
}

/// Interpolates 10 octave-band EQ gains (dB) onto FFmpeg `superequalizer`'s 18 bands
/// (`1b`..`18b`, linear amplitude `0.0..=20.0`) and returns `af add @eq:...` or `af remove @eq`.
#[must_use]
pub fn build_eq_filter_command(bands_db: &EqBandsDb) -> Vec<String> {
    let is_flat = bands_db
        .iter()
        .all(|&db| !db.is_finite() || db.abs() < 0.01);
    if is_flat {
        return vec!["af".to_string(), "remove".to_string(), "@eq".to_string()];
    }

    let mut params = Vec::with_capacity(18);
    for (idx, &target_hz) in SUPEREQUALIZER_BAND_FREQS_HZ.iter().enumerate() {
        let gain_db = interpolate_eq_db(bands_db, target_hz).clamp(-24.0, 24.0);
        let linear = 10.0_f64.powf(gain_db / 20.0).clamp(0.0, 20.0);
        params.push(format!("{}b={:.3}", idx + 1, linear));
    }

    vec![
        "af".to_string(),
        "add".to_string(),
        format!("@eq:lavfi=[superequalizer={}]", params.join(":")),
    ]
}

fn interpolate_eq_db(bands_db: &EqBandsDb, freq_hz: f64) -> f64 {
    let log_f = freq_hz.ln();
    let first_hz = f64::from(EQ_BAND_FREQUENCIES_HZ[0]);
    if freq_hz <= first_hz {
        return if bands_db[0].is_finite() {
            bands_db[0]
        } else {
            0.0
        };
    }

    let last_idx = EQ_BAND_FREQUENCIES_HZ.len() - 1;
    let last_hz = f64::from(EQ_BAND_FREQUENCIES_HZ[last_idx]);
    if freq_hz >= last_hz {
        return if bands_db[last_idx].is_finite() {
            bands_db[last_idx]
        } else {
            0.0
        };
    }

    for i in 0..last_idx {
        let f0 = f64::from(EQ_BAND_FREQUENCIES_HZ[i]);
        let f1 = f64::from(EQ_BAND_FREQUENCIES_HZ[i + 1]);
        if (f0..=f1).contains(&freq_hz) {
            let t = (log_f - f0.ln()) / (f1.ln() - f0.ln());
            let d0 = if bands_db[i].is_finite() {
                bands_db[i]
            } else {
                0.0
            };
            let d1 = if bands_db[i + 1].is_finite() {
                bands_db[i + 1]
            } else {
                0.0
            };
            return d0 + t * (d1 - d0);
        }
    }

    0.0
}

/// Builds the temporary `@cropdetect` attach command (`vf add @cropdetect:...`).
#[must_use]
pub fn build_cropdetect_attach_command() -> Vec<String> {
    vec![
        "vf".to_string(),
        "add".to_string(),
        "@cropdetect:lavfi=[cropdetect=24:2:0]".to_string(),
    ]
}

/// Builds the `@cropdetect` removal command (`vf remove @cropdetect`).
#[must_use]
pub fn build_cropdetect_remove_command() -> Vec<String> {
    vec![
        "vf".to_string(),
        "remove".to_string(),
        "@cropdetect".to_string(),
    ]
}

/// Builds `vf add @crop:crop=w:h:x:y` or `vf remove @crop`.
#[must_use]
pub fn build_crop_filter_command(crop: Option<CropRect>) -> Vec<String> {
    match crop {
        Some(rect) if rect.w > 0 && rect.h > 0 => vec![
            "vf".to_string(),
            "add".to_string(),
            format!("@crop:crop={}:{}:{}:{}", rect.w, rect.h, rect.x, rect.y),
        ],
        _ => vec!["vf".to_string(), "remove".to_string(), "@crop".to_string()],
    }
}

/// Parses `vf-metadata/cropdetect` JSON emitted by `libmpv` into a [`CropRect`].
pub fn parse_cropdetect_metadata_json(json_str: &str) -> Result<CropRect, EngineError> {
    let map: serde_json::Map<String, serde_json::Value> = serde_json::from_str(json_str)
        .map_err(|err| EngineError::CropDetectFailed(format!("invalid metadata JSON: {err}")))?;

    let parse_dim = |key: &str| -> Result<u32, EngineError> {
        let val = map.get(key).ok_or_else(|| {
            EngineError::CropDetectFailed(format!("missing `{key}` in cropdetect metadata"))
        })?;
        match val {
            serde_json::Value::Number(num) => num
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| EngineError::CropDetectFailed(format!("invalid `{key}` number"))),
            serde_json::Value::String(s) => s
                .trim()
                .parse::<u32>()
                .map_err(|_| EngineError::CropDetectFailed(format!("invalid `{key}` value `{s}`"))),
            _ => Err(EngineError::CropDetectFailed(format!(
                "unexpected JSON type for `{key}`"
            ))),
        }
    };

    let rect = CropRect {
        w: parse_dim("lavfi.cropdetect.w")?,
        h: parse_dim("lavfi.cropdetect.h")?,
        x: parse_dim("lavfi.cropdetect.x")?,
        y: parse_dim("lavfi.cropdetect.y")?,
    };
    if rect.w == 0 || rect.h == 0 {
        return Err(EngineError::CropDetectFailed(
            "detected crop rectangle has zero width or height".to_string(),
        ));
    }
    Ok(rect)
}

/// Builds `vf add @sharpen:...` or `vf remove @sharpen`.
#[must_use]
pub fn build_sharpen_filter_command(sharpen: f64) -> Vec<String> {
    let clamped = if sharpen.is_finite() {
        sharpen.clamp(0.0, 5.0)
    } else {
        0.0
    };
    if clamped > 0.0 {
        vec![
            "vf".to_string(),
            "add".to_string(),
            format!("@sharpen:lavfi=[unsharp=5:5:{clamped:.2}:5:5:0.0]"),
        ]
    } else {
        vec![
            "vf".to_string(),
            "remove".to_string(),
            "@sharpen".to_string(),
        ]
    }
}

/// Builds `vf add @deband:...` or `vf remove @deband`.
#[must_use]
pub fn build_deband_filter_command(enabled: bool) -> Vec<String> {
    if enabled {
        vec![
            "vf".to_string(),
            "add".to_string(),
            "@deband:lavfi=[deband]".to_string(),
        ]
    } else {
        vec![
            "vf".to_string(),
            "remove".to_string(),
            "@deband".to_string(),
        ]
    }
}

/// Builds labeled flip video filter commands (`@fliph` / `@flipv`).
#[must_use]
pub fn build_flip_filter_command(horizontal: bool, enabled: bool) -> Vec<String> {
    let (label, filter_name) = if horizontal {
        ("@fliph", "hflip")
    } else {
        ("@flipv", "vflip")
    };
    if enabled {
        vec![
            "vf".to_string(),
            "add".to_string(),
            format!("{label}:lavfi=[{filter_name}]"),
        ]
    } else {
        vec!["vf".to_string(), "remove".to_string(), label.to_string()]
    }
}

/// Computes new `(zoom, pan_x, pan_y)` keeping the video point under normalized
/// cursor coordinates `(norm_cursor_x, norm_cursor_y)` (`0.0..=1.0`) anchored.
#[must_use]
pub fn compute_cursor_focal_zoom_pan(
    current_zoom: f64,
    current_pan_x: f64,
    current_pan_y: f64,
    new_zoom: f64,
    norm_cursor_x: f64,
    norm_cursor_y: f64,
) -> (f64, f64, f64) {
    let old_z = if current_zoom.is_finite() {
        current_zoom.clamp(-5.0, 5.0)
    } else {
        0.0
    };
    let new_z = if new_zoom.is_finite() {
        new_zoom.clamp(-5.0, 5.0)
    } else {
        old_z
    };
    let old_px = if current_pan_x.is_finite() {
        current_pan_x.clamp(-5.0, 5.0)
    } else {
        0.0
    };
    let old_py = if current_pan_y.is_finite() {
        current_pan_y.clamp(-5.0, 5.0)
    } else {
        0.0
    };
    let cx = if norm_cursor_x.is_finite() {
        norm_cursor_x.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let cy = if norm_cursor_y.is_finite() {
        norm_cursor_y.clamp(0.0, 1.0)
    } else {
        0.5
    };

    let wx = cx - 0.5;
    let wy = cy - 0.5;
    let inv_scale_delta = 2.0_f64.powf(-new_z) - 2.0_f64.powf(-old_z);

    let new_px = (old_px + wx * inv_scale_delta).clamp(-5.0, 5.0);
    let new_py = (old_py + wy * inv_scale_delta).clamp(-5.0, 5.0);
    (new_z, new_px, new_py)
}

/// Resolves bundled GLSL shader file paths for a [`ShaderPreset`] under `shader_dir`.
#[must_use]
pub fn resolve_shader_paths(preset: ShaderPreset, shader_dir: &Path) -> Vec<PathBuf> {
    let (subdir, files): (&str, &[&str]) = match preset {
        ShaderPreset::None => return Vec::new(),
        ShaderPreset::Anime4kFast => (
            "anime4k-fast",
            &[
                "Anime4K_Clamp_Highlights.glsl",
                "Anime4K_Restore_CNN_M.glsl",
                "Anime4K_Upscale_CNN_x2_M.glsl",
            ],
        ),
        ShaderPreset::Anime4kHq => (
            "anime4k-hq",
            &[
                "Anime4K_Clamp_Highlights.glsl",
                "Anime4K_Restore_CNN_VL.glsl",
                "Anime4K_Upscale_CNN_x2_VL.glsl",
                "Anime4K_AutoDownscalePre_x2.glsl",
                "Anime4K_AutoDownscalePre_x4.glsl",
                "Anime4K_Upscale_CNN_x2_M.glsl",
            ],
        ),
        ShaderPreset::Fsr => ("fsr", &["FSR.glsl"]),
        ShaderPreset::Fsrcnnx => ("fsrcnnx", &["FSRCNNX_x2_8-0-4-1.glsl"]),
    };

    files
        .iter()
        .map(|file| {
            let nested = shader_dir.join(subdir).join(file);
            if nested.is_file() {
                nested
            } else {
                shader_dir.join(file)
            }
        })
        .collect()
}

/// Builds `change-list glsl-shaders ...` command arguments for a [`ShaderPreset`].
#[must_use]
pub fn build_shader_command(preset: ShaderPreset, shader_dir: &Path) -> Vec<String> {
    let paths = resolve_shader_paths(preset, shader_dir);
    if paths.is_empty() {
        return vec![
            "change-list".to_string(),
            "glsl-shaders".to_string(),
            "clr".to_string(),
            String::new(),
        ];
    }

    #[cfg(target_os = "windows")]
    let sep = ";";
    #[cfg(not(target_os = "windows"))]
    let sep = ":";

    let joined = paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(sep);

    vec![
        "change-list".to_string(),
        "glsl-shaders".to_string(),
        "set".to_string(),
        joined,
    ]
}

/// Computes the minimal ordered sequence of [`MpvOp`] calls needed to transition
/// `libmpv` from `prev` (or full application when `None`) to `next`.
#[must_use]
pub fn build_modifier_ops(
    prev: Option<&VideoModifiers>,
    next: &VideoModifiers,
    shader_dir: Option<&Path>,
) -> Vec<MpvOp> {
    let mut ops = Vec::new();
    let changed = |cond: bool| prev.is_none() || cond;

    if changed(prev.is_some_and(|p| (p.speed - next.speed).abs() > f64::EPSILON)) {
        ops.push(MpvOp::SetPropertyF64 {
            name: "speed".to_string(),
            value: next.speed,
        });
    }

    if changed(prev.is_some_and(|p| p.pitch_correction != next.pitch_correction)) {
        ops.push(MpvOp::Command(build_pitch_filter_command(
            next.pitch_correction,
        )));
    }

    if changed(prev.is_some_and(|p| p.silence_skip != next.silence_skip))
        && (prev.is_some() || next.silence_skip.enabled)
    {
        ops.push(MpvOp::Command(build_silence_filter_command(
            &next.silence_skip,
        )));
    }

    if changed(prev.is_some_and(|p| (p.zoom - next.zoom).abs() > f64::EPSILON)) {
        ops.push(MpvOp::SetPropertyF64 {
            name: "video-zoom".to_string(),
            value: next.zoom,
        });
    }

    if changed(prev.is_some_and(|p| (p.pan_x - next.pan_x).abs() > f64::EPSILON)) {
        ops.push(MpvOp::SetPropertyF64 {
            name: "video-pan-x".to_string(),
            value: next.pan_x,
        });
    }

    if changed(prev.is_some_and(|p| (p.pan_y - next.pan_y).abs() > f64::EPSILON)) {
        ops.push(MpvOp::SetPropertyF64 {
            name: "video-pan-y".to_string(),
            value: next.pan_y,
        });
    }

    if changed(prev.is_some_and(|p| p.crop != next.crop)) {
        match next.crop {
            Some(CropSetting::Rect(rect)) => {
                ops.push(MpvOp::Command(build_crop_filter_command(Some(rect))));
            }
            None if prev.is_some() => {
                ops.push(MpvOp::Command(build_crop_filter_command(None)));
            }
            None | Some(CropSetting::Auto) => {
                // Auto-crop detection runs asynchronously via `MediaEngine::detect_crop`.
            }
        }
    }

    if changed(prev.is_some_and(|p| p.aspect_override != next.aspect_override)) {
        let aspect = match next.aspect_override.as_deref() {
            None | Some("auto") | Some("") => "-1".to_string(),
            Some(custom) => custom.to_string(),
        };
        ops.push(MpvOp::SetPropertyString {
            name: "video-aspect-override".to_string(),
            value: aspect,
        });
    }

    if changed(prev.is_some_and(|p| (p.rotate_deg - next.rotate_deg).abs() > f64::EPSILON)) {
        let deg = if next.rotate_deg.is_finite() {
            (next.rotate_deg.round() as i64).rem_euclid(360)
        } else {
            0
        };
        ops.push(MpvOp::SetPropertyI64 {
            name: "video-rotate".to_string(),
            value: deg,
        });
    }

    if changed(prev.is_some_and(|p| p.flip_h != next.flip_h)) && (prev.is_some() || next.flip_h) {
        ops.push(MpvOp::Command(build_flip_filter_command(true, next.flip_h)));
    }

    if changed(prev.is_some_and(|p| p.flip_v != next.flip_v)) && (prev.is_some() || next.flip_v) {
        ops.push(MpvOp::Command(build_flip_filter_command(
            false,
            next.flip_v,
        )));
    }

    if changed(
        prev.is_some_and(|p| (p.color.brightness - next.color.brightness).abs() > f64::EPSILON),
    ) {
        ops.push(MpvOp::SetPropertyF64 {
            name: "brightness".to_string(),
            value: next.color.brightness,
        });
    }
    if changed(prev.is_some_and(|p| (p.color.contrast - next.color.contrast).abs() > f64::EPSILON))
    {
        ops.push(MpvOp::SetPropertyF64 {
            name: "contrast".to_string(),
            value: next.color.contrast,
        });
    }
    if changed(
        prev.is_some_and(|p| (p.color.saturation - next.color.saturation).abs() > f64::EPSILON),
    ) {
        ops.push(MpvOp::SetPropertyF64 {
            name: "saturation".to_string(),
            value: next.color.saturation,
        });
    }
    if changed(prev.is_some_and(|p| (p.color.gamma - next.color.gamma).abs() > f64::EPSILON)) {
        ops.push(MpvOp::SetPropertyF64 {
            name: "gamma".to_string(),
            value: next.color.gamma,
        });
    }
    if changed(prev.is_some_and(|p| (p.color.hue - next.color.hue).abs() > f64::EPSILON)) {
        ops.push(MpvOp::SetPropertyF64 {
            name: "hue".to_string(),
            value: next.color.hue,
        });
    }

    if changed(prev.is_some_and(|p| (p.sharpen - next.sharpen).abs() > f64::EPSILON))
        && (prev.is_some() || next.sharpen > 0.0)
    {
        ops.push(MpvOp::Command(build_sharpen_filter_command(next.sharpen)));
    }

    if changed(prev.is_some_and(|p| p.deband != next.deband)) && (prev.is_some() || next.deband) {
        ops.push(MpvOp::Command(build_deband_filter_command(next.deband)));
    }

    if changed(prev.is_some_and(|p| p.shader_preset != next.shader_preset)) {
        if let Some(dir) = shader_dir {
            ops.push(MpvOp::Command(build_shader_command(
                next.shader_preset,
                dir,
            )));
        } else if next.shader_preset == ShaderPreset::None {
            ops.push(MpvOp::Command(build_shader_command(
                ShaderPreset::None,
                Path::new(""),
            )));
        }
    }

    if changed(prev.is_some_and(|p| (p.audio.volume - next.audio.volume).abs() > f64::EPSILON)) {
        ops.push(MpvOp::SetPropertyF64 {
            name: "volume".to_string(),
            value: next.audio.volume,
        });
    }

    if changed(prev.is_some_and(|p| p.audio.night_mode != next.audio.night_mode))
        && (prev.is_some() || next.audio.night_mode)
    {
        ops.push(MpvOp::Command(build_night_mode_filter_command(
            next.audio.night_mode,
        )));
    }

    let eq_is_flat = next
        .audio
        .eq_bands_db
        .iter()
        .all(|&db| !db.is_finite() || db.abs() < 0.01);
    if changed(prev.is_some_and(|p| p.audio.eq_bands_db != next.audio.eq_bands_db))
        && (prev.is_some() || !eq_is_flat)
    {
        ops.push(MpvOp::Command(build_eq_filter_command(
            &next.audio.eq_bands_db,
        )));
    }

    if changed(prev.is_some_and(|p| (p.audio.delay_ms - next.audio.delay_ms).abs() > f64::EPSILON))
    {
        ops.push(MpvOp::SetPropertyF64 {
            name: "audio-delay".to_string(),
            value: next.audio.delay_ms / 1000.0,
        });
    }

    if changed(prev.is_some_and(|p| (p.sub_delay_ms - next.sub_delay_ms).abs() > f64::EPSILON)) {
        ops.push(MpvOp::SetPropertyF64 {
            name: "sub-delay".to_string(),
            value: next.sub_delay_ms / 1000.0,
        });
    }

    if changed(prev.is_some_and(|p| (p.subtitle.scale - next.subtitle.scale).abs() > f64::EPSILON))
    {
        ops.push(MpvOp::SetPropertyF64 {
            name: "sub-scale".to_string(),
            value: next.subtitle.scale,
        });
        ops.push(MpvOp::SetPropertyF64 {
            name: "secondary-sub-scale".to_string(),
            value: next.subtitle.scale,
        });
    }
    if changed(prev.is_some_and(|p| (p.subtitle.pos - next.subtitle.pos).abs() > f64::EPSILON)) {
        ops.push(MpvOp::SetPropertyF64 {
            name: "sub-pos".to_string(),
            value: next.subtitle.pos,
        });
    }
    let color_changed = prev.is_some_and(|p| p.subtitle.color != next.subtitle.color);
    let outline_size_changed = prev.is_some_and(|p| {
        (p.subtitle.outline_size - next.subtitle.outline_size).abs() > f64::EPSILON
    });
    let outline_color_changed =
        prev.is_some_and(|p| p.subtitle.outline_color != next.subtitle.outline_color);
    let bg_opacity_changed = prev
        .is_some_and(|p| (p.subtitle.bg_opacity - next.subtitle.bg_opacity).abs() > f64::EPSILON);

    if changed(color_changed || outline_size_changed || outline_color_changed || bg_opacity_changed)
    {
        let ass_override = next.subtitle.mpv_ass_override().to_string();
        ops.push(MpvOp::SetPropertyString {
            name: "sub-ass-override".to_string(),
            value: ass_override.clone(),
        });
        ops.push(MpvOp::SetPropertyString {
            name: "secondary-sub-ass-override".to_string(),
            value: ass_override,
        });
    }
    if changed(color_changed) {
        ops.push(MpvOp::SetPropertyString {
            name: "sub-color".to_string(),
            value: next.subtitle.color.clone(),
        });
    }
    if changed(outline_size_changed) {
        ops.push(MpvOp::SetPropertyF64 {
            name: "sub-border-size".to_string(),
            value: next.subtitle.outline_size,
        });
    }
    if changed(outline_color_changed) {
        ops.push(MpvOp::SetPropertyString {
            name: "sub-border-color".to_string(),
            value: next.subtitle.outline_color.clone(),
        });
    }
    if changed(bg_opacity_changed) {
        ops.push(MpvOp::SetPropertyString {
            name: "sub-back-color".to_string(),
            value: next.subtitle.mpv_back_color(),
        });
        ops.push(MpvOp::SetPropertyString {
            name: "sub-border-style".to_string(),
            value: next.subtitle.mpv_border_style().to_string(),
        });
    }
    if changed(prev.is_some_and(|p| {
        (p.subtitle.secondary_pos - next.subtitle.secondary_pos).abs() > f64::EPSILON
    })) {
        ops.push(MpvOp::SetPropertyF64 {
            name: "secondary-sub-pos".to_string(),
            value: next.subtitle.secondary_pos,
        });
    }

    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_init_options_for_all_platforms() {
        let win = build_init_options_for_platform(Some(0x1234), MpvTargetOs::Windows);
        assert!(win.contains(&("wid", "4660".to_string())));
        assert!(win.contains(&("vo", "gpu-next".to_string())));
        assert!(win.contains(&("gpu-api", "d3d11".to_string())));
        assert!(win.contains(&("hwdec", "auto-safe".to_string())));
        assert!(!win.iter().any(|(k, _)| *k == "gpu-context"));

        let mac = build_init_options_for_platform(Some(99), MpvTargetOs::MacOs);
        assert!(mac.contains(&("wid", "99".to_string())));
        assert!(mac.contains(&("vo", "gpu-next".to_string())));
        assert!(mac.contains(&("gpu-api", "auto".to_string())));
        assert!(mac.contains(&("hwdec", "auto-safe".to_string())));
        assert!(mac.contains(&("macos-fs-animation-duration", "0".to_string())));

        let linux_xid = build_init_options_for_platform(Some(42), MpvTargetOs::Linux);
        assert!(linux_xid.contains(&("wid", "42".to_string())));
        assert!(linux_xid.contains(&("vo", "gpu-next".to_string())));
        assert!(linux_xid.contains(&("gpu-context", "x11egl".to_string())));
        assert!(linux_xid.contains(&("hwdec", "auto-safe".to_string())));
        assert!(!linux_xid.iter().any(|(k, _)| *k == "gpu-api"));

        let linux_headless = build_init_options_for_platform(None, MpvTargetOs::Linux);
        assert!(!linux_headless.iter().any(|(k, _)| *k == "wid"));
        assert!(linux_headless.contains(&("gpu-context", "auto".to_string())));

        assert!(win.contains(&("sub-ass-override", "scale".to_string())));
        assert!(win.contains(&("secondary-sub-ass-override", "scale".to_string())));
        assert!(win.contains(&("sub-codepage", "auto".to_string())));
        assert!(win.contains(&("sub-visibility", "yes".to_string())));
        assert!(win.contains(&("cache-pause", "yes".to_string())));
        assert!(win.contains(&("cache-pause-initial", "yes".to_string())));
        assert!(win.contains(&("cache-pause-wait", "3.0".to_string())));
        assert!(!win.iter().any(|(k, _)| *k == "demuxer-donate-buffer"));
        assert!(win.contains(&("demuxer-max-bytes", "134217728".to_string())));
        assert!(win.contains(&("demuxer-max-back-bytes", "33554432".to_string())));
        assert!(win.contains(&("demuxer-readahead-secs", "60".to_string())));
        assert!(win.contains(&("network-timeout", "20".to_string())));
        assert!(win.contains(&(
            "stream-lavf-o",
            "reconnect=1,reconnect_streamed=1,reconnect_on_network_error=1,reconnect_delay_max=5,reconnect_max_retries=3,http_persistent=1"
                .to_string(),
        )));
    }

    #[test]
    fn build_buffer_options_covers_vod_and_live_presets() {
        let fast = build_buffer_options(BufferPreset::FastStart, false);
        assert!(fast.contains(&("demuxer-readahead-secs", "20".to_string())));
        assert!(fast.contains(&("demuxer-max-bytes", "67108864".to_string())));
        assert!(fast.contains(&("demuxer-max-back-bytes", "16777216".to_string())));
        assert!(fast.contains(&("demuxer-donate-buffer", "no".to_string())));
        assert!(fast.contains(&("cache-pause", "yes".to_string())));
        assert!(fast.contains(&("cache-pause-initial", "yes".to_string())));
        assert!(fast.contains(&("cache-pause-wait", "2.0".to_string())));
        assert!(fast.contains(&("demuxer-lavf-probesize", "262144".to_string())));
        assert!(fast.contains(&("demuxer-lavf-analyzeduration", "0.5".to_string())));
        assert!(fast.contains(&("hls-bitrate", "max".to_string())));

        let balanced = build_buffer_options(BufferPreset::Balanced, false);
        assert!(balanced.contains(&("demuxer-readahead-secs", "60".to_string())));
        assert!(balanced.contains(&("demuxer-max-bytes", "134217728".to_string())));
        assert!(balanced.contains(&("demuxer-max-back-bytes", "33554432".to_string())));
        assert!(balanced.contains(&("cache-pause-initial", "yes".to_string())));
        assert!(balanced.contains(&("cache-pause-wait", "3.0".to_string())));

        let low = build_buffer_options(BufferPreset::LowInternet, false);
        assert!(low.contains(&("demuxer-readahead-secs", "120".to_string())));
        assert!(low.contains(&("demuxer-max-bytes", "268435456".to_string())));
        assert!(low.contains(&("demuxer-max-back-bytes", "67108864".to_string())));
        assert!(low.contains(&("cache-pause-initial", "yes".to_string())));
        assert!(low.contains(&("cache-pause-wait", "5.0".to_string())));
        assert!(low.contains(&("demuxer-lavf-probesize", "524288".to_string())));
        assert!(low.contains(&("demuxer-lavf-analyzeduration", "1.0".to_string())));

        let live_bal = build_buffer_options(BufferPreset::Balanced, true);
        assert!(live_bal.contains(&("demuxer-readahead-secs", "15".to_string())));
        assert!(live_bal.contains(&("demuxer-max-bytes", "67108864".to_string())));
        assert!(live_bal.contains(&("demuxer-max-back-bytes", "16777216".to_string())));
        assert!(live_bal.contains(&("cache-pause-initial", "yes".to_string())));
        assert!(live_bal.contains(&("cache-pause-wait", "1.0".to_string())));
        assert!(live_bal.contains(&("demuxer-lavf-probesize", "1048576".to_string())));
        assert!(live_bal.contains(&("demuxer-lavf-analyzeduration", "2.0".to_string())));
        assert!(live_bal.contains(&("hls-bitrate", "max".to_string())));

        let live_low = build_buffer_options(BufferPreset::LowInternet, true);
        assert!(live_low.contains(&("demuxer-readahead-secs", "25".to_string())));
        assert!(live_low.contains(&("cache-pause-initial", "yes".to_string())));
        assert!(live_low.contains(&("cache-pause-wait", "2.0".to_string())));
        assert!(live_low.contains(&("demuxer-lavf-probesize", "1048576".to_string())));
        assert!(live_low.contains(&("demuxer-lavf-analyzeduration", "2.0".to_string())));
    }

    #[test]
    fn subtitle_style_modifier_ops_pip_autoscale_and_eq_presets() {
        use crate::types::{
            compute_pip_sub_scale, PartialSubtitleStyleSettings, PartialVideoModifiers,
            AUDIO_EQ_PRESETS,
        };
        let base = VideoModifiers::default();
        let next = base
            .merge(&PartialVideoModifiers {
                subtitle: Some(PartialSubtitleStyleSettings {
                    scale: Some(1.5),
                    pos: Some(85.0),
                    bg_opacity: Some(0.5),
                    outline_size: Some(2.0),
                    color: Some("#ffff00".to_string()),
                    outline_color: Some("invalid".to_string()),
                    secondary_pos: Some(12.0),
                    auto_scale_pip: Some(false),
                }),
                ..Default::default()
            })
            .clamp();

        assert_eq!(next.subtitle.color, "#FFFFFF00");
        assert_eq!(next.subtitle.outline_color, "#FF000000");
        assert!(!next.subtitle.auto_scale_pip);

        let ops = build_modifier_ops(Some(&base), &next, None);
        assert!(ops.contains(&MpvOp::SetPropertyF64 {
            name: "sub-scale".to_string(),
            value: 1.5,
        }));
        assert!(ops.contains(&MpvOp::SetPropertyF64 {
            name: "secondary-sub-scale".to_string(),
            value: 1.5,
        }));
        assert!(ops.contains(&MpvOp::SetPropertyF64 {
            name: "sub-pos".to_string(),
            value: 85.0,
        }));
        assert!(ops.contains(&MpvOp::SetPropertyString {
            name: "sub-ass-override".to_string(),
            value: "force".to_string(),
        }));
        assert!(ops.contains(&MpvOp::SetPropertyString {
            name: "secondary-sub-ass-override".to_string(),
            value: "force".to_string(),
        }));
        assert!(ops.contains(&MpvOp::SetPropertyString {
            name: "sub-color".to_string(),
            value: "#FFFFFF00".to_string(),
        }));
        assert!(ops.contains(&MpvOp::SetPropertyF64 {
            name: "sub-border-size".to_string(),
            value: 2.0,
        }));
        assert!(ops.contains(&MpvOp::SetPropertyString {
            name: "sub-back-color".to_string(),
            value: "#80000000".to_string(),
        }));
        assert!(ops.contains(&MpvOp::SetPropertyString {
            name: "sub-border-style".to_string(),
            value: "background-box".to_string(),
        }));
        assert!(ops.contains(&MpvOp::SetPropertyF64 {
            name: "secondary-sub-pos".to_string(),
            value: 12.0,
        }));

        // Resetting back to default styling restores `"scale"` ASS override mode for both tracks.
        let reset_ops = build_modifier_ops(Some(&next), &base, None);
        assert!(reset_ops.contains(&MpvOp::SetPropertyString {
            name: "sub-ass-override".to_string(),
            value: "scale".to_string(),
        }));
        assert!(reset_ops.contains(&MpvOp::SetPropertyString {
            name: "secondary-sub-ass-override".to_string(),
            value: "scale".to_string(),
        }));
        assert!(reset_ops.contains(&MpvOp::SetPropertyF64 {
            name: "secondary-sub-scale".to_string(),
            value: 1.0,
        }));

        // PiP auto-scale curve: neutral at >=480px, 1.45x at 180px, respects toggle.
        assert!((compute_pip_sub_scale(1.0, 720, true) - 1.0).abs() < 1e-6);
        assert!((compute_pip_sub_scale(1.0, 480, true) - 1.0).abs() < 1e-6);
        assert!((compute_pip_sub_scale(1.0, 180, true) - 1.45).abs() < 1e-6);
        assert!((compute_pip_sub_scale(1.0, 180, false) - 1.0).abs() < 1e-6);

        // EQ presets produce valid filter commands.
        assert_eq!(AUDIO_EQ_PRESETS.len(), 5);
        for preset in AUDIO_EQ_PRESETS {
            let cmd = build_eq_filter_command(&preset.bands_db);
            assert_eq!(cmd[0], "af");
        }

        // Direct unclamped NaN endpoint values must fall back to 0 dB instead of emitting `NaN`.
        let nan_eq = build_eq_filter_command(&[
            f64::NAN,
            0.0,
            0.0,
            0.0,
            6.0,
            0.0,
            0.0,
            0.0,
            0.0,
            f64::INFINITY,
        ]);
        assert!(!nan_eq[2].contains("NaN"));
        assert!(!nan_eq[2].contains("inf"));

        // `mpv_border_style` stays consistent with `mpv_back_color` alpha rounding.
        let tiny_alpha = VideoModifiers::default().merge(&PartialVideoModifiers {
            subtitle: Some(PartialSubtitleStyleSettings {
                bg_opacity: Some(0.003),
                ..Default::default()
            }),
            ..Default::default()
        });
        assert_eq!(tiny_alpha.subtitle.mpv_back_color(), "#01000000");
        assert_eq!(tiny_alpha.subtitle.mpv_border_style(), "background-box");
        assert_eq!(tiny_alpha.subtitle.mpv_ass_override(), "force");

        let zero_alpha = VideoModifiers::default().merge(&PartialVideoModifiers {
            subtitle: Some(PartialSubtitleStyleSettings {
                bg_opacity: Some(0.001),
                ..Default::default()
            }),
            ..Default::default()
        });
        assert_eq!(zero_alpha.subtitle.mpv_back_color(), "#00000000");
        assert_eq!(zero_alpha.subtitle.mpv_border_style(), "outline-and-shadow");
        assert_eq!(zero_alpha.subtitle.mpv_ass_override(), "scale");

        // Each styling knob independently triggers `"force"` override mode.
        let color_only = VideoModifiers::default().merge(&PartialVideoModifiers {
            subtitle: Some(PartialSubtitleStyleSettings {
                color: Some("#FFFFE066".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        });
        assert_eq!(color_only.subtitle.mpv_ass_override(), "force");
        let outline_only = VideoModifiers::default().merge(&PartialVideoModifiers {
            subtitle: Some(PartialSubtitleStyleSettings {
                outline_size: Some(4.0),
                ..Default::default()
            }),
            ..Default::default()
        });
        assert_eq!(outline_only.subtitle.mpv_ass_override(), "force");
        let outline_color_only = VideoModifiers::default().merge(&PartialVideoModifiers {
            subtitle: Some(PartialSubtitleStyleSettings {
                outline_color: Some("#FF112233".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        });
        assert_eq!(outline_color_only.subtitle.mpv_ass_override(), "force");
    }

    #[test]
    fn stream_lavf_options_bound_retries_and_omit_reconnect_streamed_for_loopback() {
        assert!(is_loopback_http_url("http://127.0.0.1:11470/stream/0"));
        assert!(is_loopback_http_url("HTTP://LOCALHOST:8080/chunk"));
        assert!(is_loopback_http_url("http://[::1]:9000/video"));
        assert!(!is_loopback_http_url("http://127.0.0.1.evil.com/video"));
        assert!(!is_loopback_http_url("https://example.com/video.mp4"));
        assert!(!is_loopback_http_url("file:///C:/Videos/movie.mkv"));

        let loopback = build_stream_lavf_options(Some("http://127.0.0.1:11470/proxy/abc"));
        assert!(loopback.contains("reconnect_max_retries=3"));
        assert!(!loopback.contains("reconnect_streamed=1"));

        let remote = build_stream_lavf_options(Some("https://cdn.example.com/video.mp4"));
        assert!(remote.contains("reconnect_max_retries=3"));
        assert!(remote.contains("reconnect_streamed=1"));

        let startup = build_stream_lavf_options(None);
        assert!(startup.contains("reconnect_max_retries=3"));
        assert!(startup.contains("reconnect_streamed=1"));
    }
}
