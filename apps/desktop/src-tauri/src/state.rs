use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use local_rpc::{OriginAuthStore, RpcEvent, RpcServerHandle, YtDlpManager};
use media_intel::{
    canonicalize_resume_url, compute_media_key, detect_system_subtitle_lang,
    normalize_sub_lang_code, AniSkipClient, AudioTrackPreference, Bookmark, CinemetaClient,
    CinemetaMeta, CinemetaSeriesMeta, ExternalSubtitleRef, IntroDbClient, OpenSubtitlesRestClient,
    OpenSubtitlesRestConfig, PersistedSkipPreferences, ProfileStore, SegmentSkipTracker,
    SilenceSkipper, SponsorBlockClient, StremioAddonDescriptor, StremioAddonStream,
    StremioApiClient, StremioLocalServerClient, StremioOpenSubtitlesClient,
    StremioPlayerPreference, SubtitleTrackPreference, TraktClient, TraktConfig, TraktToken,
    UserPreferences, WindowBounds, DEFAULT_HOLD_BOOST_MULTIPLIER,
};
use mpv_bridge::{
    AbLoopState, BufferPreset, GameProcessInfo, GraphicsApi as MpvGraphicsApi, MediaEngine,
    OpenMediaPayload, PartialVideoModifiers, PlaybackBackend, PlaybackState, SkipSegment,
    SkipSegmentCategory, SubtitleSource, VideoModifiers, WindowMode,
};
use overlay_win32::{
    GameCandidate, GameHookBackend, GameHookConfig, GraphicsApi as OverlayGraphicsApi,
    NoopOverlayHost, OverlayHost, WindowMode as OverlayWindowMode,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch, Mutex as AsyncMutex};

pub use crate::stremio_desktop::StremioDesktopIntegrationStatus;

pub const EPISODE_STREAMS_CACHE_TTL: Duration = Duration::from_secs(300);
pub const EPISODE_STREAMS_CACHE_MAX_ENTRIES: usize = 24;
pub const CINEMETA_META_CACHE_TTL: Duration = Duration::from_secs(30 * 60);
pub const CINEMETA_META_CACHE_MAX_ENTRIES: usize = 64;
pub const QUEUE_ENRICH_HTTP_CONCURRENCY: usize = 4;
pub const QUEUE_ENRICH_YTDLP_CONCURRENCY: usize = 2;
pub const SUBTITLE_CACHE_MAX_FILES: usize = 100;
pub const STREMIO_ADDONS_DISK_CACHE_STALE_AGE: Duration = Duration::from_secs(15 * 60);

fn default_true() -> bool {
    true
}

/// Frontend-synchronized skip preferences matching `SkipPreferences` in `apps/desktop/src/lib/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkipPreferences {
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
    pub auto_skip_categories: Vec<SkipSegmentCategory>,
    #[serde(default = "default_true")]
    pub next_episode_prompt_enabled: bool,
    #[serde(default = "default_true")]
    pub auto_play_next_episode: bool,
}

impl Default for SkipPreferences {
    fn default() -> Self {
        Self {
            sponsor_block_enabled: true,
            ani_skip_enabled: true,
            intro_db_enabled: true,
            chapter_auto_skip_enabled: false,
            auto_skip_enabled: false,
            auto_skip_categories: vec![
                SkipSegmentCategory::Sponsor,
                SkipSegmentCategory::Op,
                SkipSegmentCategory::Intro,
                SkipSegmentCategory::Recap,
                SkipSegmentCategory::Outro,
                SkipSegmentCategory::Ed,
                SkipSegmentCategory::Credits,
            ],
            next_episode_prompt_enabled: true,
            auto_play_next_episode: true,
        }
    }
}

impl From<&PersistedSkipPreferences> for SkipPreferences {
    fn from(prefs: &PersistedSkipPreferences) -> Self {
        Self {
            sponsor_block_enabled: prefs.sponsor_block_enabled,
            ani_skip_enabled: prefs.ani_skip_enabled,
            intro_db_enabled: prefs.intro_db_enabled,
            chapter_auto_skip_enabled: prefs.chapter_auto_skip_enabled,
            auto_skip_enabled: prefs.auto_skip_enabled,
            auto_skip_categories: prefs.auto_skip_categories.clone(),
            next_episode_prompt_enabled: prefs.next_episode_prompt_enabled,
            auto_play_next_episode: prefs.auto_play_next_episode,
        }
    }
}

impl From<PersistedSkipPreferences> for SkipPreferences {
    fn from(prefs: PersistedSkipPreferences) -> Self {
        Self::from(&prefs)
    }
}

impl From<&SkipPreferences> for PersistedSkipPreferences {
    fn from(prefs: &SkipPreferences) -> Self {
        Self {
            sponsor_block_enabled: prefs.sponsor_block_enabled,
            ani_skip_enabled: prefs.ani_skip_enabled,
            intro_db_enabled: prefs.intro_db_enabled,
            chapter_auto_skip_enabled: prefs.chapter_auto_skip_enabled,
            auto_skip_enabled: prefs.auto_skip_enabled,
            auto_skip_categories: prefs.auto_skip_categories.clone(),
            next_episode_prompt_enabled: prefs.next_episode_prompt_enabled,
            auto_play_next_episode: prefs.auto_play_next_episode,
        }
    }
}

impl From<SkipPreferences> for PersistedSkipPreferences {
    fn from(prefs: SkipPreferences) -> Self {
        Self::from(&prefs)
    }
}

pub use media_intel::is_ephemeral_stream_url;

/// Sync-accessible snapshot of the currently loaded (or closing) media item for lifecycle
/// persistence and accurate `RpcEvent::Closed` / RPC `PlaybackState` reporting.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveResumeSnapshot {
    pub load_seq: u64,
    pub origin_url: String,
    pub title: Option<String>,
    pub imdb_id: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub time_pos_sec: f64,
    pub duration_sec: f64,
    pub playback_backend: &'static str,
    pub source_origin: Option<String>,
    pub resolve_with_ytdlp: bool,
    pub is_live: bool,
    pub completed: bool,
    pub last_saved_key: Option<String>,
    pub closed_emitted: bool,
}

/// Frontend-synchronized user preferences DTO matching `UserPreferencesDto` in `apps/desktop/src/lib/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPreferencesDto {
    pub always_on_top: bool,
    pub hold_boost_multiplier: f64,
    pub skip_prefs: SkipPreferences,
    pub buffer_preset: BufferPreset,
    pub preferred_sub_lang: String,
    pub system_sub_lang: String,
    #[serde(default)]
    pub auto_restore_last_media: bool,
}

/// On-demand subtitle entry exposed to the Inspector UI (`floatplay://subtitles` & `get_available_subtitles`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableSubtitleDto {
    pub id: String,
    pub url: String,
    pub lang: String,
    pub label: String,
    pub source: SubtitleSource,
    pub is_auto: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addon_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded_track_id: Option<u64>,
}

/// On-demand multi-language audio track exposed to the Inspector UI (`floatplay://audio-tracks` & `get_available_audio_tracks`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableAudioTrackDto {
    pub id: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    pub label: String,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub is_original: bool,
    #[serde(default)]
    pub is_auto_dubbed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate_bps: Option<u64>,
    #[serde(default)]
    pub selected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded_track_id: Option<u64>,
}

