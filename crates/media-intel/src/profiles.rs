//! Pure-Rust atomic JSON persistence store (`<app_data>/floatplay_store.json`)
//! for Smart Context Profiles (`domain`, `imdb`, `preset`), timestamp `Bookmark`s,
//! playback `QueueItem`s, and local watch resume positions (`ResumeEntry`).

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use mpv_bridge::{
    BufferPreset, OpenMediaPayload, PartialVideoModifiers, SkipSegmentCategory, VideoModifiers,
    WindowMode, OPACITY_MAX, OPACITY_MIN,
};
use serde::{Deserialize, Serialize};

use crate::silence_skipper::DEFAULT_HOLD_BOOST_MULTIPLIER;
use crate::stremio_api::{StremioAddonDescriptor, StremioSession};
use crate::track_prefs::{
    merge_effective_track_prefs, normalize_track_scope_key, EffectiveMediaTrackPreferences,
    MediaTrackPreferenceEntry, MAX_MEDIA_TRACK_PREF_ENTRIES,
};
use crate::{MediaIntelError, Result};

/// Store filename written inside the application data directory.
pub const STORE_FILE_NAME: &str = "floatplay_store.json";

/// Disk cache filename for resolved Stremio addons written inside the application data directory.
pub const STREMIO_ADDONS_CACHE_FILE_NAME: &str = "stremio_addons_cache.json";

/// Current on-disk JSON schema version.
pub const STORE_SCHEMA_VERSION: u32 = 1;

/// Maximum number of watch resume entries retained in `floatplay_store.json`.
pub const MAX_RESUME_ENTRIES: usize = 50;

/// Default number of newest-first resume entries surfaced in the Play Again list.
pub const DEFAULT_RECENT_RESUMES_LIMIT: usize = 5;

/// Maximum number of queued playback items retained in `floatplay_store.json`.
pub const MAX_QUEUE_ITEMS: usize = 20;

/// Maximum length in Unicode scalar values for persisted Watch-Together display names.
pub const MAX_WATCH_TOGETHER_DISPLAY_NAME_CHARS: usize = 48;

const MAX_PERSISTED_URL_LEN: usize = 2048;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);
static ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Minimum allowed Hold-to-Boost speed multiplier.
pub const HOLD_BOOST_MIN: f64 = 1.1;

/// Maximum allowed Hold-to-Boost speed multiplier.
pub const HOLD_BOOST_MAX: f64 = 8.0;

fn default_store_version() -> u32 {
    STORE_SCHEMA_VERSION
}

fn default_true() -> bool {
    true
}

fn default_opacity() -> f64 {
    1.0
}

fn default_hold_boost_multiplier() -> f64 {
    DEFAULT_HOLD_BOOST_MULTIPLIER
}

fn default_auto_skip_categories() -> Vec<SkipSegmentCategory> {
    vec![
        SkipSegmentCategory::Sponsor,
        SkipSegmentCategory::Op,
        SkipSegmentCategory::Intro,
        SkipSegmentCategory::Recap,
        SkipSegmentCategory::Outro,
        SkipSegmentCategory::Ed,
        SkipSegmentCategory::Credits,
    ]
}

#[inline]
fn clamp_finite(value: f64, min: f64, max: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback.clamp(min, max)
    }
}

/// Persisted outer window geometry in screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Persisted segment skip provider toggles and auto-skip settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedSkipPreferences {
    #[serde(default = "default_true")]
    pub sponsor_block_enabled: bool,
    #[serde(default = "default_true")]
    pub ani_skip_enabled: bool,
    #[serde(default = "default_true")]
    pub intro_db_enabled: bool,
    #[serde(default)]
    pub chapter_auto_skip_enabled: bool,
    #[serde(default)]
    pub auto_skip_enabled: bool,
    #[serde(default = "default_auto_skip_categories")]
    pub auto_skip_categories: Vec<SkipSegmentCategory>,
    #[serde(default = "default_true")]
    pub next_episode_prompt_enabled: bool,
    #[serde(default = "default_true")]
    pub auto_play_next_episode: bool,
}

impl Default for PersistedSkipPreferences {
    fn default() -> Self {
        Self {
            sponsor_block_enabled: true,
            ani_skip_enabled: true,
            intro_db_enabled: true,
            chapter_auto_skip_enabled: false,
            auto_skip_enabled: false,
            auto_skip_categories: default_auto_skip_categories(),
            next_episode_prompt_enabled: true,
            auto_play_next_episode: true,
        }
    }
}

/// Persisted user configuration restored across FloatPlay launches.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPreferences {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_bounds: Option<WindowBounds>,
    #[serde(default)]
    pub window_mode: WindowMode,
    #[serde(default = "default_true")]
    pub always_on_top: bool,
    #[serde(default = "default_opacity")]
    pub opacity: f64,
    #[serde(default)]
    pub modifiers: VideoModifiers,
    #[serde(default = "default_hold_boost_multiplier")]
    pub hold_boost_multiplier: f64,
    #[serde(default)]
    pub skip_prefs: PersistedSkipPreferences,
    #[serde(default)]
    pub buffer_preset: BufferPreset,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_sub_lang: Option<String>,
    #[serde(default)]
    pub auto_restore_last_media: bool,
    #[serde(default = "default_true")]
    pub queue_auto_advance: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_together_display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_together_relay_url: Option<String>,
}

impl Default for UserPreferences {
    fn default() -> Self {
        Self {
            window_bounds: None,
            window_mode: WindowMode::Overlay,
            always_on_top: true,
            opacity: 1.0,
            modifiers: VideoModifiers::default(),
            hold_boost_multiplier: DEFAULT_HOLD_BOOST_MULTIPLIER,
            skip_prefs: PersistedSkipPreferences::default(),
            buffer_preset: BufferPreset::Balanced,
            preferred_sub_lang: None,
            auto_restore_last_media: false,
            queue_auto_advance: true,
            watch_together_display_name: None,
            watch_together_relay_url: None,
        }
    }
}

fn normalize_preferred_sub_lang(raw: &str) -> Option<String> {
    let norm = crate::subtitles::normalize_sub_lang_code(raw);
    if norm.is_empty() || norm == "system" {
        None
    } else {
        Some(norm)
    }
}

fn normalize_watch_together_display_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean: String = trimmed
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_WATCH_TOGETHER_DISPLAY_NAME_CHARS)
        .collect();
    let final_trimmed = clean.trim();
    (!final_trimmed.is_empty()).then(|| final_trimmed.to_string())
}

fn validate_persisted_url(raw: &str, allowed_schemes: &[&str]) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PERSISTED_URL_LEN {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !allowed_schemes.contains(&parsed.scheme()) {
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

fn strip_leading_notification_badge(input: &str) -> &str {
    let trimmed = input.trim();
    let Some(rest) = trimmed.strip_prefix('(') else {
        return trimmed;
    };
    let digit_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_len == 0 {
        return trimmed;
    }
    let Some(after_paren) = rest[digit_len..].strip_prefix(')') else {
        return trimmed;
    };
    after_paren.trim_start()
}

fn strip_prefix_ascii_ci<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() >= prefix.len()
        && input.is_char_boundary(prefix.len())
        && input[..prefix.len()].eq_ignore_ascii_case(prefix)
    {
        Some(&input[prefix.len()..])
    } else {
        None
    }
}

fn strip_suffix_ascii_ci<'a>(input: &'a str, suffix: &str) -> Option<&'a str> {
    let start = input.len().checked_sub(suffix.len())?;
    if input.is_char_boundary(start) && input[start..].eq_ignore_ascii_case(suffix) {
        Some(&input[..start])
    } else {
        None
    }
}

/// Returns `true` when a queue/media title is missing, blank, a raw URL, a bare numeric
/// Stremio file index (e.g. `"0"`, `"12"`), or a generic site/browser placeholder.
#[must_use]
pub fn title_needs_enrichment(title: Option<&str>) -> bool {
    let Some(raw) = title.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let stripped = strip_leading_notification_badge(raw).trim();
    if stripped.is_empty() {
        return true;
    }
    let raw_lower = raw.to_ascii_lowercase();
    let stripped_lower = stripped.to_ascii_lowercase();
    if [raw_lower.as_str(), stripped_lower.as_str()]
        .iter()
        .any(|candidate| {
            candidate.starts_with("http://")
                || candidate.starts_with("https://")
                || candidate.starts_with("file://")
                || candidate.starts_with("www.")
        })
    {
        return true;
    }
    if stripped.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    matches!(
        stripped_lower.as_str(),
        "youtube"
            | "twitch"
            | "vimeo"
            | "stremio"
            | "stremio - freedom to stream"
            | "freedom to stream"
            | "untitled"
            | "watch"
            | "video"
            | "new tab"
            | "loading..."
            | "loading"
            | "home"
    )
}

/// Cleans leading `(<digits>)` notification badges and known site suffixes/prefixes
/// from browser tab titles, returning `None` if nothing meaningful remains.
#[must_use]
pub fn clean_noisy_tab_title(title: &str) -> Option<String> {
    let mut current = strip_leading_notification_badge(title).trim();
    loop {
        let mut changed = false;
        if let Some(rest) = strip_prefix_ascii_ci(current, "Stremio - ") {
            current = rest.trim();
            changed = true;
        }
        for suffix in [" - YouTube", " - Twitch", " - Vimeo", " - Stremio"] {
            if let Some(rest) = strip_suffix_ascii_ci(current, suffix) {
                current = rest.trim();
                changed = true;
                break;
            }
            if current.eq_ignore_ascii_case(suffix.trim_start()) {
                current = "";
                changed = true;
                break;
            }
        }
        if !changed {
            break;
        }
    }
    let cleaned = strip_leading_notification_badge(current).trim();
    if title_needs_enrichment(Some(cleaned)) {
        None
    } else {
        Some(cleaned.to_string())
    }
}

fn sanitize_http_thumbnail_url(raw: &str) -> Option<String> {
    validate_persisted_url(raw, &["http", "https"])
}

fn normalize_watch_together_relay_url(raw: &str) -> Option<String> {
    validate_persisted_url(raw, &["ws", "wss"])
}

impl UserPreferences {
    /// Sanitizes persisted preferences for startup restore, clamping numeric ranges,
    /// clearing transient per-video framing transforms, converting transient window
    /// modes back to `Overlay`, and dropping invalid tiny window bounds.
    #[must_use]
    pub fn sanitized_for_restore(&self) -> Self {
        let mut modifiers = self.modifiers.clamp();
        modifiers.zoom = 0.0;
        modifiers.pan_x = 0.0;
        modifiers.pan_y = 0.0;
        modifiers.crop = None;
        modifiers.rotate_deg = 0.0;
        modifiers.flip_h = false;
        modifiers.flip_v = false;

        let window_mode = match self.window_mode {
            WindowMode::Overlay | WindowMode::Standard => self.window_mode,
            WindowMode::Fullscreen | WindowMode::GameHook => WindowMode::Overlay,
        };

        let window_bounds = self
            .window_bounds
            .filter(|b| b.width >= 200 && b.height >= 120);

        Self {
            window_bounds,
            window_mode,
            always_on_top: self.always_on_top,
            opacity: clamp_finite(self.opacity, OPACITY_MIN, OPACITY_MAX, 1.0),
            modifiers,
            hold_boost_multiplier: clamp_finite(
                self.hold_boost_multiplier,
                HOLD_BOOST_MIN,
                HOLD_BOOST_MAX,
                DEFAULT_HOLD_BOOST_MULTIPLIER,
            ),
            skip_prefs: self.skip_prefs.clone(),
            buffer_preset: self.buffer_preset,
            preferred_sub_lang: self
                .preferred_sub_lang
                .as_deref()
                .and_then(normalize_preferred_sub_lang),
            auto_restore_last_media: self.auto_restore_last_media,
            queue_auto_advance: self.queue_auto_advance,
            watch_together_display_name: self
                .watch_together_display_name
                .as_deref()
                .and_then(normalize_watch_together_display_name),
            watch_together_relay_url: self
                .watch_together_relay_url
                .as_deref()
                .and_then(normalize_watch_together_relay_url),
        }
    }
}

/// Returns the current UTC timestamp encoded as RFC 3339.
pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

/// Generates a unique collision-free identifier with the given prefix.
pub fn generate_id(prefix: &str) -> String {
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = Utc::now().timestamp_nanos_opt().unwrap_or_default();
    format!("{prefix}_{nanos}_{seq}")
}

/// Resolves `<app_data>/floatplay_store.json`.
pub fn store_path_in_app_data(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(STORE_FILE_NAME)
}

/// Key namespace for a [`ContextProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContextProfileKeyType {
    Domain,
    Imdb,
    Preset,
}

/// Per-domain, per-series/movie IMDb, or named preset profile storing modifier defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextProfile {
    pub id: String,
    pub key_type: ContextProfileKeyType,
    pub key: String,
    pub name: String,
    pub modifiers: PartialVideoModifiers,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_skip_categories: Option<Vec<SkipSegmentCategory>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_audio_lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_sub_lang: Option<String>,
    pub updated_at: String,
}

/// Persistent user timestamp bookmark bound to a canonical `mediaKey`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bookmark {
    pub id: String,
    pub media_key: String,
    pub time_sec: f64,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: String,
}

/// Persistent playback queue item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    pub id: String,
    pub payload: OpenMediaPayload,
    pub added_at: String,
    #[serde(default)]
    pub played: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_played_at: Option<String>,
    #[serde(default)]
    pub resolve_with_ytdlp: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_sec: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
}

/// Persistent local playback resume entry for instant reopen-at-timestamp.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeEntry {
    pub media_key: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imdb_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u32>,
    pub time_pos_sec: f64,
    pub duration_sec: f64,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<String>,
    #[serde(default)]
    pub resolve_with_ytdlp: bool,
    #[serde(default)]
    pub completed: bool,
}

/// On-disk JSON snapshot serialized to `floatplay_store.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreSnapshot {
    #[serde(default = "default_store_version")]
    pub version: u32,
    #[serde(default)]
    pub profiles: Vec<ContextProfile>,
    #[serde(default)]
    pub bookmarks: Vec<Bookmark>,
    #[serde(default)]
    pub queue: Vec<QueueItem>,
    #[serde(default)]
    pub resumes: Vec<ResumeEntry>,
    #[serde(default)]
    pub keybinds: HashMap<String, String>,
    #[serde(default)]
    pub exclude_from_capture: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stremio_session: Option<StremioSession>,
    #[serde(default)]
    pub custom_stremio_addons: Vec<String>,
    #[serde(default)]
    pub disabled_stremio_addons: Vec<String>,
    #[serde(default)]
    pub preferences: UserPreferences,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_track_prefs: Vec<MediaTrackPreferenceEntry>,
}

impl Default for StoreSnapshot {
    fn default() -> Self {
        Self {
            version: STORE_SCHEMA_VERSION,
            profiles: Vec::new(),
            bookmarks: Vec::new(),
            queue: Vec::new(),
            resumes: Vec::new(),
            keybinds: HashMap::new(),
            exclude_from_capture: false,
            stremio_session: None,
            custom_stremio_addons: Vec::new(),
            disabled_stremio_addons: Vec::new(),
            preferences: UserPreferences::default(),
            media_track_prefs: Vec::new(),
        }
    }
}

/// Atomic JSON persistence store for FloatPlay profiles, bookmarks, queue, and resume positions.
#[derive(Debug, Clone)]
pub struct ProfileStore {
    path: PathBuf,
    data: StoreSnapshot,
}

