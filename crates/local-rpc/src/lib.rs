//! Localhost HTTP/WebSocket RPC server, origin authorization boundary,
//! `floatplay://` deep-link URI parser, and managed `yt-dlp` integration.

pub mod auth;
pub mod error;
pub mod proxy;
pub mod server;
pub mod thumbnails;
pub mod uri;
pub mod watch_together;
pub mod ytdlp;

pub use auth::{
    is_trusted_hud_origin, normalize_extension_id, parse_and_normalize_origin, validate_media_url,
    AccessDecision, ApprovedOriginRecord, AuthConfig, AuthDecisionRequest, AuthDecisionResult,
    AuthPrompt, CallerTrust, NormalizedOrigin, OriginAuthStore, OriginKind, PersistedAuthData,
    ALLOWED_MEDIA_PROTOCOLS,
};
pub use error::LocalRpcError;
pub use proxy::{is_youtube_chunked_proxy_candidate, ProxiedStreamEntry, StreamProxyRegistry};
pub use server::{
    build_rpc_router, spawn_rpc_server, EngineBridgeAdapter, HealthResponse, PlayerControlBridge,
    RpcAppState, RpcEvent, RpcRequest, RpcServerConfig, RpcServerHandle, StateResponse,
};
pub use thumbnails::{
    classify_thumbnail_source, get_thumbnail_handler, is_trusted_thumbnail_cors_origin,
    is_trusted_thumbnail_origin, ThumbnailBinary, ThumbnailMetadata, ThumbnailService,
    ThumbnailSourceKind, ThumbnailSourceTarget, DEFAULT_THUMBNAIL_BUCKET_SEC,
};
pub use uri::{
    build_open_uri, build_play_uri, build_queue_uri, build_wake_uri, classify_cli_arg,
    classify_cli_args, parse_external_player_cli_options, parse_floatplay_uri, path_to_file_url,
    validate_open_media_payload, CliTarget, ExternalPlayerCliOptions, ParsedFloatPlayUri,
    FLOATPLAY_RPC_HOST, FLOATPLAY_RPC_PORT, FLOATPLAY_URI_PREFIX, FLOATPLAY_URI_SCHEME,
    FLOATPLAY_URI_WAKE, STREMIO_STREAM_PORT,
};
pub use ytdlp::{
    extract_youtube_id_from_url, find_ytdlp_binary, find_ytdlp_in_dirs, is_direct_stream_url,
    is_live_stream_page_url, is_twitch_url, managed_ytdlp_path, parse_description_chapters,
    parse_innertube_storyboard_spec, parse_ytdlp_json, preferred_release_asset_names,
    ytdlp_binary_name, StoryboardSpec, YtDlpAudioTrack, YtDlpManager, YtDlpMediaInfo,
    YtDlpUpdateInfo, YTDLP_CACHE_MAX_ENTRIES, YTDLP_DEFAULT_CACHE_TTL, YTDLP_LATEST_RELEASE_API,
    YTDLP_LIVE_CACHE_TTL,
};