/// Payload emitted on `floatplay://auth-required`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RpcAuthPromptPayload {
    pub origin: String,
    pub message: String,
}

/// Payload emitted on `floatplay://skip-toast`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkipUndoToastPayload {
    pub segment: SkipSegment,
    pub from_sec: f64,
    pub to_sec: f64,
    pub expires_at_ms: i64,
}

/// Payload emitted on `floatplay://time-pos`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimePosEventPayload {
    pub time_pos_sec: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_sec: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buffered_sec: Option<f64>,
}

/// Payload emitted on `floatplay://inspector-changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectorChangedPayload {
    pub open: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab: Option<String>,
}

/// OpenSubtitles candidate DTO matching `OpenSubtitlesCandidate` in `apps/desktop/src/lib/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenSubtitlesCandidateDto {
    pub id: String,
    pub title: String,
    pub lang: String,
    pub label: String,
    pub url: String,
    pub downloads: u64,
    pub hash_matched: bool,
}

/// Trakt device code DTO matching `TraktDeviceCodeInfo` in `apps/desktop/src/lib/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraktDeviceCodeInfoDto {
    pub device_code: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in_sec: u64,
    pub interval_sec: u64,
}

/// Trakt auth state DTO matching `TraktAuthState` in `apps/desktop/src/lib/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraktAuthStateDto {
    pub connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_code: Option<TraktDeviceCodeInfoDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
}

/// Stremio account auth state DTO matching `StremioAuthState` in `apps/desktop/src/lib/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioAuthStateDto {
    pub connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub sync_progress_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    #[serde(default)]
    pub custom_addons: Vec<String>,
}

/// Stremio episode item DTO matching `StremioEpisodeItem` in `apps/desktop/src/lib/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioEpisodeItemDto {
    pub id: String,
    pub season: u32,
    pub episode: u32,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub released: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_file_index: Option<u32>,
    pub is_current: bool,
    pub watched: bool,
}

/// Source of a synced Stremio addon matching `StremioUserAddon.source` in `apps/desktop/src/lib/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StremioAddonSource {
    Account,
    Custom,
}

/// Synced Stremio addon DTO matching `StremioUserAddon` in `apps/desktop/src/lib/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioUserAddonDto {
    pub id: String,
    pub manifest_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
    pub transport_url: String,
    pub source: StremioAddonSource,
    pub enabled: bool,
    pub supports_series_streams: bool,
    #[serde(default)]
    pub supports_movie_streams: bool,
}

fn default_stremio_media_type() -> String {
    "series".to_string()
}

/// Stremio series or movie context DTO matching `StremioSeriesContext` in `apps/desktop/src/lib/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioSeriesContextDto {
    pub imdb_id: String,
    pub series_title: String,
    #[serde(default = "default_stremio_media_type")]
    pub media_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_info_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_file_index: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_season: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_episode: Option<u32>,
    pub seasons: Vec<u32>,
    pub episodes: Vec<StremioEpisodeItemDto>,
    pub addon_streams_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_binge_group: Option<String>,
    #[serde(default)]
    pub active_player: Option<StremioPlayerPreference>,
}

/// Stremio addon stream DTO matching `StremioAddonStream` in `apps/desktop/src/lib/ipc.ts`.
pub type StremioAddonStreamDto = StremioAddonStream;

/// Response DTO matching `StremioEpisodeStreamsResponse` in `apps/desktop/src/lib/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioEpisodeStreamsResponseDto {
    pub imdb_id: String,
    pub season: u32,
    pub episode: u32,
    pub streams: Vec<StremioAddonStreamDto>,
    pub queried_addons: usize,
    pub errors: Vec<String>,
}

/// Incremental addon query progress payload emitted on `floatplay://stremio-episode-streams-partial`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioEpisodeStreamsPartialDto {
    pub imdb_id: String,
    pub season: u32,
    pub episode: u32,
    pub streams: Vec<StremioAddonStreamDto>,
    pub queried_addons: usize,
    pub total_addons: usize,
    pub done: bool,
    pub errors: Vec<String>,
}

pub type EpisodeStreamsCacheKey = (String, String, u32, u32, Vec<String>);

#[derive(Debug, Clone)]
pub struct CachedEpisodeStreams {
    pub response: StremioEpisodeStreamsResponseDto,
    pub cached_at: Instant,
}

/// Bounded 5-minute TTL cache for episode addon stream queries.
#[derive(Debug, Default)]
pub struct EpisodeStreamsCache {
    entries: HashMap<EpisodeStreamsCacheKey, CachedEpisodeStreams>,
}

impl EpisodeStreamsCache {
    pub fn prune_expired(&mut self) {
        self.entries
            .retain(|_, v| v.cached_at.elapsed() < EPISODE_STREAMS_CACHE_TTL);
    }

    pub fn get(
        &mut self,
        key: &EpisodeStreamsCacheKey,
    ) -> Option<StremioEpisodeStreamsResponseDto> {
        self.prune_expired();
        if let Some(entry) = self.entries.get(key) {
            return Some(entry.response.clone());
        }
        // If querying a subset of addons (e.g., locked-addon-first), check whether a larger
        // superset entry for the same episode/movie is already cached and filter its streams.
        let (imdb, media_type, season, episode, requested_addons) = key;
        if requested_addons.is_empty() {
            return None;
        }
        for ((c_imdb, c_type, c_s, c_e, c_addons), entry) in &self.entries {
            if c_imdb == imdb
                && c_type == media_type
                && *c_s == *season
                && *c_e == *episode
                && requested_addons.iter().all(|req| c_addons.contains(req))
            {
                let filtered: Vec<StremioAddonStreamDto> = entry
                    .response
                    .streams
                    .iter()
                    .filter(|s| {
                        let norm = s.addon_id.trim().to_ascii_lowercase();
                        requested_addons.iter().any(|req| req == &norm)
                    })
                    .cloned()
                    .collect();
                return Some(StremioEpisodeStreamsResponseDto {
                    imdb_id: entry.response.imdb_id.clone(),
                    season: *season,
                    episode: *episode,
                    streams: filtered,
                    queried_addons: requested_addons.len(),
                    errors: Vec::new(),
                });
            }
        }
        None
    }

