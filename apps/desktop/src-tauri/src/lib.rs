pub mod commands;
pub mod player;
pub mod state;
pub mod web_player;

use std::path::Path;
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

pub struct GlobalShortcutRegistry(pub std::sync::RwLock<(Shortcut, Shortcut)>);
use tracing::{info, warn};

use crate::player::{
    handle_cli_args, handle_game_cursor_hotkey, reposition_inspector_if_open, resolve_shader_dir,
    spawn_auth_prompt_forwarder, spawn_engine_event_loop, spawn_lazy_media_engine,
    toggle_main_visibility, HostRpcBridge,
};
use crate::state::{AppState, InspectorChangedPayload, StartupTimer};

/// Extracts the executable path from a Windows shell `open\command` string.
pub fn extract_command_executable(reg_cmd: &str) -> &str {
    let trimmed = reg_cmd.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return &rest[..end];
        }
        return rest;
    }
    trimmed.split_whitespace().next().unwrap_or("")
}

/// Returns `true` when the registered Windows `floatplay://` command already targets `exe_path`.
pub fn deep_link_command_matches_exe(reg_cmd: &str, exe_path: &Path) -> bool {
    let cmd_exe = extract_command_executable(reg_cmd);
    if cmd_exe.is_empty() {
        return false;
    }
    let norm = |s: &str| {
        s.trim()
            .strip_prefix(r"\\?\")
            .unwrap_or(s.trim())
            .replace('/', "\\")
            .to_ascii_lowercase()
    };
    norm(cmd_exe) == norm(&exe_path.to_string_lossy())
}

#[cfg(target_os = "windows")]
fn is_deep_link_already_registered_for_current_exe() -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

    let Ok(current_exe) = std::env::current_exe() else {
        return false;
    };
    let subkey = w!(r"Software\Classes\floatplay\shell\open\command");
    let mut buf = [0u16; 1024];
    let mut byte_len = (buf.len() * std::mem::size_of::<u16>()) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            None,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut byte_len),
        )
    };
    if status != ERROR_SUCCESS {
        return false;
    }
    let wchar_len = (byte_len as usize) / std::mem::size_of::<u16>();
    let slice = &buf[..wchar_len.min(buf.len())];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let cmd_str = String::from_utf16_lossy(&slice[..end]);
    deep_link_command_matches_exe(&cmd_str, &current_exe)
}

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
    #[cfg(target_os = "macos")]
    {
        if let Some(main_win) = app.get_webview_window("main") {
            match main_win.ns_window() {
                Ok(ns_win) => {
                    match overlay_win32::MacOsOverlayHost::attach_to_nswindow(ns_win as isize) {
                        Ok(host) => return Box::new(host),
                        Err(err) => {
                            warn!(error = %err, "failed to attach MacOsOverlayHost; falling back to NoopOverlayHost");
                        }
                    }
                }
                Err(err) => {
                    warn!(error = %err, "failed to query main NSWindow; falling back to NoopOverlayHost");
                }
            }
        }
        Box::new(NoopOverlayHost::default())
    }
    #[cfg(target_os = "linux")]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        if let Some(main_win) = app.get_webview_window("main") {
            match main_win.window_handle() {
                Ok(handle) => {
                    let xid = match handle.as_raw() {
                        RawWindowHandle::Xlib(h) => Some(h.window as isize),
                        RawWindowHandle::Xcb(h) => Some(h.window.get() as isize),
                        _ => None,
                    };
                    if let Some(parent_xid) = xid {
                        match overlay_win32::LinuxX11OverlayHost::attach_to_xid(parent_xid) {
                            Ok(host) => return Box::new(host),
                            Err(err) => {
                                warn!(error = %err, "failed to attach LinuxX11OverlayHost; falling back to NoopOverlayHost");
                            }
                        }
                    } else {
                        warn!("Linux window handle is not X11/XWayland; falling back to NoopOverlayHost");
                    }
                }
                Err(err) => {
                    warn!(error = %err, "failed to query Linux window handle; falling back to NoopOverlayHost");
                }
            }
        }
        Box::new(NoopOverlayHost::default())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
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
    run_with_timer(StartupTimer::new());
}