/// Returns the crate identifier and confirms upstream crate linkage.
#[must_use]
pub fn crate_name() -> &'static str {
    let _ = media_intel::crate_name();
    let _ = mpv_bridge::crate_name();
    "local-rpc"
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Arc;
    use std::time::Duration;

    use axum::http::{header, StatusCode};
    use mpv_bridge::{
        MediaEngine, MockMpvEngine, OpenMediaPayload, PartialVideoModifiers, WindowMode,
    };

    use super::*;

    #[test]
    fn exposes_crate_name_and_strict_loopback_default_binding() {
        assert_eq!(crate_name(), "local-rpc");
        let cfg = RpcServerConfig::default();
        assert_eq!(cfg.port, FLOATPLAY_RPC_PORT);
        assert_eq!(cfg.bind_addr().ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(cfg.bind_addr().port(), 21470);
    }

    #[test]
    fn rpc_request_and_event_serde_match_ts_protocol_shapes() {
        let req_json = r#"{
            "type": "openMedia",
            "requestId": "req-42",
            "payload": {
                "url": "https://cdn.example.com/stream.m3u8",
                "startTimeSec": 30.5
            },
            "resolveWithYtdlp": true
        }"#;
        let parsed: RpcRequest = serde_json::from_str(req_json).unwrap();
        match parsed {
            RpcRequest::OpenMedia {
                request_id,
                payload,
                resolve_with_ytdlp,
            } => {
                assert_eq!(request_id.as_deref(), Some("req-42"));
                assert_eq!(payload.url, "https://cdn.example.com/stream.m3u8");
                assert_eq!(payload.start_time_sec, Some(30.5));
                assert_eq!(resolve_with_ytdlp, Some(true));
            }
            other => panic!("unexpected variant: {other:?}"),
        }

        let mod_req = RpcRequest::SetModifiers {
            request_id: Some("mod-1".to_string()),
            modifiers: PartialVideoModifiers {
                speed: Some(1.5),
                ..Default::default()
            },
        };
        let mod_val = serde_json::to_value(&mod_req).unwrap();
        assert_eq!(mod_val["type"], "setModifiers");
        assert_eq!(mod_val["requestId"], "mod-1");
        assert_eq!(mod_val["modifiers"]["speed"], 1.5);

        let closed_ev = RpcEvent::Closed {
            last_time_pos_sec: 123.4,
            url: Some("https://cdn.example.com/stream.m3u8".to_string()),
        };
        let closed_val = serde_json::to_value(&closed_ev).unwrap();
        assert_eq!(closed_val["type"], "closed");
        assert_eq!(closed_val["lastTimePosSec"], 123.4);

        let mode_ev = RpcEvent::WindowModeChanged {
            mode: WindowMode::GameHook,
        };
        let mode_val = serde_json::to_value(&mode_ev).unwrap();
        assert_eq!(mode_val["type"], "windowModeChanged");
        assert_eq!(mode_val["mode"], "game_hook");
    }

    #[tokio::test]
    async fn http_open_with_wait_true_completes_after_hud_approval_and_persists_origin() {
        let store_path = std::env::temp_dir().join(format!(
            "floatplay_lib_e2e_{}.json",
            uuid::Uuid::new_v4().simple()
        ));
        let auth_store = OriginAuthStore::load_or_init(&store_path, AuthConfig::default()).unwrap();
        let mut prompt_rx = auth_store.subscribe_prompts();

        let engine = Arc::new(MockMpvEngine::new());
        let bridge: Arc<dyn PlayerControlBridge> =
            Arc::new(EngineBridgeAdapter::new(engine.clone()));
        let ytdlp = Arc::new(YtDlpManager::system_only());

        let mut cfg = RpcServerConfig::for_testing();
        cfg.prompt_timeout = Duration::from_secs(5);

        let handle = spawn_rpc_server(cfg, bridge, auth_store.clone(), ytdlp)
            .await
            .unwrap();

        let client = reqwest::Client::new();
        let open_url = format!("{}/v1/open?wait=true", handle.http_url());
        let open_fut = client
            .post(open_url)
            .header(header::ORIGIN, "https://streamapp.example")
            .json(&OpenMediaPayload {
                url: "https://cdn.streamapp.example/ep1.mp4".to_string(),
                title: Some("Episode 1".to_string()),
                start_time_sec: Some(5.0),
                ..Default::default()
            })
            .send();

        let hud_task = tokio::spawn(async move {
            let prompt = tokio::time::timeout(Duration::from_secs(5), prompt_rx.recv())
                .await
                .expect("timed out waiting for AuthPrompt")
                .unwrap();
            assert_eq!(prompt.domain, "streamapp.example");
            auth_store
                .resolve_decision(AuthDecisionRequest {
                    prompt_id: Some(prompt.prompt_id),
                    origin: None,
                    approved: true,
                    remember: false,
                })
                .unwrap()
        });

        let (resp_res, decision_res) = tokio::join!(open_fut, hud_task);
        let resp = resp_res.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let json: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(json["ok"], true);
        let token = json["token"].as_str().unwrap().to_string();
        assert_eq!(decision_res.unwrap().token.as_deref(), Some(token.as_str()));

        assert_eq!(
            engine.state().await.media.as_ref().unwrap().url,
            "https://cdn.streamapp.example/ep1.mp4"
        );

        handle.stop().await;
        let _ = std::fs::remove_file(&store_path);
    }
}
