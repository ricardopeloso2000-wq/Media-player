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
use crate::{MediaIntelError, Result};

/// Store filename written inside the application data directory.
pub const STORE_FILE_NAME: &str = "floatplay_store.json";

/// Disk cache filename for resolved Stremio addons written inside the application data directory.
pub const STREMIO_ADDONS_CACHE_FILE_NAME: &str = "stremio_addons_cache.json";

/// Current on-disk JSON schema version.
pub const STORE_SCHEMA_VERSION: u32 = 1;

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
    #[serde(default)]
    pub chapter_auto_skip_enabled: bool,
    #[serde(default)]
    pub auto_skip_enabled: bool,
    #[serde(default = "default_auto_skip_categories")]
    pub auto_skip_categories: Vec<SkipSegmentCategory>,
}

impl Default for PersistedSkipPreferences {
    fn default() -> Self {
        Self {
            sponsor_block_enabled: true,
            ani_skip_enabled: true,
            chapter_auto_skip_enabled: false,
            auto_skip_enabled: false,
            auto_skip_categories: default_auto_skip_categories(),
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
        Ok(Self { path, data })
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
                Ok(Self { path, data })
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

    pub fn enqueue(&mut self, mut item: QueueItem) {
        if item.added_at.trim().is_empty() {
            item.added_at = now_rfc3339();
        }
        self.data.queue.push(item);
    }

    pub fn next_unplayed(&self) -> Option<&QueueItem> {
        self.data.queue.iter().find(|item| !item.played)
    }

    pub fn mark_played(&mut self, id: &str) -> bool {
        if let Some(item) = self.data.queue.iter_mut().find(|i| i.id == id) {
            item.played = true;
            true
        } else {
            false
        }
    }

    pub fn pop_next(&mut self) -> Option<QueueItem> {
        if let Some(pos) = self.data.queue.iter().position(|i| !i.played) {
            Some(self.data.queue.remove(pos))
        } else {
            None
        }
    }

    pub fn remove_queue_item(&mut self, id: &str) -> bool {
        let before = self.data.queue.len();
        self.data.queue.retain(|i| i.id != id);
        self.data.queue.len() != before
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

    /// Inserts or updates a [`ResumeEntry`] keyed by `media_key`.
    pub fn upsert_resume(&mut self, mut entry: ResumeEntry) {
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
    }

    pub fn get_resume(&self, media_key: &str) -> Option<&ResumeEntry> {
        self.data.resumes.iter().find(|r| r.media_key == media_key)
    }

    pub fn remove_resume(&mut self, media_key: &str) -> bool {
        let before = self.data.resumes.len();
        self.data.resumes.retain(|r| r.media_key != media_key);
        self.data.resumes.len() != before
    }

    /// Returns up to `limit` most recently updated resume entries (newest first).
    pub fn recent_resumes(&self, limit: usize) -> Vec<&ResumeEntry> {
        let mut entries: Vec<&ResumeEntry> = self.data.resumes.iter().collect();
        entries.sort_by(|a, b| {
            let ta = chrono::DateTime::parse_from_rfc3339(&a.updated_at).ok();
            let tb = chrono::DateTime::parse_from_rfc3339(&b.updated_at).ok();
            match (tb, ta) {
                (Some(tb_dt), Some(ta_dt)) => tb_dt.cmp(&ta_dt),
                _ => b.updated_at.cmp(&a.updated_at),
            }
        });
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
        assert!(partial.skip_prefs.auto_skip_enabled);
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
                chapter_auto_skip_enabled: true,
                auto_skip_enabled: true,
                auto_skip_categories: vec![
                    SkipSegmentCategory::Sponsor,
                    SkipSegmentCategory::Outro,
                ],
            },
            buffer_preset: BufferPreset::LowInternet,
            preferred_sub_lang: Some("pt-br".to_string()),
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
                chapter_auto_skip_enabled: false,
                auto_skip_enabled: true,
                auto_skip_categories: vec![SkipSegmentCategory::Op],
            },
            buffer_preset: BufferPreset::LowInternet,
            preferred_sub_lang: Some("pt-BR".to_string()),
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
}