impl ProfileStore {
    /// Creates an empty in-memory store bound to `path` without touching disk yet.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            data: StoreSnapshot::default(),
        }
    }

    /// Creates an empty in-memory store bound to `<app_data_dir>/floatplay_store.json`.
    pub fn in_app_data(app_data_dir: &Path) -> Self {
        Self::new(store_path_in_app_data(app_data_dir))
    }

    /// Loads `path` synchronously if it exists, or initializes an empty store if missing.
    pub fn load_or_init(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        if !path.exists() {
            return Ok(Self::new(path));
        }
        let bytes = std::fs::read(&path)?;
        if bytes.is_empty() {
            return Ok(Self::new(path));
        }
        let data: StoreSnapshot = serde_json::from_slice(&bytes)?;
        let mut store = Self { path, data };
        store.prune_ephemeral_resumes();
        store.sanitize_queue_items();
        store.sanitize_media_track_prefs();
        Ok(store)
    }

    /// Loads `path` asynchronously if it exists, or initializes an empty store if missing.
    pub async fn load_or_init_async(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        match tokio::fs::read(&path).await {
            Ok(bytes) => {
                if bytes.is_empty() {
                    return Ok(Self::new(path));
                }
                let data: StoreSnapshot = serde_json::from_slice(&bytes)?;
                let mut store = Self { path, data };
                store.prune_ephemeral_resumes();
                store.sanitize_queue_items();
                store.sanitize_media_track_prefs();
                Ok(store)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::new(path)),
            Err(err) => Err(MediaIntelError::Io(err)),
        }
    }

    /// Atomically writes the store JSON to disk using a sibling temp file + `sync_all` + `rename`.
    pub fn save(&self) -> Result<()> {
        let payload = serde_json::to_vec_pretty(&self.data)?;
        write_bytes_atomic_sync(&self.path, &payload)
    }

    /// Serializes the current snapshot into pretty JSON bytes along with the target store path,
    /// allowing callers to drop any mutex guard before performing async disk I/O via
    /// [`write_snapshot_bytes_async`].
    pub fn prepare_save_bytes(&self) -> Result<(PathBuf, Vec<u8>)> {
        let payload = serde_json::to_vec_pretty(&self.data)?;
        Ok((self.path.clone(), payload))
    }

    /// Asynchronous variant of [`Self::save`] performing atomic write-and-rename via `tokio::fs`.
    pub async fn save_async(&self) -> Result<()> {
        let (path, bytes) = self.prepare_save_bytes()?;
        write_snapshot_bytes_async(path, bytes).await
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn snapshot(&self) -> &StoreSnapshot {
        &self.data
    }

    // -----------------------------------------------------------------------
    // Smart Context Profiles
    // -----------------------------------------------------------------------

    /// Inserts or updates a [`ContextProfile`], matching by `id` or `(key_type, normalized_key)`.
    pub fn upsert_profile(&mut self, mut profile: ContextProfile) {
        profile.key = normalize_profile_key(profile.key_type, &profile.key);
        if profile.updated_at.trim().is_empty() {
            profile.updated_at = now_rfc3339();
        }
        if let Some(existing) = self.data.profiles.iter_mut().find(|p| {
            p.id == profile.id
                || (p.key_type == profile.key_type
                    && normalize_profile_key(p.key_type, &p.key) == profile.key)
        }) {
            *existing = profile;
        } else {
            self.data.profiles.push(profile);
        }
    }

    /// Looks up a profile by `(key_type, key)`.
    pub fn get_profile(
        &self,
        key_type: ContextProfileKeyType,
        key: &str,
    ) -> Option<&ContextProfile> {
        let norm = normalize_profile_key(key_type, key);
        self.data
            .profiles
            .iter()
            .find(|p| p.key_type == key_type && normalize_profile_key(p.key_type, &p.key) == norm)
    }

    /// Resolves the highest-precedence profile for media (`imdb` > `domain` > `preset`).
    pub fn resolve_profile_for_media(
        &self,
        domain: Option<&str>,
        imdb_id: Option<&str>,
        preset_name: Option<&str>,
    ) -> Option<&ContextProfile> {
        if let Some(imdb) = imdb_id.filter(|s| !s.trim().is_empty()) {
            if let Some(found) = self.get_profile(ContextProfileKeyType::Imdb, imdb) {
                return Some(found);
            }
        }
        if let Some(dom) = domain.filter(|s| !s.trim().is_empty()) {
            if let Some(found) = self.get_profile(ContextProfileKeyType::Domain, dom) {
                return Some(found);
            }
        }
        if let Some(preset) = preset_name.filter(|s| !s.trim().is_empty()) {
            if let Some(found) = self.get_profile(ContextProfileKeyType::Preset, preset) {
                return Some(found);
            }
        }
        None
    }

    pub fn remove_profile(&mut self, id: &str) -> bool {
        let before = self.data.profiles.len();
        self.data.profiles.retain(|p| p.id != id);
        self.data.profiles.len() != before
    }

    pub fn list_profiles(&self) -> &[ContextProfile] {
        &self.data.profiles
    }

    pub fn get_profile_by_id(&self, id: &str) -> Option<&ContextProfile> {
        self.data.profiles.iter().find(|p| p.id == id)
    }

    // -----------------------------------------------------------------------
    // Bookmarks
    // -----------------------------------------------------------------------

    /// Adds or replaces a [`Bookmark`] by `id`.
    pub fn add_bookmark(&mut self, mut bookmark: Bookmark) {
        if bookmark.created_at.trim().is_empty() {
            bookmark.created_at = now_rfc3339();
        }
        if let Some(existing) = self.data.bookmarks.iter_mut().find(|b| b.id == bookmark.id) {
            *existing = bookmark;
        } else {
            self.data.bookmarks.push(bookmark);
        }
    }

    /// Returns bookmarks for `media_key` sorted chronologically by `time_sec`.
    pub fn bookmarks_for_media(&self, media_key: &str) -> Vec<&Bookmark> {
        let mut list: Vec<&Bookmark> = self
            .data
            .bookmarks
            .iter()
            .filter(|b| b.media_key == media_key)
            .collect();
        list.sort_by(|a, b| a.time_sec.total_cmp(&b.time_sec));
        list
    }

    pub fn remove_bookmark(&mut self, id: &str) -> bool {
        let before = self.data.bookmarks.len();
        self.data.bookmarks.retain(|b| b.id != id);
        self.data.bookmarks.len() != before
    }

    // -----------------------------------------------------------------------
    // Queue
    // -----------------------------------------------------------------------

    pub fn enqueue(&mut self, item: QueueItem) {
        let _ = self.enqueue_with_position(item, false, None);
    }

    /// Sanitizes, canonicalizes, deduplicates URLs (promoting an inactive played item back to
    /// unplayed instead of duplicating slots), optionally inserts right after `after_id`
    /// (or ahead of the first unplayed item) when `play_next` is `true`, and enforces
    /// [`MAX_QUEUE_ITEMS`] by evicting oldest-played items first. Rejects empty or ephemeral
    /// stream URLs.
    pub fn enqueue_with_position(
        &mut self,
        mut item: QueueItem,
        play_next: bool,
        after_id: Option<&str>,
    ) -> Option<&QueueItem> {
        let raw_url = item.payload.url.trim();
        if raw_url.is_empty() || is_ephemeral_stream_url(raw_url) {
            return None;
        }
        let canonical_url = canonicalize_resume_url(raw_url);
        if canonical_url.trim().is_empty() || is_ephemeral_stream_url(&canonical_url) {
            return None;
        }
        item.payload.url = canonical_url.clone();
        item.duration_sec = item.duration_sec.filter(|d| d.is_finite() && *d > 0.0);
        item.thumbnail_url = item
            .thumbnail_url
            .as_deref()
            .and_then(sanitize_http_thumbnail_url);
        if item.played {
            item.last_played_at = item
                .last_played_at
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        } else {
            item.last_played_at = None;
        }
        if item.id.trim().is_empty() {
            item.id = generate_id("q");
        }
        if item.added_at.trim().is_empty() {
            item.added_at = now_rfc3339();
        }

        // Deduplicate against an existing unplayed item first; otherwise promote an inactive
        // played item with the exact canonical URL instead of consuming two of MAX_QUEUE_ITEMS.
        let unplayed_idx = self.data.queue.iter().position(|q| {
            !q.played && canonicalize_resume_url(q.payload.url.trim()) == canonical_url
        });
        let played_match_idx = if unplayed_idx.is_none() {
            self.data.queue.iter().position(|q| {
                q.played
                    && after_id != Some(q.id.as_str())
                    && canonicalize_resume_url(q.payload.url.trim()) == canonical_url
            })
        } else {
            None
        };

        let target_id = if let Some(existing_idx) = unplayed_idx.or(played_match_idx) {
            let promoted_from_played = played_match_idx.is_some();
            let existing = &mut self.data.queue[existing_idx];
            if promoted_from_played {
                existing.played = false;
                existing.last_played_at = None;
                existing.added_at = item.added_at;
            }
            let existing_title_missing = existing
                .payload
                .title
                .as_deref()
                .is_none_or(|t| t.trim().is_empty());
            let incoming_title_present = item
                .payload
                .title
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty());
            let incoming_title_non_generic = item
                .payload
                .title
                .as_deref()
                .is_some_and(|t| !title_needs_enrichment(Some(t)));
            if (existing_title_missing && incoming_title_present)
                || (title_needs_enrichment(existing.payload.title.as_deref())
                    && incoming_title_non_generic)
            {
                existing.payload.title = item.payload.title;
            }
            if existing.payload.imdb_id.is_none() {
                existing.payload.imdb_id = item.payload.imdb_id;
            }
            if existing.payload.media_type.is_none() {
                existing.payload.media_type = item.payload.media_type;
            }
            if existing.payload.season.is_none() {
                existing.payload.season = item.payload.season;
            }
            if existing.payload.episode.is_none() {
                existing.payload.episode = item.payload.episode;
            }
            existing.payload.is_live |= item.payload.is_live;
            if existing.payload.source_origin.is_none() {
                existing.payload.source_origin = item.payload.source_origin;
            }
            if existing.payload.headers.is_none() {
                existing.payload.headers = item.payload.headers;
            }
            if existing.payload.subtitles.is_none() {
                existing.payload.subtitles = item.payload.subtitles;
            }
            if existing.duration_sec.is_none() {
                existing.duration_sec = item.duration_sec;
            }
            if existing.thumbnail_url.is_none() {
                existing.thumbnail_url = item.thumbnail_url;
            }
            existing.resolve_with_ytdlp |= item.resolve_with_ytdlp;
            let id = existing.id.clone();

            if play_next {
                let insert_idx = compute_play_next_insert_index(&self.data.queue, after_id);
                let moved = self.data.queue.remove(existing_idx);
                let adjusted_idx = if existing_idx < insert_idx {
                    insert_idx.saturating_sub(1)
                } else {
                    insert_idx
                }
                .min(self.data.queue.len());
                self.data.queue.insert(adjusted_idx, moved);
            } else if promoted_from_played {
                let moved = self.data.queue.remove(existing_idx);
                self.data.queue.push(moved);
            }
            id
        } else {
            let id = item.id.clone();
            if play_next {
                let insert_idx = compute_play_next_insert_index(&self.data.queue, after_id)
                    .min(self.data.queue.len());
                self.data.queue.insert(insert_idx, item);
            } else {
                self.data.queue.push(item);
            }
            id
        };

        // Enforce MAX_QUEUE_ITEMS: evict oldest played items first (never evict active/new).
        while self.data.queue.len() > MAX_QUEUE_ITEMS {
            if let Some(idx) =
                find_queue_eviction_index(&self.data.queue, Some(target_id.as_str()), after_id)
            {
                self.data.queue.remove(idx);
            } else {
                break;
            }
        }

        self.data.queue.iter().find(|q| q.id == target_id)
    }

    pub fn get_queue_item(&self, id: &str) -> Option<&QueueItem> {
        self.data.queue.iter().find(|i| i.id == id)
    }

    pub fn next_unplayed(&self) -> Option<&QueueItem> {
        self.data.queue.iter().find(|item| !item.played)
    }

    pub fn mark_played(&mut self, id: &str) -> bool {
        self.set_queue_item_played(id, true)
    }

    pub fn set_queue_item_played(&mut self, id: &str, played: bool) -> bool {
        if let Some(item) = self.data.queue.iter_mut().find(|i| i.id == id) {
            item.played = played;
            item.last_played_at = if played { Some(now_rfc3339()) } else { None };
            true
        } else {
            false
        }
    }

    /// Restores a queue item's prior `(played, last_played_at)` state (e.g., rollback on load failure).
    pub fn restore_queue_item_played_state(
        &mut self,
        id: &str,
        played: bool,
        last_played_at: Option<String>,
    ) -> bool {
        if let Some(item) = self.data.queue.iter_mut().find(|i| i.id == id) {
            item.played = played;
            item.last_played_at = if played {
                last_played_at
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            } else {
                None
            };
            true
        } else {
            false
        }
    }

    /// Updates a queue item's display title (e.g., after yt-dlp resolves the real title).
    pub fn update_queue_item_title(&mut self, id: &str, title: String) -> bool {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return false;
        }
        if let Some(item) = self.data.queue.iter_mut().find(|i| i.id == id) {
            if item.payload.title.as_deref() == Some(trimmed) {
                return false;
            }
            item.payload.title = Some(trimmed.to_string());
            true
        } else {
            false
        }
    }

    /// Updates a queue item's title, sanitized HTTP(S) thumbnail URL, and/or positive finite
    /// duration. Returns `true` iff any field actually changed.
    pub fn update_queue_item_metadata(
        &mut self,
        id: &str,
        title: Option<String>,
        thumbnail_url: Option<String>,
        duration_sec: Option<f64>,
        replace_generic_title: bool,
    ) -> bool {
        let Some(item) = self.data.queue.iter_mut().find(|i| i.id == id) else {
            return false;
        };
        let mut changed = false;

        if let Some(raw_title) = title.as_deref() {
            let trimmed = raw_title.trim();
            if !title_needs_enrichment(Some(trimmed))
                && (title_needs_enrichment(item.payload.title.as_deref()) || replace_generic_title)
                && item.payload.title.as_deref() != Some(trimmed)
            {
                item.payload.title = Some(trimmed.to_string());
                changed = true;
            }
        }

        if let Some(clean_thumb) = thumbnail_url
            .as_deref()
            .and_then(sanitize_http_thumbnail_url)
        {
            if item.thumbnail_url.as_deref() != Some(clean_thumb.as_str()) {
                item.thumbnail_url = Some(clean_thumb);
                changed = true;
            }
        }

        if let Some(valid_duration) = duration_sec.filter(|d| d.is_finite() && *d > 0.0) {
            if item.duration_sec != Some(valid_duration) {
                item.duration_sec = Some(valid_duration);
                changed = true;
            }
        }

        changed
    }

    /// Moves the queue item matching `id` to `to_index` (clamped to queue bounds).
    /// Returns `true` when the item existed and moved to a new position.
    pub fn reorder_queue_item(&mut self, id: &str, to_index: usize) -> bool {
        let Some(from_index) = self.data.queue.iter().position(|i| i.id == id) else {
            return false;
        };
        let target = to_index.min(self.data.queue.len().saturating_sub(1));
        if from_index == target {
            return false;
        }
        let item = self.data.queue.remove(from_index);
        self.data.queue.insert(target, item);
        true
    }

    pub fn remove_queue_item(&mut self, id: &str) -> bool {
        let before = self.data.queue.len();
        self.data.queue.retain(|i| i.id != id);
        self.data.queue.len() != before
    }

    /// Removes played queue items (optionally retaining `keep_id`), returning how many were removed.
    pub fn clear_played_queue_items(&mut self, keep_id: Option<&str>) -> usize {
        let before = self.data.queue.len();
        self.data
            .queue
            .retain(|i| !i.played || keep_id == Some(i.id.as_str()));
        before - self.data.queue.len()
    }

    /// Removes queued items whose URL is empty or an ephemeral stream link.
    pub fn prune_ephemeral_queue_items(&mut self) -> bool {
        let before = self.data.queue.len();
        self.data.queue.retain(|q| {
            !q.payload.url.trim().is_empty() && !is_ephemeral_stream_url(&q.payload.url)
        });
        self.data.queue.len() != before
    }

    /// Prunes ephemeral queue entries, sanitizes `duration_sec` / `thumbnail_url` / `last_played_at`
    /// on existing items, and enforces [`MAX_QUEUE_ITEMS`] (evicting oldest played items first).
    pub fn sanitize_queue_items(&mut self) {
        self.prune_ephemeral_queue_items();
        for item in &mut self.data.queue {
            item.duration_sec = item.duration_sec.filter(|d| d.is_finite() && *d > 0.0);
            item.thumbnail_url = item
                .thumbnail_url
                .as_deref()
                .and_then(sanitize_http_thumbnail_url);
            item.last_played_at = if item.played {
                item.last_played_at
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            } else {
                None
            };
        }
        while self.data.queue.len() > MAX_QUEUE_ITEMS {
            if let Some(evict_idx) = find_queue_eviction_index(&self.data.queue, None, None) {
                self.data.queue.remove(evict_idx);
            } else {
                break;
            }
        }
    }

    pub fn clear_queue(&mut self) {
        self.data.queue.clear();
    }

    pub fn queue(&self) -> &[QueueItem] {
        &self.data.queue
    }

    // -----------------------------------------------------------------------
    // Local Watch Resume Positions
    // -----------------------------------------------------------------------

    /// Inserts or updates a [`ResumeEntry`] keyed by `media_key`, prunes ephemeral/empty
    /// entries, sorts newest-first, and retains at most [`MAX_RESUME_ENTRIES`].
    pub fn upsert_resume(&mut self, mut entry: ResumeEntry) {
        if entry.url.trim().is_empty() || is_ephemeral_stream_url(&entry.url) {
            return;
        }
        self.prune_ephemeral_resumes();
        if entry.updated_at.trim().is_empty() {
            entry.updated_at = now_rfc3339();
        }
        if !entry.time_pos_sec.is_finite() || entry.time_pos_sec < 0.0 {
            entry.time_pos_sec = 0.0;
        }
        if !entry.duration_sec.is_finite() || entry.duration_sec < 0.0 {
            entry.duration_sec = 0.0;
        }
        if let Some(existing) = self
            .data
            .resumes
            .iter_mut()
            .find(|r| r.media_key == entry.media_key)
        {
            *existing = entry;
        } else {
            self.data.resumes.push(entry);
        }
        self.data
            .resumes
            .sort_by(|a, b| compare_resume_updated_desc(&a.updated_at, &b.updated_at));
        self.data.resumes.truncate(MAX_RESUME_ENTRIES);
    }

    pub fn get_resume(&self, media_key: &str) -> Option<&ResumeEntry> {
        self.data.resumes.iter().find(|r| r.media_key == media_key)
    }

    pub fn remove_resume(&mut self, media_key: &str) -> bool {
        let before = self.data.resumes.len();
        self.data.resumes.retain(|r| r.media_key != media_key);
        self.data.resumes.len() != before
    }

    /// Removes all saved resume entries whose URL is empty or an ephemeral stream link.
    pub fn prune_ephemeral_resumes(&mut self) -> bool {
        let before = self.data.resumes.len();
        self.data
            .resumes
            .retain(|r| !r.url.trim().is_empty() && !is_ephemeral_stream_url(&r.url));
        self.data.resumes.len() != before
    }

    /// Removes all saved resume entries.
    pub fn clear_resumes(&mut self) {
        self.data.resumes.clear();
    }

    /// Returns up to `limit` most recently updated non-ephemeral resume entries (newest first).
    pub fn recent_resumes(&self, limit: usize) -> Vec<&ResumeEntry> {
        let mut entries: Vec<&ResumeEntry> = self
            .data
            .resumes
            .iter()
            .filter(|r| !r.url.trim().is_empty() && !is_ephemeral_stream_url(&r.url))
            .collect();
        entries.sort_by(|a, b| compare_resume_updated_desc(&a.updated_at, &b.updated_at));
        entries.truncate(limit);
        entries
    }

    pub fn keybinds(&self) -> &HashMap<String, String> {
        &self.data.keybinds
    }

    pub fn set_keybinds(&mut self, keybinds: HashMap<String, String>) {
        self.data.keybinds = keybinds;
    }

    pub fn exclude_from_capture(&self) -> bool {
        self.data.exclude_from_capture
    }

    pub fn set_exclude_from_capture(&mut self, excluded: bool) {
        self.data.exclude_from_capture = excluded;
    }

    pub fn stremio_session(&self) -> Option<&StremioSession> {
        self.data.stremio_session.as_ref()
    }

    pub fn set_stremio_session(&mut self, session: StremioSession) {
        self.data.stremio_session = Some(session);
    }

    pub fn clear_stremio_session(&mut self) {
        self.data.stremio_session = None;
    }

    pub fn custom_stremio_addons(&self) -> &[String] {
        &self.data.custom_stremio_addons
    }

    pub fn add_custom_stremio_addon(&mut self, raw_url: &str) -> Result<String> {
        let normalized = normalize_stremio_addon_url(raw_url)?;
        if !self
            .data
            .custom_stremio_addons
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&normalized))
        {
            self.data.custom_stremio_addons.push(normalized.clone());
        }
        Ok(normalized)
    }

    pub fn remove_custom_stremio_addon(&mut self, raw_url: &str) -> bool {
        let target =
            normalize_stremio_addon_url(raw_url).unwrap_or_else(|_| raw_url.trim().to_string());
        let before = self.data.custom_stremio_addons.len();
        self.data.custom_stremio_addons.retain(|u| {
            !u.eq_ignore_ascii_case(&target) && !u.eq_ignore_ascii_case(raw_url.trim())
        });
        self.data.custom_stremio_addons.len() != before
    }

    pub fn preferences(&self) -> &UserPreferences {
        &self.data.preferences
    }

    pub fn preferences_mut(&mut self) -> &mut UserPreferences {
        &mut self.data.preferences
    }

    pub fn set_preferences(&mut self, prefs: UserPreferences) {
        self.data.preferences = prefs;
    }

    pub fn disabled_stremio_addons(&self) -> &[String] {
        &self.data.disabled_stremio_addons
    }

    pub fn is_stremio_addon_enabled(&self, addon_id: &str) -> bool {
        let canonical = normalize_stremio_addon_id(addon_id);
        if canonical.is_empty() {
            return true;
        }
        !self
            .data
            .disabled_stremio_addons
            .iter()
            .any(|id| normalize_stremio_addon_id(id) == canonical)
    }

    pub fn set_stremio_addon_enabled(&mut self, addon_id: &str, enabled: bool) {
        let canonical = normalize_stremio_addon_id(addon_id);
        if canonical.is_empty() {
            return;
        }
        if enabled {
            self.data
                .disabled_stremio_addons
                .retain(|id| normalize_stremio_addon_id(id) != canonical);
        } else if !self
            .data
            .disabled_stremio_addons
            .iter()
            .any(|id| normalize_stremio_addon_id(id) == canonical)
        {
            self.data.disabled_stremio_addons.push(canonical);
        }
    }

    pub fn clear_disabled_stremio_addons(&mut self) {
        self.data.disabled_stremio_addons.clear();
    }

    pub fn preferred_sub_lang(&self) -> Option<&str> {
        self.data.preferences.preferred_sub_lang.as_deref()
    }

    pub fn set_preferred_sub_lang(&mut self, lang: Option<&str>) {
        self.data.preferences.preferred_sub_lang = lang.and_then(normalize_preferred_sub_lang);
    }

    // -----------------------------------------------------------------------
    // Per-Title / Per-Item Media Track & Subtitle Preferences
    // -----------------------------------------------------------------------

    /// Returns all persisted media track preference entries (newest first).
    pub fn media_track_prefs(&self) -> &[MediaTrackPreferenceEntry] {
        &self.data.media_track_prefs
    }

    /// Looks up a persisted media track preference entry by normalized `scope_key`.
    pub fn get_media_track_pref(&self, scope_key: &str) -> Option<&MediaTrackPreferenceEntry> {
        let norm = normalize_track_scope_key(scope_key)?;
        self.data.media_track_prefs.iter().find(|entry| {
            normalize_track_scope_key(&entry.scope_key).as_deref() == Some(norm.as_str())
        })
    }

    /// Resolves merged effective track preferences from title/series scope and item/episode scope,
    /// falling back to optional local-hash keys when canonical ID entries are absent.
    #[must_use]
    pub fn resolve_media_track_prefs(
        &self,
        title_scope_key: Option<&str>,
        fallback_title_scope_key: Option<&str>,
        item_scope_key: Option<&str>,
        fallback_item_scope_key: Option<&str>,
    ) -> EffectiveMediaTrackPreferences {
        let title_entry = title_scope_key
            .and_then(|k| self.get_media_track_pref(k))
            .or_else(|| fallback_title_scope_key.and_then(|k| self.get_media_track_pref(k)));
        let item_entry = item_scope_key
            .and_then(|k| self.get_media_track_pref(k))
            .or_else(|| fallback_item_scope_key.and_then(|k| self.get_media_track_pref(k)));
        merge_effective_track_prefs(title_entry, item_entry)
    }

    /// Inserts or replaces a [`MediaTrackPreferenceEntry`], sanitizing values, deduplicating by
    /// normalized `scope_key`, sorting newest-first, and capping at [`MAX_MEDIA_TRACK_PREF_ENTRIES`].
    /// If the sanitized entry is empty, removes any existing entry for that `scope_key`.
    pub fn upsert_media_track_pref(&mut self, entry: MediaTrackPreferenceEntry) -> bool {
        let Some(norm_key) = normalize_track_scope_key(&entry.scope_key) else {
            return false;
        };
        let Some(mut clean) = entry.sanitized() else {
            return self.remove_media_track_pref(&norm_key);
        };
        if clean.updated_at.is_empty() {
            clean.updated_at = now_rfc3339();
        }
        if let Some(existing) =
            self.data.media_track_prefs.iter_mut().find(|e| {
                normalize_track_scope_key(&e.scope_key).as_deref() == Some(norm_key.as_str())
            })
        {
            *existing = clean;
        } else {
            self.data.media_track_prefs.push(clean);
        }
        self.data
            .media_track_prefs
            .sort_by(|a, b| compare_resume_updated_desc(&a.updated_at, &b.updated_at));
        self.data
            .media_track_prefs
            .truncate(MAX_MEDIA_TRACK_PREF_ENTRIES);
        true
    }

    /// Mutates (or creates) the [`MediaTrackPreferenceEntry`] for `scope_key`, updates its
    /// timestamp, and removes it automatically if all fields become empty.
    pub fn update_media_track_pref<F>(&mut self, scope_key: &str, mutator: F) -> bool
    where
        F: FnOnce(&mut MediaTrackPreferenceEntry),
    {
        let Some(norm_key) = normalize_track_scope_key(scope_key) else {
            return false;
        };
        let prev = self.get_media_track_pref(&norm_key).cloned();
        let mut entry = prev.clone().unwrap_or_else(|| MediaTrackPreferenceEntry {
            scope_key: norm_key.clone(),
            ..Default::default()
        });
        entry.scope_key = norm_key.clone();
        mutator(&mut entry);

        let sanitized = entry.sanitized();
        match (prev, sanitized) {
            (None, None) => false,
            (Some(_), None) => self.remove_media_track_pref(&norm_key),
            (prev_opt, Some(mut next)) => {
                let changed = prev_opt.as_ref().is_none_or(|p| {
                    p.audio != next.audio
                        || p.subtitle != next.subtitle
                        || p.external_sub != next.external_sub
                        || p.secondary_subtitle != next.secondary_subtitle
                        || p.secondary_external_sub != next.secondary_external_sub
                        || p.sub_delay_ms != next.sub_delay_ms
                        || p.audio_delay_ms != next.audio_delay_ms
                });
                if !changed {
                    return false;
                }
                next.updated_at = now_rfc3339();
                self.upsert_media_track_pref(next)
            }
        }
    }

    /// Removes a persisted media track preference entry by `scope_key`.
    pub fn remove_media_track_pref(&mut self, scope_key: &str) -> bool {
        let Some(norm) = normalize_track_scope_key(scope_key) else {
            return false;
        };
        let before = self.data.media_track_prefs.len();
        self.data.media_track_prefs.retain(|entry| {
            normalize_track_scope_key(&entry.scope_key).as_deref() != Some(norm.as_str())
        });
        self.data.media_track_prefs.len() != before
    }

    /// Sanitizes, deduplicates, sorts newest-first, and caps `media_track_prefs` after loading.
    pub fn sanitize_media_track_prefs(&mut self) {
        let mut raw = std::mem::take(&mut self.data.media_track_prefs);
        raw.sort_by(|a, b| compare_resume_updated_desc(&a.updated_at, &b.updated_at));
        let mut seen = std::collections::HashSet::new();
        let mut cleaned = Vec::with_capacity(raw.len().min(MAX_MEDIA_TRACK_PREF_ENTRIES));
        for entry in raw {
            if let Some(clean) = entry.sanitized() {
                if seen.insert(clean.scope_key.clone()) {
                    cleaned.push(clean);
                    if cleaned.len() >= MAX_MEDIA_TRACK_PREF_ENTRIES {
                        break;
                    }
                }
            }
        }
        self.data.media_track_prefs = cleaned;
    }
}

