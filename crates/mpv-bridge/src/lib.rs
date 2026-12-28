//! Dynamic `libmpv` FFI bridge, filter graph builders, and async playback engine.

pub mod engine;
pub mod ffi;
pub mod filters;
pub mod types;

pub use engine::{
    parse_mpv_chapter_list, parse_mpv_track_list, LazyMpvEngine, LibMpvConfig, LibMpvEngine,
    MediaEngine, MockCommand, MockMpvEngine,
};
pub use ffi::{
    build_discovery_candidates, build_priority_candidates, platform_library_filenames, MpvContext,
    MpvLibrary, MpvPropertyValue, RawMpvEvent,
};
pub use filters::{
    build_buffer_options, build_crop_filter_command, build_cropdetect_attach_command,
    build_cropdetect_remove_command, build_deband_filter_command, build_eq_filter_command,
    build_flip_filter_command, build_init_options, build_init_options_for_platform,
    build_modifier_ops, build_night_mode_filter_command, build_pitch_filter_command,
    build_shader_command, build_sharpen_filter_command, build_silence_filter_command,
    compute_cursor_focal_zoom_pan, escape_mpv_list_item, parse_cropdetect_metadata_json,
    resolve_shader_paths, translate_http_headers, translate_payload_headers, MpvOp, MpvTargetOs,
    TranslatedHeaders,
};
pub use types::{
    compute_pip_sub_scale, sanitize_mpv_color, AbLoopState, AudioEqPreset, AudioSettings,
    BufferPreset, ChapterInfo, ColorSettings, CropRect, CropSetting, DisplayServer, EngineError,
    EngineEvent, EqBandsDb, FrameStepDirection, GameProcessInfo, GraphicsApi, OpenMediaPayload,
    PartialAudioSettings, PartialColorSettings, PartialSilenceSkipConfig,
    PartialSubtitleStyleSettings, PartialVideoModifiers, PitchCorrectionMode, PlatformCapabilities,
    PlatformOs, PlaybackBackend, PlaybackState, ShaderPreset, SilenceSkipConfig, SkipSegment,
    SkipSegmentActionType, SkipSegmentCategory, SkipSegmentSource, SubtitleInput, SubtitleSource,
    SubtitleStyleSettings, TrackInfo, TrackType, VideoModifiers, WebviewDrmSupport, WindowMode,
    AUDIO_EQ_PRESETS, EQ_BAND_FREQUENCIES_HZ, OPACITY_MAX, OPACITY_MIN, SECONDARY_SUB_POS_DEFAULT,
    SPEED_MAX, SPEED_MIN, SUB_OUTLINE_SIZE_DEFAULT, SUB_PIP_AUTO_SCALE_THRESHOLD_PX,
    SUB_POS_DEFAULT, SUB_SCALE_MAX, SUB_SCALE_MIN, VOLUME_MAX, VOLUME_MIN,
};

