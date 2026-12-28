//! Core protocol, playback state, event, and error types for `mpv-bridge`.
//!
//! All serialized field names and enum encodings mirror `@floatplay/protocol`
//! (`packages/protocol/src/index.ts`) using `camelCase` JSON conventions.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// Minimum playback speed supported by `scaletempo2` / `rubberband`.
pub const SPEED_MIN: f64 = 0.1;

/// Maximum user-configured base playback speed.
pub const SPEED_MAX: f64 = 8.0;

/// Minimum audio volume percentage.
pub const VOLUME_MIN: f64 = 0.0;

/// Maximum audio volume percentage (300% software boost).
pub const VOLUME_MAX: f64 = 300.0;

/// Minimum floating overlay opacity (`15%`).
pub const OPACITY_MIN: f64 = 0.15;

/// Maximum floating overlay opacity (`100%`).
pub const OPACITY_MAX: f64 = 1.0;

/// Center frequencies in Hz for the 10-band `superequalizer` filter.
pub const EQ_BAND_FREQUENCIES_HZ: [u32; 10] =
    [31, 62, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];

/// Clamps `value` into `[min, max]`, falling back to `fallback` when non-finite.
#[inline]
fn clamp_finite(value: f64, min: f64, max: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback.clamp(min, max)
    }
}

/// Normalizes an angle in degrees into `[0.0, 360.0)`.
#[inline]
fn normalize_degrees(deg: f64) -> f64 {
    if !deg.is_finite() {
        return 0.0;
    }
    let wrapped = deg.rem_euclid(360.0);
    if wrapped >= 360.0 {
        0.0
    } else {
        wrapped
    }
}

/// Window presentation mode for the desktop overlay host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum WindowMode {
    #[default]
    #[serde(rename = "overlay")]
    Overlay,
    #[serde(rename = "standard")]
    Standard,
    #[serde(rename = "fullscreen")]
    Fullscreen,
    #[serde(rename = "game_hook")]
    GameHook,
}

/// Audio time-stretching filter used for pitch-preserving speed adjustment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PitchCorrectionMode {
    #[default]
    Scaletempo2,
    Rubberband,
}

/// Bundled GLSL upscaling / enhancement shader preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ShaderPreset {
    #[default]
    #[serde(rename = "none")]
    None,
    #[serde(rename = "anime4k-fast")]
    Anime4kFast,
    #[serde(rename = "anime4k-hq")]
    Anime4kHq,
    #[serde(rename = "fsr")]
    Fsr,
    #[serde(rename = "fsrcnnx")]
    Fsrcnnx,
}

/// Origin of an external or embedded subtitle track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubtitleSource {
    Embedded,
    Stremio,
    Opensubtitles,
    Ytdlp,
    Local,
    External,
}

/// External subtitle track passed alongside media load or attached dynamically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleInput {
    pub url: String,
    pub lang: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SubtitleSource>,
}

/// Active playback backend selected for a stream or session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PlaybackBackend {
    #[default]
    Mpv,
    Webview,
}

/// Network cache and demuxer readahead preset for `libmpv` playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum BufferPreset {
    #[serde(rename = "fast_start")]
    FastStart,
    #[default]
    #[serde(rename = "balanced")]
    Balanced,
    #[serde(rename = "low_internet")]
    LowInternet,
}

/// Host operating system identifier reported in [`PlatformCapabilities`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlatformOs {
    Windows,
    Macos,
    Linux,
}

/// Active display server / windowing backend reported in [`PlatformCapabilities`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DisplayServer {
    Win32,
    Cocoa,
    X11,
    Wayland,
    Unknown,
}

/// Level of DRM playback support provided by the embedded web player on this OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebviewDrmSupport {
    Full,
    Fairplay,
    None,
}

/// Runtime platform capability flags exposed to the UI and browser extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformCapabilities {
    pub os: PlatformOs,
    pub display_server: DisplayServer,
    pub supports_exclude_from_capture: bool,
    pub supports_screen_share_mode: bool,
    pub supports_game_hook: bool,
    pub webview_drm_support: WebviewDrmSupport,
    pub primary_modifier_label: String,
}