    pub fn insert(
        &mut self,
        key: EpisodeStreamsCacheKey,
        response: StremioEpisodeStreamsResponseDto,
    ) {
        self.prune_expired();
        if !self.entries.contains_key(&key) {
            while self.entries.len() >= EPISODE_STREAMS_CACHE_MAX_ENTRIES {
                let oldest_key = self
                    .entries
                    .iter()
                    .min_by_key(|(_, v)| v.cached_at)
                    .map(|(k, _)| k.clone());
                if let Some(k) = oldest_key {
                    self.entries.remove(&k);
                } else {
                    break;
                }
            }
        }
        self.entries.insert(
            key,
            CachedEpisodeStreams {
                response,
                cached_at: Instant::now(),
            },
        );
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

pub type CinemetaMetaCacheKey = (String, String);

#[derive(Debug, Clone)]
pub enum CachedCinemetaMeta {
    Series(CinemetaSeriesMeta),
    Movie(CinemetaMeta),
}

#[derive(Debug, Clone)]
struct CachedCinemetaEntry {
    meta: CachedCinemetaMeta,
    cached_at: Instant,
}

/// Bounded 30-minute TTL cache for Cinemeta series and movie metadata lookups.
#[derive(Debug, Default)]
pub struct CinemetaMetaCache {
    entries: HashMap<CinemetaMetaCacheKey, CachedCinemetaEntry>,
}

impl CinemetaMetaCache {
    fn normalize_key(media_type: &str, imdb_id: &str) -> CinemetaMetaCacheKey {
        (
            media_type.trim().to_ascii_lowercase(),
            imdb_id.trim().to_ascii_lowercase(),
        )
    }

    pub fn prune_expired(&mut self) {
        self.entries
            .retain(|_, entry| entry.cached_at.elapsed() < CINEMETA_META_CACHE_TTL);
    }

    pub fn get_series(&mut self, imdb_id: &str) -> Option<CinemetaSeriesMeta> {
        self.prune_expired();
        let key = Self::normalize_key("series", imdb_id);
        match self.entries.get(&key).map(|entry| &entry.meta) {
            Some(CachedCinemetaMeta::Series(meta)) => Some(meta.clone()),
            _ => None,
        }
    }

    pub fn insert_series(&mut self, imdb_id: &str, meta: CinemetaSeriesMeta) {
        self.insert_raw("series", imdb_id, CachedCinemetaMeta::Series(meta));
    }

    pub fn get_movie(&mut self, imdb_id: &str) -> Option<CinemetaMeta> {
        self.prune_expired();
        let key = Self::normalize_key("movie", imdb_id);
        match self.entries.get(&key).map(|entry| &entry.meta) {
            Some(CachedCinemetaMeta::Movie(meta)) => Some(meta.clone()),
            _ => None,
        }
    }

    pub fn insert_movie(&mut self, imdb_id: &str, meta: CinemetaMeta) {
        self.insert_raw("movie", imdb_id, CachedCinemetaMeta::Movie(meta));
    }

    fn insert_raw(&mut self, media_type: &str, imdb_id: &str, meta: CachedCinemetaMeta) {
        let key = Self::normalize_key(media_type, imdb_id);
        if key.1.is_empty() {
            return;
        }
        self.prune_expired();
        if !self.entries.contains_key(&key) {
            while self.entries.len() >= CINEMETA_META_CACHE_MAX_ENTRIES {
                let oldest_key = self
                    .entries
                    .iter()
                    .min_by_key(|(_, v)| v.cached_at)
                    .map(|(k, _)| k.clone());
                if let Some(k) = oldest_key {
                    self.entries.remove(&k);
                } else {
                    break;
                }
            }
        }
        self.entries.insert(
            key,
            CachedCinemetaEntry {
                meta,
                cached_at: Instant::now(),
            },
        );
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    pub fn backdate_entry(&mut self, media_type: &str, imdb_id: &str, age: Duration) {
        let key = Self::normalize_key(media_type, imdb_id);
        if let Some(entry) = self.entries.get_mut(&key) {
            if let Some(ts) = Instant::now().checked_sub(age) {
                entry.cached_at = ts;
            }
        }
    }
}

/// Failure category matching `StremioPlayerFallbackReason` in `apps/desktop/src/lib/ipc.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StremioPlayerFallbackReason {
    PathNotFound,
    AddonDisabled,
    StreamLaunchFailed,
    PlaybackError,
    NoStreamsFound,
}

/// Actionable player fallback DTO matching `StremioPlayerFallback` in `apps/desktop/src/lib/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StremioPlayerFallbackDto {
    pub imdb_id: String,
    pub season: u32,
    pub episode: u32,
    pub episode_title: String,
    pub reason_kind: StremioPlayerFallbackReason,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_addon_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_addon_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_player_label: Option<String>,
    pub same_addon_streams: Vec<StremioAddonStreamDto>,
    pub other_addon_streams: Vec<StremioAddonStreamDto>,
    pub has_disabled_addons: bool,
}

/// Next-episode command result DTO matching `NextStremioEpisodeResult` in `apps/desktop/src/lib/ipc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NextStremioEpisodeResultDto {
    pub switched: bool,
    pub next_episode: Option<StremioEpisodeItemDto>,
    #[serde(default)]
    pub fallback: Option<StremioPlayerFallbackDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Tracks a newly launched Stremio addon stream until `libmpv` confirms playback
/// (`TracksChanged` with video/audio or `timePos > 0.5s`) or reports an `Eof` error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAddonPlayback {
    pub imdb_id: String,
    pub season: u32,
    pub episode: u32,
    pub episode_title: String,
    pub stream: StremioAddonStream,
    pub stream_key: String,
    pub expected_url: String,
    pub confirmed_playing: bool,
}

/// Distinguishes local user playback actions from remote Watch-Together sync commands
/// to prevent echo loops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaybackCommandSource {
    #[default]
    Local,
    Remote,
}

/// Per-playback session tracking Stremio audio/subtitle restoration state, manual user
/// overrides, and buffered selections made before async Stremio enrichment finishes.
#[derive(Debug, Clone, Default)]
pub struct ActiveTrackSession {
    pub enrich_seq: u64,
    pub is_stremio_tracked: bool,
    pub title_scope_key: Option<String>,
    pub fallback_title_scope_key: Option<String>,
    pub item_scope_key: Option<String>,
    pub fallback_item_scope_key: Option<String>,
    pub user_overrode_audio: bool,
    pub user_overrode_sub: bool,
    pub user_overrode_secondary_sub: bool,
    pub user_overrode_sub_delay: bool,
    pub user_overrode_audio_delay: bool,
    pub audio_restored: bool,
    pub sub_restored: bool,
    pub secondary_sub_restored: bool,
    pub delays_restored: bool,
    pub external_subs_ready: bool,
    pub external_subs_exhausted: bool,
    pub pending_user_audio: Option<AudioTrackPreference>,
    pub pending_user_sub: Option<SubtitleTrackPreference>,
    pub pending_clear_sub: bool,
    pub pending_user_secondary_sub: Option<SubtitleTrackPreference>,
    pub pending_clear_secondary_sub: bool,
    pub pending_user_external_sub: Option<ExternalSubtitleRef>,
    pub pending_clear_external_sub: bool,
    pub pending_user_secondary_external_sub: Option<ExternalSubtitleRef>,
    pub pending_clear_secondary_external_sub: bool,
    pub pending_user_sub_delay_ms: Option<Option<f64>>,
    pub pending_user_audio_delay_ms: Option<Option<f64>>,
    pub loaded_external_subs: HashMap<u64, ExternalSubtitleRef>,
}

impl ActiveTrackSession {
    /// Returns `true` when at least one title or fallback scope key is available for lookup/save.
    #[must_use]
    pub fn has_title_scope(&self) -> bool {
        self.title_scope_key.is_some() || self.fallback_title_scope_key.is_some()
    }

