//! Reproducible startup warmup and `load_media` dispatch timing tests for `mpv-bridge`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mpv_bridge::{
    build_discovery_candidates, build_priority_candidates, platform_library_filenames, EngineError,
    EngineEvent, LazyMpvEngine, LibMpvConfig, LibMpvEngine, MediaEngine, MockMpvEngine, MpvLibrary,
    MpvOp, OpenMediaPayload,
};

#[tokio::test]
async fn mock_load_media_dispatch_and_header_skip_timing() {
    let engine = MockMpvEngine::new();

    // Two consecutive headerless loads should emit zero `referrer`/`user-agent`/`http-header-fields` ops.
    let t0 = Instant::now();
    engine
        .load_media(OpenMediaPayload {
            url: "http://127.0.0.1:11470/hash/0".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    let first_us = t0.elapsed().as_micros();

    let t1 = Instant::now();
    engine
        .load_media(OpenMediaPayload {
            url: "https://cdn.example.com/master.m3u8".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    let second_us = t1.elapsed().as_micros();

    let ops = engine.mpv_ops_history();
    assert!(
        !ops.iter().any(|op| matches!(
            op,
            MpvOp::SetPropertyString { name, .. }
                if name == "referrer" || name == "user-agent" || name == "http-header-fields"
        )),
        "headerless loads should skip clearing already-empty header properties"
    );

    // Loading with headers sets them; subsequent headerless load clears them once.
    let mut headers = BTreeMap::new();
    headers.insert("Referer".to_string(), "https://example.com/".to_string());
    engine
        .load_media(OpenMediaPayload {
            url: "https://cdn.example.com/protected.m3u8".to_string(),
            headers: Some(headers),
            ..Default::default()
        })
        .await
        .unwrap();

    engine.clear_history();
    engine
        .load_media(OpenMediaPayload {
            url: "https://cdn.example.com/public.mp4".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    let clear_ops = engine.mpv_ops_history();
    assert!(
        clear_ops.iter().any(|op| matches!(
            op,
            MpvOp::SetPropertyString { name, value } if name == "referrer" && value.is_empty()
        )),
        "transitioning from custom headers to headerless payload must clear stale headers"
    );

    eprintln!(
        "[bench] mock_load_media first={}us second={}us",
        first_us, second_us
    );
    assert!(
        first_us < 20_000 && second_us < 20_000,
        "mock load_media should dispatch well under 20ms (got {first_us}us / {second_us}us)"
    );
}

#[tokio::test]
async fn lazy_mpv_engine_nonblocking_warmup_and_fallback() {
    let start = Instant::now();
    let lazy = LazyMpvEngine::spawn_warmup_with(|| {
        std::thread::sleep(Duration::from_millis(80));
        let mock = MockMpvEngine::new();
        let err = "simulated missing libmpv".to_string();
        mock.set_error(Some(err.clone()));
        (Arc::new(mock) as Arc<dyn MediaEngine>, Some(err))
    });

    let mut rx = lazy.subscribe_events();
    let initial_state = lazy.state().await;
    let boot_ms = start.elapsed().as_millis();

    eprintln!("[bench] lazy_mpv_engine spawn+state non-blocking boot={boot_ms}ms");
    assert!(
        boot_ms < 40,
        "LazyMpvEngine spawn_warmup + state() blocked for {boot_ms}ms"
    );
    assert!(initial_state.idle);
    assert!(!lazy.is_ready());

    let ready_start = Instant::now();
    lazy.load_media(OpenMediaPayload {
        url: "https://cdn.example.com/video.mp4".to_string(),
        ..Default::default()
    })
    .await
    .unwrap();
    let load_waited_ms = ready_start.elapsed().as_millis();

    eprintln!(
        "[bench] lazy_mpv_engine load_media_after_warmup={load_waited_ms}ms warmup_recorded={:?}ms",
        lazy.warmup_duration_ms()
    );

    assert!(lazy.is_ready());
    assert!(lazy.warmup_duration_ms().is_some());
    assert_eq!(
        lazy.fallback_error().as_deref(),
        Some("simulated missing libmpv")
    );
    assert!(!lazy.state().await.idle);

    let mut saw_fallback_error_event = false;
    let mut saw_loaded_state = false;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    while !(saw_fallback_error_event && saw_loaded_state) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(EngineEvent::StateChanged { state })) => {
                if state.error.as_deref() == Some("simulated missing libmpv") {
                    saw_fallback_error_event = true;
                }
                if !state.idle {
                    saw_loaded_state = true;
                }
            }
            Ok(Ok(_)) => {}
            _ => break,
        }
    }
    assert!(saw_fallback_error_event);
    assert!(saw_loaded_state);
}

#[tokio::test]
async fn lazy_mpv_engine_works_when_spawned_outside_tokio_runtime() {
    let lazy = std::thread::spawn(|| {
        LazyMpvEngine::spawn_warmup_with(|| {
            let mock = MockMpvEngine::new();
            (Arc::new(mock) as Arc<dyn MediaEngine>, None)
        })
    })
    .join()
    .unwrap();

    let mut rx = lazy.subscribe_events();
    lazy.load_media(OpenMediaPayload {
        url: "https://cdn.example.com/clip.mkv".to_string(),
        ..Default::default()
    })
    .await
    .unwrap();

    let mut saw_tracks = false;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    while !saw_tracks {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(EngineEvent::TracksChanged { .. })) => {
                saw_tracks = true;
            }
            Ok(Ok(_)) => {}
            _ => break,
        }
    }
    assert!(saw_tracks);
    assert!(lazy.is_ready());
}

#[test]
fn priority_discovery_excludes_path_dirs() {
    let custom_dir = PathBuf::from("/floatplay/custom-bin");
    let priority = build_priority_candidates(std::slice::from_ref(&custom_dir));
    let full = build_discovery_candidates(std::slice::from_ref(&custom_dir));
    let expected_name = platform_library_filenames()[0];

    assert!(priority
        .iter()
        .any(|p| p == &custom_dir.join(expected_name)));
    assert!(full.len() >= priority.len());
    // Bare library name fallback should only appear in full discovery, not priority discovery.
    assert!(!priority.iter().any(|p| p == &PathBuf::from(expected_name)));
    assert!(full.iter().any(|p| p == &PathBuf::from(expected_name)));
}

#[tokio::test]
async fn conditional_real_libmpv_warmup_and_load_bench() {
    let discover_start = Instant::now();
    match MpvLibrary::discover_and_load(&[]) {
        Ok(lib) => {
            let discover_ms = discover_start.elapsed().as_millis();
            let init_start = Instant::now();
            let engine = LibMpvEngine::from_library(lib, LibMpvConfig::default()).unwrap();
            let init_ms = init_start.elapsed().as_millis();

            let lazy_start = Instant::now();
            let lazy =
                LazyMpvEngine::spawn_warmup(LibMpvConfig::default(), PathBuf::from("shaders"));
            let lazy_boot_ms = lazy_start.elapsed().as_millis();
            let _ = lazy.ensure_ready().await;
            let lazy_total_ms = lazy_start.elapsed().as_millis();

            drop(engine);
            eprintln!(
                "[bench] real_libmpv discover={}ms init={}ms lazy_boot={}ms lazy_total={}ms",
                discover_ms, init_ms, lazy_boot_ms, lazy_total_ms
            );
            assert!(lazy_boot_ms < 20);
        }
        Err(EngineError::LibraryNotFound { .. }) => {
            eprintln!(
                "[bench] real_libmpv skipped (libmpv absent in default search dirs; discover_and_load took {}ms)",
                discover_start.elapsed().as_millis()
            );
        }
        Err(other) => panic!("unexpected libmpv discovery error: {other:?}"),
    }
}