impl PlatformCapabilities {
    /// Returns the canonical capability matrix for the given OS and display server.
    #[must_use]
    pub fn for_platform(os: PlatformOs, display_server: DisplayServer) -> Self {
        match os {
            PlatformOs::Windows => Self {
                os,
                display_server,
                supports_exclude_from_capture: true,
                supports_screen_share_mode: true,
                supports_game_hook: true,
                webview_drm_support: WebviewDrmSupport::Full,
                primary_modifier_label: "Ctrl".to_string(),
            },
            PlatformOs::Macos => Self {
                os,
                display_server,
                supports_exclude_from_capture: true,
                supports_screen_share_mode: false,
                supports_game_hook: false,
                webview_drm_support: WebviewDrmSupport::Fairplay,
                primary_modifier_label: "Cmd".to_string(),
            },
            PlatformOs::Linux => Self {
                os,
                display_server,
                supports_exclude_from_capture: false,
                supports_screen_share_mode: false,
                supports_game_hook: false,
                webview_drm_support: WebviewDrmSupport::None,
                primary_modifier_label: "Ctrl".to_string(),
            },
        }
    }
}

/// Payload required to load a local file, Stremio stream, or authenticated web stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OpenMediaPayload {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitles: Option<Vec<SubtitleInput>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imdb_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time_sec: Option<f64>,
    #[serde(default)]
    pub is_live: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<String>,
    #[serde(default)]
    pub playback_backend: PlaybackBackend,
}

/// Smart Silence Skipper parameters (`lavfi` `silencedetect`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SilenceSkipConfig {
    pub enabled: bool,
    pub threshold_db: f64,
    pub min_silence_sec: f64,
    pub skip_speed: f64,
}

impl Default for SilenceSkipConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold_db: -35.0,
            min_silence_sec: 0.35,
            skip_speed: 3.0,
        }
    }
}

impl SilenceSkipConfig {
    /// Merges a partial silence-skip patch onto `self`.
    #[must_use]
    pub fn merge(&self, patch: &PartialSilenceSkipConfig) -> Self {
        Self {
            enabled: patch.enabled.unwrap_or(self.enabled),
            threshold_db: patch.threshold_db.unwrap_or(self.threshold_db),
            min_silence_sec: patch.min_silence_sec.unwrap_or(self.min_silence_sec),
            skip_speed: patch.skip_speed.unwrap_or(self.skip_speed),
        }
    }

    /// Clamps silence-skip values to safe operational bounds.
    #[must_use]
    pub fn clamp(&self) -> Self {
        let defaults = Self::default();
        Self {
            enabled: self.enabled,
            threshold_db: clamp_finite(self.threshold_db, -90.0, 0.0, defaults.threshold_db),
            min_silence_sec: clamp_finite(
                self.min_silence_sec,
                0.05,
                30.0,
                defaults.min_silence_sec,
            ),
            skip_speed: clamp_finite(self.skip_speed, 0.5, 16.0, defaults.skip_speed),
        }
    }
}

/// Partial update payload for [`SilenceSkipConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PartialSilenceSkipConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_silence_sec: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_speed: Option<f64>,
}

/// Explicit pixel crop rectangle applied via `@crop:crop=w:h:x:y`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CropRect {
    pub w: u32,
    pub h: u32,
    pub x: u32,
    pub y: u32,
}

/// Video crop mode: either automatic black-bar detection or an explicit rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CropSetting {
    Auto,
    Rect(CropRect),
}