/// Persisted stale-while-revalidate disk cache of resolved Stremio account and custom addons.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StremioAddonsDiskCache {
    #[serde(default)]
    pub account_addons: Vec<StremioAddonDescriptor>,
    #[serde(default)]
    pub custom_addons: HashMap<String, StremioAddonDescriptor>,
    #[serde(default)]
    pub fetched_at_unix_sec: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
}

impl StremioAddonsDiskCache {
    /// Returns `true` when the cache has no valid timestamp or has reached `max_age`.
    #[must_use]
    pub fn is_stale(&self, max_age: std::time::Duration) -> bool {
        if self.fetched_at_unix_sec == 0 {
            return true;
        }
        let now = Utc::now().timestamp().max(0) as u64;
        now.saturating_sub(self.fetched_at_unix_sec) >= max_age.as_secs()
    }
}

/// Resolves `<app_data>/stremio_addons_cache.json` (accepting either an app-data directory or file path).
#[must_use]
pub fn stremio_addons_cache_path(app_data_dir_or_file: &Path) -> PathBuf {
    if app_data_dir_or_file
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(STREMIO_ADDONS_CACHE_FILE_NAME))
    {
        app_data_dir_or_file.to_path_buf()
    } else {
        app_data_dir_or_file.join(STREMIO_ADDONS_CACHE_FILE_NAME)
    }
}

/// Loads `<app_data>/stremio_addons_cache.json` synchronously, returning `Ok(None)` if missing or empty.
pub fn load_stremio_addons_cache(app_data_dir: &Path) -> Result<Option<StremioAddonsDiskCache>> {
    let path = stremio_addons_cache_path(app_data_dir);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(MediaIntelError::Io(err)),
    };
    if bytes.is_empty() {
        return Ok(None);
    }
    let cache: StremioAddonsDiskCache = serde_json::from_slice(&bytes)?;
    Ok(Some(cache))
}

/// Atomically writes `<app_data>/stremio_addons_cache.json` synchronously via sibling temp file + `sync_all` + `rename`.
pub fn save_stremio_addons_cache(
    app_data_dir: &Path,
    cache: &StremioAddonsDiskCache,
) -> Result<()> {
    let path = stremio_addons_cache_path(app_data_dir);
    let bytes = serde_json::to_vec_pretty(cache)?;
    write_bytes_atomic_sync(&path, &bytes)
}