    /// Returns the preferred scope key for title/series-level audio & subtitle persistence.
    #[must_use]
    pub fn effective_title_scope_key(&self) -> Option<&str> {
        self.title_scope_key
            .as_deref()
            .or(self.fallback_title_scope_key.as_deref())
    }

    /// Returns the preferred scope key for item-level (movie/episode) delays & external sub replay.
    #[must_use]
    pub fn effective_item_scope_key(&self) -> Option<&str> {
        self.item_scope_key
            .as_deref()
            .or(self.fallback_item_scope_key.as_deref())
    }
}

/// Host-side window, overlay, loop, and status state layered over `MediaEngine::state()`.
#[derive(Debug, Clone)]
pub struct OverlayRuntimeState {
    pub window_mode: WindowMode,
    pub opacity: f64,
    pub always_on_top: bool,
    pub hold_boost_multiplier: f64,
    pub buffer_preset: BufferPreset,
    pub modifiers: VideoModifiers,
    pub base_global_modifiers: VideoModifiers,
    pub active_profile_id: Option<String>,
    pub active_profile_modifiers: Option<PartialVideoModifiers>,
    pub active_queue_item_id: Option<String>,
    pub queue_auto_advance: bool,
    pub queue_play_in_flight_id: Option<String>,
    pub queue_last_started: Option<(String, Instant)>,
    pub watch_together_display_name: Option<String>,
    pub watch_together_relay_url: Option<String>,
    pub last_window_height_px: u32,
    pub last_effective_sub_scale: Option<f64>,
    pub global_sub_delay_ms: f64,
    pub global_audio_delay_ms: f64,
    pub loading_media_label: Option<String>,
    pub canonical_media_url: Option<String>,
    pub origin_media_url: Option<String>,
    pub active_media_is_live: bool,
    pub last_non_fullscreen_bounds: Option<WindowBounds>,
    pub inspector_open: bool,
    pub inspector_tab: String,
    pub ab_loop: AbLoopState,
    pub attached_game: Option<GameProcessInfo>,
    pub fallback_error: Option<String>,
    pub last_error: Option<String>,
    pub active_youtube_id: Option<String>,
    pub hud_visible: bool,
    pub playback_backend: PlaybackBackend,
    pub exclude_from_capture: bool,
    pub screen_share_mode: bool,
    pub web_player_url: Option<String>,
    pub web_player_payload: Option<OpenMediaPayload>,
    pub stremio_context: Option<StremioSeriesContextDto>,
    pub active_binge_group: Option<String>,
    pub active_player: Option<StremioPlayerPreference>,
    pub pending_addon_playback: Option<PendingAddonPlayback>,
    pub stremio_player_fallback: Option<StremioPlayerFallbackDto>,
    pub last_episode_streams: Option<((String, u32, u32), Vec<StremioAddonStream>)>,
    pub failed_stream_keys: Vec<String>,
    pub failed_stream_target: Option<(String, u32, u32)>,
    pub preferred_sub_lang: Option<String>,
    pub available_subtitles: Vec<AvailableSubtitleDto>,
    pub available_audio_tracks: Vec<AvailableAudioTrackDto>,
    pub available_audio_headers: BTreeMap<String, String>,
    pub available_audio_track_headers: HashMap<String, BTreeMap<String, String>>,
    pub track_session: ActiveTrackSession,
    pub auto_restore_last_media: bool,
}

impl Default for OverlayRuntimeState {
    fn default() -> Self {
        Self {
            window_mode: WindowMode::Overlay,
            opacity: 1.0,
            always_on_top: true,
            hold_boost_multiplier: DEFAULT_HOLD_BOOST_MULTIPLIER,
            buffer_preset: BufferPreset::default(),
            modifiers: VideoModifiers::default(),
            base_global_modifiers: VideoModifiers::default(),
            active_profile_id: None,
            active_profile_modifiers: None,
            active_queue_item_id: None,
            queue_auto_advance: true,
            queue_play_in_flight_id: None,
            queue_last_started: None,
            watch_together_display_name: None,
            watch_together_relay_url: None,
            last_window_height_px: 0,
            last_effective_sub_scale: None,
            global_sub_delay_ms: 0.0,
            global_audio_delay_ms: 0.0,
            loading_media_label: None,
            canonical_media_url: None,
            origin_media_url: None,
            active_media_is_live: false,
            last_non_fullscreen_bounds: None,
            inspector_open: false,
            inspector_tab: "speed".to_string(),
            ab_loop: AbLoopState::default(),
            attached_game: None,
            fallback_error: None,
            last_error: None,
            active_youtube_id: None,
            hud_visible: true,
            playback_backend: PlaybackBackend::Mpv,
            exclude_from_capture: false,
            screen_share_mode: false,
            web_player_url: None,
            web_player_payload: None,
            stremio_context: None,
            active_binge_group: None,
            active_player: None,
            pending_addon_playback: None,
            stremio_player_fallback: None,
            last_episode_streams: None,
            failed_stream_keys: Vec::new(),
            failed_stream_target: None,
            preferred_sub_lang: None,
            available_subtitles: Vec::new(),
            available_audio_tracks: Vec::new(),
            available_audio_headers: BTreeMap::new(),
            available_audio_track_headers: HashMap::new(),
            track_session: ActiveTrackSession::default(),
            auto_restore_last_media: false,
        }
    }
}

/// Lightweight startup phase timer emitting structured `tracing::info!` spans
/// and optional `FLOATPLAY_BENCH_STARTUP=1` JSON timing lines to stderr.
#[derive(Debug, Clone)]
pub struct StartupTimer {
    start: Instant,
    phases: Arc<Mutex<Vec<(&'static str, f64)>>>,
}

impl Default for StartupTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl StartupTimer {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
            phases: Arc::new(Mutex::new(Vec::with_capacity(12))),
        }
    }

    pub fn elapsed_ms(&self) -> f64 {
        self.start.elapsed().as_secs_f64() * 1000.0
    }

    pub fn mark(&self, phase: &'static str) -> f64 {
        let ms = self.elapsed_ms();
        if let Ok(mut guard) = self.phases.lock() {
            if let Some(existing) = guard.iter_mut().find(|(k, _)| *k == phase) {
                existing.1 = ms;
            } else {
                guard.push((phase, ms));
            }
        }
        ms
    }

    pub fn snapshot(&self) -> Vec<(&'static str, f64)> {
        self.phases.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn emit_summary(&self, stage: &str) {
        let snapshot = self.snapshot();
        let total_ms = self.elapsed_ms();
        tracing::info!(
            stage,
            total_ms = format_args!("{total_ms:.2}"),
            ?snapshot,
            "FloatPlay startup timing"
        );
        if std::env::var("FLOATPLAY_BENCH_STARTUP").as_deref() == Ok("1") {
            let mut map = serde_json::Map::new();
            map.insert(
                "event".to_string(),
                serde_json::Value::String("floatplay_startup".to_string()),
            );
            map.insert(
                "stage".to_string(),
                serde_json::Value::String(stage.to_string()),
            );
            map.insert(
                "totalMs".to_string(),
                serde_json::Value::from((total_ms * 100.0).round() / 100.0),
            );
            for (k, v) in snapshot {
                map.insert(
                    k.to_string(),
                    serde_json::Value::from((v * 100.0).round() / 100.0),
                );
            }
            eprintln!("{}", serde_json::Value::Object(map));
        }
    }
}