#[derive(Serialize, Deserialize)]
enum CropAutoKeyword {
    #[serde(rename = "auto")]
    Auto,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum CropSettingWire {
    Auto(CropAutoKeyword),
    Rect(CropRect),
}

impl Serialize for CropSetting {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match *self {
            Self::Auto => CropSettingWire::Auto(CropAutoKeyword::Auto).serialize(serializer),
            Self::Rect(rect) => CropSettingWire::Rect(rect).serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for CropSetting {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match CropSettingWire::deserialize(deserializer)? {
            CropSettingWire::Auto(_) => Ok(Self::Auto),
            CropSettingWire::Rect(rect) => Ok(Self::Rect(rect)),
        }
    }
}

/// Live `libmpv` video equalizer properties (`-100..=100`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ColorSettings {
    pub brightness: f64,
    pub contrast: f64,
    pub saturation: f64,
    pub gamma: f64,
    pub hue: f64,
}

impl ColorSettings {
    /// Merges a partial color patch onto `self`.
    #[must_use]
    pub fn merge(&self, patch: &PartialColorSettings) -> Self {
        Self {
            brightness: patch.brightness.unwrap_or(self.brightness),
            contrast: patch.contrast.unwrap_or(self.contrast),
            saturation: patch.saturation.unwrap_or(self.saturation),
            gamma: patch.gamma.unwrap_or(self.gamma),
            hue: patch.hue.unwrap_or(self.hue),
        }
    }

    /// Clamps color equalizer parameters to `[-100.0, 100.0]`.
    #[must_use]
    pub fn clamp(&self) -> Self {
        Self {
            brightness: clamp_finite(self.brightness, -100.0, 100.0, 0.0),
            contrast: clamp_finite(self.contrast, -100.0, 100.0, 0.0),
            saturation: clamp_finite(self.saturation, -100.0, 100.0, 0.0),
            gamma: clamp_finite(self.gamma, -100.0, 100.0, 0.0),
            hue: clamp_finite(self.hue, -100.0, 100.0, 0.0),
        }
    }
}

/// Partial update payload for [`ColorSettings`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PartialColorSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brightness: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contrast: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saturation: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gamma: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hue: Option<f64>,
}

/// Fixed 10-band equalizer gain tuple in decibels.
pub type EqBandsDb = [f64; 10];

/// Audio output volume, night-mode normalization, EQ, and A/V sync offset.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioSettings {
    pub volume: f64,
    pub night_mode: bool,
    pub eq_bands_db: EqBandsDb,
    pub delay_ms: f64,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            volume: 100.0,
            night_mode: false,
            eq_bands_db: [0.0; 10],
            delay_ms: 0.0,
        }
    }
}

impl AudioSettings {
    /// Merges a partial audio patch onto `self`.
    #[must_use]
    pub fn merge(&self, patch: &PartialAudioSettings) -> Self {
        Self {
            volume: patch.volume.unwrap_or(self.volume),
            night_mode: patch.night_mode.unwrap_or(self.night_mode),
            eq_bands_db: patch.eq_bands_db.unwrap_or(self.eq_bands_db),
            delay_ms: patch.delay_ms.unwrap_or(self.delay_ms),
        }
    }

    /// Clamps audio settings to safe operational bounds.
    #[must_use]
    pub fn clamp(&self) -> Self {
        let mut bands = self.eq_bands_db;
        for band in &mut bands {
            *band = clamp_finite(*band, -24.0, 24.0, 0.0);
        }
        Self {
            volume: clamp_finite(self.volume, VOLUME_MIN, VOLUME_MAX, 100.0),
            night_mode: self.night_mode,
            eq_bands_db: bands,
            delay_ms: clamp_finite(self.delay_ms, -10_000.0, 10_000.0, 0.0),
        }
    }
}

/// Partial update payload for [`AudioSettings`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PartialAudioSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub night_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eq_bands_db: Option<EqBandsDb>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<f64>,
}

/// Named 10-band equalizer preset matching [`EQ_BAND_FREQUENCIES_HZ`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioEqPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub bands_db: EqBandsDb,
    pub night_mode: bool,
}