/// Loads `<app_data>/stremio_addons_cache.json` asynchronously, returning `Ok(None)` if missing or empty.
pub async fn load_stremio_addons_cache_async(
    app_data_dir: &Path,
) -> Result<Option<StremioAddonsDiskCache>> {
    let path = stremio_addons_cache_path(app_data_dir);
    match tokio::fs::read(&path).await {
        Ok(bytes) if bytes.is_empty() => Ok(None),
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(MediaIntelError::Io(err)),
    }
}

/// Atomically writes `<app_data>/stremio_addons_cache.json` asynchronously via [`write_snapshot_bytes_async`].
pub async fn save_stremio_addons_cache_async(
    app_data_dir: &Path,
    cache: &StremioAddonsDiskCache,
) -> Result<()> {
    let path = stremio_addons_cache_path(app_data_dir);
    let bytes = serde_json::to_vec_pretty(cache)?;
    write_snapshot_bytes_async(path, bytes).await
}

fn normalize_stremio_addon_id(addon_id: &str) -> String {
    let trimmed = addon_id.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized = if trimmed.len() >= 10 && trimmed[..10].eq_ignore_ascii_case("stremio://") {
        format!("https://{}", &trimmed[10..])
    } else {
        trimmed.to_string()
    };
    let without_manifest = if normalized.len() >= 14
        && normalized[normalized.len() - 14..].eq_ignore_ascii_case("/manifest.json")
    {
        &normalized[..normalized.len() - 14]
    } else {
        normalized.as_str()
    };
    without_manifest.trim_end_matches('/').to_ascii_lowercase()
}

/// Normalizes a user-supplied Stremio addon URL (`stremio://` -> `https://`, ensures `/manifest.json` suffix).
pub fn normalize_stremio_addon_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MediaIntelError::InvalidInput(
            "Stremio addon URL must not be empty".to_string(),
        ));
    }
    let http_url = if let Some(rest) = trimmed
        .strip_prefix("stremio://")
        .or_else(|| trimmed.strip_prefix("STREMIO://"))
    {
        format!("https://{rest}")
    } else if !trimmed.contains("://") {
        format!("https://{trimmed}")
    } else {
        trimmed.to_string()
    };

    let mut parsed = url::Url::parse(&http_url)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(MediaIntelError::InvalidInput(
            "Stremio addon URL must use http://, https://, or stremio://".to_string(),
        ));
    }
    let path = parsed.path().trim_end_matches('/');
    if !path.ends_with("/manifest.json") && path != "/manifest.json" {
        let next_path = if path.is_empty() {
            "/manifest.json".to_string()
        } else {
            format!("{path}/manifest.json")
        };
        parsed.set_path(&next_path);
    }
    Ok(parsed.to_string())
}

fn sibling_temp_path_for(target: &Path, parent: &Path) -> PathBuf {
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let base_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(STORE_FILE_NAME);
    parent.join(format!("{base_name}.tmp.{}.{seq}", std::process::id()))
}

/// Atomically writes `payload` to `path` synchronously using a sibling temp file, `sync_all`, and `rename`.
fn write_bytes_atomic_sync(path: &Path, payload: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() {
        std::fs::create_dir_all(parent)?;
    }

    let tmp_path = sibling_temp_path_for(path, parent);
    let write_result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(payload)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(MediaIntelError::Io(err));
    }
    Ok(())
}

/// Atomically writes pre-serialized snapshot bytes to `path` using a sibling temp file,
/// `sync_all`, and atomic rename so callers can perform disk I/O without holding locks.
pub async fn write_snapshot_bytes_async(path: PathBuf, bytes: Vec<u8>) -> Result<()> {
    use tokio::io::AsyncWriteExt;

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let tmp_path = sibling_temp_path_for(&path, parent);

    let write_result = async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .await?;
        file.write_all(&bytes).await?;
        file.sync_all().await?;
        drop(file);
        tokio::fs::rename(&tmp_path, &path).await?;
        Ok::<(), std::io::Error>(())
    }
    .await;

    if let Err(err) = write_result {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(MediaIntelError::Io(err));
    }

    Ok(())
}

/// Returns `true` when `url` is a transient local chunked-proxy, `blob:` URL, or
/// expiring CDN video stream (e.g. `*.googlevideo.com`) that must never be persisted
/// as a reopenable origin URL or emitted to external RPC clients.
pub fn is_ephemeral_stream_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("blob:") {
        return true;
    }
    if let Ok(parsed) = url::Url::parse(trimmed) {
        if parsed.scheme().eq_ignore_ascii_case("blob") {
            return true;
        }
        if let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) {
            if (host == "127.0.0.1" || host == "localhost")
                && parsed
                    .path()
                    .to_ascii_lowercase()
                    .contains("/v1/proxy/stream/")
            {
                return true;
            }
            if host == "googlevideo.com" || host.ends_with(".googlevideo.com") {
                return true;
            }
        }
    }
    let is_local_proxy = (lower.starts_with("http://127.0.0.1:")
        || lower.starts_with("http://localhost:"))
        && lower.contains("/v1/proxy/stream/");
    is_local_proxy || lower.contains(".googlevideo.com/")
}

/// Normalizes a profile key for lookup (`domain` strips `www.` and lowercases; `imdb` lowercases).
pub fn normalize_profile_key(key_type: ContextProfileKeyType, key: &str) -> String {
    let trimmed = key.trim().to_ascii_lowercase();
    match key_type {
        ContextProfileKeyType::Domain => {
            if let Ok(parsed) = url::Url::parse(&trimmed) {
                if let Some(host) = parsed.host_str() {
                    return host.strip_prefix("www.").unwrap_or(host).to_string();
                }
            }
            trimmed.strip_prefix("www.").unwrap_or(&trimmed).to_string()
        }
        ContextProfileKeyType::Imdb | ContextProfileKeyType::Preset => trimmed,
    }
}

fn compute_play_next_insert_index(queue: &[QueueItem], after_id: Option<&str>) -> usize {
    if let Some(id) = after_id {
        if let Some(idx) = queue.iter().position(|q| q.id == id) {
            return idx + 1;
        }
    }
    queue.iter().position(|q| !q.played).unwrap_or(queue.len())
}

fn compare_timestamp_asc(a: &str, b: &str) -> std::cmp::Ordering {
    let ta = chrono::DateTime::parse_from_rfc3339(a).ok();
    let tb = chrono::DateTime::parse_from_rfc3339(b).ok();
    match (ta, tb) {
        (Some(ta_dt), Some(tb_dt)) => ta_dt.cmp(&tb_dt),
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (None, None) => a.cmp(b),
    }
}

fn find_queue_eviction_index(
    queue: &[QueueItem],
    target_id: Option<&str>,
    after_id: Option<&str>,
) -> Option<usize> {
    let is_protected =
        |q: &QueueItem| target_id == Some(q.id.as_str()) || after_id == Some(q.id.as_str());
    let oldest_played = queue
        .iter()
        .enumerate()
        .filter(|(_, q)| q.played && !is_protected(q))
        .min_by(|(idx_a, a), (idx_b, b)| {
            let ts_a = a
                .last_played_at
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(a.added_at.as_str());
            let ts_b = b
                .last_played_at
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(b.added_at.as_str());
            compare_timestamp_asc(ts_a, ts_b).then_with(|| idx_a.cmp(idx_b))
        })
        .map(|(idx, _)| idx);

    oldest_played.or_else(|| {
        queue
            .iter()
            .enumerate()
            .filter(|(_, q)| !is_protected(q))
            .min_by(|(idx_a, a), (idx_b, b)| {
                compare_timestamp_asc(&a.added_at, &b.added_at).then_with(|| idx_a.cmp(idx_b))
            })
            .map(|(idx, _)| idx)
    })
}

fn compare_resume_updated_desc(a: &str, b: &str) -> std::cmp::Ordering {
    let ta = chrono::DateTime::parse_from_rfc3339(a).ok();
    let tb = chrono::DateTime::parse_from_rfc3339(b).ok();
    match (tb, ta) {
        (Some(tb_dt), Some(ta_dt)) => tb_dt.cmp(&ta_dt),
        _ => b.cmp(a),
    }
}

fn is_valid_youtube_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_youtube_host(host: &str) -> bool {
    matches!(
        host,
        "youtube.com"
            | "www.youtube.com"
            | "m.youtube.com"
            | "music.youtube.com"
            | "youtu.be"
            | "youtube-nocookie.com"
            | "www.youtube-nocookie.com"
    )
}

/// Extracts an 11-character YouTube video ID from standard watch, `youtu.be`, Shorts,
/// embed, or live URLs.
pub fn extract_youtube_video_id(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !is_youtube_host(&host) {
        return None;
    }

    if host == "youtu.be" {
        let seg = parsed.path_segments()?.find(|s| !s.is_empty())?;
        return is_valid_youtube_video_id(seg).then(|| seg.to_string());
    }

    if let Some((_, v)) = parsed
        .query_pairs()
        .find(|(k, v)| k == "v" && is_valid_youtube_video_id(v))
    {
        return Some(v.into_owned());
    }

    let mut segments = parsed.path_segments()?.filter(|s| !s.is_empty());
    let first = segments.next()?;
    if matches!(first, "shorts" | "embed" | "live" | "v") {
        if let Some(id) = segments.next() {
            if is_valid_youtube_video_id(id) {
                return Some(id.to_string());
            }
        }
    }
    None
}

/// Canonicalizes YouTube URLs (`https://www.youtube.com/watch?v=<id>` or `/shorts/<id>`,
/// stripping transient `t`/`start`/`feature`/`si`/`pp` params) and removes URL `#fragment`s.
pub fn canonicalize_resume_url(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if let Some(yt_id) = extract_youtube_video_id(trimmed) {
        let is_shorts = url::Url::parse(trimmed)
            .ok()
            .and_then(|u| {
                u.path_segments()
                    .and_then(|mut s| s.next().map(|p| p == "shorts"))
            })
            .unwrap_or(false);
        return if is_shorts {
            format!("https://www.youtube.com/shorts/{yt_id}")
        } else {
            format!("https://www.youtube.com/watch?v={yt_id}")
        };
    }

    if let Ok(mut parsed) = url::Url::parse(trimmed) {
        parsed.set_fragment(None);
        return parsed.to_string();
    }

    trimmed.to_string()
}

/// Extracts normalized hostname (without leading `www.`) from a stream or page URL.
pub fn extract_domain_from_url(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    Some(host.strip_prefix("www.").unwrap_or(&host).to_string())
}

