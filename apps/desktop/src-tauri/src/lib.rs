pub mod commands;
pub mod player;
pub mod state;

use std::sync::Arc;

use local_rpc::{spawn_rpc_server, AuthConfig, OriginAuthStore, RpcServerConfig, YtDlpManager};
use media_intel::{store_path_in_app_data, ProfileStore};
use overlay_win32::{GameHookBackend, NoopOverlayHost, OverlayHost};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager, WindowEvent,
};
use tauri_plugin_deep_link::DeepLinkExt;
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
use tracing::{info, warn};

use crate::player::{
    build_media_engine, handle_cli_args, handle_game_cursor_hotkey, reposition_inspector_if_open,
    resolve_shader_dir, spawn_auth_prompt_forwarder, spawn_engine_event_loop,
    toggle_main_visibility, HostRpcBridge,
};
use crate::state::{AppState, InspectorChangedPayload};

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

fn create_platform_overlay_host(app: &tauri::App) -> Box<dyn OverlayHost> {
    #[cfg(target_os = "windows")]
    {
        if let Some(main_win) = app.get_webview_window("main") {
            match main_win.hwnd() {
                Ok(hwnd) => {
                    match overlay_win32::Win32OverlayHost::attach_new_child(hwnd.0 as isize) {
                        Ok(host) => return Box::new(host),
                        Err(err) => {
                            warn!(error = %err, "failed to attach Win32 child HWND; falling back to NoopOverlayHost");
                        }
                    }
                }
                Err(err) => {
                    warn!(error = %err, "failed to query main HWND; falling back to NoopOverlayHost");
                }
            }
        }
        Box::new(NoopOverlayHost::default())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = app;
        Box::new(NoopOverlayHost::default())
    }
}

fn create_platform_game_hook() -> Box<dyn GameHookBackend> {
    #[cfg(target_os = "windows")]
    {
        Box::new(overlay_win32::Win32GameHookBackend::new())
    }
    #[cfg(not(target_os = "windows"))]
    {
        Box::new(overlay_win32::MockGameHookBackend::default())
    }
}

fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    let show_item = MenuItem::with_id(
        app,
        "toggle_show",
        "Show / Hide Overlay",
        true,
        None::<&str>,
    )?;
    let play_item = MenuItem::with_id(app, "toggle_pause", "Play / Pause", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "Quit FloatPlay", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show_item, &play_item, &quit_item])?;

    let mut builder = TrayIconBuilder::new()
        .tooltip("FloatPlay")
        .menu(&menu)
        .on_menu_event(|app_handle, event| match event.id.as_ref() {
            "toggle_show" => toggle_main_visibility(app_handle),
            "toggle_pause" => {
                if let Some(state) = app_handle.try_state::<Arc<AppState>>() {
                    let st = Arc::clone(state.inner());
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = st.engine.toggle_pause().await;
                        player::emit_state_and_rpc(Some(&handle), &st).await;
                    });
                }
            }
            "quit" => {
                app_handle.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_main_visibility(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    builder.build(app)?;
    Ok(())
}

/// Launches the Tauri v2 FloatPlay desktop host.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    init_tracing();

    let game_cursor_shortcut =
        Shortcut::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::Space);
    let show_hide_shortcut = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::KeyH);

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.show();
                let _ = win.unminimize();
                let _ = win.set_focus();
            }
            if let Some(state) = app.try_state::<Arc<AppState>>() {
                let app_handle = app.clone();
                let state_arc = Arc::clone(state.inner());
                tauri::async_runtime::spawn(async move {
                    handle_cli_args(&app_handle, &state_arc, argv, true).await;
                });
            }
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(move |app, shortcut, event| {
                    if event.state != ShortcutState::Pressed {
                        return;
                    }
                    if *shortcut == game_cursor_shortcut {
                        if let Some(state) = app.try_state::<Arc<AppState>>() {
                            handle_game_cursor_hotkey(app, state.inner());
                        }
                    } else if *shortcut == show_hide_shortcut {
                        toggle_main_visibility(app);
                    }
                })
                .build(),
        );

    builder
        .setup(move |app| {
            let app_data_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| std::env::temp_dir().join("floatplay"));
            let _ = std::fs::create_dir_all(&app_data_dir);
            let resource_dir = app.path().resource_dir().ok();
            let shader_dir = resolve_shader_dir(resource_dir.as_deref(), &app_data_dir);

            let overlay_host = create_platform_overlay_host(app);
            let wid = overlay_host.child_hwnd().map(|h| h as i64);
            let game_hook = create_platform_game_hook();

            let (engine, fallback_error) =
                build_media_engine(wid, resource_dir.as_deref(), &app_data_dir, &shader_dir);

            let profile_store = ProfileStore::load_or_init(store_path_in_app_data(&app_data_dir))
                .unwrap_or_else(|err| {
                    warn!(error = %err, "failed to load profile store; initializing empty store");
                    ProfileStore::in_app_data(&app_data_dir)
                });

            let auth_store = OriginAuthStore::load_or_init(
                app_data_dir.join("approved_origins.json"),
                AuthConfig::default().with_trust_any_extension_scheme(true),
            )
            .unwrap_or_else(|err| {
                warn!(error = %err, "failed to load origin auth store; using ephemeral store");
                OriginAuthStore::in_memory(
                    AuthConfig::default().with_trust_any_extension_scheme(true),
                )
            });

            let ytdlp = Arc::new(YtDlpManager::new(&app_data_dir));

            let app_state = Arc::new(AppState::new(
                engine,
                app_data_dir,
                shader_dir,
                overlay_host,
                game_hook,
                profile_store,
                auth_store,
                ytdlp,
                fallback_error,
            )?);

            app.manage(Arc::clone(&app_state));

            // Spawn localhost RPC server on 127.0.0.1:21470.
            let rpc_state = Arc::clone(&app_state);
            let rpc_app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let bridge = Arc::new(HostRpcBridge::new(
                    Arc::clone(&rpc_state),
                    Some(rpc_app_handle),
                ));
                match spawn_rpc_server(
                    RpcServerConfig::default(),
                    bridge,
                    rpc_state.auth_store.clone(),
                    Arc::clone(&rpc_state.ytdlp),
                )
                .await
                {
                    Ok(handle) => {
                        info!(url = %handle.http_url(), "FloatPlay local RPC server listening");
                        let mut guard = rpc_state.rpc_server.lock().await;
                        *guard = Some(handle);
                    }
                    Err(err) => {
                        warn!(error = %err, "failed to bind local RPC server on 127.0.0.1:21470");
                    }
                }
            });

            // Forward MediaEngine events & AuthPrompts to Tauri windows + RPC clients.
            spawn_engine_event_loop(app.handle().clone(), Arc::clone(&app_state));
            spawn_auth_prompt_forwarder(app.handle().clone(), Arc::clone(&app_state));

            // Register deep links & runtime URL callback (also supports portable Windows .exe).
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            {
                if let Err(err) = app.deep_link().register_all() {
                    warn!(error = %err, "failed to register deep-link schemes");
                }
            }
            {
                let dl_app = app.handle().clone();
                let dl_state = Arc::clone(&app_state);
                app.deep_link().on_open_url(move |event| {
                    let urls: Vec<String> =
                        event.urls().into_iter().map(|u| u.to_string()).collect();
                    let app_clone = dl_app.clone();
                    let state_clone = Arc::clone(&dl_state);
                    tauri::async_runtime::spawn(async move {
                        handle_cli_args(&app_clone, &state_clone, urls, false).await;
                    });
                });
            }

            // Register global shortcuts (ignore conflicts gracefully).
            if let Err(err) = app.global_shortcut().register(game_cursor_shortcut) {
                warn!(error = %err, "failed to register Ctrl+Shift+Space global shortcut");
            }
            if let Err(err) = app.global_shortcut().register(show_hide_shortcut) {
                warn!(error = %err, "failed to register Ctrl+Shift+H global shortcut");
            }

            if let Err(err) = setup_tray(app) {
                warn!(error = %err, "failed to initialize system tray icon");
            }

            // Process startup CLI args (.m3u / file path / floatplay:// URI).
            let startup_args: Vec<String> = std::env::args().collect();
            if startup_args.len() > 1 {
                let startup_app = app.handle().clone();
                let startup_state = Arc::clone(&app_state);
                tauri::async_runtime::spawn(async move {
                    handle_cli_args(&startup_app, &startup_state, startup_args, true).await;
                });
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            let label = window.label();
            if label == "main" {
                match event {
                    WindowEvent::Resized(size) => {
                        if let Some(state) = window.app_handle().try_state::<Arc<AppState>>() {
                            if let Ok(mut host) = state.overlay_host.lock() {
                                let _ = host.sync_bounds(
                                    i32::try_from(size.width).unwrap_or(480),
                                    i32::try_from(size.height).unwrap_or(270),
                                );
                            }
                            reposition_inspector_if_open(window.app_handle(), state.inner());
                        }
                    }
                    WindowEvent::Moved(_) | WindowEvent::Focused(true) => {
                        if let Some(state) = window.app_handle().try_state::<Arc<AppState>>() {
                            let (w, h) = window
                                .outer_size()
                                .map(|s| {
                                    (
                                        i32::try_from(s.width).unwrap_or(480),
                                        i32::try_from(s.height).unwrap_or(270),
                                    )
                                })
                                .unwrap_or((480, 270));
                            if let Ok(mut host) = state.overlay_host.lock() {
                                let _ = host.sync_bounds(w, h);
                            }
                            reposition_inspector_if_open(window.app_handle(), state.inner());
                        }
                    }
                    WindowEvent::CloseRequested { .. } => {
                        if let Some(inspector) = window.app_handle().get_webview_window("inspector")
                        {
                            let _ = inspector.destroy();
                        }
                        window.app_handle().exit(0);
                    }
                    _ => {}
                }
            } else if label == "inspector" {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = window.hide();
                    if let Some(state) = window.app_handle().try_state::<Arc<AppState>>() {
                        if let Ok(mut ov) = state.overlay.write() {
                            ov.inspector_open = false;
                        }
                    }
                    let _ = window.app_handle().emit(
                        "floatplay://inspector-changed",
                        InspectorChangedPayload {
                            open: false,
                            tab: None,
                        },
                    );
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_playback_state,
            commands::open_media,
            commands::close_media,
            commands::set_paused,
            commands::toggle_pause,
            commands::seek_media,
            commands::frame_step,
            commands::set_modifiers,
            commands::reset_modifiers,
            commands::set_window_mode,
            commands::set_opacity,
            commands::set_always_on_top,
            commands::set_hold_boost,
            commands::auto_blackbar_crop,
            commands::select_track,
            commands::add_subtitle,
            commands::toggle_inspector,
            commands::get_bookmarks,
            commands::add_bookmark,
            commands::remove_bookmark,
            commands::set_ab_loop,
            commands::skip_segment,
            commands::undo_last_skip,
            commands::set_skip_preferences,
            commands::respond_rpc_auth,
            commands::search_opensubtitles,
            commands::start_trakt_device_auth,
            commands::poll_trakt_device_auth,
            commands::disconnect_trakt,
            commands::list_game_processes,
            commands::attach_game_overlay,
            commands::detach_game_overlay,
        ])
        .run(tauri::generate_context!())
        .expect("error while running FloatPlay desktop application");
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use local_rpc::{AuthConfig, OriginAuthStore, PlayerControlBridge, YtDlpManager};
    use media_intel::ProfileStore;
    use mpv_bridge::{MediaEngine, MockMpvEngine, OpenMediaPayload, WindowMode};
    use overlay_win32::{
        AntiCheatFinding, FindingKind, MockGameHookBackend, MockProcessEntry, NoopOverlayHost,
        OverlayError, ProcessSnapshot, ServiceStatus,
    };

    use crate::player::{apply_opacity, apply_window_mode, open_media_unified, HostRpcBridge};
    use crate::state::AppState;

    fn test_app_state(
        mock_games: Vec<MockProcessEntry>,
        services: Vec<ServiceStatus>,
        fallback_error: Option<String>,
    ) -> Arc<AppState> {
        let dir = std::env::temp_dir().join(format!("floatplay_tauri_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let engine: Arc<dyn MediaEngine> = Arc::new(MockMpvEngine::new());
        let host = Box::new(NoopOverlayHost::default());
        let game_hook = Box::new(MockGameHookBackend::new(mock_games, services));
        let profile_store = ProfileStore::in_app_data(&dir);
        let auth_store = OriginAuthStore::in_memory(AuthConfig::default());
        let ytdlp = Arc::new(YtDlpManager::system_only());

        Arc::new(
            AppState::new(
                engine,
                dir.clone(),
                dir.join("shaders"),
                host,
                game_hook,
                profile_store,
                auth_store,
                ytdlp,
                fallback_error,
            )
            .expect("AppState::new"),
        )
    }

    #[tokio::test]
    async fn fallback_mock_engine_surfaces_error_and_opens_media() {
        let state = test_app_state(
            Vec::new(),
            Vec::new(),
            Some("libmpv missing; mock fallback".to_string()),
        );
        let initial = state.compose_playback_state().await;
        assert!(initial.idle);
        assert_eq!(
            initial.error.as_deref(),
            Some("libmpv missing; mock fallback")
        );

        let bridge = HostRpcBridge::new(Arc::clone(&state), None);
        bridge
            .open_media(OpenMediaPayload {
                url: "https://cdn.example.com/movie.mkv".to_string(),
                title: Some("Sample".to_string()),
                ..Default::default()
            })
            .await
            .expect("open_media");

        let after = bridge.state().await.unwrap();
        assert!(!after.idle);
        assert_eq!(
            after.media.as_ref().map(|m| m.url.as_str()),
            Some("https://cdn.example.com/movie.mkv")
        );
    }

    #[tokio::test]
    async fn window_mode_opacity_and_anticheat_refusal_work() {
        let games = vec![
            MockProcessEntry {
                snapshot: ProcessSnapshot {
                    pid: 1001,
                    exe_name: "SafeGame.exe".to_string(),
                    exe_path: None,
                    window_title: "Safe Game".to_string(),
                    loaded_modules: vec!["d3d11.dll".to_string()],
                },
                is_fullscreen: true,
            },
            MockProcessEntry {
                snapshot: ProcessSnapshot {
                    pid: 2002,
                    exe_name: "VALORANT-Win64-Shipping.exe".to_string(),
                    exe_path: None,
                    window_title: "VALORANT".to_string(),
                    loaded_modules: vec!["vgk.sys".to_string()],
                },
                is_fullscreen: true,
            },
        ];
        let services = vec![ServiceStatus {
            name: "vgc".to_string(),
            display_name: "Vanguard".to_string(),
            active: true,
            pid: Some(900),
        }];
        let _unused = AntiCheatFinding {
            kind: FindingKind::LoadedModule,
            matched_name: "vgk.sys".to_string(),
            rule: "vgk*".to_string(),
        };

        let state = test_app_state(games, services, None);
        apply_window_mode(None, &state, WindowMode::Standard)
            .await
            .unwrap();
        apply_opacity(None, &state, 0.5).await.unwrap();
        let st = state.compose_playback_state().await;
        assert_eq!(st.window_mode, WindowMode::Standard);
        assert!((st.opacity - 0.5).abs() < 1e-6);

        // Anti-cheat blocked PID must return BlockedByAntiCheat error.
        let mut hook = state.game_hook.lock().unwrap();
        let err = hook.attach(2002, &state.game_hook_config).unwrap_err();
        assert!(matches!(err, OverlayError::BlockedByAntiCheat { .. }));
    }

    #[tokio::test]
    async fn open_media_unified_rejects_disallowed_file_url_when_untrusted() {
        let state = test_app_state(Vec::new(), Vec::new(), None);
        let res = open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "file:///C:/secret.mkv".to_string(),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await;
        assert!(res.is_err());
    }
}