/// Built-in audio EQ presets shared across desktop UI and tests.
pub const AUDIO_EQ_PRESETS: &[AudioEqPreset] = &[
    AudioEqPreset {
        id: "flat",
        label: "Flat",
        bands_db: [0.0; 10],
        night_mode: false,
    },
    AudioEqPreset {
        id: "voice_boost",
        label: "Voice Boost",
        bands_db: [-3.0, -2.0, -1.0, 2.0, 4.5, 5.0, 3.5, 1.0, -1.0, -2.0],
        night_mode: false,
    },
    AudioEqPreset {
        id: "late_night",
        label: "Late Night",
        bands_db: [-4.0, -2.0, 0.0, 1.5, 3.0, 3.5, 2.0, 0.0, -2.0, -3.5],
        night_mode: true,
    },
    AudioEqPreset {
        id: "bass_boost",
        label: "Bass Boost",
        bands_db: [7.0, 6.0, 4.5, 2.0, 0.0, 0.0, 0.0, 0.5, 1.0, 1.5],
        night_mode: false,
    },
    AudioEqPreset {
        id: "cinema",
        label: "Cinema",
        bands_db: [4.5, 3.5, 1.5, 0.0, 1.5, 3.0, 2.5, 1.5, 2.5, 3.0],
        night_mode: false,
    },
];

/// Minimum allowed subtitle scale multiplier (`sub-scale`).
pub const SUB_SCALE_MIN: f64 = 0.3;
/// Maximum allowed subtitle scale multiplier (`sub-scale`).
pub const SUB_SCALE_MAX: f64 = 3.0;
/// Default primary subtitle vertical position (`sub-pos`, `100` = bottom).
pub const SUB_POS_DEFAULT: f64 = 100.0;
/// Default secondary subtitle vertical position (`secondary-sub-pos`, `0` = top).
pub const SECONDARY_SUB_POS_DEFAULT: f64 = 0.0;
/// Default subtitle outline thickness (`sub-border-size`).
pub const SUB_OUTLINE_SIZE_DEFAULT: f64 = 3.0;
/// Window height threshold below which PiP auto-scaling boosts subtitle legibility.
pub const SUB_PIP_AUTO_SCALE_THRESHOLD_PX: f64 = 480.0;

fn default_sub_scale() -> f64 {
    1.0
}
fn default_sub_pos() -> f64 {
    SUB_POS_DEFAULT
}
fn default_sub_outline_size() -> f64 {
    SUB_OUTLINE_SIZE_DEFAULT
}
fn default_sub_color() -> String {
    "#FFFFFFFF".to_string()
}
fn default_sub_outline_color() -> String {
    "#FF000000".to_string()
}
fn default_true() -> bool {
    true
}

/// Validates and normalizes an `#RRGGBB` or `#AARRGGBB` color string for `libmpv`,
/// returning `fallback` when invalid.
#[must_use]
pub fn sanitize_mpv_color(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if (hex.len() == 6 || hex.len() == 8) && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        if hex.len() == 6 {
            format!("#FF{}", hex.to_ascii_uppercase())
        } else {
            format!("#{}", hex.to_ascii_uppercase())
        }
    } else {
        fallback.to_string()
    }
}

/// Computes the effective runtime `sub-scale` given a user base scale and window height.
/// Neutral (`base_scale`) at `>= 480px` height; smoothly boosts up to `1.45x` at `320x180` PiP.
#[must_use]
pub fn compute_pip_sub_scale(base_scale: f64, window_height_px: u32, auto_scale_pip: bool) -> f64 {
    let clamped_base = clamp_finite(base_scale, SUB_SCALE_MIN, SUB_SCALE_MAX, 1.0);
    if !auto_scale_pip || window_height_px == 0 {
        return clamped_base;
    }
    let h = f64::from(window_height_px);
    if h >= SUB_PIP_AUTO_SCALE_THRESHOLD_PX {
        return clamped_base;
    }
    let t = ((SUB_PIP_AUTO_SCALE_THRESHOLD_PX - h) / 300.0).clamp(0.0, 1.0);
    let boost = 1.0 + t * 0.45;
    (clamped_base * boost).clamp(SUB_SCALE_MIN, SUB_SCALE_MAX)
}

/// Subtitle typography, positioning, background box, dual-sub placement, and PiP auto-scaling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleStyleSettings {
    #[serde(default = "default_sub_scale")]
    pub scale: f64,
    #[serde(default = "default_sub_pos")]
    pub pos: f64,
    #[serde(default)]
    pub bg_opacity: f64,
    #[serde(default = "default_sub_outline_size")]
    pub outline_size: f64,
    #[serde(default = "default_sub_color")]
    pub color: String,
    #[serde(default = "default_sub_outline_color")]
    pub outline_color: String,
    #[serde(default)]
    pub secondary_pos: f64,
    #[serde(default = "default_true")]
    pub auto_scale_pip: bool,
}