/// Returns the crate identifier for workspace wiring checks.
#[must_use]
pub fn crate_name() -> &'static str {
    "mpv-bridge"
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use super::*;

    #[test]
    fn exposes_crate_name() {
        assert_eq!(crate_name(), "mpv-bridge");
    }

    #[test]
    fn enum_json_encodings_match_ts_protocol() {
        assert_eq!(
            serde_json::to_string(&WindowMode::Overlay).unwrap(),
            "\"overlay\""
        );
        assert_eq!(
            serde_json::to_string(&WindowMode::GameHook).unwrap(),
            "\"game_hook\""
        );
        assert_eq!(
            serde_json::to_string(&PitchCorrectionMode::Scaletempo2).unwrap(),
            "\"scaletempo2\""
        );
        assert_eq!(
            serde_json::to_string(&PitchCorrectionMode::Rubberband).unwrap(),
            "\"rubberband\""
        );
        assert_eq!(
            serde_json::to_string(&ShaderPreset::Anime4kFast).unwrap(),
            "\"anime4k-fast\""
        );
        assert_eq!(
            serde_json::to_string(&ShaderPreset::Anime4kHq).unwrap(),
            "\"anime4k-hq\""
        );
        assert_eq!(
            serde_json::to_string(&ShaderPreset::Fsrcnnx).unwrap(),
            "\"fsrcnnx\""
        );
        assert_eq!(
            serde_json::to_string(&SkipSegmentCategory::MusicOfftopic).unwrap(),
            "\"music_offtopic\""
        );
        assert_eq!(
            serde_json::to_string(&SkipSegmentSource::Sponsorblock).unwrap(),
            "\"sponsorblock\""
        );
        assert_eq!(
            serde_json::to_string(&PlaybackBackend::Mpv).unwrap(),
            "\"mpv\""
        );
        assert_eq!(
            serde_json::to_string(&PlaybackBackend::Webview).unwrap(),
            "\"webview\""
        );
        assert_eq!(
            serde_json::to_string(&BufferPreset::FastStart).unwrap(),
            "\"fast_start\""
        );
        assert_eq!(
            serde_json::to_string(&BufferPreset::Balanced).unwrap(),
            "\"balanced\""
        );
        assert_eq!(
            serde_json::to_string(&BufferPreset::LowInternet).unwrap(),
            "\"low_internet\""
        );
    }

    #[test]
    fn crop_setting_and_playback_state_serde_roundtrip() {
        let auto_json = serde_json::to_string(&CropSetting::Auto).unwrap();
        assert_eq!(auto_json, "\"auto\"");
        assert_eq!(
            serde_json::from_str::<CropSetting>(&auto_json).unwrap(),
            CropSetting::Auto
        );

        let rect = CropSetting::Rect(CropRect {
            w: 1920,
            h: 800,
            x: 0,
            y: 140,
        });
        let rect_json = serde_json::to_string(&rect).unwrap();
        assert_eq!(
            serde_json::from_str::<CropSetting>(&rect_json).unwrap(),
            rect
        );

        let state = PlaybackState::default();
        let val = serde_json::to_value(&state).unwrap();
        assert_eq!(val["idle"], true);
        assert!(val["media"].is_null());
        assert!(val["attachedGame"].is_null());
        assert!(val["error"].is_null());
        assert_eq!(val["windowMode"], "overlay");
        assert_eq!(val["playbackBackend"], "mpv");
        assert_eq!(val["excludeFromCapture"], false);
        assert_eq!(val["screenShareMode"], false);
        assert_eq!(val["abLoop"]["enabled"], false);
        assert!(val["abLoop"]["aSec"].is_null());
        assert_eq!(val["modifiers"]["aspectOverride"], "auto");
        assert!(val["modifiers"].get("crop").is_none());
        assert!(val.get("bufferingReason").is_none());
        assert!(val.get("bufferingPercent").is_none());

        let roundtrip: PlaybackState = serde_json::from_value(val).unwrap();
        assert_eq!(roundtrip, state);

        let with_reason = PlaybackState {
            buffering: true,
            buffering_reason: Some("Buffering audio…".to_string()),
            ..PlaybackState::default()
        };
        let reason_val = serde_json::to_value(&with_reason).unwrap();
        assert_eq!(reason_val["bufferingReason"], "Buffering audio…");
        assert_eq!(
            serde_json::from_value::<PlaybackState>(reason_val).unwrap(),
            with_reason
        );

        let webview_payload: OpenMediaPayload = serde_json::from_str(
            r#"{"url":"https://www.netflix.com/watch/123","playbackBackend":"webview"}"#,
        )
        .unwrap();
        assert_eq!(webview_payload.playback_backend, PlaybackBackend::Webview);

        let default_payload: OpenMediaPayload =
            serde_json::from_str(r#"{"url":"https://example.com/v.mp4"}"#).unwrap();
        assert_eq!(default_payload.playback_backend, PlaybackBackend::Mpv);
        assert!(!default_payload.is_live);

        let live_payload: OpenMediaPayload =
            serde_json::from_str(r#"{"url":"https://twitch.tv/demo","isLive":true}"#).unwrap();
        assert!(live_payload.is_live);

        assert!(!state.loading);
        assert!(state.buffering_reason.is_none());
        assert!(!state.is_live);
        assert!(state.buffered_sec.abs() < f64::EPSILON);
        assert!(state.buffering_percent.is_none());
    }

    #[test]
    fn engine_event_tagged_camel_case_serialization() {
        let ev = EngineEvent::TimePos {
            time_pos_sec: 42.5,
            duration_sec: Some(120.0),
            buffered_sec: Some(88.5),
        };
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], "timePos");
        assert_eq!(v["timePosSec"], 42.5);
        assert_eq!(v["durationSec"], 120.0);
        assert_eq!(v["bufferedSec"], 88.5);

        let closed = EngineEvent::Closed {
            last_time_pos_sec: 99.0,
            url: None,
        };
        let cv = serde_json::to_value(&closed).unwrap();
        assert_eq!(cv["type"], "closed");
        assert_eq!(cv["lastTimePosSec"], 99.0);
        assert!(cv.get("url").is_none());
    }

    #[test]
    fn video_modifiers_merge_and_clamp() {
        let base = VideoModifiers::default();
        let patch = PartialVideoModifiers {
            speed: Some(15.0),
            rotate_deg: Some(-90.0),
            color: Some(PartialColorSettings {
                contrast: Some(250.0),
                ..Default::default()
            }),
            audio: Some(PartialAudioSettings {
                volume: Some(450.0),
                night_mode: Some(true),
                eq_bands_db: Some([-40.0, 6.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 35.0]),
                ..Default::default()
            }),
            ..Default::default()
        };

        let clamped = base.merge(&patch).clamp();
        assert!((clamped.speed - SPEED_MAX).abs() < f64::EPSILON);
        assert!((clamped.rotate_deg - 270.0).abs() < f64::EPSILON);
        assert!((clamped.color.contrast - 100.0).abs() < f64::EPSILON);
        assert!(clamped.color.brightness.abs() < f64::EPSILON);
        assert!((clamped.audio.volume - VOLUME_MAX).abs() < f64::EPSILON);
        assert!(clamped.audio.night_mode);
        assert!((clamped.audio.eq_bands_db[0] - (-24.0)).abs() < f64::EPSILON);
        assert!((clamped.audio.eq_bands_db[1] - 6.0).abs() < f64::EPSILON);
        assert!((clamped.audio.eq_bands_db[9] - 24.0).abs() < f64::EPSILON);

        let wrapped = VideoModifiers {
            rotate_deg: 450.0,
            speed: f64::NAN,
            ..Default::default()
        }
        .clamp();
        assert!((wrapped.rotate_deg - 90.0).abs() < f64::EPSILON);
        assert!((wrapped.speed - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn ffi_discovery_handles_absent_library_without_panicking() {
        let fake_dir = std::env::temp_dir().join("floatplay-nonexistent-mpv-dir");
        let candidates = build_discovery_candidates(std::slice::from_ref(&fake_dir));
        let expected_name = platform_library_filenames()[0];
        assert!(candidates
            .iter()
            .any(|p| p == &fake_dir.join(expected_name)));

        let missing_path = fake_dir.join(expected_name);
        match MpvLibrary::load_from_path(&missing_path) {
            Err(EngineError::LibraryLoadFailed { path, .. }) => assert_eq!(path, missing_path),
            other => panic!("expected LibraryLoadFailed for missing path, got {other:?}"),
        }

        match MpvLibrary::discover_and_load(&[fake_dir]) {
            Ok(lib) => assert!(!lib.loaded_path().as_os_str().is_empty()),
            Err(EngineError::LibraryNotFound { searched }) => assert!(!searched.is_empty()),
            Err(other) => panic!("expected Ok or LibraryNotFound, got {other:?}"),
        }
    }

    #[test]
    fn init_options_include_windows_d3d11_and_embedding() {
        let win_opts = build_init_options_for_platform(Some(0x1234), MpvTargetOs::Windows);
        assert!(win_opts.contains(&("wid", "4660".to_string())));
        assert!(win_opts.contains(&("config", "no".to_string())));
        assert!(win_opts.contains(&("load-scripts", "no".to_string())));
        assert!(win_opts.contains(&("ytdl", "no".to_string())));
        assert!(win_opts.contains(&("vo", "gpu-next".to_string())));
        assert!(win_opts.contains(&("gpu-api", "d3d11".to_string())));
        assert!(win_opts.contains(&("hwdec", "auto-safe".to_string())));
        assert!(win_opts.contains(&("keep-open", "yes".to_string())));
        assert!(win_opts.contains(&("volume-max", "300".to_string())));
        assert!(win_opts.contains(&("sub-ass-override", "scale".to_string())));
        assert!(win_opts.contains(&("secondary-sub-ass-override", "scale".to_string())));
        assert!(win_opts.contains(&("sub-codepage", "auto".to_string())));
        assert!(win_opts.contains(&("sub-visibility", "yes".to_string())));
        assert!(win_opts.contains(&("cache", "yes".to_string())));
        assert!(win_opts.contains(&("cache-pause", "yes".to_string())));
        assert!(win_opts.contains(&("cache-pause-initial", "yes".to_string())));
        assert!(win_opts.contains(&("cache-pause-wait", "3.0".to_string())));
        assert!(!win_opts.iter().any(|(k, _)| *k == "demuxer-donate-buffer"));
        assert!(win_opts.contains(&("demuxer-max-bytes", "134217728".to_string())));
        assert!(win_opts.contains(&("demuxer-max-back-bytes", "33554432".to_string())));
        assert!(win_opts.contains(&("demuxer-readahead-secs", "60".to_string())));
        assert!(win_opts.contains(&("network-timeout", "20".to_string())));
        assert!(win_opts.contains(&(
            "stream-lavf-o",
            "reconnect=1,reconnect_streamed=1,reconnect_on_network_error=1,reconnect_delay_max=5,reconnect_max_retries=3,http_persistent=1"
                .to_string()
        )));

        let linux_opts = build_init_options_for_platform(None, MpvTargetOs::Linux);
        assert!(!linux_opts.iter().any(|(k, _)| *k == "wid"));
        assert!(!linux_opts.iter().any(|(k, _)| *k == "gpu-api"));
        assert!(linux_opts.contains(&("gpu-context", "auto".to_string())));
    }

    #[test]
    fn http_headers_translate_and_escape_commas_quotes() {
        let mut headers = BTreeMap::new();
        headers.insert(
            "Referer".to_string(),
            "https://web.stremio.com/\r\nX-Inject: evil".to_string(),
        );
        headers.insert("User-Agent".to_string(), "FloatPlay/1.0".to_string());
        headers.insert("Cookie".to_string(), "a=\"1,2\"; b=3".to_string());
        headers.insert("Authorization".to_string(), "Bearer tok".to_string());

        let translated = translate_http_headers(Some(&headers));
        assert_eq!(
            translated.referrer.as_deref(),
            Some("https://web.stremio.com/X-Inject: evil")
        );
        assert_eq!(translated.user_agent.as_deref(), Some("FloatPlay/1.0"));
        assert_eq!(translated.http_header_fields.len(), 2);

        let formatted = translated.format_http_header_fields();
        let expected_cookie = "Cookie: a=\"1,2\"; b=3";
        assert!(formatted.contains(&format!("%{}%{expected_cookie}", expected_cookie.len())));
        assert!(formatted.contains("Authorization: Bearer tok"));

        let cleared_ops = translate_http_headers(None).to_mpv_ops();
        assert_eq!(
            cleared_ops,
            vec![
                MpvOp::SetPropertyString {
                    name: "referrer".to_string(),
                    value: String::new(),
                },
                MpvOp::SetPropertyString {
                    name: "user-agent".to_string(),
                    value: String::new(),
                },
                MpvOp::SetPropertyString {
                    name: "http-header-fields".to_string(),
                    value: String::new(),
                },
            ]
        );
    }

    #[test]
    fn labeled_filter_builders_generate_exact_commands() {
        assert_eq!(
            build_pitch_filter_command(PitchCorrectionMode::Scaletempo2),
            vec![
                "af",
                "add",
                "@pitch:scaletempo2=max-speed=8.0:min-speed=0.1",
            ]
        );
        assert_eq!(
            build_pitch_filter_command(PitchCorrectionMode::Rubberband),
            vec!["af", "add", "@pitch:rubberband=pitch=quality"]
        );

        let silence_on = SilenceSkipConfig {
            enabled: true,
            threshold_db: -35.0,
            min_silence_sec: 0.35,
            skip_speed: 3.0,
        };
        assert_eq!(
            build_silence_filter_command(&silence_on),
            vec![
                "af",
                "add",
                "@silence:lavfi=[silencedetect=n=-35.0dB:d=0.350]"
            ]
        );
        assert_eq!(
            build_silence_filter_command(&SilenceSkipConfig::default()),
            vec!["af", "remove", "@silence"]
        );

        assert_eq!(
            build_night_mode_filter_command(true),
            vec![
                "af",
                "add",
                "@nightmode:lavfi=[dynaudnorm=f=150:g=15:p=0.95]",
            ]
        );

        let flat_eq = [0.0; 10];
        assert_eq!(
            build_eq_filter_command(&flat_eq),
            vec!["af", "remove", "@eq"]
        );

        let boosted_eq = [6.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -6.0];
        let eq_cmd = build_eq_filter_command(&boosted_eq);
        assert_eq!(eq_cmd[0], "af");
        assert_eq!(eq_cmd[1], "add");
        assert!(eq_cmd[2].starts_with("@eq:lavfi=[superequalizer=1b="));
        assert!(eq_cmd[2].contains(":18b="));

        assert_eq!(
            build_sharpen_filter_command(1.5),
            vec!["vf", "add", "@sharpen:lavfi=[unsharp=5:5:1.50:5:5:0.0]"]
        );
        assert_eq!(
            build_deband_filter_command(true),
            vec!["vf", "add", "@deband:lavfi=[deband]"]
        );
    }

    #[test]
    fn cropdetect_metadata_parser_handles_strings_and_numbers() {
        let json_str = r#"{"lavfi.cropdetect.w":"1920","lavfi.cropdetect.h":"800","lavfi.cropdetect.x":"0","lavfi.cropdetect.y":"140"}"#;
        let rect = parse_cropdetect_metadata_json(json_str).unwrap();
        assert_eq!(
            rect,
            CropRect {
                w: 1920,
                h: 800,
                x: 0,
                y: 140,
            }
        );

        let json_num = r#"{"lavfi.cropdetect.w":1280,"lavfi.cropdetect.h":720,"lavfi.cropdetect.x":0,"lavfi.cropdetect.y":0}"#;
        assert_eq!(
            parse_cropdetect_metadata_json(json_num).unwrap(),
            CropRect {
                w: 1280,
                h: 720,
                x: 0,
                y: 0,
            }
        );

        let zero = r#"{"lavfi.cropdetect.w":"0","lavfi.cropdetect.h":"720","lavfi.cropdetect.x":"0","lavfi.cropdetect.y":"0"}"#;
        assert!(parse_cropdetect_metadata_json(zero).is_err());
    }

    #[test]
    fn cursor_focal_zoom_pan_preserves_hovered_point() {
        let (z1, px1, py1) = compute_cursor_focal_zoom_pan(0.0, 0.0, 0.0, 1.0, 0.75, 0.25);
        assert!((z1 - 1.0).abs() < 1e-12);
        assert!((px1 - (-0.125)).abs() < 1e-12);
        assert!((py1 - 0.125).abs() < 1e-12);

        // Verify the video point (vx = 0.25, vy = -0.25) remains at window offset (0.25, -0.25).
        let wx = 2.0_f64.powf(z1) * (0.25 + px1);
        let wy = 2.0_f64.powf(z1) * (-0.25 + py1);
        assert!((wx - 0.25).abs() < 1e-12);
        assert!((wy - (-0.25)).abs() < 1e-12);

        // Zooming back out at the same cursor returns to (0, 0, 0).
        let (z0, px0, py0) = compute_cursor_focal_zoom_pan(z1, px1, py1, 0.0, 0.75, 0.25);
        assert!(z0.abs() < 1e-12);
        assert!(px0.abs() < 1e-12);
        assert!(py0.abs() < 1e-12);

        // Center cursor leaves pan unchanged.
        let (_, cpx, cpy) = compute_cursor_focal_zoom_pan(0.0, 0.2, -0.3, 2.0, 0.5, 0.5);
        assert!((cpx - 0.2).abs() < 1e-12);
        assert!((cpy - (-0.3)).abs() < 1e-12);

        // Non-finite inputs clamp safely without NaN propagation.
        let (zn, pxn, pyn) = compute_cursor_focal_zoom_pan(f64::NAN, 0.0, 0.0, 10.0, f64::NAN, 2.0);
        assert!((zn - 5.0).abs() < 1e-12);
        assert!(pxn.abs() < 1e-12);
        assert!(pyn.is_finite());
    }

    #[test]
    fn shader_path_resolution_supports_flat_and_nested_dirs() {
        assert!(resolve_shader_paths(ShaderPreset::None, Path::new("/shaders")).is_empty());
        assert_eq!(
            build_shader_command(ShaderPreset::None, Path::new("/shaders")),
            vec!["change-list", "glsl-shaders", "clr", ""]
        );

        let fsr_paths = resolve_shader_paths(ShaderPreset::Fsr, Path::new("/shaders"));
        assert_eq!(fsr_paths, vec![PathBuf::from("/shaders/FSR.glsl")]);

        let anime_hq = resolve_shader_paths(ShaderPreset::Anime4kHq, Path::new("/shaders"));
        assert_eq!(anime_hq.len(), 6);

        let temp_root = std::env::temp_dir().join("floatplay-shader-test");
        let nested = temp_root.join("fsrcnnx");
        let _ = fs::create_dir_all(&nested);
        let shader_file = nested.join("FSRCNNX_x2_8-0-4-1.glsl");
        let _ = fs::write(&shader_file, "// test shader");

        let resolved = resolve_shader_paths(ShaderPreset::Fsrcnnx, &temp_root);
        assert_eq!(resolved, vec![shader_file]);

        let cmd = build_shader_command(ShaderPreset::Fsrcnnx, &temp_root);
        assert_eq!(cmd[0], "change-list");
        assert_eq!(cmd[1], "glsl-shaders");
        assert_eq!(cmd[2], "set");
        assert!(cmd[3].contains("FSRCNNX_x2_8-0-4-1.glsl"));

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn modifier_diffing_emits_only_changed_operations() {
        let base = VideoModifiers::default();
        let next = base.merge(&PartialVideoModifiers {
            deband: Some(true),
            audio: Some(PartialAudioSettings {
                volume: Some(150.0),
                ..Default::default()
            }),
            ..Default::default()
        });

        let ops = build_modifier_ops(Some(&base), &next, Some(Path::new("/shaders")));
        assert_eq!(
            ops,
            vec![
                MpvOp::Command(vec![
                    "vf".to_string(),
                    "add".to_string(),
                    "@deband:lavfi=[deband]".to_string(),
                ]),
                MpvOp::SetPropertyF64 {
                    name: "volume".to_string(),
                    value: 150.0,
                },
            ]
        );
    }

    #[test]
    fn parses_mpv_track_and_chapter_lists() {
        let track_json = r#"[
            {"id":1,"type":"video","demux-w":1920,"demux-h":1080,"codec":"hevc","selected":true},
            {"id":2,"type":"audio","lang":"jpn","title":"Japanese 5.1","audio-channels":6,"demux-samplerate":48000,"selected":true,"default":true},
            {"id":3,"type":"sub","lang":"eng","title":"English","external":true,"selected":false}
        ]"#;
        let tracks = parse_mpv_track_list(track_json).unwrap();
        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[0].width, Some(1920));
        assert_eq!(tracks[1].channels, Some(6));
        assert_eq!(tracks[1].sample_rate_hz, Some(48000));
        assert_eq!(tracks[2].external, Some(true));

        let chapter_json = r#"[
            {"title":"Opening","time":0.0},
            {"title":"Episode","time":90.0}
        ]"#;
        let chapters = parse_mpv_chapter_list(chapter_json, Some(1440.0)).unwrap();
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[0].end_sec, Some(90.0));
        assert_eq!(chapters[1].end_sec, Some(1440.0));
    }

    #[tokio::test]
    async fn mock_engine_drives_full_playback_and_events_lifecycle() {
        let engine = MockMpvEngine::new().with_shader_dir("/app/shaders");
        let mut rx = engine.subscribe_events();

        // Seeking while idle fails cleanly.
        assert!(matches!(
            engine.seek(10.0, false).await,
            Err(EngineError::NoActiveMedia)
        ));

        let mut headers = BTreeMap::new();
        headers.insert(
            "Referer".to_string(),
            "https://web.stremio.com/".to_string(),
        );
        headers.insert("Cookie".to_string(), "a=1,b=2".to_string());

        engine
            .load_media(OpenMediaPayload {
                url: "http://127.0.0.1:11470/hash/0".to_string(),
                title: Some("Show S01E01".to_string()),
                headers: Some(headers),
                subtitles: Some(vec![SubtitleInput {
                    url: "https://subs.example/en.srt".to_string(),
                    lang: "eng".to_string(),
                    label: "English".to_string(),
                    is_default: Some(true),
                    source: Some(SubtitleSource::Stremio),
                }]),
                start_time_sec: Some(45.0),
                ..Default::default()
            })
            .await
            .unwrap();

        let state = engine.state().await;
        assert!(!state.idle);
        assert!((state.time_pos_sec - 45.0).abs() < f64::EPSILON);
        assert_eq!(state.tracks.len(), 3);

        // Apply modifiers and preserve base speed under Silence Skipper effective speed.
        let mods = engine
            .apply_modifiers(PartialVideoModifiers {
                speed: Some(1.5),
                crop: Some(CropSetting::Auto),
                shader_preset: Some(ShaderPreset::Fsr),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!((mods.speed - 1.5).abs() < f64::EPSILON);
        assert_eq!(
            mods.crop,
            Some(CropSetting::Rect(CropRect {
                w: 1920,
                h: 800,
                x: 0,
                y: 140,
            }))
        );

        engine.set_effective_speed(3.0, true, false).await.unwrap();
        let boosted = engine.state().await;
        assert!((boosted.modifiers.speed - 1.5).abs() < f64::EPSILON);
        assert!((boosted.effective_speed - 3.0).abs() < f64::EPSILON);
        assert!(boosted.silence_active);

        engine.set_speed(2.0).await.unwrap();
        assert!((engine.state().await.modifiers.speed - 2.0).abs() < f64::EPSILON);

        engine.set_zoom_pan(1.0, -0.125, 0.125).await.unwrap();
        let zoomed = engine.state().await;
        assert!((zoomed.modifiers.zoom - 1.0).abs() < f64::EPSILON);

        engine
            .add_subtitle(SubtitleInput {
                url: "https://subs.example/es.srt".to_string(),
                lang: "spa".to_string(),
                label: "Spanish".to_string(),
                is_default: Some(true),
                source: Some(SubtitleSource::Opensubtitles),
            })
            .await
            .unwrap();
        assert_eq!(engine.state().await.tracks.len(), 4);

        engine.select_track(TrackType::Sub, None).await.unwrap();
        assert!(engine
            .state()
            .await
            .tracks
            .iter()
            .filter(|t| t.track_type == TrackType::Sub)
            .all(|t| !t.selected));

        engine.simulate_time_pos(50.0, Some(1400.0));
        engine.simulate_silence_log("[silencedetect @ 0x1] silence_start: 50.25");
        engine.seek(12.5, true).await.unwrap();
        assert!((engine.state().await.time_pos_sec - 62.5).abs() < f64::EPSILON);

        assert!(engine.toggle_pause().await.unwrap());
        assert!(!engine.toggle_pause().await.unwrap());

        engine
            .frame_step(FrameStepDirection::Forward)
            .await
            .unwrap();
        assert!(engine.state().await.paused);

        let cleared = engine.clear_crop().await.unwrap();
        assert!(cleared.crop.is_none());

        let reset = engine.reset_modifiers().await.unwrap();
        assert!((reset.speed - 1.0).abs() < f64::EPSILON);

        engine.set_mock_crop_result(Err("no black bars".to_string()));
        assert!(matches!(
            engine.detect_crop().await,
            Err(EngineError::CropDetectFailed(_))
        ));

        engine.simulate_eof(None);
        assert!(engine.state().await.eof_reached);

        engine.close_media().await.unwrap();
        assert!(engine.state().await.idle);

        let mut saw_silence_log = false;
        let mut saw_crop = false;
        let mut saw_eof = false;
        let mut saw_closed = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                EngineEvent::SilenceLog { text, .. } if text.contains("silence_start:") => {
                    saw_silence_log = true;
                }
                EngineEvent::CropDetected { crop } if crop.h == 800 => {
                    saw_crop = true;
                }
                EngineEvent::Eof { reason_error: None } => {
                    saw_eof = true;
                }
                EngineEvent::Closed { url, .. }
                    if url.as_deref() == Some("http://127.0.0.1:11470/hash/0") =>
                {
                    saw_closed = true;
                }
                _ => {}
            }
        }
        assert!(saw_silence_log);
        assert!(saw_crop);
        assert!(saw_eof);
        assert!(saw_closed);
        assert!(!engine.command_history().is_empty());
        assert!(!engine.mpv_ops_history().is_empty());
    }

    #[tokio::test]
    async fn mock_engine_attaches_external_audio_via_audio_add() {
        let engine = MockMpvEngine::new();
        engine
            .load_media(OpenMediaPayload {
                url: "https://video.example.com/video.mp4".to_string(),
                audio_url: Some("https://audio.example.com/audio.webm".to_string()),
                ..Default::default()
            })
            .await
            .expect("load_media with external audio");

        let ops = engine.mpv_ops_history();
        assert!(
            ops.iter().any(|op| {
                matches!(
                    op,
                    MpvOp::Command(args)
                        if args == &[
                            "audio-add".to_string(),
                            "https://audio.example.com/audio.webm".to_string(),
                            "select".to_string()
                        ]
                )
            }),
            "expected audio-add command for external audio URL, got {ops:?}"
        );

        engine
            .load_media(OpenMediaPayload {
                url: "https://video.example.com/muxed.mp4".to_string(),
                ..Default::default()
            })
            .await
            .expect("load_media without external audio");

        let ops_after = engine.mpv_ops_history();
        let audio_add_count = ops_after
            .iter()
            .filter(|op| matches!(op, MpvOp::Command(args) if args.first().map(String::as_str) == Some("audio-add")))
            .count();
        assert_eq!(
            audio_add_count, 1,
            "subsequent muxed load must not emit audio-add"
        );
    }

    #[tokio::test]
    async fn mock_engine_handles_buffer_presets_live_streams_and_buffered_sec() {
        let engine = MockMpvEngine::new().with_buffer_preset(BufferPreset::Balanced);
        let mut rx = engine.subscribe_events();

        engine
            .load_media(OpenMediaPayload {
                url: "https://www.twitch.tv/somechannel".to_string(),
                title: Some("Live Stream".to_string()),
                start_time_sec: Some(120.0),
                is_live: true,
                ..Default::default()
            })
            .await
            .unwrap();

        let live_state = engine.state().await;
        assert!(live_state.is_live);
        assert!(
            live_state.time_pos_sec.abs() < f64::EPSILON,
            "live streams must ignore stale start_time_sec"
        );
        assert!(live_state.buffered_sec.abs() < f64::EPSILON);

        let ops = engine.mpv_ops_history();
        assert!(ops.iter().any(|op| matches!(
            op,
            MpvOp::SetPropertyString { name, value } if name == "start" && value == "none"
        )));
        assert!(ops.iter().any(|op| matches!(
            op,
            MpvOp::SetPropertyString { name, value } if name == "demuxer-lavf-probesize" && value == "1048576"
        )));

        engine.clear_history();
        engine
            .set_buffer_preset(BufferPreset::LowInternet)
            .await
            .unwrap();
        assert_eq!(engine.buffer_preset(), BufferPreset::LowInternet);
        assert!(engine
            .command_history()
            .contains(&MockCommand::SetBufferPreset(BufferPreset::LowInternet)));
        let preset_ops = engine.mpv_ops_history();
        assert!(preset_ops.iter().any(|op| matches!(
            op,
            MpvOp::SetPropertyString { name, value } if name == "demuxer-readahead-secs" && value == "25"
        )));

        engine.simulate_time_pos(50.0, Some(100.0));
        let buffered = engine.simulate_demuxer_cache_duration(75.0);
        assert!((buffered - 100.0).abs() < f64::EPSILON);
        assert!((engine.state().await.buffered_sec - 100.0).abs() < f64::EPSILON);

        engine.seek(20.0, false).await.unwrap();
        let mut saw_time_pos_with_buffer = false;
        while let Ok(ev) = rx.try_recv() {
            if let EngineEvent::TimePos {
                time_pos_sec,
                buffered_sec,
                ..
            } = ev
            {
                if (time_pos_sec - 20.0).abs() < f64::EPSILON && buffered_sec == Some(100.0) {
                    saw_time_pos_with_buffer = true;
                }
            }
        }
        assert!(saw_time_pos_with_buffer);

        engine.close_media().await.unwrap();
        let closed_state = engine.state().await;
        assert!(!closed_state.is_live);
        assert!(closed_state.buffered_sec.abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn lazy_engine_preserves_initial_modifiers_before_warmup_and_updates_buffer_preset() {
        let custom_mods = VideoModifiers {
            speed: 1.75,
            deband: true,
            audio: AudioSettings {
                volume: 140.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mods_for_loader = custom_mods.clone();
        let lazy = LazyMpvEngine::spawn_warmup_with_config(
            custom_mods.clone(),
            BufferPreset::LowInternet,
            move || {
                std::thread::sleep(std::time::Duration::from_millis(60));
                let mock = MockMpvEngine::new()
                    .with_initial_modifiers(mods_for_loader)
                    .with_buffer_preset(BufferPreset::LowInternet);
                (Arc::new(mock) as Arc<dyn MediaEngine>, None)
            },
        );

        let pre_warmup_state = lazy.state().await;
        assert!(pre_warmup_state.idle);
        assert!((pre_warmup_state.modifiers.speed - 1.75).abs() < f64::EPSILON);
        assert!((pre_warmup_state.effective_speed - 1.75).abs() < f64::EPSILON);
        assert!((pre_warmup_state.modifiers.audio.volume - 140.0).abs() < f64::EPSILON);
        assert!(pre_warmup_state.modifiers.deband);

        lazy.set_buffer_preset(BufferPreset::FastStart)
            .await
            .unwrap();
        assert!(lazy.is_ready());
        let post_warmup_state = lazy.state().await;
        assert!((post_warmup_state.modifiers.speed - 1.75).abs() < f64::EPSILON);
    }
}