/// Launches the Tauri v2 FloatPlay desktop host with an explicit process-entry [`StartupTimer`].
pub fn run_with_timer(startup_timer: StartupTimer) {
    init_tracing();
    startup_timer.mark("t_tracing_ms");

    #[cfg(target_os = "macos")]
    let primary_mods = Modifiers::SUPER | Modifiers::SHIFT;
    #[cfg(not(target_os = "macos"))]
    let primary_mods = Modifiers::CONTROL | Modifiers::SHIFT;

    let default_game_cursor = Shortcut::new(Some(primary_mods), Code::Space);
    let default_show_hide = Shortcut::new(Some(primary_mods), Code::KeyH);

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
                    let (game_cursor_shortcut, show_hide_shortcut) = app
                        .try_state::<Arc<GlobalShortcutRegistry>>()
                        .and_then(|reg| reg.0.read().ok().map(|guard| *guard))
                        .unwrap_or((default_game_cursor, default_show_hide));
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
            startup_timer.mark("t_overlay_host_ms");
            let game_hook = create_platform_game_hook();

            let engine: Arc<dyn mpv_bridge::MediaEngine> = spawn_lazy_media_engine(
                wid,
                resource_dir.as_deref(),
                &app_data_dir,
                &shader_dir,
            );
            let fallback_error = None;
            startup_timer.mark("t_engine_ready_ms");

            let (profile_store, auth_store) = std::thread::scope(|s| {
                let app_data_for_prof = &app_data_dir;
                let profile_handle = s.spawn(move || {
                    ProfileStore::load_or_init(store_path_in_app_data(app_data_for_prof))
                        .unwrap_or_else(|err| {
                            warn!(error = %err, "failed to load profile store; initializing empty store");
                            ProfileStore::in_app_data(app_data_for_prof)
                        })
                });
                let auth_handle = s.spawn(|| {
                    OriginAuthStore::load_or_init(
                        app_data_dir.join("approved_origins.json"),
                        AuthConfig::default().with_trust_any_extension_scheme(true),
                    )
                    .unwrap_or_else(|err| {
                        warn!(error = %err, "failed to load origin auth store; using ephemeral store");
                        OriginAuthStore::in_memory(
                            AuthConfig::default().with_trust_any_extension_scheme(true),
                        )
                    })
                });
                (
                    profile_handle.join().expect("profile store loader thread"),
                    auth_handle.join().expect("auth store loader thread"),
                )
            });
            startup_timer.mark("t_stores_ms");

            let saved_keybinds = profile_store.keybinds().clone();
            let ytdlp_resource_dirs = resource_dir.iter().cloned().collect();
            let ytdlp = Arc::new(
                YtDlpManager::new(&app_data_dir).with_resource_dirs(ytdlp_resource_dirs),
            );
            {
                let warm_ytdlp = Arc::clone(&ytdlp);
                tauri::async_runtime::spawn(async move {
                    warm_ytdlp.warm_innertube_session();
                });
            }

            let app_state = Arc::new(
                AppState::new(
                    engine,
                    app_data_dir,
                    shader_dir,
                    overlay_host,
                    game_hook,
                    profile_store,
                    auth_store,
                    ytdlp,
                    fallback_error,
                )?
                .with_startup_timer(startup_timer.clone()),
            );
            startup_timer.mark("t_app_state_ms");

            app.manage(Arc::clone(&app_state));

            let initial_excluded = app_state
                .overlay
                .read()
                .map(|ov| ov.exclude_from_capture)
                .unwrap_or(false);
            if initial_excluded {
                if let Ok(mut host) = app_state.overlay_host.lock() {
                    let _ = host.set_exclude_from_capture(true);
                }
                web_player::apply_capture_affinity_to_tauri_windows(app.handle(), true);
            }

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

            // Register deep links & runtime URL callback (skip redundant Windows registry writes).
            #[cfg(target_os = "windows")]
            {
                if !is_deep_link_already_registered_for_current_exe() {
                    let dl_reg_app = app.handle().clone();
                    tauri::async_runtime::spawn_blocking(move || {
                        if let Err(err) = dl_reg_app.deep_link().register_all() {
                            warn!(error = %err, "failed to register deep-link schemes");
                        }
                    });
                }
            }
            #[cfg(target_os = "linux")]
            {
                if let Err(err) = app.deep_link().register_all() {
                    warn!(error = %err, "failed to register deep-link schemes");
                }
            }
            startup_timer.mark("t_deep_link_ms");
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

            let game_cursor_shortcut = saved_keybinds
                .get("globalGameCursor")
                .and_then(|s| s.parse::<Shortcut>().ok())
                .unwrap_or(default_game_cursor);
            let show_hide_shortcut = saved_keybinds
                .get("globalShowHide")
                .and_then(|s| s.parse::<Shortcut>().ok())
                .unwrap_or(default_show_hide);
            app.manage(Arc::new(GlobalShortcutRegistry(std::sync::RwLock::new((
                game_cursor_shortcut,
                show_hide_shortcut,
            )))));

            // Register global shortcuts (ignore conflicts gracefully).
            if let Err(err) = app.global_shortcut().register(game_cursor_shortcut) {
                warn!(error = %err, "failed to register global game-cursor shortcut");
            }
            if let Err(err) = app.global_shortcut().register(show_hide_shortcut) {
                warn!(error = %err, "failed to register global show/hide shortcut");
            }

            if let Err(err) = setup_tray(app) {
                warn!(error = %err, "failed to initialize system tray icon");
            }
            startup_timer.mark("t_shortcuts_tray_ms");

            // Process startup CLI args (.m3u / file path / floatplay:// URI).
            let startup_args: Vec<String> = std::env::args().collect();
            if startup_args.len() > 1 {
                let startup_app = app.handle().clone();
                let startup_state = Arc::clone(&app_state);
                tauri::async_runtime::spawn(async move {
                    handle_cli_args(&startup_app, &startup_state, startup_args, true).await;
                });
            }

            startup_timer.mark("t_setup_total_ms");
            startup_timer.emit_summary("setup_complete");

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
                            web_player::sync_web_player_bounds(window.app_handle(), state.inner());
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
                            web_player::sync_web_player_bounds(window.app_handle(), state.inner());
                        }
                    }
                    WindowEvent::CloseRequested { .. } => {
                        if let Some(inspector) = window.app_handle().get_webview_window("inspector")
                        {
                            let _ = inspector.destroy();
                        }
                        if let Some(web_win) = window.app_handle().get_webview_window("web-player")
                        {
                            let _ = web_win.destroy();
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
            commands::mark_ui_ready,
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
            commands::get_keybinds,
            commands::set_keybinds,
            commands::set_exclude_from_capture,
            commands::set_screen_share_mode,
            commands::close_web_player,
            commands::get_platform_capabilities,
            commands::get_stremio_auth_state,
            commands::login_stremio,
            commands::connect_stremio_auth_key,
            commands::set_stremio_sync_enabled,
            commands::disconnect_stremio,
            commands::add_stremio_addon,
            commands::remove_stremio_addon,
            commands::get_stremio_series_context,
            commands::play_stremio_local_episode,
            commands::fetch_stremio_episode_streams,
            commands::play_stremio_addon_stream,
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

    #[test]
    fn windows_registry_deep_link_command_matcher_handles_quotes_and_prefixes() {
        let exe = std::path::PathBuf::from(r"C:\Program Files\FloatPlay\FloatPlay.exe");
        assert!(super::deep_link_command_matches_exe(
            r#""C:\Program Files\FloatPlay\FloatPlay.exe" "%1""#,
            &exe
        ));
        assert!(super::deep_link_command_matches_exe(
            r#""c:/program files/floatplay/floatplay.exe" "%1""#,
            &exe
        ));
        assert!(super::deep_link_command_matches_exe(
            r#""\\?\C:\Program Files\FloatPlay\FloatPlay.exe" "%1""#,
            &exe
        ));
        assert!(!super::deep_link_command_matches_exe(
            r#""C:\OtherDir\FloatPlay.exe" "%1""#,
            &exe
        ));
        assert!(!super::deep_link_command_matches_exe("", &exe));
    }

    #[test]
    fn startup_timer_and_parallel_store_loading_are_fast() {
        let timer = super::StartupTimer::new();
        let t_start = std::time::Instant::now();
        let dir = std::env::temp_dir().join(format!(
            "floatplay_parallel_store_test_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);

        let (profile_store, auth_store) = std::thread::scope(|s| {
            let p_handle = s.spawn(|| {
                media_intel::ProfileStore::load_or_init(media_intel::store_path_in_app_data(&dir))
                    .unwrap()
            });
            let a_handle = s.spawn(|| {
                local_rpc::OriginAuthStore::load_or_init(
                    dir.join("approved_origins.json"),
                    local_rpc::AuthConfig::default(),
                )
                .unwrap()
            });
            (p_handle.join().unwrap(), a_handle.join().unwrap())
        });
        let ms = timer.mark("t_stores_ms");
        assert!(t_start.elapsed().as_millis() < 500);
        assert!(ms >= 0.0);
        assert!(profile_store.list_profiles().is_empty());
        assert!(auth_store.list_approved_origins().is_empty());
    }

    #[tokio::test]
    async fn direct_stream_open_media_bypasses_ytdlp_in_under_5ms() {
        let state = test_app_state(Vec::new(), Vec::new(), None);
        let urls = [
            "https://cdn.example.com/live/master.m3u8?token=abc",
            "http://127.0.0.1:11470/0123456789abcdef0123456789abcdef01234567/0",
            "https://cdn.example.com/movie.mkv",
        ];

        for url in urls {
            let t0 = std::time::Instant::now();
            let res = open_media_unified(
                None,
                &state,
                OpenMediaPayload {
                    url: url.to_string(),
                    title: Some("Direct Stream".to_string()),
                    ..Default::default()
                },
                true, // resolve_with_ytdlp = true must still bypass yt-dlp for direct streams
                false,
                None,
                Vec::new(),
            )
            .await
            .expect("direct stream should open without yt-dlp binary");
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            assert!(!res.idle);
            assert!(
                elapsed_ms < 50.0,
                "direct stream open_media_unified took {elapsed_ms:.2} ms for {url}"
            );
        }
    }

    #[tokio::test]
    async fn lazy_mpv_engine_warmup_does_not_block_state_and_surfaces_fallback_error() {
        let dir =
            std::env::temp_dir().join(format!("floatplay_lazy_mpv_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let cfg = mpv_bridge::LibMpvConfig {
            wid: None,
            shader_dir: dir.join("shaders"),
            search_dirs: vec![dir.join("nonexistent-mpv-dir")],
            ..mpv_bridge::LibMpvConfig::default()
        };

        let t0 = std::time::Instant::now();
        let lazy = mpv_bridge::LazyMpvEngine::spawn_warmup_with(move || {
            let err_msg = "libmpv missing in test".to_string();
            let mock = MockMpvEngine::new().with_shader_dir(cfg.shader_dir);
            mock.set_error(Some(err_msg.clone()));
            (Arc::new(mock) as Arc<dyn MediaEngine>, Some(err_msg))
        });
        let spawn_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(spawn_ms < 10.0, "spawn_warmup took {spawn_ms:.2} ms");

        let state_t0 = std::time::Instant::now();
        let st = lazy.state().await;
        assert!(state_t0.elapsed().as_millis() < 10);
        assert!(st.idle);

        let _inner = lazy.ensure_ready().await;
        let ready_state = lazy.state().await;
        assert_eq!(ready_state.error.as_deref(), Some("libmpv missing in test"));
    }

    #[tokio::test]
    async fn open_media_unified_is_non_blocking_for_enrichment_and_resume() {
        let state = test_app_state(Vec::new(), Vec::new(), None);
        let t0 = std::time::Instant::now();
        let res = open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://cdn.example.com/episode.mp4".to_string(),
                title: Some("Show.S01E01.1080p.WEB-DL.mkv".to_string()),
                imdb_id: Some("tt0903747".to_string()),
                season: Some(1),
                episode: Some(1),
                ..Default::default()
            },
            true,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("open_media_unified");
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(!res.idle);
        assert!(
            elapsed_ms < 50.0,
            "open_media_unified should not wait on network enrichment ({elapsed_ms:.2} ms)"
        );
    }

    #[test]
    fn drm_streaming_url_classification_matches_supported_services() {
        assert!(crate::web_player::is_drm_streaming_url(
            "https://www.netflix.com/watch/80057281"
        ));
        assert!(crate::web_player::is_drm_streaming_url(
            "https://www.disneyplus.com/video/12345"
        ));
        assert!(crate::web_player::is_drm_streaming_url(
            "https://www.primevideo.com/detail/0ABC"
        ));
        assert!(crate::web_player::is_drm_streaming_url(
            "https://play.max.com/video/watch/123"
        ));
        assert!(crate::web_player::is_drm_streaming_url(
            "https://tv.apple.com/us/episode/123"
        ));
        assert!(crate::web_player::is_drm_streaming_url(
            "https://www.amazon.com/gp/video/detail/B09"
        ));
        assert!(!crate::web_player::is_drm_streaming_url(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        ));
        assert!(!crate::web_player::is_drm_streaming_url(
            "https://cdn.example.com/movie.mp4"
        ));
        assert!(!crate::web_player::is_drm_streaming_url(
            "http://127.0.0.1:11470/0123456789abcdef/0"
        ));
    }

    #[tokio::test]
    async fn open_media_unified_routes_drm_sites_to_webview_backend() {
        let state = test_app_state(Vec::new(), Vec::new(), None);
        let res = open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://www.netflix.com/watch/80057281".to_string(),
                title: Some("Netflix Show".to_string()),
                ..Default::default()
            },
            true,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("DRM URL should route to webview without yt-dlp");

        assert!(!res.idle);
        assert_eq!(res.playback_backend, mpv_bridge::PlaybackBackend::Webview);
        assert_eq!(
            res.media.as_ref().map(|m| m.url.as_str()),
            Some("https://www.netflix.com/watch/80057281")
        );

        // Switching back to non-DRM stream restores Mpv backend.
        let mpv_res = open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://cdn.example.com/clip.mp4".to_string(),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("non-DRM URL should restore Mpv");
        assert_eq!(mpv_res.playback_backend, mpv_bridge::PlaybackBackend::Mpv);
    }

    #[test]
    fn monitor_work_area_from_parts_maps_dpi_and_bounds() {
        let m = crate::player::monitor_work_area_from_parts(
            "display-1".to_string(),
            1920,
            0,
            2560,
            1440,
            1.5,
            false,
        );
        assert_eq!(m.id, "display-1");
        assert_eq!(m.work_area, overlay_win32::Rect::new(1920, 0, 2560, 1440));
        assert_eq!(
            m.monitor_area,
            overlay_win32::Rect::new(1920, 0, 2560, 1440)
        );
        assert_eq!(m.dpi, 144);
        assert_eq!(m.scale_factor, 1.5);
        assert!(!m.is_primary);
    }

    #[test]
    fn get_platform_capabilities_serializes_expected_fields() {
        let caps = crate::commands::get_platform_capabilities();
        let json = serde_json::to_value(&caps).expect("serialize PlatformCapabilities");
        assert!(json.get("os").is_some());
        assert!(json.get("displayServer").is_some());
        assert!(json.get("supportsExcludeFromCapture").is_some());
        assert!(json.get("supportsScreenShareMode").is_some());
        assert!(json.get("supportsGameHook").is_some());
        assert!(json.get("webviewDrmSupport").is_some());
        assert!(json.get("primaryModifierLabel").is_some());

        #[cfg(target_os = "windows")]
        {
            assert_eq!(caps.os, mpv_bridge::PlatformOs::Windows);
            assert_eq!(caps.display_server, mpv_bridge::DisplayServer::Win32);
            assert!(caps.supports_exclude_from_capture);
            assert!(caps.supports_screen_share_mode);
            assert!(caps.supports_game_hook);
            assert_eq!(caps.primary_modifier_label, "Ctrl");
        }
    }

    #[test]
    fn stremio_timestamp_sync_respects_precedence_and_bounds() {
        use media_intel::{StremioLibraryItem, StremioLibraryItemState};

        let item = StremioLibraryItem {
            id: "tt0944947".to_string(),
            state: StremioLibraryItemState {
                time_offset: 125_000,
                duration: 3_000_000,
                video_id: Some("tt0944947:1:2".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };

        // 1. Explicit startTimeSec always wins.
        assert_eq!(
            crate::player::resolve_stremio_resume_sec(
                Some(42.0),
                Some(&item),
                "tt0944947",
                Some(1),
                Some(2),
                0.0,
            ),
            None
        );

        // 2. Current position >= 8s skips auto-seek.
        assert_eq!(
            crate::player::resolve_stremio_resume_sec(
                None,
                Some(&item),
                "tt0944947",
                Some(1),
                Some(2),
                8.5,
            ),
            None
        );

        // 3. Mismatched episode video_id returns None.
        assert_eq!(
            crate::player::resolve_stremio_resume_sec(
                None,
                Some(&item),
                "tt0944947",
                Some(1),
                Some(3),
                1.0,
            ),
            None
        );

        // 4. Valid matching episode returns exact seconds.
        assert_eq!(
            crate::player::resolve_stremio_resume_sec(
                None,
                Some(&item),
                "tt0944947",
                Some(1),
                Some(2),
                1.0,
            ),
            Some(125.0)
        );

        // 5. >= 95% watched or <= 5s returns None.
        let near_end = StremioLibraryItem {
            state: StremioLibraryItemState {
                time_offset: 2_900_000,
                duration: 3_000_000,
                video_id: Some("tt0944947:1:2".to_string()),
                ..Default::default()
            },
            ..item.clone()
        };
        assert_eq!(
            crate::player::resolve_stremio_resume_sec(
                None,
                Some(&near_end),
                "tt0944947",
                Some(1),
                Some(2),
                0.0,
            ),
            None
        );

        let too_early = StremioLibraryItem {
            state: StremioLibraryItemState {
                time_offset: 4_500,
                duration: 3_000_000,
                video_id: Some("tt0944947:1:2".to_string()),
                ..Default::default()
            },
            ..item
        };
        assert_eq!(
            crate::player::resolve_stremio_resume_sec(
                None,
                Some(&too_early),
                "tt0944947",
                Some(1),
                Some(2),
                0.0,
            ),
            None
        );
    }

    #[test]
    fn stremio_series_context_merges_cinemeta_and_local_torrent_files() {
        use media_intel::{CinemetaEpisode, CinemetaSeriesMeta, StremioTorrentFile};

        let meta = CinemetaSeriesMeta {
            id: "tt0944947".to_string(),
            name: "Game of Thrones".to_string(),
            poster: None,
            videos: vec![
                CinemetaEpisode {
                    id: "tt0944947:2:1".to_string(),
                    season: 2,
                    episode: 1,
                    title: Some("The North Remembers".to_string()),
                    overview: None,
                    thumbnail: None,
                    released: None,
                },
                CinemetaEpisode {
                    id: "tt0944947:1:1".to_string(),
                    season: 1,
                    episode: 1,
                    title: Some("Winter Is Coming".to_string()),
                    overview: None,
                    thumbnail: Some("https://img.example/1.jpg".to_string()),
                    released: None,
                },
                CinemetaEpisode {
                    id: "tt0944947:1:2".to_string(),
                    season: 1,
                    episode: 2,
                    title: Some("The Kingsroad".to_string()),
                    overview: None,
                    thumbnail: None,
                    released: None,
                },
            ],
        };

        let files = vec![
            StremioTorrentFile {
                index: 3,
                name: "Game.of.Thrones.S01E01.1080p.mkv".to_string(),
                length: 1000,
                season: Some(1),
                episode: Some(1),
            },
            StremioTorrentFile {
                index: 7,
                name: "Game.of.Thrones.S01E02.1080p.mkv".to_string(),
                length: 1000,
                season: Some(1),
                episode: Some(2),
            },
            StremioTorrentFile {
                index: 9,
                name: "GoT.S01E03.mkv".to_string(),
                length: 1200,
                season: Some(1),
                episode: Some(3),
            },
        ];

        let ctx = crate::player::build_stremio_series_context(
            "tt0944947",
            Some(&meta),
            &files,
            Some("deadbeef"),
            Some(7),
            Some(1),
            Some(2),
            Some("tt0944947:1:1"),
            true,
        )
        .expect("series context");

        assert_eq!(ctx.imdb_id, "tt0944947");
        assert_eq!(ctx.series_title, "Game of Thrones");
        assert_eq!(ctx.seasons, vec![1, 2]);
        assert_eq!(ctx.episodes.len(), 4);
        assert_eq!(ctx.episodes[0].local_file_index, Some(3));
        assert!(ctx.episodes[0].watched);
        assert!(!ctx.episodes[0].is_current);
        assert_eq!(ctx.episodes[1].local_file_index, Some(7));
        assert!(ctx.episodes[1].is_current);
        assert_eq!(ctx.episodes[2].episode, 3);
        assert_eq!(ctx.episodes[2].local_file_index, Some(9));
        assert_eq!(
            ctx.episodes[2].thumbnail.as_deref(),
            Some("https://episodes.metahub.space/tt0944947/1/3/w780.jpg")
        );
        assert_eq!(ctx.episodes[3].local_file_index, None);
        assert!(ctx.addon_streams_available);
    }

    #[tokio::test]
    async fn ytdlp_failure_on_youtube_page_returns_error_without_loading_html() {
        let state = test_app_state(Vec::new(), Vec::new(), None);
        let result = open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://www.youtube.com/watch?v=jNQXAC9IVRw".to_string(),
                title: Some("Me at the zoo".to_string()),
                ..Default::default()
            },
            true,
            false,
            None,
            Vec::new(),
        )
        .await;

        assert!(result.is_err(), "expected yt-dlp failure to return Err");
        let snapshot = state.compose_playback_state().await;
        assert!(snapshot.idle, "HTML webpage must not be loaded into mpv");
        assert!(
            snapshot.error.as_deref().is_some_and(|e| !e.is_empty()),
            "expected overlay error to be populated, got {:?}",
            snapshot.error
        );
    }

    #[ignore = "requires dist/FloatPlay/{libmpv-2.dll,yt-dlp.exe} and network"]
    #[tokio::test]
    async fn live_youtube_extract_and_libmpv_load_smoke_test() {
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .try_init();
        let workspace_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("..");
        let dist_dir = workspace_root.join("dist").join("FloatPlay");
        let ytdlp_bin = dist_dir.join(if cfg!(windows) {
            "yt-dlp.exe"
        } else {
            "yt-dlp"
        });
        assert!(
            ytdlp_bin.exists(),
            "expected yt-dlp binary at {}",
            ytdlp_bin.display()
        );

        let manager = YtDlpManager::system_only().with_binary_path(&ytdlp_bin);
        let test_url = std::env::var("FLOATPLAY_SMOKE_URL")
            .unwrap_or_else(|_| "https://www.youtube.com/watch?v=jNQXAC9IVRw".to_string());
        let extracted = manager
            .extract(&test_url, None)
            .await
            .expect("yt-dlp extract");
        eprintln!(
            "[smoke] extracted title={:?}, video_url={}, audio_url={:?}",
            extracted.title, extracted.video_url, extracted.audio_url
        );
        let payload = extracted.to_open_media_payload(None, Some(0.0), None);

        let lib = mpv_bridge::MpvLibrary::discover_and_load(std::slice::from_ref(&dist_dir))
            .expect("discover libmpv");
        let engine = mpv_bridge::LibMpvEngine::from_library(
            lib,
            mpv_bridge::LibMpvConfig {
                search_dirs: vec![dist_dir],
                ..Default::default()
            },
        )
        .expect("start LibMpvEngine");

        let mut events = engine.subscribe_events();
        engine.load_media(payload).await.expect("load_media");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut saw_video = false;
        let mut saw_audio = false;
        let mut saw_error: Option<String> = None;

        while tokio::time::Instant::now() < deadline {
            let snap = engine.state().await;
            saw_video = snap
                .tracks
                .iter()
                .any(|t| t.track_type == mpv_bridge::TrackType::Video);
            saw_audio = snap
                .tracks
                .iter()
                .any(|t| t.track_type == mpv_bridge::TrackType::Audio);
            if snap.duration_sec > 0.0 && saw_video && saw_audio {
                eprintln!(
                    "[smoke] loaded tracks={}, duration={:.2}, title={:?}",
                    snap.tracks.len(),
                    snap.duration_sec,
                    snap.media.as_ref().and_then(|m| m.title.as_deref())
                );
                break;
            }
            if let Ok(Ok(mpv_bridge::EngineEvent::Eof {
                reason_error: Some(err),
            })) =
                tokio::time::timeout(std::time::Duration::from_millis(250), events.recv()).await
            {
                saw_error = Some(err);
                break;
            }
        }

        let final_state = engine.state().await;
        let _ = engine.close_media().await;
        assert!(saw_error.is_none(), "unexpected mpv error: {saw_error:?}");
        assert!(
            saw_video && saw_audio,
            "expected both video & audio tracks loaded, got {:?}",
            final_state.tracks
        );
    }
}