impl Default for SubtitleStyleSettings {
    fn default() -> Self {
        Self {
            scale: 1.0,
            pos: SUB_POS_DEFAULT,
            bg_opacity: 0.0,
            outline_size: SUB_OUTLINE_SIZE_DEFAULT,
            color: default_sub_color(),
            outline_color: default_sub_outline_color(),
            secondary_pos: SECONDARY_SUB_POS_DEFAULT,
            auto_scale_pip: true,
        }
    }
}

impl SubtitleStyleSettings {
    /// Merges a partial subtitle style patch onto `self`.
    #[must_use]
    pub fn merge(&self, patch: &PartialSubtitleStyleSettings) -> Self {
        Self {
            scale: patch.scale.unwrap_or(self.scale),
            pos: patch.pos.unwrap_or(self.pos),
            bg_opacity: patch.bg_opacity.unwrap_or(self.bg_opacity),
            outline_size: patch.outline_size.unwrap_or(self.outline_size),
            color: patch.color.clone().unwrap_or_else(|| self.color.clone()),
            outline_color: patch
                .outline_color
                .clone()
                .unwrap_or_else(|| self.outline_color.clone()),
            secondary_pos: patch.secondary_pos.unwrap_or(self.secondary_pos),
            auto_scale_pip: patch.auto_scale_pip.unwrap_or(self.auto_scale_pip),
        }
    }

    /// Clamps numeric fields and sanitizes color strings to safe `libmpv` values.
    #[must_use]
    pub fn clamp(&self) -> Self {
        Self {
            scale: clamp_finite(self.scale, SUB_SCALE_MIN, SUB_SCALE_MAX, 1.0),
            pos: clamp_finite(self.pos, 0.0, 150.0, SUB_POS_DEFAULT),
            bg_opacity: clamp_finite(self.bg_opacity, 0.0, 1.0, 0.0),
            outline_size: clamp_finite(self.outline_size, 0.0, 10.0, SUB_OUTLINE_SIZE_DEFAULT),
            color: sanitize_mpv_color(&self.color, "#FFFFFFFF"),
            outline_color: sanitize_mpv_color(&self.outline_color, "#FF000000"),
            secondary_pos: clamp_finite(self.secondary_pos, 0.0, 150.0, SECONDARY_SUB_POS_DEFAULT),
            auto_scale_pip: self.auto_scale_pip,
        }
    }

    fn mpv_back_alpha(&self) -> u8 {
        (clamp_finite(self.bg_opacity, 0.0, 1.0, 0.0) * 255.0).round() as u8
    }

    /// Returns the `libmpv` `sub-back-color` string derived from `bg_opacity`.
    #[must_use]
    pub fn mpv_back_color(&self) -> String {
        format!("#{:02X}000000", self.mpv_back_alpha())
    }

    /// Returns the `libmpv` `sub-border-style` string derived from `bg_opacity`.
    /// Uses `background-box` (ASS `BorderStyle=4`) so `sub-back-color` alpha controls
    /// box translucency instead of `opaque-box` (`BorderStyle=3`, which uses `sub-border-color`).
    #[must_use]
    pub fn mpv_border_style(&self) -> &'static str {
        if self.mpv_back_alpha() > 0 {
            "background-box"
        } else {
            "outline-and-shadow"
        }
    }

    /// Returns the `libmpv` `sub-ass-override` / `secondary-sub-ass-override` value.
    /// Uses `"scale"` when all styling fields are at defaults (preserving native ASS typesetting),
    /// and `"force"` whenever the user customizes color, background opacity, outline size, or outline color.
    #[must_use]
    pub fn mpv_ass_override(&self) -> &'static str {
        let color_norm = sanitize_mpv_color(&self.color, "#FFFFFFFF");
        let outline_color_norm = sanitize_mpv_color(&self.outline_color, "#FF000000");
        let outline_norm = clamp_finite(self.outline_size, 0.0, 10.0, SUB_OUTLINE_SIZE_DEFAULT);
        let customized = color_norm != "#FFFFFFFF"
            || self.mpv_back_alpha() > 0
            || (outline_norm - SUB_OUTLINE_SIZE_DEFAULT).abs() > f64::EPSILON
            || outline_color_norm != "#FF000000";
        if customized {
            "force"
        } else {
            "scale"
        }
    }
}