/// Shared Tauri v2 desktop application state.
pub struct AppState {
    pub engine: Arc<dyn MediaEngine>,
    pub app_data_dir: PathBuf,
    pub shader_dir: PathBuf,
    pub http_client: reqwest::Client,
    pub startup_timer: StartupTimer,
    pub overlay_host: Mutex<Box<dyn OverlayHost>>,
    pub game_hook: Mutex<Box<dyn GameHookBackend>>,
    pub game_hook_config: GameHookConfig,
    pub game_watch_seq: AtomicU64,
    pub silence_skipper: Mutex<SilenceSkipper>,
    pub segment_tracker: Mutex<SegmentSkipTracker>,
    pub skip_prefs: RwLock<SkipPreferences>,
    pub profile_store: AsyncMutex<ProfileStore>,
    pub profile_store_write_lock: AsyncMutex<()>,
    pub auth_store: OriginAuthStore,
    pub ytdlp: Arc<YtDlpManager>,
    pub trakt_client: Option<TraktClient>,
    pub trakt_token: RwLock<Option<TraktToken>>,
    pub trakt_username: RwLock<Option<String>>,
    pub stremio_subs: StremioOpenSubtitlesClient,
    pub stremio_api: StremioApiClient,
    pub stremio_local: StremioLocalServerClient,
    pub stremio_account_addons: RwLock<Vec<StremioAddonDescriptor>>,
    pub stremio_custom_addons: RwLock<HashMap<String, StremioAddonDescriptor>>,
    pub stremio_enrich_seq: AtomicU64,
    pub opensubs_rest: OpenSubtitlesRestClient,
    pub sponsorblock: SponsorBlockClient,
    pub aniskip: AniSkipClient,
    pub introdb: IntroDbClient,
    pub cinemeta: CinemetaClient,
    pub overlay: RwLock<OverlayRuntimeState>,
    pub prefs_save_tx: watch::Sender<u64>,
    pub rpc_events_tx: broadcast::Sender<RpcEvent>,
    pub rpc_server: AsyncMutex<Option<RpcServerHandle>>,
    pub last_resume_saved_sec: Mutex<f64>,
    pub last_stremio_sync_at: Mutex<Option<Instant>>,
    pub system_sub_lang: String,
    pub subtitle_cache_dir: PathBuf,
    pub addon_resolve_lock: AsyncMutex<()>,
    pub episode_streams_cache: Mutex<EpisodeStreamsCache>,
    pub cinemeta_meta_cache: Mutex<CinemetaMetaCache>,
    pub queue_enrich_http_sem: Arc<tokio::sync::Semaphore>,
    pub queue_enrich_ytdlp_sem: Arc<tokio::sync::Semaphore>,
    pub queue_enrich_in_flight: Arc<Mutex<HashSet<String>>>,
    pub next_episode_prefetched_key: Mutex<Option<String>>,
    pub stremio_addons_disk_loaded: Mutex<Option<String>>,
    pub stremio_swr_refresh_in_flight: AtomicBool,
    pub active_resume: Mutex<Option<ActiveResumeSnapshot>>,
    pub shutting_down: AtomicBool,
    pub explicit_media_open: AtomicBool,
    pub pending_mpv_close_events: AtomicUsize,
    pub media_open_seq: AtomicU64,
    pub watch_together: Arc<crate::watch_together::WatchTogetherController>,
    pub watch_together_adapter: Arc<DeferredWatchTogetherAdapter>,
}

/// Late-bound [`crate::watch_together::WatchTogetherHostAdapter`] allowing `AppState::new` to
/// construct [`crate::watch_together::WatchTogetherController`] without circular `Arc` setup.
pub struct DeferredWatchTogetherAdapter {
    inner: RwLock<Option<Arc<dyn crate::watch_together::WatchTogetherHostAdapter>>>,
}

impl DeferredWatchTogetherAdapter {
    pub fn unbound() -> Self {
        Self {
            inner: RwLock::new(None),
        }
    }

    pub fn bind(&self, adapter: Arc<dyn crate::watch_together::WatchTogetherHostAdapter>) {
        if let Ok(mut guard) = self.inner.write() {
            *guard = Some(adapter);
        }
    }

    fn current(&self) -> Option<Arc<dyn crate::watch_together::WatchTogetherHostAdapter>> {
        self.inner.read().ok().and_then(|g| g.clone())
    }
}

#[async_trait::async_trait]
impl crate::watch_together::WatchTogetherHostAdapter for DeferredWatchTogetherAdapter {
    async fn snapshot_playback(&self) -> PlaybackState {
        if let Some(a) = self.current() {
            a.snapshot_playback().await
        } else {
            PlaybackState::default()
        }
    }

    async fn current_media_identity(
        &self,
    ) -> Option<local_rpc::watch_together::WatchTogetherMedia> {
        match self.current() {
            Some(a) => a.current_media_identity().await,
            None => None,
        }
    }

    async fn apply_remote_paused(&self, paused: bool) -> Result<(), String> {
        match self.current() {
            Some(a) => a.apply_remote_paused(paused).await,
            None => Ok(()),
        }
    }

    async fn apply_remote_seek(&self, target_sec: f64) -> Result<(), String> {
        match self.current() {
            Some(a) => a.apply_remote_seek(target_sec).await,
            None => Ok(()),
        }
    }

    async fn apply_remote_effective_speed(&self, effective_speed: f64) -> Result<(), String> {
        match self.current() {
            Some(a) => a.apply_remote_effective_speed(effective_speed).await,
            None => Ok(()),
        }
    }

    async fn apply_remote_base_speed(&self, speed: f64) -> Result<(), String> {
        match self.current() {
            Some(a) => a.apply_remote_base_speed(speed).await,
            None => Ok(()),
        }
    }

    async fn restore_local_effective_speed(&self) -> Result<(), String> {
        match self.current() {
            Some(a) => a.restore_local_effective_speed().await,
            None => Ok(()),
        }
    }

    async fn open_remote_media(
        &self,
        media: &local_rpc::watch_together::WatchTogetherMedia,
        start_time_sec: f64,
    ) -> Result<crate::watch_together::MediaOpenOutcome, String> {
        match self.current() {
            Some(a) => a.open_remote_media(media, start_time_sec).await,
            None => Ok(crate::watch_together::MediaOpenOutcome::Mismatch {
                message: "Watch-Together adapter not bound.".to_string(),
                suggested_file_name: None,
            }),
        }
    }

    fn emit_state(&self, state: crate::watch_together::WatchTogetherStateDto) {
        if let Some(a) = self.current() {
            a.emit_state(state);
        }
    }