/// Computes a stable `mediaKey` for bookmarks and local watch resume entries.
pub fn compute_media_key(
    imdb_id: Option<&str>,
    season: Option<u32>,
    episode: Option<u32>,
    url: &str,
) -> String {
    if let Some(imdb) = imdb_id.map(str::trim).filter(|s| !s.is_empty()) {
        let norm_imdb = imdb.to_ascii_lowercase();
        return match (season, episode) {
            (Some(s), Some(e)) => format!("imdb:{norm_imdb}:s{s:02}e{e:02}"),
            _ => format!("imdb:{norm_imdb}"),
        };
    }

    if let Some(yt_id) = extract_youtube_video_id(url) {
        return format!("youtube:{yt_id}");
    }

    if let Ok(mut parsed) = url::Url::parse(url.trim()) {
        parsed.set_fragment(None);
        return format!("url:{parsed}");
    }

    format!("raw:{}", url.trim())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use mpv_bridge::{
        CropSetting, PartialAudioSettings, PitchCorrectionMode, ShaderPreset, SilenceSkipConfig,
    };

    use super::*;

    static TEST_DIR_SEQ: AtomicUsize = AtomicUsize::new(1);

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(name: &str) -> Self {
            let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "floatplay_profile_test_{}_{}_{}",
                std::process::id(),
                seq,
                name
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn atomic_store_persists_profiles_bookmarks_queue_and_resumes() {
        let temp = TempDirGuard::new("sync");
        let store_path = store_path_in_app_data(&temp.path);
        assert_eq!(store_path.file_name().unwrap(), "floatplay_store.json");

        let mut store = ProfileStore::load_or_init(&store_path).unwrap();
        assert!(store.list_profiles().is_empty());

        // 1. Smart Context Profiles (domain, imdb, preset) with precedence resolution.
        store.upsert_profile(ContextProfile {
            id: "p_domain".to_string(),
            key_type: ContextProfileKeyType::Domain,
            key: "www.YouTube.com".to_string(),
            name: "YouTube Speedup".to_string(),
            modifiers: PartialVideoModifiers {
                speed: Some(1.5),
                ..Default::default()
            },
            auto_skip_categories: Some(vec![SkipSegmentCategory::Sponsor]),
            preferred_audio_lang: None,
            preferred_sub_lang: None,
            updated_at: "2026-11-30T10:00:00Z".to_string(),
        });
        store.upsert_profile(ContextProfile {
            id: "p_imdb".to_string(),
            key_type: ContextProfileKeyType::Imdb,
            key: "TT0903747".to_string(),
            name: "Breaking Bad Anime4K".to_string(),
            modifiers: PartialVideoModifiers {
                shader_preset: Some(ShaderPreset::Anime4kFast),
                audio: Some(PartialAudioSettings {
                    night_mode: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            },
            auto_skip_categories: Some(vec![SkipSegmentCategory::Intro]),
            preferred_audio_lang: Some("en".to_string()),
            preferred_sub_lang: Some("en".to_string()),
            updated_at: "2026-11-30T11:00:00Z".to_string(),
        });
        store.upsert_profile(ContextProfile {
            id: "p_preset".to_string(),
            key_type: ContextProfileKeyType::Preset,
            key: "late-night".to_string(),
            name: "Late Night".to_string(),
            modifiers: PartialVideoModifiers::default(),
            auto_skip_categories: None,
            preferred_audio_lang: None,
            preferred_sub_lang: None,
            updated_at: "2026-11-30T09:00:00Z".to_string(),
        });

        let media_key = compute_media_key(
            Some("tt0903747"),
            Some(1),
            Some(2),
            "https://www.youtube.com/watch?v=abc",
        );
        assert_eq!(media_key, "imdb:tt0903747:s01e02");

        // 2. Bookmarks
        store.add_bookmark(Bookmark {
            id: "bm2".to_string(),
            media_key: media_key.clone(),
            time_sec: 450.0,
            label: "Second Act".to_string(),
            note: None,
            created_at: "2026-11-30T12:00:00Z".to_string(),
        });
        store.add_bookmark(Bookmark {
            id: "bm1".to_string(),
            media_key: media_key.clone(),
            time_sec: 120.0,
            label: "Opening Hook".to_string(),
            note: Some("Great shot".to_string()),
            created_at: "2026-11-30T11:59:00Z".to_string(),
        });

        // 3. Queue
        store.enqueue(QueueItem {
            id: "q1".to_string(),
            payload: OpenMediaPayload {
                url: "https://example.com/ep1.mkv".to_string(),
                title: Some("Episode 1".to_string()),
                ..Default::default()
            },
            added_at: "2026-11-30T10:00:00Z".to_string(),
            played: false,
            last_played_at: None,
            resolve_with_ytdlp: false,
            duration_sec: None,
            thumbnail_url: None,
        });

        // 4. Resume entry
        store.upsert_resume(ResumeEntry {
            media_key: media_key.clone(),
            url: "http://127.0.0.1:11470/hash/1".to_string(),
            title: Some("Breaking Bad S01E02".to_string()),
            imdb_id: Some("tt0903747".to_string()),
            season: Some(1),
            episode: Some(2),
            time_pos_sec: 785.5,
            duration_sec: 2880.0,
            updated_at: "2026-11-30T12:30:00Z".to_string(),
            playback_backend: None,
            source_origin: None,
            resolve_with_ytdlp: false,
            completed: false,
        });

        store.save().unwrap();
        assert!(store_path.exists());

        // Reload from disk and verify everything round-tripped cleanly.
        let mut reloaded = ProfileStore::load_or_init(&store_path).unwrap();
        let resolved = reloaded
            .resolve_profile_for_media(
                extract_domain_from_url("https://www.youtube.com/watch?v=1").as_deref(),
                Some("tt0903747"),
                Some("late-night"),
            )
            .unwrap();
        assert_eq!(resolved.id, "p_imdb");

        let domain_only = reloaded
            .resolve_profile_for_media(Some("youtube.com"), None, Some("late-night"))
            .unwrap();
        assert_eq!(domain_only.id, "p_domain");

        let bms = reloaded.bookmarks_for_media(&media_key);
        assert_eq!(bms.len(), 2);
        assert_eq!(bms[0].id, "bm1");
        assert_eq!(bms[1].id, "bm2");

        let resume = reloaded.get_resume(&media_key).unwrap();
        assert!((resume.time_pos_sec - 785.5).abs() < 1e-6);

        assert_eq!(reloaded.next_unplayed().unwrap().id, "q1");
        assert!(reloaded.mark_played("q1"));
        assert!(reloaded.next_unplayed().is_none());

        // Check no stray temp files remain in directory.
        let entries: Vec<_> = std::fs::read_dir(&temp.path)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(entries.len(), 1);
    }

    #[tokio::test]
    async fn async_save_and_load_round_trip() {
        let temp = TempDirGuard::new("async");
        let store_path = store_path_in_app_data(&temp.path);

        let mut store = ProfileStore::load_or_init_async(&store_path).await.unwrap();
        store.upsert_resume(ResumeEntry {
            media_key: "url:https://cdn.example.com/movie.mkv".to_string(),
            url: "https://cdn.example.com/movie.mkv".to_string(),
            title: Some("Movie".to_string()),
            imdb_id: None,
            season: None,
            episode: None,
            time_pos_sec: 42.0,
            duration_sec: 1200.0,
            updated_at: "2026-11-30T15:00:00Z".to_string(),
            playback_backend: None,
            source_origin: None,
            resolve_with_ytdlp: false,
            completed: false,
        });
        store.save_async().await.unwrap();

        let loaded = ProfileStore::load_or_init_async(&store_path).await.unwrap();
        assert_eq!(loaded.recent_resumes(5).len(), 1);
        assert_eq!(loaded.recent_resumes(5)[0].time_pos_sec, 42.0);
    }

    #[tokio::test]
    async fn lock_free_prepare_save_bytes_and_write_snapshot_bytes_async_round_trip() {
        let temp = TempDirGuard::new("lockfree");
        let store_path = store_path_in_app_data(&temp.path);

        let mut store = ProfileStore::load_or_init_async(&store_path).await.unwrap();
        store.upsert_resume(ResumeEntry {
            media_key: "imdb:tt15239678".to_string(),
            url: "https://cdn.example.com/dune2.mkv".to_string(),
            title: Some("Dune: Part Two".to_string()),
            imdb_id: Some("tt15239678".to_string()),
            season: None,
            episode: None,
            time_pos_sec: 1234.5,
            duration_sec: 9900.0,
            updated_at: "2026-12-01T08:00:00Z".to_string(),
            playback_backend: None,
            source_origin: None,
            resolve_with_ytdlp: false,
            completed: false,
        });

        let (prepared_path, bytes) = store.prepare_save_bytes().unwrap();
        drop(store);

        write_snapshot_bytes_async(prepared_path.clone(), bytes)
            .await
            .unwrap();

        let reloaded = ProfileStore::load_or_init_async(&prepared_path)
            .await
            .unwrap();
        let entry = reloaded.get_resume("imdb:tt15239678").unwrap();
        assert!((entry.time_pos_sec - 1234.5).abs() < 1e-6);

        let entries: Vec<_> = std::fs::read_dir(&temp.path)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn exclude_from_capture_persists_across_round_trip() {
        let temp = TempDirGuard::new("exclude_capture");
        let store_path = store_path_in_app_data(&temp.path);

        // Legacy JSON missing `excludeFromCapture` must default to false.
        std::fs::write(&store_path, r#"{"version":1,"profiles":[]}"#).unwrap();
        let mut store = ProfileStore::load_or_init(&store_path).unwrap();
        assert!(!store.exclude_from_capture());

        store.set_exclude_from_capture(true);
        assert!(store.exclude_from_capture());
        store.save().unwrap();

        let mut reloaded = ProfileStore::load_or_init(&store_path).unwrap();
        assert!(reloaded.exclude_from_capture());

        reloaded.set_exclude_from_capture(false);
        reloaded.save().unwrap();
        let reloaded_off = ProfileStore::load_or_init(&store_path).unwrap();
        assert!(!reloaded_off.exclude_from_capture());
    }

    #[test]
    fn stremio_session_persists_and_clears_across_round_trip() {
        let temp = TempDirGuard::new("stremio_session");
        let store_path = store_path_in_app_data(&temp.path);

        let mut store = ProfileStore::load_or_init(&store_path).unwrap();
        assert!(store.stremio_session().is_none());

        store.set_stremio_session(StremioSession {
            auth_key: "auth-xyz".to_string(),
            email: "user@stremio.example".to_string(),
            user_id: Some("u-42".to_string()),
            sync_progress_enabled: true,
        });
        store.save().unwrap();

        let mut reloaded = ProfileStore::load_or_init(&store_path).unwrap();
        let session = reloaded.stremio_session().unwrap();
        assert_eq!(session.auth_key, "auth-xyz");
        assert_eq!(session.email, "user@stremio.example");
        assert_eq!(session.user_id.as_deref(), Some("u-42"));
        assert!(session.sync_progress_enabled);

        reloaded.clear_stremio_session();
        reloaded.save().unwrap();
        let reloaded_cleared = ProfileStore::load_or_init(&store_path).unwrap();
        assert!(reloaded_cleared.stremio_session().is_none());
    }

    #[test]
    fn custom_stremio_addons_normalize_dedup_persist_and_remove() {
        let temp = TempDirGuard::new("custom_stremio_addons");
        let store_path = store_path_in_app_data(&temp.path);

        let mut store = ProfileStore::load_or_init(&store_path).unwrap();
        let added = store
            .add_custom_stremio_addon("stremio://torrentio.strem.fun")
            .unwrap();
        assert_eq!(added, "https://torrentio.strem.fun/manifest.json");
        store
            .add_custom_stremio_addon("https://torrentio.strem.fun/manifest.json")
            .unwrap();
        assert_eq!(store.custom_stremio_addons().len(), 1);

        store.save().unwrap();
        let mut reloaded = ProfileStore::load_or_init(&store_path).unwrap();
        assert_eq!(
            reloaded.custom_stremio_addons(),
            &["https://torrentio.strem.fun/manifest.json"]
        );

        assert!(reloaded.remove_custom_stremio_addon("https://torrentio.strem.fun/manifest.json"));
        assert!(reloaded.custom_stremio_addons().is_empty());
    }

    #[test]
    fn user_preferences_backward_compatible_json_and_partial_fields() {
        let temp = TempDirGuard::new("prefs_compat");
        let store_path = store_path_in_app_data(&temp.path);

        // Old store JSON without `preferences` key must deserialize with defaults.
        std::fs::write(
            &store_path,
            r#"{"version":1,"profiles":[],"bookmarks":[],"queue":[],"resumes":[]}"#,
        )
        .unwrap();
        let store = ProfileStore::load_or_init(&store_path).unwrap();
        let prefs = store.preferences();
        assert!(prefs.window_bounds.is_none());
        assert_eq!(prefs.window_mode, WindowMode::Overlay);
        assert!(prefs.always_on_top);
        assert!((prefs.opacity - 1.0).abs() < f64::EPSILON);
        assert_eq!(prefs.modifiers, VideoModifiers::default());
        assert!((prefs.hold_boost_multiplier - 2.5).abs() < f64::EPSILON);
        assert!(prefs.skip_prefs.sponsor_block_enabled);
        assert!(prefs.skip_prefs.ani_skip_enabled);
        assert!(!prefs.skip_prefs.chapter_auto_skip_enabled);
        assert!(!prefs.skip_prefs.auto_skip_enabled);
        assert_eq!(
            prefs.skip_prefs.auto_skip_categories,
            vec![
                SkipSegmentCategory::Sponsor,
                SkipSegmentCategory::Op,
                SkipSegmentCategory::Intro,
                SkipSegmentCategory::Recap,
                SkipSegmentCategory::Outro,
                SkipSegmentCategory::Ed,
                SkipSegmentCategory::Credits,
            ]
        );
        assert_eq!(prefs.buffer_preset, BufferPreset::Balanced);

        // Partial `preferences` and partial `skipPrefs` JSON also fill missing defaults.
        std::fs::write(
            &store_path,
            r#"{"version":1,"preferences":{"opacity":0.8,"skipPrefs":{"autoSkipEnabled":true}}}"#,
        )
        .unwrap();
        let partial_store = ProfileStore::load_or_init(&store_path).unwrap();
        let partial = partial_store.preferences();
        assert!((partial.opacity - 0.8).abs() < f64::EPSILON);
        assert!(partial.always_on_top);
        assert!((partial.hold_boost_multiplier - 2.5).abs() < f64::EPSILON);
        assert!(partial.skip_prefs.sponsor_block_enabled);
        assert!(partial.skip_prefs.ani_skip_enabled);
        assert!(partial.skip_prefs.intro_db_enabled);
        assert!(partial.skip_prefs.auto_skip_enabled);
        assert!(partial.skip_prefs.next_episode_prompt_enabled);
        assert!(partial.skip_prefs.auto_play_next_episode);
        assert_eq!(partial.buffer_preset, BufferPreset::Balanced);
    }

    #[test]
    fn user_preferences_round_trip_persistence_via_profile_store() {
        let temp = TempDirGuard::new("prefs_roundtrip");
        let store_path = store_path_in_app_data(&temp.path);

        let mut store = ProfileStore::load_or_init(&store_path).unwrap();
        let mut custom = UserPreferences {
            window_bounds: Some(WindowBounds {
                x: 120,
                y: 80,
                width: 854,
                height: 480,
            }),
            window_mode: WindowMode::Standard,
            always_on_top: false,
            opacity: 0.85,
            modifiers: VideoModifiers {
                speed: 1.25,
                pitch_correction: PitchCorrectionMode::Rubberband,
                silence_skip: SilenceSkipConfig {
                    enabled: true,
                    threshold_db: -32.0,
                    min_silence_sec: 0.4,
                    skip_speed: 3.5,
                },
                aspect_override: Some("16:9".to_string()),
                sharpen: 1.2,
                deband: true,
                shader_preset: ShaderPreset::Anime4kFast,
                sub_delay_ms: -250.0,
                ..Default::default()
            },
            hold_boost_multiplier: 3.25,
            skip_prefs: PersistedSkipPreferences {
                sponsor_block_enabled: true,
                ani_skip_enabled: false,
                intro_db_enabled: false,
                chapter_auto_skip_enabled: true,
                auto_skip_enabled: true,
                next_episode_prompt_enabled: false,
                auto_play_next_episode: false,
                auto_skip_categories: vec![
                    SkipSegmentCategory::Sponsor,
                    SkipSegmentCategory::Outro,
                ],
            },
            buffer_preset: BufferPreset::LowInternet,
            preferred_sub_lang: Some("pt-br".to_string()),
            auto_restore_last_media: true,
            queue_auto_advance: false,
            watch_together_display_name: Some("Alex".to_string()),
            watch_together_relay_url: Some("wss://relay.example.com/wt/ws".to_string()),
        };
        custom.modifiers.color.brightness = 8.0;
        custom.modifiers.audio.volume = 65.0;
        custom.modifiers.audio.night_mode = true;

        store.set_preferences(custom.clone());
        store.preferences_mut().opacity = 0.75;
        store.save().unwrap();

        let reloaded = ProfileStore::load_or_init(&store_path).unwrap();
        let expected = UserPreferences {
            opacity: 0.75,
            ..custom
        };
        assert_eq!(reloaded.preferences(), &expected);
    }

    #[test]
    fn user_preferences_sanitized_for_restore_resets_transient_and_clamps_bounds() {
        let mut dirty = UserPreferences {
            window_bounds: Some(WindowBounds {
                x: 50,
                y: 50,
                width: 199,
                height: 400,
            }),
            window_mode: WindowMode::Fullscreen,
            always_on_top: false,
            opacity: 0.05,
            modifiers: VideoModifiers {
                speed: 12.0,
                pitch_correction: PitchCorrectionMode::Rubberband,
                silence_skip: SilenceSkipConfig {
                    enabled: true,
                    threshold_db: -40.0,
                    min_silence_sec: 0.5,
                    skip_speed: 4.0,
                },
                zoom: 2.2,
                pan_x: 0.35,
                pan_y: -0.2,
                crop: Some(CropSetting::Auto),
                aspect_override: Some("21:9".to_string()),
                rotate_deg: 90.0,
                flip_h: true,
                flip_v: true,
                sharpen: 1.5,
                deband: true,
                shader_preset: ShaderPreset::Fsr,
                sub_delay_ms: 150.0,
                ..Default::default()
            },
            hold_boost_multiplier: 12.0,
            skip_prefs: PersistedSkipPreferences {
                sponsor_block_enabled: true,
                ani_skip_enabled: true,
                intro_db_enabled: true,
                chapter_auto_skip_enabled: false,
                auto_skip_enabled: true,
                auto_skip_categories: vec![SkipSegmentCategory::Op],
                next_episode_prompt_enabled: true,
                auto_play_next_episode: true,
            },
            buffer_preset: BufferPreset::LowInternet,
            preferred_sub_lang: Some("pt-BR".to_string()),
            auto_restore_last_media: true,
            queue_auto_advance: false,
            watch_together_display_name: Some("  Alex\nViewer  ".to_string()),
            watch_together_relay_url: Some("http://not-websocket.example/wt".to_string()),
        };
        dirty.modifiers.color.contrast = 20.0;
        dirty.modifiers.audio.volume = 65.0;
        dirty.modifiers.audio.night_mode = true;

        let clean = dirty.sanitized_for_restore();
        assert!(clean.window_bounds.is_none());
        assert_eq!(clean.window_mode, WindowMode::Overlay);
        assert!(!clean.always_on_top);
        assert!((clean.opacity - OPACITY_MIN).abs() < f64::EPSILON);
        assert!((clean.hold_boost_multiplier - HOLD_BOOST_MAX).abs() < f64::EPSILON);
        assert_eq!(clean.buffer_preset, BufferPreset::LowInternet);
        assert_eq!(clean.skip_prefs, dirty.skip_prefs);
        assert_eq!(clean.preferred_sub_lang.as_deref(), Some("pt-br"));

        // Transient per-video framing fields reset to neutral.
        assert!((clean.modifiers.zoom - 0.0).abs() < f64::EPSILON);
        assert!((clean.modifiers.pan_x - 0.0).abs() < f64::EPSILON);
        assert!((clean.modifiers.pan_y - 0.0).abs() < f64::EPSILON);
        assert!(clean.modifiers.crop.is_none());
        assert!((clean.modifiers.rotate_deg - 0.0).abs() < f64::EPSILON);
        assert!(!clean.modifiers.flip_h);
        assert!(!clean.modifiers.flip_v);

        // Persistent modifier preferences preserved & clamped.
        assert!((clean.modifiers.speed - 8.0).abs() < f64::EPSILON);
        assert_eq!(
            clean.modifiers.pitch_correction,
            PitchCorrectionMode::Rubberband
        );
        assert!(clean.modifiers.silence_skip.enabled);
        assert_eq!(clean.modifiers.aspect_override.as_deref(), Some("21:9"));
        assert!((clean.modifiers.color.contrast - 20.0).abs() < f64::EPSILON);
        assert!((clean.modifiers.sharpen - 1.5).abs() < f64::EPSILON);
        assert!(clean.modifiers.deband);
        assert_eq!(clean.modifiers.shader_preset, ShaderPreset::Fsr);
        assert!((clean.modifiers.audio.volume - 65.0).abs() < f64::EPSILON);
        assert!(clean.modifiers.audio.night_mode);
        assert!((clean.modifiers.sub_delay_ms - 150.0).abs() < f64::EPSILON);

        // Check non-finite fallbacks, GameHook -> Overlay, Standard preserved, valid bounds preserved, and height < 120 dropped.
        let non_finite = UserPreferences {
            window_bounds: Some(WindowBounds {
                x: -10,
                y: 20,
                width: 400,
                height: 119,
            }),
            window_mode: WindowMode::GameHook,
            opacity: f64::NAN,
            hold_boost_multiplier: f64::INFINITY,
            ..Default::default()
        }
        .sanitized_for_restore();
        assert!(non_finite.window_bounds.is_none());
        assert_eq!(non_finite.window_mode, WindowMode::Overlay);
        assert!((non_finite.opacity - 1.0).abs() < f64::EPSILON);
        assert!((non_finite.hold_boost_multiplier - 2.5).abs() < f64::EPSILON);

        let standard_valid = UserPreferences {
            window_bounds: Some(WindowBounds {
                x: -10,
                y: 20,
                width: 200,
                height: 120,
            }),
            window_mode: WindowMode::Standard,
            opacity: 2.0,
            hold_boost_multiplier: 0.5,
            ..Default::default()
        }
        .sanitized_for_restore();
        assert_eq!(
            standard_valid.window_bounds,
            Some(WindowBounds {
                x: -10,
                y: 20,
                width: 200,
                height: 120,
            })
        );
        assert_eq!(standard_valid.window_mode, WindowMode::Standard);
        assert!((standard_valid.opacity - OPACITY_MAX).abs() < f64::EPSILON);
        assert!((standard_valid.hold_boost_multiplier - HOLD_BOOST_MIN).abs() < f64::EPSILON);
    }

    #[test]
    fn disabled_stremio_addons_normalize_persist_and_load_legacy_snapshots() {
        let temp = TempDirGuard::new("disabled_stremio_addons");
        let store_path = store_path_in_app_data(&temp.path);

        // Legacy JSON missing `disabledStremioAddons` defaults cleanly to empty (all enabled).
        std::fs::write(&store_path, r#"{"version":1,"profiles":[]}"#).unwrap();
        let mut store = ProfileStore::load_or_init(&store_path).unwrap();
        assert!(store.disabled_stremio_addons().is_empty());
        assert!(store.is_stremio_addon_enabled("https://torrentio.strem.fun"));

        // Disabling normalizes case, scheme, trailing slash, and `/manifest.json`, and deduplicates.
        store.set_stremio_addon_enabled("HTTPS://Torrentio.Strem.Fun/manifest.json/", false);
        store.set_stremio_addon_enabled("stremio://torrentio.strem.fun/manifest.json", false);
        store.set_stremio_addon_enabled("https://comet.elfhosted.com", false);
        assert_eq!(
            store.disabled_stremio_addons(),
            &[
                "https://torrentio.strem.fun".to_string(),
                "https://comet.elfhosted.com".to_string(),
            ]
        );
        assert!(!store.is_stremio_addon_enabled("https://torrentio.strem.fun"));
        assert!(!store.is_stremio_addon_enabled("STREMIO://TORRENTIO.STREM.FUN/manifest.json"));
        assert!(!store.is_stremio_addon_enabled("https://comet.elfhosted.com/"));
        assert!(store.is_stremio_addon_enabled("https://mediafusion.elfhosted.com"));

        store.save().unwrap();
        let mut reloaded = ProfileStore::load_or_init(&store_path).unwrap();
        assert!(!reloaded.is_stremio_addon_enabled("https://torrentio.strem.fun"));
        assert!(!reloaded.is_stremio_addon_enabled("https://comet.elfhosted.com"));

        // Re-enabling removes the canonical entry.
        reloaded.set_stremio_addon_enabled("https://TORRENTIO.STREM.FUN/manifest.json", true);
        assert!(reloaded.is_stremio_addon_enabled("https://torrentio.strem.fun"));
        assert_eq!(
            reloaded.disabled_stremio_addons(),
            &["https://comet.elfhosted.com".to_string()]
        );

        // Clearing removes all remaining disabled entries.
        reloaded.clear_disabled_stremio_addons();
        assert!(reloaded.disabled_stremio_addons().is_empty());
        assert!(reloaded.is_stremio_addon_enabled("https://comet.elfhosted.com"));
    }

    #[test]
    fn preferred_sub_lang_getter_setter_normalizes_and_persists() {
        let temp = TempDirGuard::new("preferred_sub_lang");
        let store_path = store_path_in_app_data(&temp.path);

        let mut store = ProfileStore::load_or_init(&store_path).unwrap();
        assert_eq!(store.preferred_sub_lang(), None);

        store.set_preferred_sub_lang(Some("pt_BR.UTF-8"));
        assert_eq!(store.preferred_sub_lang(), Some("pt-br"));
        store.save().unwrap();

        let mut reloaded = ProfileStore::load_or_init(&store_path).unwrap();
        assert_eq!(reloaded.preferred_sub_lang(), Some("pt-br"));

        reloaded.set_preferred_sub_lang(Some("OFF"));
        assert_eq!(reloaded.preferred_sub_lang(), Some("off"));
        reloaded.set_preferred_sub_lang(Some("system"));
        assert_eq!(reloaded.preferred_sub_lang(), None);
    }

    #[tokio::test]
    async fn stremio_addons_disk_cache_roundtrip_atomic_and_staleness() {
        use crate::stremio_api::{StremioAddonManifest, StremioAddonResource};

        let temp = TempDirGuard::new("stremio_addons_cache");
        assert!(load_stremio_addons_cache(&temp.path).unwrap().is_none());
        assert!(load_stremio_addons_cache_async(&temp.path)
            .await
            .unwrap()
            .is_none());

        let desc = StremioAddonDescriptor {
            transport_url: "https://torrentio.example/manifest.json".to_string(),
            transport_name: Some("Torrentio".to_string()),
            manifest: StremioAddonManifest {
                id: "com.stremio.torrentio".to_string(),
                name: "Torrentio".to_string(),
                resources: vec![StremioAddonResource::Name("stream".to_string())],
                types: vec!["series".to_string()],
                ..Default::default()
            },
        };
        let mut custom = HashMap::new();
        custom.insert("https://custom.example".to_string(), desc.clone());

        let now_sec = Utc::now().timestamp().max(0) as u64;
        let cache = StremioAddonsDiskCache {
            account_addons: vec![desc],
            custom_addons: custom,
            fetched_at_unix_sec: now_sec,
            account_key: Some("user-1".to_string()),
        };

        assert!(!cache.is_stale(std::time::Duration::from_secs(900)));
        let old_cache = StremioAddonsDiskCache {
            fetched_at_unix_sec: now_sec.saturating_sub(1000),
            ..cache.clone()
        };
        assert!(old_cache.is_stale(std::time::Duration::from_secs(900)));

        save_stremio_addons_cache(&temp.path, &cache).unwrap();
        let loaded_sync = load_stremio_addons_cache(&temp.path).unwrap().unwrap();
        assert_eq!(loaded_sync, cache);

        save_stremio_addons_cache_async(&temp.path, &old_cache)
            .await
            .unwrap();
        let loaded_async = load_stremio_addons_cache_async(&temp.path)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded_async, old_cache);

        let entries: Vec<_> = std::fs::read_dir(&temp.path)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].file_name(), STREMIO_ADDONS_CACHE_FILE_NAME);
    }

    #[test]
    fn resume_entry_backward_compat_cap_clear_and_youtube_canonicalization() {
        let temp = TempDirGuard::new("resume_lifecycle");
        let store_path = store_path_in_app_data(&temp.path);

        // Legacy ResumeEntry JSON without the 4 new fields must deserialize cleanly.
        std::fs::write(
            &store_path,
            r#"{
              "version": 1,
              "resumes": [{
                "mediaKey": "youtube:dQw4w9WgXcQ",
                "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "title": "Legacy Video",
                "timePosSec": 15.0,
                "durationSec": 212.0,
                "updatedAt": "2026-12-01T00:00:00Z"
              }]
            }"#,
        )
        .unwrap();
        let mut store = ProfileStore::load_or_init(&store_path).unwrap();
        assert!(!store.preferences().auto_restore_last_media);
        let legacy = store.get_resume("youtube:dQw4w9WgXcQ").unwrap();
        assert_eq!(legacy.playback_backend, None);
        assert_eq!(legacy.source_origin, None);
        assert!(!legacy.resolve_with_ytdlp);
        assert!(!legacy.completed);

        // Insert > MAX_RESUME_ENTRIES entries and verify newest-first cap.
        for idx in 0..55u32 {
            store.upsert_resume(ResumeEntry {
                media_key: format!("url:https://example.com/v/{idx}"),
                url: format!("https://example.com/v/{idx}"),
                title: Some(format!("Video {idx}")),
                imdb_id: None,
                season: None,
                episode: None,
                time_pos_sec: f64::from(idx),
                duration_sec: 100.0,
                updated_at: format!("2026-12-10T00:00:{idx:02}Z"),
                playback_backend: Some("mpv".to_string()),
                source_origin: Some("desktop-input".to_string()),
                resolve_with_ytdlp: false,
                completed: false,
            });
        }
        assert_eq!(store.snapshot().resumes.len(), MAX_RESUME_ENTRIES);
        assert_eq!(
            store.recent_resumes(1)[0].media_key,
            "url:https://example.com/v/54"
        );
        assert!(store.get_resume("youtube:dQw4w9WgXcQ").is_none());

        store.clear_resumes();
        assert!(store.snapshot().resumes.is_empty());

        // YouTube URL extraction, canonicalization, and media_key normalization.
        for yt_url in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=45s&feature=youtu.be",
            "https://m.youtube.com/watch?v=dQw4w9WgXcQ&si=abc&pp=xyz",
            "https://music.youtube.com/watch?v=dQw4w9WgXcQ&start=12",
            "https://youtu.be/dQw4w9WgXcQ?t=99",
            "https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ?start=10",
            "https://youtube.com/live/dQw4w9WgXcQ?si=123",
        ] {
            assert_eq!(
                extract_youtube_video_id(yt_url).as_deref(),
                Some("dQw4w9WgXcQ")
            );
            assert_eq!(
                canonicalize_resume_url(yt_url),
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
            );
            assert_eq!(
                compute_media_key(None, None, None, yt_url),
                "youtube:dQw4w9WgXcQ"
            );
        }

        let shorts = "https://www.youtube.com/shorts/abcdefghijk?si=123&t=5";
        assert_eq!(
            canonicalize_resume_url(shorts),
            "https://www.youtube.com/shorts/abcdefghijk"
        );
        assert_eq!(
            compute_media_key(None, None, None, shorts),
            "youtube:abcdefghijk"
        );
        assert_eq!(
            compute_media_key(
                Some("TT0903747"),
                Some(1),
                Some(2),
                "https://youtu.be/dQw4w9WgXcQ"
            ),
            "imdb:tt0903747:s01e02"
        );
    }

    #[tokio::test]
    async fn prunes_legacy_ephemeral_resume_urls_on_load_upsert_and_recent() {
        let temp = TempDirGuard::new("prune_ephemeral_resumes");
        let store_path = store_path_in_app_data(&temp.path);

        let payload = r#"{
          "version": 1,
          "resumes": [
            {
              "mediaKey": "url:https://rr3---sn-oxunxg8pjvn-cncs.googlevideo.com/videoplayback?itag=271",
              "url": "https://rr3---sn-oxunxg8pjvn-cncs.googlevideo.com/videoplayback?itag=271",
              "title": "Silent Video Only",
              "timePosSec": 120.0,
              "durationSec": 600.0,
              "updatedAt": "2026-12-17T12:00:00Z"
            },
            {
              "mediaKey": "url:https://manifest.googlevideo.com/api/manifest/hls_variant/index.m3u8",
              "url": "https://manifest.googlevideo.com/api/manifest/hls_variant/index.m3u8",
              "title": "Manifest HLS",
              "timePosSec": 30.0,
              "durationSec": 0.0,
              "updatedAt": "2026-12-17T11:00:00Z"
            },
            {
              "mediaKey": "url:http://127.0.0.1:21470/v1/proxy/stream/abc",
              "url": "http://127.0.0.1:21470/v1/proxy/stream/abc",
              "title": "Proxy Stream",
              "timePosSec": 15.0,
              "durationSec": 300.0,
              "updatedAt": "2026-12-17T10:00:00Z"
            },
            {
              "mediaKey": "url:blob:https://www.youtube.com/1234",
              "url": "blob:https://www.youtube.com/1234",
              "title": "Blob Stream",
              "timePosSec": 5.0,
              "durationSec": 100.0,
              "updatedAt": "2026-12-17T09:00:00Z"
            },
            {
              "mediaKey": "youtube:dQw4w9WgXcQ",
              "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
              "title": "Valid Canonical YouTube",
              "timePosSec": 45.0,
              "durationSec": 212.0,
              "updatedAt": "2026-12-17T08:00:00Z"
            }
          ]
        }"#;
        std::fs::write(&store_path, payload).unwrap();

        let sync_loaded = ProfileStore::load_or_init(&store_path).unwrap();
        assert_eq!(sync_loaded.snapshot().resumes.len(), 1);
        assert_eq!(
            sync_loaded.snapshot().resumes[0].media_key,
            "youtube:dQw4w9WgXcQ"
        );

        let mut async_loaded = ProfileStore::load_or_init_async(&store_path).await.unwrap();
        assert_eq!(async_loaded.snapshot().resumes.len(), 1);
        assert_eq!(
            async_loaded.recent_resumes(10)[0].url,
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );

        // Upserting ephemeral or empty URLs must be ignored without dropping the canonical entry.
        for bad_url in [
            "",
            "https://rr1---sn.googlevideo.com/videoplayback?itag=400",
            "https://manifest.googlevideo.com/api/manifest/live.m3u8",
            "http://localhost:21470/v1/proxy/stream/xyz",
            "blob:https://player.vimeo.com/abcd",
        ] {
            assert!(
                bad_url.is_empty() || is_ephemeral_stream_url(bad_url),
                "expected ephemeral classification for {bad_url}"
            );
            async_loaded.upsert_resume(ResumeEntry {
                media_key: format!("url:{bad_url}"),
                url: bad_url.to_string(),
                title: Some("Should Skip".to_string()),
                imdb_id: None,
                season: None,
                episode: None,
                time_pos_sec: 12.0,
                duration_sec: 60.0,
                updated_at: "2026-12-17T23:59:59Z".to_string(),
                playback_backend: None,
                source_origin: None,
                resolve_with_ytdlp: false,
                completed: false,
            });
        }
        assert_eq!(async_loaded.snapshot().resumes.len(), 1);
        assert_eq!(
            async_loaded.recent_resumes(5)[0].media_key,
            "youtube:dQw4w9WgXcQ"
        );
    }

    #[test]
    fn media_track_prefs_persist_backward_compat_clamp_and_lru_cap() {
        use crate::track_prefs::{
            AudioTrackPreference, ExternalSubtitleRef, SubtitlePreferenceMode,
            SubtitleTrackPreference, AUDIO_DELAY_MAX_MS, SUB_DELAY_MAX_MS,
        };
        use mpv_bridge::SubtitleSource;

        let temp = TempDirGuard::new("media_track_prefs");
        let store_path = store_path_in_app_data(&temp.path);

        // Legacy v1 JSON without `mediaTrackPrefs` must load cleanly with empty list.
        std::fs::write(
            &store_path,
            r#"{"version":1,"profiles":[],"bookmarks":[],"queue":[],"resumes":[]}"#,
        )
        .unwrap();
        let mut store = ProfileStore::load_or_init(&store_path).unwrap();
        assert!(store.media_track_prefs().is_empty());

        // Upsert series-level audio + subtitle and episode-level external sub + delays.
        assert!(store.update_media_track_pref("IMDB:TT0903747", |entry| {
            entry.audio = AudioTrackPreference::from_lang("jpn");
            entry.subtitle = Some(SubtitleTrackPreference::from_external_metadata(
                Some("pob"),
                Some("OpenSubtitles PT-BR"),
                SubtitleSource::Stremio,
                Some("OpenSubtitles v3"),
            ));
        }));
        assert!(
            store.update_media_track_pref("imdb:tt0903747:s01e01", |entry| {
                entry.external_sub = Some(ExternalSubtitleRef {
                    url: "https://subs.example/e01.srt".to_string(),
                    lang: Some("pt-br".to_string()),
                    label: Some("OpenSubtitles PT-BR".to_string()),
                    source: Some(SubtitleSource::Stremio),
                    addon_name: Some("OpenSubtitles v3".to_string()),
                });
                entry.sub_delay_ms = Some(999_999.0); // exceeds max -> clamped
                entry.audio_delay_ms = Some(50_000.0); // exceeds max -> clamped
            })
        );
        store.save().unwrap();

        let mut reloaded = ProfileStore::load_or_init(&store_path).unwrap();
        let eff_ep1 = reloaded.resolve_media_track_prefs(
            Some("imdb:tt0903747"),
            None,
            Some("imdb:tt0903747:s01e01"),
            None,
        );
        assert_eq!(eff_ep1.audio.as_ref().unwrap().lang.as_deref(), Some("ja"));
        assert_eq!(
            eff_ep1.subtitle.as_ref().unwrap().mode,
            SubtitlePreferenceMode::Track
        );
        assert_eq!(
            eff_ep1.subtitle.as_ref().unwrap().lang.as_deref(),
            Some("pt-br")
        );
        assert_eq!(
            eff_ep1.external_sub.as_ref().unwrap().url,
            "https://subs.example/e01.srt"
        );
        assert_eq!(eff_ep1.sub_delay_ms, Some(SUB_DELAY_MAX_MS));
        assert_eq!(eff_ep1.audio_delay_ms, Some(AUDIO_DELAY_MAX_MS));

        // Advancing to S01E02 inherits series audio/subtitle without E01's external_sub or delays.
        let eff_ep2 = reloaded.resolve_media_track_prefs(
            Some("imdb:tt0903747"),
            None,
            Some("imdb:tt0903747:s01e02"),
            None,
        );
        assert_eq!(eff_ep2.audio.as_ref().unwrap().lang.as_deref(), Some("ja"));
        assert_eq!(
            eff_ep2.subtitle.as_ref().unwrap().lang.as_deref(),
            Some("pt-br")
        );
        assert!(eff_ep2.external_sub.is_none());
        assert!(eff_ep2.sub_delay_ms.is_none());
        assert!(eff_ep2.audio_delay_ms.is_none());

        // Clearing all fields on an entry removes it automatically.
        assert!(
            reloaded.update_media_track_pref("imdb:tt0903747:s01e01", |entry| {
                entry.external_sub = None;
                entry.sub_delay_ms = Some(0.0);
                entry.audio_delay_ms = Some(f64::NAN);
            })
        );
        assert!(reloaded
            .get_media_track_pref("imdb:tt0903747:s01e01")
            .is_none());

        // Bounded LRU cap at MAX_MEDIA_TRACK_PREF_ENTRIES.
        for i in 0..(MAX_MEDIA_TRACK_PREF_ENTRIES + 25) {
            reloaded.upsert_media_track_pref(MediaTrackPreferenceEntry {
                scope_key: format!("imdb:tt{:07}", 1000000 + i),
                audio: AudioTrackPreference::from_lang("en"),
                updated_at: format!("2026-12-24T12:{:02}:{:02}Z", i / 60, i % 60),
                ..Default::default()
            });
        }
        assert_eq!(
            reloaded.media_track_prefs().len(),
            MAX_MEDIA_TRACK_PREF_ENTRIES
        );
    }

    #[test]
    fn queue_helpers_dedup_play_next_reorder_evict_and_prune_ephemeral() {
        let temp = TempDirGuard::new("queue_helpers");
        let store_path = store_path_in_app_data(&temp.path);

        // Legacy v1 queue JSON without new optional fields loads cleanly.
        std::fs::write(
            &store_path,
            r#"{
              "version": 1,
              "queue": [
                {
                  "id": "legacy_ok",
                  "payload": { "url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ", "title": "Legacy YT" },
                  "addedAt": "2026-12-01T00:00:00Z",
                  "played": false
                },
                {
                  "id": "legacy_ephemeral",
                  "payload": { "url": "https://rr1---sn.googlevideo.com/videoplayback?itag=22" },
                  "addedAt": "2026-12-01T00:01:00Z",
                  "played": false
                }
              ]
            }"#,
        )
        .unwrap();

        let mut store = ProfileStore::load_or_init(&store_path).unwrap();
        assert_eq!(store.queue().len(), 1);
        assert_eq!(store.queue()[0].id, "legacy_ok");
        assert!(!store.queue()[0].resolve_with_ytdlp);
        assert!(store.queue()[0].duration_sec.is_none());
        assert!(store.queue()[0].thumbnail_url.is_none());
        assert!(store.preferences().queue_auto_advance);

        // Ephemeral and empty URLs are rejected.
        assert!(store
            .enqueue_with_position(
                QueueItem {
                    id: String::new(),
                    payload: OpenMediaPayload {
                        url: "http://127.0.0.1:21470/v1/proxy/stream/tok".to_string(),
                        ..Default::default()
                    },
                    added_at: String::new(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: false,
                    duration_sec: None,
                    thumbnail_url: None,
                },
                false,
                None,
            )
            .is_none());

        // Deduplicating YouTube short URL merges metadata and respects play_next.
        let merged = store
            .enqueue_with_position(
                QueueItem {
                    id: "dup_ignored".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://youtu.be/dQw4w9WgXcQ?t=42".to_string(),
                        title: Some("Other Title".to_string()),
                        ..Default::default()
                    },
                    added_at: String::new(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: true,
                    duration_sec: Some(212.0),
                    thumbnail_url: Some("https://img.youtube.com/vi/dQw4w9WgXcQ/0.jpg".to_string()),
                },
                false,
                None,
            )
            .unwrap()
            .clone();
        assert_eq!(store.queue().len(), 1);
        assert_eq!(merged.id, "legacy_ok");
        assert!(merged.resolve_with_ytdlp);
        assert_eq!(merged.duration_sec, Some(212.0));
        assert_eq!(
            merged.thumbnail_url.as_deref(),
            Some("https://img.youtube.com/vi/dQw4w9WgXcQ/0.jpg")
        );
        assert_eq!(merged.payload.title.as_deref(), Some("Legacy YT"));

        // Mark legacy_ok played and insert two items, then play_next inserts right after legacy_ok.
        assert!(store.set_queue_item_played("legacy_ok", true));
        let q_b = store
            .enqueue_with_position(
                QueueItem {
                    id: "q_b".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://example.com/b.mp4".to_string(),
                        ..Default::default()
                    },
                    added_at: String::new(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: false,
                    duration_sec: Some(f64::NAN),
                    thumbnail_url: Some("javascript:alert(1)".to_string()),
                },
                false,
                Some("legacy_ok"),
            )
            .unwrap()
            .clone();
        assert!(q_b.duration_sec.is_none());
        assert!(q_b.thumbnail_url.is_none());

        store
            .enqueue_with_position(
                QueueItem {
                    id: "q_next".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://example.com/next.mp4".to_string(),
                        ..Default::default()
                    },
                    added_at: String::new(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: false,
                    duration_sec: None,
                    thumbnail_url: None,
                },
                true,
                Some("legacy_ok"),
            )
            .unwrap();
        let ids: Vec<&str> = store.queue().iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["legacy_ok", "q_next", "q_b"]);

        // Reorder by id moves item cleanly and returns false for no-op or missing id.
        assert!(store.reorder_queue_item("q_b", 0));
        assert!(!store.reorder_queue_item("q_b", 0));
        assert!(!store.reorder_queue_item("missing", 1));
        let ids: Vec<&str> = store.queue().iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["q_b", "legacy_ok", "q_next"]);

        // clear_played_queue_items honors keep_id.
        assert_eq!(store.clear_played_queue_items(Some("legacy_ok")), 0);
        assert_eq!(store.clear_played_queue_items(None), 1);
        assert!(store.get_queue_item("legacy_ok").is_none());
        assert_eq!(store.queue().len(), 2);

        // Enforce MAX_QUEUE_ITEMS eviction cap.
        for i in 0..(MAX_QUEUE_ITEMS + 10) {
            store.enqueue_with_position(
                QueueItem {
                    id: format!("cap_{i}"),
                    payload: OpenMediaPayload {
                        url: format!("https://example.com/v_{i}.mp4"),
                        ..Default::default()
                    },
                    added_at: String::new(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: false,
                    duration_sec: None,
                    thumbnail_url: None,
                },
                false,
                None,
            );
        }
        assert_eq!(store.queue().len(), MAX_QUEUE_ITEMS);
        assert!(store
            .get_queue_item(&format!("cap_{}", MAX_QUEUE_ITEMS + 9))
            .is_some());
    }

    #[test]
    fn user_preferences_watch_together_sanitization_and_profile_lookup() {
        let dirty = UserPreferences {
            queue_auto_advance: false,
            watch_together_display_name: Some("  Alex\t\n".repeat(12)),
            watch_together_relay_url: Some("wss://relay.example.com:8443/wt/ws".to_string()),
            ..Default::default()
        };
        let clean = dirty.sanitized_for_restore();
        assert!(!clean.queue_auto_advance);
        let name = clean.watch_together_display_name.unwrap();
        assert!(name.chars().count() <= MAX_WATCH_TOGETHER_DISPLAY_NAME_CHARS);
        assert!(!name.contains('\n') && !name.contains('\t'));
        assert_eq!(
            clean.watch_together_relay_url.as_deref(),
            Some("wss://relay.example.com:8443/wt/ws")
        );

        let invalid_relay = UserPreferences {
            watch_together_display_name: Some("   ".to_string()),
            watch_together_relay_url: Some("http://example.com/wt".to_string()),
            ..Default::default()
        }
        .sanitized_for_restore();
        assert!(invalid_relay.watch_together_display_name.is_none());
        assert!(invalid_relay.watch_together_relay_url.is_none());

        let mut store = ProfileStore::new("/tmp/unused_profile_lookup.json");
        store.upsert_profile(ContextProfile {
            id: "prof_1".to_string(),
            key_type: ContextProfileKeyType::Imdb,
            key: "tt1234567".to_string(),
            name: "Show Profile".to_string(),
            modifiers: PartialVideoModifiers::default(),
            auto_skip_categories: None,
            preferred_audio_lang: None,
            preferred_sub_lang: None,
            updated_at: String::new(),
        });
        assert_eq!(
            store.get_profile_by_id("prof_1").map(|p| p.name.as_str()),
            Some("Show Profile")
        );
        assert!(store.get_profile_by_id("missing").is_none());

        // Relay URLs with credentials, fragments, control chars, or excessive length are rejected.
        let long_relay = format!(
            "wss://relay.example.com/{}",
            "a".repeat(MAX_PERSISTED_URL_LEN)
        );
        for bad_relay in [
            "wss://user:pass@relay.example.com/wt",
            "wss://relay.example.com/wt#frag",
            "wss://relay.example.com/wt\r\nX-Test: 1",
            "wss://relay.example.com/\twt",
            long_relay.as_str(),
        ] {
            let sanitized = UserPreferences {
                watch_together_relay_url: Some(bad_relay.to_string()),
                ..Default::default()
            }
            .sanitized_for_restore();
            assert!(
                sanitized.watch_together_relay_url.is_none(),
                "expected relay URL `{bad_relay}` to be rejected"
            );
        }
    }

    #[test]
    fn queue_case_sensitive_dedupe_url_validation_and_load_time_bounds() {
        let temp = TempDirGuard::new("queue_bounds");
        let store_path = store_path_in_app_data(&temp.path);

        let mut store = ProfileStore::new(&store_path);
        // Distinct case-sensitive YouTube IDs must NOT collide.
        store
            .enqueue_with_position(
                QueueItem {
                    id: "yt_upper".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://www.youtube.com/watch?v=AbCdEfGhIjK".to_string(),
                        ..Default::default()
                    },
                    added_at: String::new(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: true,
                    duration_sec: None,
                    thumbnail_url: Some("https://user:pass@img.example/a.jpg".to_string()),
                },
                false,
                None,
            )
            .unwrap();
        store
            .enqueue_with_position(
                QueueItem {
                    id: "yt_lower".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://www.youtube.com/watch?v=abcdefghijk".to_string(),
                        ..Default::default()
                    },
                    added_at: String::new(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: true,
                    duration_sec: None,
                    thumbnail_url: Some("https://img.example/a.jpg#frag".to_string()),
                },
                false,
                None,
            )
            .unwrap();
        assert_eq!(store.queue().len(), 2);
        assert!(store.queue()[0].thumbnail_url.is_none());
        assert!(store.queue()[1].thumbnail_url.is_none());

        // Control chars and oversized thumbnail URLs are rejected; uppercase HTTPS is accepted.
        let long_thumb = format!("https://img.example/{}", "x".repeat(MAX_PERSISTED_URL_LEN));
        store
            .enqueue_with_position(
                QueueItem {
                    id: "thumb_ctrl".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://example.com/ctrl.mp4".to_string(),
                        ..Default::default()
                    },
                    added_at: String::new(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: false,
                    duration_sec: None,
                    thumbnail_url: Some("https://img.example/a.jpg\r\n".to_string()),
                },
                false,
                None,
            )
            .unwrap();
        assert!(store
            .get_queue_item("thumb_ctrl")
            .unwrap()
            .thumbnail_url
            .is_none());
        store
            .enqueue_with_position(
                QueueItem {
                    id: "thumb_long".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://example.com/long.mp4".to_string(),
                        ..Default::default()
                    },
                    added_at: String::new(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: false,
                    duration_sec: None,
                    thumbnail_url: Some(long_thumb),
                },
                false,
                None,
            )
            .unwrap();
        assert!(store
            .get_queue_item("thumb_long")
            .unwrap()
            .thumbnail_url
            .is_none());
        store
            .enqueue_with_position(
                QueueItem {
                    id: "thumb_upper".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://example.com/upper.mp4".to_string(),
                        ..Default::default()
                    },
                    added_at: String::new(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: false,
                    duration_sec: None,
                    thumbnail_url: Some("HTTPS://img.example/ok.jpg".to_string()),
                },
                false,
                None,
            )
            .unwrap();
        assert_eq!(
            store
                .get_queue_item("thumb_upper")
                .unwrap()
                .thumbnail_url
                .as_deref(),
            Some("https://img.example/ok.jpg")
        );

        // Public `enqueue()` enforces MAX_QUEUE_ITEMS and sanitization.
        for i in 0..(MAX_QUEUE_ITEMS + 10) {
            store.enqueue(QueueItem {
                id: format!("enq_{i}"),
                payload: OpenMediaPayload {
                    url: format!("https://example.com/enq_{i}.mp4"),
                    ..Default::default()
                },
                added_at: String::new(),
                played: false,
                last_played_at: None,
                resolve_with_ytdlp: false,
                duration_sec: Some(-5.0),
                thumbnail_url: Some("javascript:alert(1)".to_string()),
            });
        }
        assert_eq!(store.queue().len(), MAX_QUEUE_ITEMS);
        let last = store
            .get_queue_item(&format!("enq_{}", MAX_QUEUE_ITEMS + 9))
            .unwrap();
        assert!(last.duration_sec.is_none());
        assert!(last.thumbnail_url.is_none());

        // load_or_init sanitizes invalid fields and truncates oversized on-disk queues.
        let mut disk_items = Vec::new();
        for i in 0..(MAX_QUEUE_ITEMS + 15) {
            disk_items.push(serde_json::json!({
                "id": format!("disk_{i}"),
                "payload": { "url": format!("https://example.com/disk_{i}.mp4") },
                "addedAt": "2026-12-01T00:00:00Z",
                "played": i < 5,
                "durationSec": -10.0,
                "thumbnailUrl": "https://user:pw@bad.example/thumb.jpg"
            }));
        }
        let disk_json = serde_json::json!({
            "version": 1,
            "queue": disk_items,
        });
        std::fs::write(&store_path, serde_json::to_vec(&disk_json).unwrap()).unwrap();
        let loaded = ProfileStore::load_or_init(&store_path).unwrap();
        assert_eq!(loaded.queue().len(), MAX_QUEUE_ITEMS);
        assert!(loaded.get_queue_item("disk_0").is_none());
        assert!(loaded
            .queue()
            .iter()
            .all(|item| item.duration_sec.is_none() && item.thumbnail_url.is_none()));
    }

    #[test]
    fn queue_keeps_played_history_caps_at_20_evicts_oldest_played_and_promotes_requeued() {
        assert_eq!(MAX_QUEUE_ITEMS, 20);
        let temp = TempDirGuard::new("queue_history_20");
        let store_path = store_path_in_app_data(&temp.path);
        let mut store = ProfileStore::new(&store_path);

        for i in 0..MAX_QUEUE_ITEMS {
            store
                .enqueue_with_position(
                    QueueItem {
                        id: format!("q_{i}"),
                        payload: OpenMediaPayload {
                            url: format!("https://example.com/vid-{i}.mp4"),
                            title: Some(format!("Video {i}")),
                            ..Default::default()
                        },
                        added_at: format!("2026-12-01T00:{i:02}:00Z"),
                        played: false,
                        last_played_at: None,
                        resolve_with_ytdlp: false,
                        duration_sec: None,
                        thumbnail_url: None,
                    },
                    false,
                    None,
                )
                .unwrap();
        }
        assert_eq!(store.queue().len(), 20);

        // Mark three items played with explicit out-of-order timestamps:
        // q_0 (T0 - active/protected), q_5 (T1 - oldest evictable), q_2 (T2 - newer).
        assert!(store.restore_queue_item_played_state(
            "q_0",
            true,
            Some("2026-12-02T00:00:00Z".to_string())
        ));
        assert!(store.restore_queue_item_played_state(
            "q_5",
            true,
            Some("2026-12-02T01:00:00Z".to_string())
        ));
        assert!(store.restore_queue_item_played_state(
            "q_2",
            true,
            Some("2026-12-02T02:00:00Z".to_string())
        ));

        // Adding item 21 must protect active q_0 and evict q_5 (oldest evictable played item).
        store
            .enqueue_with_position(
                QueueItem {
                    id: "q_20".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://example.com/vid-20.mp4".to_string(),
                        title: None,
                        ..Default::default()
                    },
                    added_at: "2026-12-02T03:00:00Z".to_string(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: true,
                    duration_sec: None,
                    thumbnail_url: None,
                },
                false,
                Some("q_0"),
            )
            .unwrap();
        assert_eq!(store.queue().len(), 20);
        assert!(
            store.get_queue_item("q_0").is_some(),
            "active item protected"
        );
        assert!(
            store.get_queue_item("q_5").is_none(),
            "oldest played evicted"
        );
        assert!(
            store.get_queue_item("q_2").is_some(),
            "newer played retained"
        );

        // Re-queueing inactive played q_2 promotes it instead of duplicating slots.
        let promoted = store
            .enqueue_with_position(
                QueueItem {
                    id: "q_2_dup".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://example.com/vid-2.mp4".to_string(),
                        title: Some("Video 2 Updated".to_string()),
                        ..Default::default()
                    },
                    added_at: "2026-12-02T04:00:00Z".to_string(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: false,
                    duration_sec: Some(90.0),
                    thumbnail_url: None,
                },
                true,
                Some("q_0"),
            )
            .unwrap()
            .clone();
        assert_eq!(store.queue().len(), 20);
        assert_eq!(promoted.id, "q_2");
        assert!(!promoted.played);
        assert!(promoted.last_played_at.is_none());
        assert_eq!(promoted.duration_sec, Some(90.0));
        assert_eq!(store.queue()[1].id, "q_2");

        // Re-queueing the currently active played item q_0 must NOT unplay q_0.
        let requeued_active = store
            .enqueue_with_position(
                QueueItem {
                    id: "q_0_again".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://example.com/vid-0.mp4".to_string(),
                        title: Some("Video 0 Again".to_string()),
                        ..Default::default()
                    },
                    added_at: "2026-12-02T05:00:00Z".to_string(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: false,
                    duration_sec: None,
                    thumbnail_url: None,
                },
                false,
                Some("q_0"),
            )
            .unwrap()
            .clone();
        assert_eq!(requeued_active.id, "q_0_again");
        assert!(store.get_queue_item("q_0").unwrap().played);
        assert_eq!(store.queue().len(), 20);

        // update_queue_item_title enriches missing title and skips empty/unchanged values.
        assert!(!store.update_queue_item_title("q_20", "   ".to_string()));
        assert!(store.update_queue_item_title("q_20", "  Resolved Title  ".to_string()));
        assert!(!store.update_queue_item_title("q_20", "Resolved Title".to_string()));
        assert_eq!(
            store
                .get_queue_item("q_20")
                .unwrap()
                .payload
                .title
                .as_deref(),
            Some("Resolved Title")
        );

        // set_queue_item_played sets last_played_at, rollback restores prior state, and save/load preserves both.
        assert!(store.set_queue_item_played("q_20", true));
        let played_ts = store
            .get_queue_item("q_20")
            .unwrap()
            .last_played_at
            .clone()
            .expect("last_played_at set");
        store.save().unwrap();
        let mut reloaded = ProfileStore::load_or_init(&store_path).unwrap();
        assert_eq!(reloaded.queue().len(), 20);
        assert!(reloaded.get_queue_item("q_20").unwrap().played);
        assert_eq!(
            reloaded
                .get_queue_item("q_20")
                .unwrap()
                .last_played_at
                .as_deref(),
            Some(played_ts.as_str())
        );
        assert!(reloaded.restore_queue_item_played_state("q_20", false, None));
        assert!(!reloaded.get_queue_item("q_20").unwrap().played);
        assert!(reloaded
            .get_queue_item("q_20")
            .unwrap()
            .last_played_at
            .is_none());

        // sanitize_queue_items also enforces oldest-played eviction by last_played_at.
        let mut disk_items = Vec::new();
        for i in 0..23 {
            disk_items.push(serde_json::json!({
                "id": format!("s_{i}"),
                "payload": { "url": format!("https://example.com/s_{i}.mp4") },
                "addedAt": format!("2026-12-01T00:{i:02}:00Z"),
                "played": i == 1 || i == 3 || i == 7,
                "lastPlayedAt": match i {
                    1 => Some("2026-12-02T03:00:00Z"),
                    3 => Some("2026-12-02T01:00:00Z"),
                    7 => Some("2026-12-02T02:00:00Z"),
                    _ => None,
                },
            }));
        }
        std::fs::write(
            &store_path,
            serde_json::to_vec(&serde_json::json!({ "version": 1, "queue": disk_items })).unwrap(),
        )
        .unwrap();
        let sanitized = ProfileStore::load_or_init(&store_path).unwrap();
        assert_eq!(sanitized.queue().len(), 20);
        assert!(sanitized.get_queue_item("s_3").is_none());
        assert!(sanitized.get_queue_item("s_7").is_none());
        assert!(sanitized.get_queue_item("s_1").is_none());
    }

    #[test]
    fn title_enrichment_helpers_classify_and_clean_noisy_titles() {
        for needs in [
            None,
            Some(""),
            Some("   "),
            Some("http://example.com/v.mp4"),
            Some("HTTPS://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            Some("file:///C:/Movies/clip.mkv"),
            Some("www.youtube.com/watch?v=dQw4w9WgXcQ"),
            Some("0"),
            Some("12"),
            Some("YouTube"),
            Some("(3) YouTube"),
            Some("twitch"),
            Some("VIMEO"),
            Some("Stremio"),
            Some("Stremio - Freedom to Stream"),
            Some("(1) Freedom to Stream"),
            Some("Untitled"),
            Some("Watch"),
            Some("Video"),
            Some("New Tab"),
            Some("Loading..."),
            Some("loading"),
            Some("Home"),
        ] {
            assert!(
                title_needs_enrichment(needs),
                "expected title_needs_enrichment({needs:?}) == true"
            );
        }

        for ok in [
            Some("Breaking Bad S01E01"),
            Some("2001: A Space Odyssey"),
            Some("(2024) Dune Part Two"),
            Some("My Home Tour"),
            Some("YouTube Clone in Rust"),
        ] {
            assert!(
                !title_needs_enrichment(ok),
                "expected title_needs_enrichment({ok:?}) == false"
            );
        }

        assert_eq!(
            clean_noisy_tab_title("  (12) Cool Video - YouTube  ").as_deref(),
            Some("Cool Video")
        );
        assert_eq!(
            clean_noisy_tab_title("Live Stream - twitch").as_deref(),
            Some("Live Stream")
        );
        assert_eq!(
            clean_noisy_tab_title("Short Film - Vimeo").as_deref(),
            Some("Short Film")
        );
        assert_eq!(
            clean_noisy_tab_title("Stremio - Breaking Bad - Stremio").as_deref(),
            Some("Breaking Bad")
        );
        assert_eq!(clean_noisy_tab_title("(4) YouTube"), None);
        assert_eq!(clean_noisy_tab_title("Stremio - Freedom to Stream"), None);
        assert_eq!(clean_noisy_tab_title(" - YouTube"), None);
        assert_eq!(
            clean_noisy_tab_title("Cool Video - YouTube Music").as_deref(),
            Some("Cool Video - YouTube Music")
        );
    }

    #[test]
    fn update_queue_item_metadata_and_enqueue_merge_enrich_safely() {
        let temp = TempDirGuard::new("queue_meta_merge");
        let mut store = ProfileStore::in_app_data(&temp.path);

        let inserted = store
            .enqueue_with_position(
                QueueItem {
                    id: "q_yt".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
                        title: Some("(3) YouTube".to_string()),
                        ..Default::default()
                    },
                    added_at: String::new(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: true,
                    duration_sec: None,
                    thumbnail_url: None,
                },
                false,
                None,
            )
            .unwrap()
            .clone();
        assert_eq!(inserted.id, "q_yt");

        // Generic incoming title never replaces an existing generic title, but invalid thumb/duration ignored.
        assert!(!store.update_queue_item_metadata(
            "missing",
            Some("Real Title".to_string()),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg".to_string()),
            Some(120.0),
            true,
        ));
        assert!(!store.update_queue_item_metadata(
            "q_yt",
            Some("Watch".to_string()),
            Some("data:image/png;base64,abc".to_string()),
            Some(0.0),
            true,
        ));
        assert!(!store.update_queue_item_metadata(
            "q_yt",
            Some("https://example.com/raw".to_string()),
            Some("ftp://example.com/t.jpg".to_string()),
            Some(f64::NAN),
            false,
        ));

        // Valid title, thumbnail, and duration update cleanly and are idempotent.
        assert!(store.update_queue_item_metadata(
            "q_yt",
            Some("  Rick Astley - Never Gonna Give You Up  ".to_string()),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg".to_string()),
            Some(212.5),
            false,
        ));
        let updated = store.get_queue_item("q_yt").unwrap();
        assert_eq!(
            updated.payload.title.as_deref(),
            Some("Rick Astley - Never Gonna Give You Up")
        );
        assert_eq!(
            updated.thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg")
        );
        assert_eq!(updated.duration_sec, Some(212.5));
        assert!(!store.update_queue_item_metadata(
            "q_yt",
            Some("Rick Astley - Never Gonna Give You Up".to_string()),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg".to_string()),
            Some(212.5),
            false,
        ));

        // Non-generic title is preserved when replace_generic_title == false, overwritten when true.
        assert!(!store.update_queue_item_metadata(
            "q_yt",
            Some("Canonical OEmbed Title".to_string()),
            None,
            None,
            false,
        ));
        assert!(store.update_queue_item_metadata(
            "q_yt",
            Some("Canonical OEmbed Title".to_string()),
            None,
            None,
            true,
        ));
        assert_eq!(
            store
                .get_queue_item("q_yt")
                .unwrap()
                .payload
                .title
                .as_deref(),
            Some("Canonical OEmbed Title")
        );

        // enqueue_with_position replaces generic/URL title with non-generic title and merges media_type/is_live/thumb/duration.
        store
            .enqueue_with_position(
                QueueItem {
                    id: "q_ep".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://cdn.example.com/stream/ep1".to_string(),
                        title: Some("0".to_string()),
                        ..Default::default()
                    },
                    added_at: String::new(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: false,
                    duration_sec: Some(-5.0),
                    thumbnail_url: Some("javascript:alert(1)".to_string()),
                },
                false,
                None,
            )
            .unwrap();

        let merged = store
            .enqueue_with_position(
                QueueItem {
                    id: "q_ep_dup".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://cdn.example.com/stream/ep1".to_string(),
                        title: Some("Show S01E01 — Pilot".to_string()),
                        media_type: Some("series".to_string()),
                        is_live: true,
                        ..Default::default()
                    },
                    added_at: String::new(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: false,
                    duration_sec: Some(2700.0),
                    thumbnail_url: Some(
                        "https://episodes.metahub.space/tt0903747/1/1/w780.jpg".to_string(),
                    ),
                },
                false,
                None,
            )
            .unwrap()
            .clone();
        assert_eq!(merged.id, "q_ep");
        assert_eq!(merged.payload.title.as_deref(), Some("Show S01E01 — Pilot"));
        assert_eq!(merged.payload.media_type.as_deref(), Some("series"));
        assert!(merged.payload.is_live);
        assert_eq!(merged.duration_sec, Some(2700.0));
        assert_eq!(
            merged.thumbnail_url.as_deref(),
            Some("https://episodes.metahub.space/tt0903747/1/1/w780.jpg")
        );

        // A generic re-enqueue must NOT overwrite a non-generic existing title.
        let kept = store
            .enqueue_with_position(
                QueueItem {
                    id: "q_ep_dup2".to_string(),
                    payload: OpenMediaPayload {
                        url: "https://cdn.example.com/stream/ep1".to_string(),
                        title: Some("Stremio".to_string()),
                        ..Default::default()
                    },
                    added_at: String::new(),
                    played: false,
                    last_played_at: None,
                    resolve_with_ytdlp: false,
                    duration_sec: None,
                    thumbnail_url: None,
                },
                false,
                None,
            )
            .unwrap()
            .clone();
        assert_eq!(kept.payload.title.as_deref(), Some("Show S01E01 — Pilot"));
        assert!(kept.payload.is_live);
    }
}