/// Partial update payload for [`SubtitleStyleSettings`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PartialSubtitleStyleSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pos: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg_opacity: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline_size: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_pos: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_scale_pip: Option<bool>,
}

/// Complete real-time video and audio modifier state synchronized with `libmpv`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoModifiers {
    pub speed: f64,
    pub pitch_correction: PitchCorrectionMode,
    pub silence_skip: SilenceSkipConfig,
    pub zoom: f64,
    pub pan_x: f64,
    pub pan_y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop: Option<CropSetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect_override: Option<String>,
    pub rotate_deg: f64,
    pub flip_h: bool,
    pub flip_v: bool,
    pub color: ColorSettings,
    pub sharpen: f64,
    pub deband: bool,
    pub shader_preset: ShaderPreset,
    pub audio: AudioSettings,
    pub sub_delay_ms: f64,
    #[serde(default)]
    pub subtitle: SubtitleStyleSettings,
}

impl Default for VideoModifiers {
    fn default() -> Self {
        Self {
            speed: 1.0,
            pitch_correction: PitchCorrectionMode::Scaletempo2,
            silence_skip: SilenceSkipConfig::default(),
            zoom: 0.0,
            pan_x: 0.0,
            pan_y: 0.0,
            crop: None,
            aspect_override: Some("auto".to_string()),
            rotate_deg: 0.0,
            flip_h: false,
            flip_v: false,
            color: ColorSettings::default(),
            sharpen: 0.0,
            deband: false,
            shader_preset: ShaderPreset::None,
            audio: AudioSettings::default(),
            sub_delay_ms: 0.0,
            subtitle: SubtitleStyleSettings::default(),
        }
    }
}

impl VideoModifiers {
    /// Merges a deep-partial [`PartialVideoModifiers`] patch onto `self`.
    #[must_use]
    pub fn merge(&self, patch: &PartialVideoModifiers) -> Self {
        Self {
            speed: patch.speed.unwrap_or(self.speed),
            pitch_correction: patch.pitch_correction.unwrap_or(self.pitch_correction),
            silence_skip: match &patch.silence_skip {
                Some(ss) => self.silence_skip.merge(ss),
                None => self.silence_skip,
            },
            zoom: patch.zoom.unwrap_or(self.zoom),
            pan_x: patch.pan_x.unwrap_or(self.pan_x),
            pan_y: patch.pan_y.unwrap_or(self.pan_y),
            crop: patch.crop.or(self.crop),
            aspect_override: patch
                .aspect_override
                .clone()
                .or_else(|| self.aspect_override.clone()),
            rotate_deg: patch.rotate_deg.unwrap_or(self.rotate_deg),
            flip_h: patch.flip_h.unwrap_or(self.flip_h),
            flip_v: patch.flip_v.unwrap_or(self.flip_v),
            color: match &patch.color {
                Some(c) => self.color.merge(c),
                None => self.color,
            },
            sharpen: patch.sharpen.unwrap_or(self.sharpen),
            deband: patch.deband.unwrap_or(self.deband),
            shader_preset: patch.shader_preset.unwrap_or(self.shader_preset),
            audio: match &patch.audio {
                Some(a) => self.audio.merge(a),
                None => self.audio,
            },
            sub_delay_ms: patch.sub_delay_ms.unwrap_or(self.sub_delay_ms),
            subtitle: match &patch.subtitle {
                Some(sub) => self.subtitle.merge(sub),
                None => self.subtitle.clone(),
            },
        }
    }