    fn persist_settings(&self, display_name: Option<String>, custom_relay_url: Option<String>) {
        if let Some(a) = self.current() {
            a.persist_settings(display_name, custom_relay_url);
        }
    }
}

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        engine: Arc<dyn MediaEngine>,
        app_data_dir: PathBuf,
        shader_dir: PathBuf,
        overlay_host: Box<dyn OverlayHost>,
        game_hook: Box<dyn GameHookBackend>,
        profile_store: ProfileStore,
        auth_store: OriginAuthStore,
        ytdlp: Arc<YtDlpManager>,
        fallback_error: Option<String>,
    ) -> anyhow::Result<Self> {
        let http_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(15))
            .pool_max_idle_per_host(8)
            .tcp_nodelay(true)
            .user_agent(format!("FloatPlay/{}", env!("CARGO_PKG_VERSION")))
            .build()?;
        let (rpc_events_tx, _) = broadcast::channel(256);

        let trakt_client = match (
            std::env::var("FLOATPLAY_TRAKT_CLIENT_ID").ok(),
            std::env::var("FLOATPLAY_TRAKT_CLIENT_SECRET").ok(),
        ) {
            (Some(cid), Some(csec)) if !cid.trim().is_empty() && !csec.trim().is_empty() => Some(
                TraktClient::with_client(http_client.clone(), TraktConfig::new(cid, csec)),
            ),
            _ => None,
        };

        let mut os_rest_cfg = OpenSubtitlesRestConfig::default();
        if let Ok(api_key) = std::env::var("FLOATPLAY_OPENSUBTITLES_API_KEY") {
            if !api_key.trim().is_empty() {
                os_rest_cfg = os_rest_cfg.with_api_key(api_key);
            }
        }
        let opensubs_rest = OpenSubtitlesRestClient::with_client(http_client.clone(), os_rest_cfg);
        let stremio_subs = StremioOpenSubtitlesClient::with_client(http_client.clone());
        let stremio_api = StremioApiClient::with_client(http_client.clone());
        let stremio_local = StremioLocalServerClient::with_client(http_client.clone());
        let sponsorblock = SponsorBlockClient::with_client(http_client.clone());
        let aniskip = AniSkipClient::with_client(http_client.clone());
        let introdb = IntroDbClient::with_client(http_client.clone());
        let cinemeta = CinemetaClient::with_client(http_client.clone());

        let saved_prefs = profile_store.preferences().sanitized_for_restore();
        let skip_prefs = SkipPreferences::from(&saved_prefs.skip_prefs);
        let mut tracker = SegmentSkipTracker::default();
        tracker.set_auto_skip_categories(skip_prefs.auto_skip_categories.iter().copied());

        let mut silence_skipper = SilenceSkipper::new(saved_prefs.modifiers.silence_skip);
        silence_skipper.set_base_speed(saved_prefs.modifiers.speed);
        silence_skipper.set_hold_boost_multiplier(saved_prefs.hold_boost_multiplier);

        let mut dll_search_paths = vec![app_data_dir.join("bin")];
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                dll_search_paths.push(dir.to_path_buf());
                dll_search_paths.push(dir.join("resources"));
            }
        }

        let system_sub_lang = detect_system_subtitle_lang();
        let subtitle_cache_dir = app_data_dir.join("subtitle-cache");
        let watch_together_adapter = Arc::new(DeferredWatchTogetherAdapter::unbound());
        let watch_together = Arc::new(crate::watch_together::WatchTogetherController::new(
            Arc::clone(&watch_together_adapter)
                as Arc<dyn crate::watch_together::WatchTogetherHostAdapter>,
            saved_prefs.watch_together_display_name.clone(),
            saved_prefs.watch_together_relay_url.clone(),
        ));

        let overlay = OverlayRuntimeState {
            window_mode: saved_prefs.window_mode,
            opacity: saved_prefs.opacity,
            always_on_top: saved_prefs.always_on_top,
            hold_boost_multiplier: saved_prefs.hold_boost_multiplier,
            buffer_preset: saved_prefs.buffer_preset,
            modifiers: saved_prefs.modifiers.clone(),
            base_global_modifiers: saved_prefs.modifiers.clone(),
            queue_auto_advance: saved_prefs.queue_auto_advance,
            watch_together_display_name: saved_prefs.watch_together_display_name.clone(),
            watch_together_relay_url: saved_prefs.watch_together_relay_url.clone(),
            last_window_height_px: saved_prefs.window_bounds.map(|b| b.height).unwrap_or(0),
            global_sub_delay_ms: saved_prefs.modifiers.sub_delay_ms,
            global_audio_delay_ms: saved_prefs.modifiers.audio.delay_ms,
            last_non_fullscreen_bounds: saved_prefs.window_bounds,
            fallback_error,
            exclude_from_capture: profile_store.exclude_from_capture(),
            preferred_sub_lang: saved_prefs.preferred_sub_lang.clone(),
            auto_restore_last_media: saved_prefs.auto_restore_last_media,
            ..OverlayRuntimeState::default()
        };
        let (prefs_save_tx, _) = watch::channel(0u64);

        Ok(Self {
            engine,
            app_data_dir,
            shader_dir,
            http_client,
            startup_timer: StartupTimer::new(),
            overlay_host: Mutex::new(overlay_host),
            game_hook: Mutex::new(game_hook),
            game_hook_config: GameHookConfig {
                dll_search_paths,
                ..GameHookConfig::default()
            },
            game_watch_seq: AtomicU64::new(0),
            silence_skipper: Mutex::new(silence_skipper),
            segment_tracker: Mutex::new(tracker),
            skip_prefs: RwLock::new(skip_prefs),
            profile_store: AsyncMutex::new(profile_store),
            profile_store_write_lock: AsyncMutex::new(()),
            auth_store,
            ytdlp,
            trakt_client,
            trakt_token: RwLock::new(None),
            trakt_username: RwLock::new(None),
            stremio_subs,
            stremio_api,
            stremio_local,
            stremio_account_addons: RwLock::new(Vec::new()),
            stremio_custom_addons: RwLock::new(HashMap::new()),
            stremio_enrich_seq: AtomicU64::new(0),
            opensubs_rest,
            sponsorblock,
            aniskip,
            introdb,
            cinemeta,
            overlay: RwLock::new(overlay),
            prefs_save_tx,
            rpc_events_tx,
            rpc_server: AsyncMutex::new(None),
            last_resume_saved_sec: Mutex::new(0.0),
            last_stremio_sync_at: Mutex::new(None),
            system_sub_lang,
            subtitle_cache_dir,
            addon_resolve_lock: AsyncMutex::new(()),
            episode_streams_cache: Mutex::new(EpisodeStreamsCache::default()),
            cinemeta_meta_cache: Mutex::new(CinemetaMetaCache::default()),
            queue_enrich_http_sem: Arc::new(tokio::sync::Semaphore::new(
                QUEUE_ENRICH_HTTP_CONCURRENCY,
            )),
            queue_enrich_ytdlp_sem: Arc::new(tokio::sync::Semaphore::new(
                QUEUE_ENRICH_YTDLP_CONCURRENCY,
            )),
            queue_enrich_in_flight: Arc::new(Mutex::new(HashSet::new())),
            next_episode_prefetched_key: Mutex::new(None),
            stremio_addons_disk_loaded: Mutex::new(None),
            stremio_swr_refresh_in_flight: AtomicBool::new(false),
            active_resume: Mutex::new(None),
            shutting_down: AtomicBool::new(false),
            explicit_media_open: AtomicBool::new(false),
            pending_mpv_close_events: AtomicUsize::new(0),
            media_open_seq: AtomicU64::new(0),
            watch_together,
            watch_together_adapter,
        })
    }

    pub fn with_startup_timer(mut self, timer: StartupTimer) -> Self {
        self.startup_timer = timer;
        self
    }

    /// Attempts to decrement `pending_mpv_close_events` by 1, returning `true` if a pending
    /// expected close event was consumed.
    pub fn try_consume_pending_mpv_close_event(&self) -> bool {
        let mut current = self.pending_mpv_close_events.load(Ordering::Acquire);
        while current > 0 {
            match self.pending_mpv_close_events.compare_exchange_weak(
                current,
                current - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
        false
    }

    /// Stops `mpv` playback while suppressing the synthetic asynchronous `EngineEvent::Closed`
    /// echo when the caller has already handled resume flushing and `RpcEvent::Closed` emission.
    pub async fn close_mpv_engine_suppressing_closed_event(&self) -> Result<(), String> {
        self.pending_mpv_close_events.fetch_add(1, Ordering::AcqRel);
        if let Err(err) = self.engine.close_media().await {
            let _ = self.try_consume_pending_mpv_close_event();
            return Err(err.to_string());
        }
        Ok(())
    }

    /// Combines engine [`PlaybackState`] with host-managed window mode, opacity,
    /// skip segments, A-B loop, attached game, and any fallback/error message.
    pub async fn compose_playback_state(&self) -> PlaybackState {
        let state = self.engine.state().await;
        self.merge_host_fields(state)
    }

    /// Returns a clone of `state` tailored for external `local-rpc` clients, replacing transient
    /// proxy/`googlevideo.com` stream URLs with the canonical page URL (`origin_media_url`) so
    /// browser extensions can match active YouTube videos cleanly.
    pub fn rpc_playback_state(&self, mut state: PlaybackState) -> PlaybackState {
        let origin_url = self
            .overlay
            .read()
            .ok()
            .and_then(|ov| ov.origin_media_url.clone())
            .or_else(|| {
                self.active_resume
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|r| r.origin_url.clone()))
            })
            .map(|u| canonicalize_resume_url(&u))
            .filter(|u| !u.is_empty() && !is_ephemeral_stream_url(u));
        if let (Some(origin), Some(ref mut media)) = (origin_url, &mut state.media) {
            if is_ephemeral_stream_url(&media.url) {
                media.url = origin;
            }
        }
        state
    }

    /// Applies host-managed fields onto an existing [`PlaybackState`] snapshot.
    pub fn merge_host_fields(&self, mut state: PlaybackState) -> PlaybackState {
        if let Ok(ov) = self.overlay.read() {
            state.window_mode = ov.window_mode;
            state.opacity = ov.opacity;
            state.ab_loop = ov.ab_loop;
            state.attached_game = ov.attached_game.clone();
            state.playback_backend = ov.playback_backend;
            state.exclude_from_capture = ov.exclude_from_capture;
            state.screen_share_mode = ov.screen_share_mode;
            if let Some(ref label) = ov.loading_media_label {
                state.loading = true;
                state.idle = false;
                if state.media.is_none() {
                    state.media = Some(OpenMediaPayload {
                        url: label.clone(),
                        title: Some(label.clone()),
                        ..Default::default()
                    });
                }
            }
            if ov.playback_backend == PlaybackBackend::Webview {
                state.idle = false;
                if let Some(ref web_payload) = ov.web_player_payload {
                    state.media = Some(web_payload.clone());
                }
            }
            if state.error.is_none() {
                state.error = ov.last_error.clone().or_else(|| ov.fallback_error.clone());
            }
        }
        if let Ok(tracker) = self.segment_tracker.lock() {
            state.skip_segments = tracker.segments().to_vec();
        }
        state
    }

    /// Subscribes to debounced preference save notifications.
    pub fn subscribe_prefs_save(&self) -> watch::Receiver<u64> {
        self.prefs_save_tx.subscribe()
    }

    /// Captures a consistent snapshot of persistent user preferences from runtime state.
    pub fn snapshot_user_preferences(&self) -> UserPreferences {
        let skip_prefs = self
            .skip_prefs
            .read()
            .map(|s| PersistedSkipPreferences::from(&*s))
            .unwrap_or_default();

        if let Ok(ov) = self.overlay.read() {
            let mut modifiers = if ov.active_profile_id.is_some() {
                ov.base_global_modifiers.clone()
            } else {
                ov.modifiers.clone()
            };
            if ov.track_session.is_stremio_tracked {
                modifiers.sub_delay_ms = ov.global_sub_delay_ms;
                modifiers.audio.delay_ms = ov.global_audio_delay_ms;
            }
            UserPreferences {
                window_bounds: ov.last_non_fullscreen_bounds,
                window_mode: ov.window_mode,
                always_on_top: ov.always_on_top,
                opacity: ov.opacity,
                modifiers,
                hold_boost_multiplier: ov.hold_boost_multiplier,
                skip_prefs,
                buffer_preset: ov.buffer_preset,
                preferred_sub_lang: ov.preferred_sub_lang.clone(),
                auto_restore_last_media: ov.auto_restore_last_media,
                queue_auto_advance: ov.queue_auto_advance,
                watch_together_display_name: ov.watch_together_display_name.clone(),
                watch_together_relay_url: ov.watch_together_relay_url.clone(),
            }
        } else {
            UserPreferences {
                skip_prefs,
                ..UserPreferences::default()
            }
        }
    }

    /// Builds the frontend [`UserPreferencesDto`] from current runtime state.
    pub fn user_preferences_dto(&self) -> UserPreferencesDto {
        let (
            always_on_top,
            hold_boost_multiplier,
            buffer_preset,
            preferred_sub_lang,
            auto_restore_last_media,
        ) = self
            .overlay
            .read()
            .map(|ov| {
                (
                    ov.always_on_top,
                    ov.hold_boost_multiplier,
                    ov.buffer_preset,
                    ov.preferred_sub_lang
                        .clone()
                        .unwrap_or_else(|| "system".to_string()),
                    ov.auto_restore_last_media,
                )
            })
            .unwrap_or((
                true,
                DEFAULT_HOLD_BOOST_MULTIPLIER,
                BufferPreset::Balanced,
                "system".to_string(),
                false,
            ));
        let skip_prefs = self
            .skip_prefs
            .read()
            .map(|s| s.clone())
            .unwrap_or_default();
        UserPreferencesDto {
            always_on_top,
            hold_boost_multiplier,
            skip_prefs,
            buffer_preset,
            preferred_sub_lang,
            system_sub_lang: self.system_sub_lang.clone(),
            auto_restore_last_media,
        }
    }

    /// Returns the effective subtitle language code (`"off"`, `"en"`, `"pt-br"`, etc.),
    /// resolving `"system"` / `None` to [`Self::system_sub_lang`].
    pub fn effective_sub_lang(&self) -> String {
        let raw = self
            .overlay
            .read()
            .ok()
            .and_then(|ov| ov.preferred_sub_lang.clone());
        match raw.as_deref().map(normalize_sub_lang_code) {
            Some(ref norm) if !norm.is_empty() && norm != "system" => norm.clone(),
            _ => self.system_sub_lang.clone(),
        }
    }

    /// Marks user preferences dirty so the background persistence loop writes them after debounce.
    pub fn mark_preferences_dirty(&self) {
        self.prefs_save_tx.send_modify(|seq| {
            *seq = seq.wrapping_add(1);
        });
    }

    /// Serializes `profile_store` disk writes so older background snapshots cannot
    /// overwrite newer ones, without holding `profile_store` across disk I/O.
    /// Always acquires `profile_store_write_lock` before `profile_store`.
    pub async fn persist_profile_store_async(&self) -> anyhow::Result<()> {
        let _write_guard = self.profile_store_write_lock.lock().await;
        let (save_path, save_bytes) = {
            let store = self.profile_store.lock().await;
            store.prepare_save_bytes()?
        };
        media_intel::write_snapshot_bytes_async(save_path, save_bytes).await?;
        Ok(())
    }

    /// Acquires `profile_store_write_lock` synchronously from shutdown handlers to avoid
    /// racing an in-flight background write, without panicking on a `current_thread` runtime.
    pub fn try_or_lock_profile_store_write_sync(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        match self.profile_store_write_lock.try_lock() {
            Ok(guard) => Some(guard),
            Err(_) => match tokio::runtime::Handle::try_current() {
                Ok(handle)
                    if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread =>
                {
                    Some(tokio::task::block_in_place(|| {
                        handle.block_on(self.profile_store_write_lock.lock())
                    }))
                }
                Ok(_) => None,
                Err(_) => Some(self.profile_store_write_lock.blocking_lock()),
            },
        }
    }

    /// Asynchronously persists the latest [`UserPreferences`] snapshot via `profile_store`.
    pub async fn save_preferences_async(&self) -> anyhow::Result<()> {
        let prefs = self.snapshot_user_preferences();
        {
            let mut store = self.profile_store.lock().await;
            store.set_preferences(prefs);
        }
        self.persist_profile_store_async().await
    }

    /// Acquires `profile_store` synchronously from shutdown/close handlers, yielding across
    /// Tokio's `block_in_place` when invoked inside a multi-threaded runtime worker.
    pub fn lock_profile_store_sync(&self) -> tokio::sync::MutexGuard<'_, ProfileStore> {
        match self.profile_store.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    tokio::task::block_in_place(|| handle.block_on(self.profile_store.lock()))
                } else {
                    self.profile_store.blocking_lock()
                }
            }
        }
    }

    /// Synchronously flushes the latest [`UserPreferences`] snapshot to disk.
    pub fn save_preferences_now(&self) -> anyhow::Result<()> {
        let prefs = self.snapshot_user_preferences();
        let _write_guard = self.try_or_lock_profile_store_write_sync();
        let mut store = self.lock_profile_store_sync();
        store.set_preferences(prefs);
        store.save()?;
        Ok(())
    }

    /// Computes canonical `mediaKey` for the currently loaded media, if any.
    pub async fn active_media_key(&self) -> Option<String> {
        let state = self.engine.state().await;
        let origin_override = self
            .overlay
            .read()
            .ok()
            .and_then(|ov| ov.origin_media_url.clone())
            .filter(|u| !u.trim().is_empty() && !is_ephemeral_stream_url(u));
        state.media.as_ref().map(|m| {
            let url = if is_ephemeral_stream_url(&m.url) {
                origin_override.as_deref().unwrap_or(&m.url)
            } else {
                &m.url
            };
            compute_media_key(m.imdb_id.as_deref(), m.season, m.episode, url)
        })
    }

    /// Lists bookmarks for the active media (or all bookmarks when idle).
    pub async fn active_bookmarks(&self) -> Vec<Bookmark> {
        let key = self.active_media_key().await;
        let store = self.profile_store.lock().await;
        match key {
            Some(ref k) => store.bookmarks_for_media(k).into_iter().cloned().collect(),
            None => store.snapshot().bookmarks.clone(),
        }
    }

    /// Broadcasts an [`RpcEvent`] to connected WebSocket clients.
    pub fn broadcast_rpc(&self, event: RpcEvent) {
        let _ = self.rpc_events_tx.send(event);
    }

    /// Bumps and returns the monotonic Stremio enrichment sequence counter to invalidate in-flight tasks.
    pub fn bump_stremio_enrich_seq(&self) -> u64 {
        self.stremio_enrich_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Returns the current Stremio enrichment sequence counter.
    pub fn current_stremio_enrich_seq(&self) -> u64 {
        self.stremio_enrich_seq.load(Ordering::SeqCst)
    }

    /// Bumps and returns the monotonic attached-game watcher sequence counter.
    pub fn bump_game_watch_seq(&self) -> u64 {
        self.game_watch_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Returns the current attached-game watcher sequence counter.
    pub fn current_game_watch_seq(&self) -> u64 {
        self.game_watch_seq.load(Ordering::SeqCst)
    }
}

/// Creates a default headless/cross-platform [`NoopOverlayHost`] fallback.
pub fn noop_overlay_host() -> Box<dyn OverlayHost> {
    Box::new(NoopOverlayHost::default())
}

/// Converts [`mpv_bridge::WindowMode`] to [`overlay_win32::WindowMode`].
pub fn to_overlay_window_mode(mode: WindowMode) -> OverlayWindowMode {
    match mode {
        WindowMode::Overlay => OverlayWindowMode::Overlay,
        WindowMode::Standard => OverlayWindowMode::Standard,
        WindowMode::Fullscreen => OverlayWindowMode::Fullscreen,
        WindowMode::GameHook => OverlayWindowMode::GameHook,
    }
}

/// Converts [`overlay_win32::GraphicsApi`] to [`mpv_bridge::GraphicsApi`].
pub fn to_mpv_graphics_api(api: OverlayGraphicsApi) -> MpvGraphicsApi {
    match api {
        OverlayGraphicsApi::Dx9 => MpvGraphicsApi::Dx9,
        OverlayGraphicsApi::Dx11 => MpvGraphicsApi::Dx11,
        OverlayGraphicsApi::Dx12 => MpvGraphicsApi::Dx12,
        OverlayGraphicsApi::Opengl => MpvGraphicsApi::Opengl,
        OverlayGraphicsApi::Vulkan => MpvGraphicsApi::Vulkan,
        OverlayGraphicsApi::Unknown => MpvGraphicsApi::Unknown,
    }
}

/// Converts an [`overlay_win32::GameCandidate`] into protocol [`mpv_bridge::GameProcessInfo`].
pub fn candidate_to_game_info(candidate: &GameCandidate) -> GameProcessInfo {
    GameProcessInfo {
        pid: candidate.pid,
        exe_name: candidate.exe_name.clone(),
        window_title: candidate.window_title.clone(),
        graphics_api: Some(to_mpv_graphics_api(candidate.graphics_api)),
        is_fullscreen: Some(candidate.is_fullscreen),
        blocked_by_anti_cheat: candidate.blocked_by_anti_cheat,
        anti_cheat_reason: candidate.anti_cheat_reason.clone(),
        attached: Some(candidate.attached),
    }
}
