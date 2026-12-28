//! Platform-agnostic media intelligence: silence skipper, skip segments,
//! Stremio playlists, OpenSubtitles hashing/lookup, Trakt sync, and profiles.

pub mod profiles;
pub mod segments;
pub mod silence_skipper;
pub mod stremio;
pub mod stremio_api;
pub mod sub_search;
pub mod subtitles;
pub mod track_prefs;
pub mod trakt;

use thiserror::Error;

pub use profiles::{
    canonicalize_resume_url, clean_noisy_tab_title, compute_media_key, extract_domain_from_url,
    extract_youtube_video_id, generate_id, is_ephemeral_stream_url, load_stremio_addons_cache,
    load_stremio_addons_cache_async, normalize_profile_key, normalize_stremio_addon_url,
    now_rfc3339, save_stremio_addons_cache, save_stremio_addons_cache_async,
    store_path_in_app_data, stremio_addons_cache_path, title_needs_enrichment,
    write_snapshot_bytes_async, Bookmark, ContextProfile, ContextProfileKeyType,
    PersistedSkipPreferences, ProfileStore, QueueItem, ResumeEntry, StoreSnapshot,
    StremioAddonsDiskCache, UserPreferences, WindowBounds, DEFAULT_RECENT_RESUMES_LIMIT,
    MAX_RESUME_ENTRIES, STORE_FILE_NAME, STORE_SCHEMA_VERSION, STREMIO_ADDONS_CACHE_FILE_NAME,
};
pub use segments::{
    aniskip_label, chapters_to_skip_segments, merge_and_sort_segments, sponsorblock_label,
    AniSkipClient, IntroDbClient, SegmentSkipTracker, SkipAction, SponsorBlockClient, UndoableSkip,
    ANISKIP_BASE_URL, ARM_BASE_URL, DEFAULT_UNDO_WINDOW, INTRODB_BASE_URL, JIKAN_BASE_URL,
    SPONSORBLOCK_BASE_URL,
};
pub use silence_skipper::{
    parse_silencedetect_line, SilenceDetectEvent, SilenceSkipper, SilenceSkipperState,
    SpeedTransition, DEFAULT_HOLD_BOOST_MULTIPLIER, DEFAULT_SPEECH_RETURN_GUARD,
};
pub use stremio::{
    extract_imdb_id, extract_stream_url_hints, is_hls_media_playlist, parse_release_info,
    parse_stremio_local_url, parse_stremio_m3u, parse_stremio_m3u_payloads, parse_stremio_video_id,
    CinemetaClient, CinemetaEpisode, CinemetaMediaType, CinemetaMeta, CinemetaSeriesMeta,
    CinemetaVideo, ReleaseInfo, StreamUrlHints, StremioPlaylistItem, CINEMETA_BASE_URL,
    STREMIO_STREAM_PORT,
};
pub use stremio_api::{
    compute_player_signature, compute_stream_key, match_stream_for_player_path,
    StremioAddonDescriptor, StremioAddonManifest, StremioAddonQueryReport, StremioAddonResource,
    StremioAddonStream, StremioApiClient, StremioLibraryItem, StremioLibraryItemState,
    StremioLocalServerClient, StremioPlayerPreference, StremioSession, StremioTorrentFile,
    StremioTorrentStats, ADDON_META_TIMEOUT, ADDON_QUERY_TIMEOUT, STREMIO_API_BASE_URL,
    STREMIO_LOCAL_BASE_URL,
};
pub use sub_search::{
    clean_subtitle_cue_text, decode_subtitle_bytes_to_utf8, parse_subtitle_cues,
    search_subtitle_cues, SubtitleCue, SubtitleSearchHit, SubtitleSearchResult,
    MAX_SUBTITLE_SEARCH_HITS,
};
pub use subtitles::{
    compute_hash_for_url_fast, compute_opensubtitles_hash, compute_opensubtitles_hash_file,
    compute_opensubtitles_hash_file_sync, compute_opensubtitles_hash_http,
    detect_system_subtitle_lang, fetch_subtitles_from_addons, is_local_stremio_stream_url,
    normalize_lang_code, normalize_sub_lang_code, rank_subtitles, select_best_subtitle,
    OpenSubtitlesDownloadResponse, OpenSubtitlesRestClient, OpenSubtitlesRestConfig,
    OpenSubtitlesSearchQuery, StremioOpenSubtitlesClient, StremioSubtitleQuery, SubtitleCandidate,
    SubtitleSourceKind, OPENSUBTITLES_HASH_CHUNK_BYTES, OPENSUBTITLES_REST_BASE_URL,
    STREMIO_OPENSUBTITLES_V3_BASE_URL,
};
pub use track_prefs::{
    compute_stremio_item_scope_key, compute_stremio_title_scope_key,
    external_sub_ref_compatible_with_pref, extract_stremio_title_id, infer_effective_lang,
    is_commentary_audio, is_forced_subtitle, is_hearing_impaired_subtitle, match_audio_track,
    match_embedded_subtitle_track, merge_effective_track_prefs, normalize_media_lang,
    normalize_stremio_title_id, normalize_track_scope_key, score_external_subtitle_for_pref,
    title_indicates_pt_br, title_indicates_pt_pt, AudioTrackPreference,
    EffectiveMediaTrackPreferences, ExternalSubtitleDescriptor, ExternalSubtitleRef,
    MediaTrackPreferenceEntry, SubtitlePreferenceMode, SubtitleTrackPreference, AUDIO_DELAY_MAX_MS,
    AUDIO_DELAY_MIN_MS, MAX_MEDIA_TRACK_PREF_ENTRIES, SUB_DELAY_MAX_MS, SUB_DELAY_MIN_MS,
};
pub use trakt::{
    compute_progress_percent, progress_percent_to_seconds, ScrobbleAction, TraktClient,
    TraktConfig, TraktDeviceCodeResponse, TraktDevicePollOutcome, TraktEpisode, TraktIds,
    TraktMediaTarget, TraktMovie, TraktPlaybackItem, TraktScrobbleResponse, TraktShow, TraktToken,
    TRAKT_API_BASE_URL, TRAKT_API_VERSION,
};