    /// Clamps all numeric fields of `VideoModifiers` into safe operational bounds.
    #[must_use]
    pub fn clamp(&self) -> Self {
        Self {
            speed: clamp_finite(self.speed, SPEED_MIN, SPEED_MAX, 1.0),
            pitch_correction: self.pitch_correction,
            silence_skip: self.silence_skip.clamp(),
            zoom: clamp_finite(self.zoom, -5.0, 5.0, 0.0),
            pan_x: clamp_finite(self.pan_x, -5.0, 5.0, 0.0),
            pan_y: clamp_finite(self.pan_y, -5.0, 5.0, 0.0),
            crop: self.crop,
            aspect_override: self.aspect_override.clone(),
            rotate_deg: normalize_degrees(self.rotate_deg),
            flip_h: self.flip_h,
            flip_v: self.flip_v,
            color: self.color.clamp(),
            sharpen: clamp_finite(self.sharpen, 0.0, 5.0, 0.0),
            deband: self.deband,
            shader_preset: self.shader_preset,
            audio: self.audio.clamp(),
            sub_delay_ms: clamp_finite(self.sub_delay_ms, -60_000.0, 60_000.0, 0.0),
            subtitle: self.subtitle.clamp(),
        }
    }
}

/// Deep-partial update payload for mutating a subset of [`VideoModifiers`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PartialVideoModifiers {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pitch_correction: Option<PitchCorrectionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silence_skip: Option<PartialSilenceSkipConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan_x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan_y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop: Option<CropSetting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aspect_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotate_deg: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flip_h: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flip_v: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<PartialColorSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sharpen: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deband: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shader_preset: Option<ShaderPreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<PartialAudioSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_delay_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<PartialSubtitleStyleSettings>,
}

/// Media stream track category reported by `libmpv`'s `track-list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackType {
    Video,
    Audio,
    Sub,
}

/// Track metadata reported by `libmpv`'s `track-list` property.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackInfo {
    pub id: u64,
    #[serde(rename = "type")]
    pub track_type: TrackType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    pub selected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate_hz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// Chapter marker extracted from container metadata or `yt-dlp`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChapterInfo {
    pub index: u32,
    pub title: String,
    pub start_sec: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_sec: Option<f64>,
}

/// Provider source for a timeline skip segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SkipSegmentSource {
    Sponsorblock,
    Aniskip,
    Introdb,
    Chapter,
    Manual,
}

/// Semantic category of a skip segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipSegmentCategory {
    Intro,
    Op,
    Ed,
    Outro,
    Recap,
    Preview,
    Sponsor,
    Selfpromo,
    Interaction,
    MusicOfftopic,
    Filler,
    Credits,
    Chapter,
}

/// Action taken when playback enters a [`SkipSegment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SkipSegmentActionType {
    Skip,
    Mute,
    Poi,
}

/// Unified timeline skip segment from SponsorBlock, AniSkip, or MKV chapters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkipSegment {
    pub id: String,
    pub start_sec: f64,
    pub end_sec: f64,
    pub category: SkipSegmentCategory,
    pub source: SkipSegmentSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_skip: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_type: Option<SkipSegmentActionType>,
}

/// A-B loop interval bounds in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AbLoopState {
    pub a_sec: Option<f64>,
    pub b_sec: Option<f64>,
    pub enabled: bool,
}

/// Graphics API detected for an opt-in game hook candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GraphicsApi {
    Dx9,
    Dx11,
    Dx12,
    Opengl,
    Vulkan,
    Unknown,
}

/// Enumerated desktop/game process candidate for opt-in game hook attachment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameProcessInfo {
    pub pid: u32,
    pub exe_name: String,
    pub window_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphics_api: Option<GraphicsApi>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_fullscreen: Option<bool>,
    pub blocked_by_anti_cheat: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anti_cheat_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attached: Option<bool>,
}

/// Complete synchronized player state broadcast over Tauri IPC and local RPC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackState {
    pub idle: bool,
    pub media: Option<OpenMediaPayload>,
    pub time_pos_sec: f64,
    pub duration_sec: f64,
    pub paused: bool,
    pub buffering: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffering_reason: Option<String>,
    #[serde(default)]
    pub loading: bool,
    #[serde(default)]
    pub is_live: bool,
    #[serde(default)]
    pub buffered_sec: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffering_percent: Option<u8>,
    pub eof_reached: bool,
    pub window_mode: WindowMode,
    pub opacity: f64,
    pub modifiers: VideoModifiers,
    pub effective_speed: f64,
    pub silence_active: bool,
    pub hold_boost_active: bool,
    pub tracks: Vec<TrackInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_sub_id: Option<u64>,
    pub chapters: Vec<ChapterInfo>,
    pub skip_segments: Vec<SkipSegment>,
    pub ab_loop: AbLoopState,
    pub attached_game: Option<GameProcessInfo>,
    #[serde(default)]
    pub playback_backend: PlaybackBackend,
    #[serde(default)]
    pub exclude_from_capture: bool,
    #[serde(default)]
    pub screen_share_mode: bool,
    #[serde(default)]
    pub error: Option<String>,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            idle: true,
            media: None,
            time_pos_sec: 0.0,
            duration_sec: 0.0,
            paused: false,
            buffering: false,
            buffering_reason: None,
            loading: false,
            is_live: false,
            buffered_sec: 0.0,
            buffering_percent: None,
            eof_reached: false,
            window_mode: WindowMode::Overlay,
            opacity: 1.0,
            modifiers: VideoModifiers::default(),
            effective_speed: 1.0,
            silence_active: false,
            hold_boost_active: false,
            tracks: Vec::new(),
            secondary_sub_id: None,
            chapters: Vec::new(),
            skip_segments: Vec::new(),
            ab_loop: AbLoopState::default(),
            attached_game: None,
            playback_backend: PlaybackBackend::Mpv,
            exclude_from_capture: false,
            screen_share_mode: false,
            error: None,
        }
    }
}

/// Frame-step direction for single-frame stepping commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FrameStepDirection {
    Forward,
    Backward,
}

/// Real-time events emitted by a [`crate::engine::MediaEngine`] implementation.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EngineEvent {
    #[serde(rename_all = "camelCase")]
    TimePos {
        time_pos_sec: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_sec: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        buffered_sec: Option<f64>,
    },
    #[serde(rename_all = "camelCase")]
    Paused { paused: bool },
    #[serde(rename_all = "camelCase")]
    Speed { speed: f64, effective_speed: f64 },
    #[serde(rename_all = "camelCase")]
    TracksChanged { tracks: Vec<TrackInfo> },
    #[serde(rename_all = "camelCase")]
    ChaptersChanged { chapters: Vec<ChapterInfo> },
    #[serde(rename_all = "camelCase")]
    SilenceLog {
        prefix: String,
        level: String,
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    CropDetected { crop: CropRect },
    #[serde(rename_all = "camelCase")]
    Eof {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason_error: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Closed {
        last_time_pos_sec: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    StateChanged { state: PlaybackState },
}

/// Errors produced by `libmpv` discovery, FFI calls, filter generation, or engine operations.
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("libmpv shared library not found (searched: {searched:?})")]
    LibraryNotFound { searched: Vec<PathBuf> },
    #[error("failed to load libmpv library at {}: {reason}", path.display())]
    LibraryLoadFailed { path: PathBuf, reason: String },
    #[error("missing required libmpv symbol `{symbol}`: {reason}")]
    MissingSymbol {
        symbol: &'static str,
        reason: String,
    },
    #[error("failed to create mpv client handle")]
    CreateFailed,
    #[error("libmpv initialization failed: {0}")]
    InitFailed(String),
    #[error("libmpv error ({code}): {message}")]
    Mpv { code: i32, message: String },
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    #[error("interior NUL byte in string: {0}")]
    InteriorNul(#[from] std::ffi::NulError),
    #[error("no active media is currently loaded")]
    NoActiveMedia,
    #[error("media engine has been shut down")]
    EngineClosed,
    #[error("crop detection failed: {0}")]
    CropDetectFailed(String),
    #[error("engine operation failed: {0}")]
    Other(String),
}