/// Crate-wide result alias using [`MediaIntelError`].
pub type Result<T> = std::result::Result<T, MediaIntelError>;

/// Unified error type for `media-intel` operations.
#[derive(Debug, Error)]
pub enum MediaIntelError {
    #[error("mpv engine error: {0}")]
    Engine(#[from] mpv_bridge::EngineError),

    #[error("HTTP request error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("HTTP status {status} from {url}: {body}")]
    HttpStatus {
        status: u16,
        url: String,
        body: String,
    },

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("URL parse error: {0}")]
    Url(#[from] url::ParseError),

    #[error("regex error: {0}")]
    Regex(#[from] regex::Error),

    #[error("parse error: {0}")]
    Parse(String),

    #[error("invalid OpenSubtitles hash input: {0}")]
    InvalidHashInput(String),

    #[error("authentication error: {0}")]
    Auth(String),

    #[error("authorization pending")]
    AuthPending,

    #[error("authorization rejected or expired: {0}")]
    AuthRejected(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),
}

/// Returns the crate identifier and confirms `mpv-bridge` linkage.
pub fn crate_name() -> &'static str {
    let _ = mpv_bridge::crate_name();
    "media-intel"
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use mpv_bridge::{
        ChapterInfo, MediaEngine, MockMpvEngine, OpenMediaPayload, SilenceSkipConfig,
        SubtitleSource, TrackType,
    };

    use super::*;

    #[test]
    fn crate_links_mpv_bridge() {
        assert_eq!(crate_name(), "media-intel");
    }

    #[tokio::test]
    async fn silence_skipper_integrates_with_mock_mpv_engine_without_corrupting_base_speed() {
        let engine = MockMpvEngine::new();
        engine
            .load_media(OpenMediaPayload {
                url: "https://cdn.example.com/lecture.mkv".to_string(),
                ..Default::default()
            })
            .await
            .unwrap();
        engine.set_speed(1.25).await.unwrap();

        let mut rx = engine.subscribe_events();
        let mut skipper = SilenceSkipper::new(SilenceSkipConfig {
            enabled: true,
            threshold_db: -35.0,
            min_silence_sec: 0.35,
            skip_speed: 3.5,
        });
        skipper.set_base_speed(1.25);

        engine.simulate_silence_log("[silencedetect @ 0x1] silence_start: 14.0");
        let event = loop {
            match rx.recv().await.unwrap() {
                ev @ mpv_bridge::EngineEvent::SilenceLog { .. } => break ev,
                _ => continue,
            }
        };

        let t0 = Instant::now();
        let tr = skipper.on_engine_event_at(&event, t0).unwrap();
        assert!(tr.speed_changed);
        engine
            .set_effective_speed(
                tr.new_effective_speed,
                tr.state.silence_active,
                tr.state.hold_boost_active,
            )
            .await
            .unwrap();

        let state = engine.state().await;
        assert_eq!(state.modifiers.speed, 1.25);
        assert_eq!(state.effective_speed, 3.5);
        assert!(state.silence_active);

        // Engage Hold-to-Boost during silence (1.25 * 2.5 = 3.125 < 3.5 skip_speed -> stays 3.5x).
        let tr_boost = skipper.set_hold_boost(true);
        engine
            .set_effective_speed(
                tr_boost.new_effective_speed,
                tr_boost.state.silence_active,
                tr_boost.state.hold_boost_active,
            )
            .await
            .unwrap();
        assert_eq!(engine.state().await.effective_speed, 3.5);

        // Speech returns + 40ms while hold-boost is active -> transitions smoothly from 3.5x to 3.125x.
        skipper.on_silence_end_at(t0 + Duration::from_millis(100));
        let tr_after_guard = skipper.tick(t0 + Duration::from_millis(140));
        assert!(tr_after_guard.speed_changed);
        assert!((tr_after_guard.new_effective_speed - 3.125).abs() < 1e-6);
        assert!(!tr_after_guard.state.silence_active);
        engine
            .set_effective_speed(
                tr_after_guard.new_effective_speed,
                tr_after_guard.state.silence_active,
                tr_after_guard.state.hold_boost_active,
            )
            .await
            .unwrap();
        assert!((engine.state().await.effective_speed - 3.125).abs() < 1e-6);

        let tr_release = skipper.set_hold_boost(false);
        engine
            .set_effective_speed(
                tr_release.new_effective_speed,
                tr_release.state.silence_active,
                tr_release.state.hold_boost_active,
            )
            .await
            .unwrap();

        let final_state = engine.state().await;
        assert_eq!(final_state.modifiers.speed, 1.25);
        assert_eq!(final_state.effective_speed, 1.25);
        assert!(!final_state.silence_active);
        assert!(!final_state.hold_boost_active);
    }

    #[tokio::test]
    async fn stremio_chapters_and_subtitles_integrate_with_mock_mpv_engine() {
        let m3u = "#EXTM3U\n#EXTINF:-1 imdb-id=\"tt0903747\",Breaking.Bad.S01E01.1080p.BluRay.x264.mkv\nhttp://127.0.0.1:11470/0123456789abcdef0123456789abcdef01234567/0\n";
        let payloads = parse_stremio_m3u_payloads(m3u).unwrap();
        assert_eq!(payloads.len(), 1);

        let engine = MockMpvEngine::new();
        engine.load_media(payloads[0].clone()).await.unwrap();

        let candidate = SubtitleCandidate {
            id: "st1".to_string(),
            url: Some("https://subs.strem.io/bb-s01e01-en.srt".to_string()),
            file_id: None,
            lang: "en".to_string(),
            label: "English (Hash Match)".to_string(),
            source: SubtitleSourceKind::StremioOpenSubtitles,
            moviehash_match: true,
            hearing_impaired: false,
            release_name: Some("Breaking.Bad.S01E01.1080p.BluRay".to_string()),
            download_count: 100,
            rating: 9.0,
            score: 0.0,
            addon_name: None,
            encoding: None,
        };
        let sub_input = candidate.to_subtitle_input(Some(true)).unwrap();
        assert_eq!(sub_input.source, Some(SubtitleSource::Stremio));
        engine.add_subtitle(sub_input).await.unwrap();

        let state = engine.state().await;
        assert!(state
            .tracks
            .iter()
            .any(|t| t.track_type == TrackType::Sub && t.selected && t.external == Some(true)));

        // Chapter skip + Undo Skip integration with MockMpvEngine::seek
        let chapters = vec![
            ChapterInfo {
                index: 0,
                title: "Opening Credits".to_string(),
                start_sec: 15.0,
                end_sec: Some(75.0),
            },
            ChapterInfo {
                index: 1,
                title: "Act 1".to_string(),
                start_sec: 75.0,
                end_sec: Some(600.0),
            },
        ];
        let segs = chapters_to_skip_segments(&chapters, Some(600.0));
        let mut tracker = SegmentSkipTracker::new(segs);
        let t0 = Instant::now();
        let action = tracker.evaluate_at(16.0, t0).unwrap();
        engine.seek(action.seek_to_sec, false).await.unwrap();
        assert_eq!(engine.state().await.time_pos_sec, 75.0);

        let rewind = tracker
            .undo_last_skip_at(t0 + Duration::from_secs(2))
            .unwrap();
        engine.seek(rewind, false).await.unwrap();
        assert_eq!(engine.state().await.time_pos_sec, 16.0);
    }

    #[tokio::test]
    async fn shared_reqwest_client_constructs_and_queries_all_clients() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let shared_http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent("FloatPlay-Test/1.0")
            .build()
            .unwrap();

        let _sb_default = SponsorBlockClient::with_client(shared_http.clone());
        let _ani_default = AniSkipClient::with_client(shared_http.clone());
        let _cinemeta_default = CinemetaClient::with_client(shared_http.clone());
        let _stremio_default = StremioOpenSubtitlesClient::with_client(shared_http.clone());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            for idx in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await.unwrap();
                let body = match idx {
                    0 => {
                        r#"[{"segment":[5.0,15.0],"UUID":"shared1","category":"intro","actionType":"skip"}]"#
                    }
                    1 => {
                        r#"{"found":true,"results":[{"interval":{"startTime":10.0,"endTime":90.0},"skipType":"op","skipId":"shared_ani"}]}"#
                    }
                    2 => {
                        r#"{"metas":[{"id":"tt0903747","type":"series","name":"Breaking Bad","releaseInfo":"2008-2013"}]}"#
                    }
                    _ => {
                        r#"{"subtitles":[{"id":"shared_sub","url":"https://subs.strem.io/en.srt","lang":"eng"}]}"#
                    }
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

        let base = format!("http://{addr}");
        let sb = SponsorBlockClient::with_base_url_and_client(&base, shared_http.clone());
        let ani = AniSkipClient::with_base_url_and_client(&base, shared_http.clone());
        let cinemeta = CinemetaClient::with_base_url_and_client(&base, shared_http.clone());
        let stremio =
            StremioOpenSubtitlesClient::with_base_url_and_client(&base, shared_http.clone());

        let os_rest = OpenSubtitlesRestClient::with_client(
            shared_http.clone(),
            OpenSubtitlesRestConfig::default().with_base_url(&base),
        );
        let trakt = TraktClient::with_client(
            shared_http,
            TraktConfig::new("cid", "csec").with_base_url(&base),
        );
        assert_eq!(trakt.config().client_id, "cid");
        let _ = os_rest;

        assert_eq!(sb.fetch_segments("abc123", None).await.unwrap().len(), 1);
        assert_eq!(
            ani.fetch_skip_times(1, 1, Some(1400.0))
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            cinemeta
                .search_catalog(CinemetaMediaType::Series, "Breaking Bad")
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            stremio
                .fetch_subtitles(&StremioSubtitleQuery {
                    imdb_id: "tt0903747".to_string(),
                    ..Default::default()
                })
                .await
                .unwrap()
                .len(),
            1
        );
    }
}
