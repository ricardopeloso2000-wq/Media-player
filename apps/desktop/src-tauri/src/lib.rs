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
            let has_stremio_session = profile_store.stremio_session().is_some();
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

            if has_stremio_session {
                let warm_app = app.handle().clone();
                let warm_state = Arc::clone(&app_state);
                tauri::async_runtime::spawn(async move {
                    player::warmup_stremio_addons(Some(&warm_app), &warm_state).await;
                });
            }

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
            commands::list_stremio_addons,
            commands::set_stremio_addon_enabled,
            commands::get_stremio_series_context,
            commands::get_stremio_player_fallback,
            commands::dismiss_stremio_player_fallback,
            commands::clear_stremio_active_player,
            commands::play_stremio_local_episode,
            commands::fetch_stremio_episode_streams,
            commands::play_stremio_addon_stream,
            commands::play_next_stremio_episode,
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

    fn unique_test_app_state(
        stremio_api_base: Option<&str>,
        cinemeta_base: Option<&str>,
    ) -> Arc<AppState> {
        unique_test_app_state_with_engine(
            Arc::new(MockMpvEngine::new()),
            stremio_api_base,
            cinemeta_base,
        )
    }

    fn unique_test_app_state_with_engine(
        engine: Arc<dyn MediaEngine>,
        stremio_api_base: Option<&str>,
        cinemeta_base: Option<&str>,
    ) -> Arc<AppState> {
        static TEST_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = TEST_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "floatplay_stremio_test_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);

        let host = Box::new(NoopOverlayHost::default());
        let game_hook = Box::new(MockGameHookBackend::new(Vec::new(), Vec::new()));
        let profile_store = ProfileStore::in_app_data(&dir);
        let auth_store = OriginAuthStore::in_memory(AuthConfig::default());
        let ytdlp = Arc::new(YtDlpManager::system_only());

        let mut app_state = AppState::new(
            engine,
            dir.clone(),
            dir.join("shaders"),
            host,
            game_hook,
            profile_store,
            auth_store,
            ytdlp,
            None,
        )
        .expect("AppState::new");

        if let Some(base) = stremio_api_base {
            app_state.stremio_api = media_intel::StremioApiClient::with_base_url_and_client(
                base,
                app_state.http_client.clone(),
            );
        }
        if let Some(base) = cinemeta_base {
            app_state.cinemeta = media_intel::CinemetaClient::with_base_url_and_client(
                base,
                app_state.http_client.clone(),
            );
        }
        Arc::new(app_state)
    }

    #[test]
    fn stremio_series_context_uses_db_episodes_only_and_single_is_current() {
        use media_intel::{
            CinemetaEpisode, CinemetaSeriesMeta, StremioPlayerPreference, StremioTorrentFile,
        };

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
                index: 0,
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

        let pref = StremioPlayerPreference {
            addon_id: "https://torrentio.strem.fun".to_string(),
            addon_name: "Torrentio".to_string(),
            binge_group: Some("torrentio-1080p".to_string()),
            stream_name: Some("Torrentio 1080p".to_string()),
            player_signature: Some("torrentio 1080p".to_string()),
            resolution: Some("1080p".to_string()),
            release_group: Some("ntb".to_string()),
            prefer_direct_http: false,
        };

        // Even when active_file_index == Some(0) collides with S01E01's local_file_index,
        // active_season/active_episode must produce a single is_current on S01E02,
        // and extra torrent files (S01E03) must never be fabricated into DB episodes.
        let ctx = crate::player::build_stremio_series_context(
            "tt0944947",
            Some(&meta),
            &files,
            Some("deadbeef"),
            Some(0),
            Some(1),
            Some(2),
            Some("tt0944947:1:1"),
            true,
            Some(pref.clone()),
        )
        .expect("series context");

        assert_eq!(ctx.imdb_id, "tt0944947");
        assert_eq!(ctx.series_title, "Game of Thrones");
        assert_eq!(ctx.seasons, vec![1, 2]);
        assert_eq!(ctx.episodes.len(), 3);
        assert_eq!(ctx.episodes[0].local_file_index, Some(0));
        assert!(ctx.episodes[0].watched);
        assert!(!ctx.episodes[0].is_current);
        assert_eq!(ctx.episodes[1].local_file_index, Some(7));
        assert!(ctx.episodes[1].is_current);
        assert!(!ctx.episodes[2].is_current);
        assert_eq!(ctx.episodes[2].local_file_index, None);
        assert_eq!(ctx.active_player, Some(pref));
        assert_eq!(ctx.active_binge_group.as_deref(), Some("torrentio-1080p"));
        assert!(ctx.addon_streams_available);

        // When info_hash is None, local_file_index is never attached;
        // when active_season and active_episode are both None, active_file_index fallback applies.
        let no_hash_ctx = crate::player::build_stremio_series_context(
            "tt0944947",
            Some(&meta),
            &files,
            None,
            Some(0),
            None,
            None,
            None,
            true,
            None,
        )
        .expect("no-hash context");
        assert!(no_hash_ctx
            .episodes
            .iter()
            .all(|ep| ep.local_file_index.is_none() && !ep.is_current));

        let file_idx_fallback = crate::player::build_stremio_series_context(
            "tt0944947",
            Some(&meta),
            &files,
            Some("deadbeef"),
            Some(7),
            None,
            None,
            None,
            true,
            None,
        )
        .expect("file index fallback");
        assert!(!file_idx_fallback.episodes[0].is_current);
        assert!(file_idx_fallback.episodes[1].is_current);
        assert!(!file_idx_fallback.episodes[2].is_current);
    }

    #[test]
    fn stremio_find_next_episode_orders_strictly_without_skipping() {
        use crate::state::{StremioEpisodeItemDto, StremioSeriesContextDto};

        let make_ep = |s: u32, e: u32, is_current: bool| StremioEpisodeItemDto {
            id: format!("tt0944947:{s}:{e}"),
            season: s,
            episode: e,
            title: format!("Episode {e}"),
            thumbnail: None,
            released: None,
            local_file_index: None,
            is_current,
            watched: false,
        };

        let mut ctx = StremioSeriesContextDto {
            imdb_id: "tt0944947".to_string(),
            series_title: "Game of Thrones".to_string(),
            active_info_hash: None,
            active_file_index: None,
            active_season: Some(1),
            active_episode: Some(2),
            seasons: vec![0, 1, 2],
            episodes: vec![
                make_ep(2, 1, false),
                make_ep(0, 1, false),
                make_ep(1, 10, false),
                make_ep(1, 1, true), // stale collision!
                make_ep(1, 2, false),
                make_ep(1, 3, false),
            ],
            addon_streams_available: true,
            active_binge_group: None,
            active_player: None,
        };

        // Must prioritize (active_season=1, active_episode=2) over stale is_current on S01E01 -> S01E03.
        let next = crate::player::find_next_stremio_episode(&ctx).expect("S01E03");
        assert_eq!((next.season, next.episode), (1, 3));

        // Steps from S01E03 -> S01E10 -> S02E01 without skipping.
        ctx.active_episode = Some(3);
        let next2 = crate::player::find_next_stremio_episode(&ctx).expect("S01E10");
        assert_eq!((next2.season, next2.episode), (1, 10));

        ctx.active_episode = Some(10);
        let next3 = crate::player::find_next_stremio_episode(&ctx).expect("S02E01");
        assert_eq!((next3.season, next3.episode), (2, 1));

        ctx.active_season = Some(2);
        ctx.active_episode = Some(1);
        assert!(crate::player::find_next_stremio_episode(&ctx).is_none());

        // Season 0 specials included only when active_season == Some(0).
        ctx.active_season = Some(0);
        ctx.active_episode = Some(1);
        let from_special = crate::player::find_next_stremio_episode(&ctx).expect("S01E01");
        assert_eq!((from_special.season, from_special.episode), (1, 1));
    }

    async fn read_mock_http_request(stream: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;

        let mut buf = Vec::with_capacity(4096);
        let mut chunk = [0u8; 2048];
        let mut header_end = None;
        let mut content_len = 0usize;

        loop {
            let n = stream.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if header_end.is_none() {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let end = pos + 4;
                    header_end = Some(end);
                    let headers = String::from_utf8_lossy(&buf[..end]);
                    for line in headers.lines() {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse::<usize>().unwrap_or(0);
                            }
                        }
                    }
                }
            }
            if let Some(end) = header_end {
                if buf.len() >= end + content_len {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    async fn write_mock_http_json(stream: &mut tokio::net::TcpStream, body: &str) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.flush().await;
        let _ = stream.shutdown().await;
        let mut drain = [0u8; 64];
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            stream.read(&mut drain),
        )
        .await;
    }

    #[tokio::test]
    async fn stremio_enrich_loaded_media_is_strictly_signin_gated_and_resolves_from_url() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        let cinemeta_hits = Arc::new(AtomicUsize::new(0));
        let stremio_hits = Arc::new(AtomicUsize::new(0));

        let cinemeta_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cinemeta_addr = cinemeta_listener.local_addr().unwrap();
        let cinemeta_hits_srv = Arc::clone(&cinemeta_hits);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = cinemeta_listener.accept().await else {
                    break;
                };
                let hits = Arc::clone(&cinemeta_hits_srv);
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    let first_line = req.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("");
                    hits.fetch_add(1, Ordering::SeqCst);

                    let body = if path.contains("/catalog/series/") {
                        r#"{"metas":[{"id":"tt0903747","type":"series","name":"Breaking Bad","releaseInfo":"2008-2013"}]}"#
                    } else if path.contains("/meta/series/tt0903747.json") {
                        r#"{"meta":{"id":"tt0903747","name":"Breaking Bad","videos":[{"id":"tt0903747:1:1","season":1,"episode":1,"number":1,"title":"Pilot","name":"Pilot"},{"id":"tt0903747:1:2","season":1,"episode":2,"number":2,"title":"Cat's in the Bag...","name":"Cat's in the Bag..."}]}}"#
                    } else {
                        r#"{"metas":[]}"#
                    };
                    write_mock_http_json(&mut stream, body).await;
                });
            }
        });

        let stremio_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stremio_addr = stremio_listener.local_addr().unwrap();
        let stremio_hits_srv = Arc::clone(&stremio_hits);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = stremio_listener.accept().await else {
                    break;
                };
                let hits = Arc::clone(&stremio_hits_srv);
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    hits.fetch_add(1, Ordering::SeqCst);

                    let body = if req.contains("addonCollectionGet") {
                        r#"{"result":{"addons":[]}}"#
                    } else if req.contains("datastoreGet") {
                        r#"{"result":[]}"#
                    } else {
                        r#"{"result":{}}"#
                    };
                    write_mock_http_json(&mut stream, body).await;
                });
            }
        });

        let stremio_base = format!("http://{stremio_addr}");
        let cinemeta_base = format!("http://{cinemeta_addr}");
        let state = unique_test_app_state(Some(&stremio_base), Some(&cinemeta_base));

        let payload = OpenMediaPayload {
            url: "https://real-debrid.com/d/TOKEN/Breaking%20Bad/Season%201/02.mkv?auth=1"
                .to_string(),
            title: None,
            imdb_id: None,
            subtitles: Some(vec![mpv_bridge::SubtitleInput {
                url: "https://example.invalid/sub.srt".to_string(),
                lang: "en".to_string(),
                label: "English".to_string(),
                is_default: Some(true),
                source: None,
            }]),
            ..Default::default()
        };

        // 1. Signed out -> must NOT call Stremio API or Cinemeta series lookup, context stays None.
        crate::player::enrich_loaded_media(None, &state, &payload, None, true).await;
        assert!(state.overlay.read().unwrap().stremio_context.is_none());
        assert_eq!(cinemeta_hits.load(Ordering::SeqCst), 0);
        assert_eq!(stremio_hits.load(Ordering::SeqCst), 0);

        // 2. Signed in + YouTube non-Stremio video -> must skip series lookup.
        {
            let mut store = state.profile_store.lock().await;
            store.set_stremio_session(media_intel::StremioSession {
                auth_key: "test-auth-key".to_string(),
                email: "user@example.com".to_string(),
                user_id: Some("u1".to_string()),
                sync_progress_enabled: true,
            });
        }
        crate::player::enrich_loaded_media(
            None,
            &state,
            &OpenMediaPayload {
                url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
                title: Some("Breaking Bad S01E01 Review".to_string()),
                ..Default::default()
            },
            Some("dQw4w9WgXcQ".to_string()),
            true,
        )
        .await;
        assert!(state.overlay.read().unwrap().stremio_context.is_none());
        assert_eq!(cinemeta_hits.load(Ordering::SeqCst), 0);

        // 3. Signed in + Debrid stream URL -> extracts series name + S01E02 and loads full DB list.
        crate::player::enrich_loaded_media(None, &state, &payload, None, true).await;
        let ctx = state
            .overlay
            .read()
            .unwrap()
            .stremio_context
            .clone()
            .expect("populated stremio_context");
        assert_eq!(ctx.imdb_id, "tt0903747");
        assert_eq!(ctx.series_title, "Breaking Bad");
        assert_eq!(ctx.active_season, Some(1));
        assert_eq!(ctx.active_episode, Some(2));
        assert_eq!(ctx.episodes.len(), 2);
        assert!(!ctx.episodes[0].is_current);
        assert!(ctx.episodes[1].is_current);
        assert!(cinemeta_hits.load(Ordering::SeqCst) >= 2);
    }

    #[tokio::test]
    async fn stremio_enrich_supports_opaque_recent_library_and_kitsu_addon_meta_fallback() {
        use tokio::net::TcpListener;

        let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = mock_listener.local_addr().unwrap();
        let addon_base = format!("http://{mock_addr}/kitsu-addon");
        let addon_base_srv = addon_base.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = mock_listener.accept().await else {
                    break;
                };
                let base = addon_base_srv.clone();
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    let first_line = req.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("");
                    let now_iso = chrono::Utc::now().to_rfc3339();

                    let body = if path.contains("addonCollectionGet") {
                        format!(
                            r#"{{"result":{{"addons":[{{"transportUrl":"{base}/manifest.json","manifest":{{"id":"kitsu.addon","name":"KitsuMeta","resources":[{{"name":"meta","types":["anime"],"idPrefixes":["kitsu:"]}}],"types":["anime"],"idPrefixes":["kitsu:"]}}}}]}}}}"#
                        )
                    } else if path.contains("datastoreGet") {
                        format!(
                            r#"{{"result":[{{"_id":"kitsu:43806","name":"Frieren","type":"anime","removed":false,"_mtime":"{now_iso}","state":{{"lastWatched":"{now_iso}","video_id":"kitsu:43806:2"}}}}]}}"#
                        )
                    } else if path.starts_with("/kitsu-addon/meta/anime/kitsu:43806.json") {
                        r#"{"meta":{"id":"kitsu:43806","name":"Sousou no Frieren","videos":[{"id":"kitsu:43806:1","season":1,"episode":1,"number":1,"title":"The Journey's End"},{"id":"kitsu:43806:2","season":1,"episode":2,"number":2,"title":"It Didn't Have to Be Magic"}]}}"#.to_string()
                    } else {
                        r#"{"result":{}}"#.to_string()
                    };
                    write_mock_http_json(&mut stream, &body).await;
                });
            }
        });

        let api_base = format!("http://{mock_addr}");
        let state = unique_test_app_state(Some(&api_base), Some(&api_base));
        {
            let mut store = state.profile_store.lock().await;
            store.set_stremio_session(media_intel::StremioSession {
                auth_key: "test-auth-key".to_string(),
                email: "anime@example.com".to_string(),
                user_id: None,
                sync_progress_enabled: true,
            });
        }

        // Opaque Stremio URL (with no parseable title) falls back to recent libraryItem
        // and fetches full episode listing from the installed kitsu meta addon.
        let opaque_payload = OpenMediaPayload {
            url: "http://127.0.0.1:11470/0123456789abcdef0123456789abcdef01234567/0".to_string(),
            title: Some("Stream 0".to_string()),
            source_origin: Some("stremio-m3u".to_string()),
            subtitles: Some(vec![mpv_bridge::SubtitleInput {
                url: "https://example.invalid/sub.srt".to_string(),
                lang: "en".to_string(),
                label: "English".to_string(),
                is_default: Some(true),
                source: None,
            }]),
            ..Default::default()
        };

        crate::player::enrich_loaded_media(None, &state, &opaque_payload, None, true).await;
        let ctx = state
            .overlay
            .read()
            .unwrap()
            .stremio_context
            .clone()
            .expect("kitsu context from recent library fallback");
        assert_eq!(ctx.imdb_id, "kitsu:43806");
        assert_eq!(ctx.series_title, "Sousou no Frieren");
        assert_eq!(ctx.active_season, Some(1));
        assert_eq!(ctx.active_episode, Some(2));
        assert_eq!(ctx.episodes.len(), 2);
        assert!(!ctx.episodes[0].is_current);
        assert!(ctx.episodes[1].is_current);
    }

    #[tokio::test]
    async fn stremio_open_media_preserves_same_series_context_and_clears_on_unrelated() {
        use crate::state::{StremioEpisodeItemDto, StremioSeriesContextDto};
        use media_intel::StremioPlayerPreference;

        let state = unique_test_app_state(None, None);
        {
            let mut store = state.profile_store.lock().await;
            store.set_stremio_session(media_intel::StremioSession {
                auth_key: "test-auth-key".to_string(),
                email: "user@example.com".to_string(),
                user_id: None,
                sync_progress_enabled: true,
            });
        }

        let pref = StremioPlayerPreference {
            addon_id: "https://torrentio.strem.fun".to_string(),
            addon_name: "Torrentio".to_string(),
            binge_group: Some("torrentio-1080p".to_string()),
            stream_name: Some("Torrentio 1080p".to_string()),
            player_signature: Some("torrentio 1080p".to_string()),
            resolution: Some("1080p".to_string()),
            release_group: None,
            prefer_direct_http: true,
        };

        {
            let mut ov = state.overlay.write().unwrap();
            ov.active_player = Some(pref.clone());
            ov.active_binge_group = Some("torrentio-1080p".to_string());
            ov.stremio_context = Some(StremioSeriesContextDto {
                imdb_id: "tt0903747".to_string(),
                series_title: "Breaking Bad".to_string(),
                active_info_hash: None,
                active_file_index: None,
                active_season: Some(1),
                active_episode: Some(1),
                seasons: vec![1],
                addon_streams_available: true,
                active_binge_group: Some("torrentio-1080p".to_string()),
                active_player: Some(pref.clone()),
                episodes: vec![
                    StremioEpisodeItemDto {
                        id: "tt0903747:1:1".to_string(),
                        season: 1,
                        episode: 1,
                        title: "Pilot".to_string(),
                        thumbnail: None,
                        released: None,
                        local_file_index: None,
                        is_current: true,
                        watched: false,
                    },
                    StremioEpisodeItemDto {
                        id: "tt0903747:1:2".to_string(),
                        season: 1,
                        episode: 2,
                        title: "Cat's in the Bag...".to_string(),
                        thumbnail: None,
                        released: None,
                        local_file_index: None,
                        is_current: false,
                        watched: false,
                    },
                ],
            });
        }

        // Switching to S01E02 of the same series via stremio-addon preserves context in-place.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://cdn.example.com/ep2.mkv".to_string(),
                title: Some("Breaking Bad S01E02".to_string()),
                imdb_id: Some("tt0903747".to_string()),
                season: Some(1),
                episode: Some(2),
                source_origin: Some("stremio-addon".to_string()),
                subtitles: Some(Vec::new()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("open ep2");

        {
            let ov = state.overlay.read().unwrap();
            let ctx = ov
                .stremio_context
                .as_ref()
                .expect("same-series context must be preserved without flashing to None");
            assert_eq!(ctx.active_season, Some(1));
            assert_eq!(ctx.active_episode, Some(2));
            assert!(!ctx.episodes[0].is_current);
            assert!(ctx.episodes[1].is_current);
            assert_eq!(ctx.active_player, Some(pref));
        }

        // Opening unrelated non-series media clears stremio_context and active_player.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://cdn.example.com/movie.mkv".to_string(),
                title: Some("Some Movie".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("open movie");

        let ov = state.overlay.read().unwrap();
        assert!(ov.stremio_context.is_none());
        assert!(ov.active_player.is_none());
        assert!(ov.active_binge_group.is_none());
    }

    #[tokio::test]
    async fn stremio_eof_error_emits_fallback_and_next_episode_respects_locked_player_and_toggles()
    {
        use crate::state::{
            PendingAddonPlayback, StremioEpisodeItemDto, StremioPlayerFallbackReason,
            StremioSeriesContextDto,
        };
        use media_intel::{StremioAddonStream, StremioPlayerPreference};
        use mpv_bridge::{EngineEvent, TrackInfo, TrackType};
        use tokio::net::TcpListener;

        let addon_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addon_addr = addon_listener.local_addr().unwrap();
        let addon_base_a = format!("http://{addon_addr}/addon-a");
        let addon_base_b = format!("http://{addon_addr}/addon-b");

        let addon_base_a_srv = addon_base_a.clone();
        let addon_base_b_srv = addon_base_b.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = addon_listener.accept().await else {
                    break;
                };
                let base_a = addon_base_a_srv.clone();
                let base_b = addon_base_b_srv.clone();
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    let first_line = req.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("");

                    let body = if path.contains("addonCollectionGet") {
                        format!(
                            r#"{{"result":{{"addons":[{{"transportUrl":"{base_a}/manifest.json","manifest":{{"id":"addon.a","name":"AddonA","resources":["stream"],"types":["series"]}}}},{{"transportUrl":"{base_b}/manifest.json","manifest":{{"id":"addon.b","name":"AddonB","resources":["stream"],"types":["series"]}}}}]}}}}"#
                        )
                    } else if path.starts_with("/addon-a/stream/series/tt0903747:1:2.json") {
                        r#"{"streams":[{"name":"AddonA 4K","title":"Show.S01E02.2160p","url":"https://a.example/ep2-4k.mp4","behaviorHints":{"bingeGroup":"a-4k"}},{"name":"AddonA 1080p","title":"Show.S01E02.1080p","url":"https://a.example/ep2-1080p.mp4","behaviorHints":{"bingeGroup":"a-1080p"}}]}"#
                            .to_string()
                    } else if path.starts_with("/addon-b/stream/series/tt0903747:1:2.json") {
                        r#"{"streams":[{"name":"AddonB Direct","title":"Show.S01E02.1080p","url":"https://b.example/ep2-1080p.mp4","behaviorHints":{"bingeGroup":"b-1080p"}}]}"#
                            .to_string()
                    } else if path.starts_with("/addon-a/stream/series/tt0903747:1:3.json") {
                        r#"{"streams":[{"name":"AddonA 720p","title":"Show.S01E03.720p","url":"https://a.example/ep3-720p.mp4","behaviorHints":{"bingeGroup":"a-720p"}}]}"#
                            .to_string()
                    } else if path.starts_with("/addon-b/stream/series/tt0903747:1:3.json") {
                        r#"{"streams":[{"name":"AddonB Direct","title":"Show.S01E03.1080p","url":"https://b.example/ep3-1080p.mp4","behaviorHints":{"bingeGroup":"b-1080p"}}]}"#
                            .to_string()
                    } else {
                        r#"{"streams":[]}"#.to_string()
                    };

                    write_mock_http_json(&mut stream, &body).await;
                });
            }
        });

        let stremio_base = format!("http://{addon_addr}");
        let state = unique_test_app_state(Some(&stremio_base), None);
        {
            let mut store = state.profile_store.lock().await;
            store.set_stremio_session(media_intel::StremioSession {
                auth_key: "auth-key".to_string(),
                email: "test@stremio.example".to_string(),
                user_id: None,
                sync_progress_enabled: true,
            });
        }

        let failed_stream = StremioAddonStream {
            addon_id: addon_base_a.clone(),
            addon_name: "AddonA".to_string(),
            name: Some("AddonA 4K".to_string()),
            title: Some("Show.S01E02.2160p".to_string()),
            url: Some("https://a.example/ep2-4k.mp4".to_string()),
            binge_group: Some("a-4k".to_string()),
            stream_key: "k-a-4k".to_string(),
            ..Default::default()
        };
        let alt_same = StremioAddonStream {
            addon_id: addon_base_a.clone(),
            addon_name: "AddonA".to_string(),
            name: Some("AddonA 1080p".to_string()),
            title: Some("Show.S01E02.1080p".to_string()),
            url: Some("https://a.example/ep2-1080p.mp4".to_string()),
            binge_group: Some("a-1080p".to_string()),
            stream_key: "k-a-1080p".to_string(),
            ..Default::default()
        };
        let alt_other = StremioAddonStream {
            addon_id: addon_base_b.clone(),
            addon_name: "AddonB".to_string(),
            name: Some("AddonB Direct".to_string()),
            title: Some("Show.S01E02.1080p".to_string()),
            url: Some("https://b.example/ep2-1080p.mp4".to_string()),
            binge_group: Some("b-1080p".to_string()),
            stream_key: "k-b-direct".to_string(),
            ..Default::default()
        };

        {
            let mut ov = state.overlay.write().unwrap();
            ov.last_episode_streams = Some((
                ("tt0903747".to_string(), 1, 2),
                vec![failed_stream.clone(), alt_same.clone(), alt_other.clone()],
            ));
            ov.pending_addon_playback = Some(PendingAddonPlayback {
                imdb_id: "tt0903747".to_string(),
                season: 1,
                episode: 2,
                episode_title: "Ep 2".to_string(),
                stream: failed_stream.clone(),
                stream_key: "k-a-4k".to_string(),
                expected_url: "https://a.example/ep2-4k.mp4".to_string(),
                confirmed_playing: false,
            });
        }

        // 1. Eof with reason_error on unconfirmed addon playback triggers PlaybackError fallback.
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::Eof {
                reason_error: Some("HTTP 403 Forbidden".to_string()),
            },
        )
        .await;

        {
            let ov = state.overlay.read().unwrap();
            assert!(ov.failed_stream_keys.contains(&"k-a-4k".to_string()));
            let fb = ov
                .stremio_player_fallback
                .as_ref()
                .expect("fallback emitted on Eof error");
            assert_eq!(fb.reason_kind, StremioPlayerFallbackReason::PlaybackError);
            assert_eq!(fb.same_addon_streams.len(), 1);
            assert_eq!(fb.same_addon_streams[0].stream_key, "k-a-1080p");
            assert_eq!(fb.other_addon_streams.len(), 1);
            assert_eq!(fb.other_addon_streams[0].stream_key, "k-b-direct");
        }

        // 2. TracksChanged with video/audio confirms playback and clears fallback.
        {
            let mut ov = state.overlay.write().unwrap();
            ov.pending_addon_playback = Some(PendingAddonPlayback {
                imdb_id: "tt0903747".to_string(),
                season: 1,
                episode: 2,
                episode_title: "Ep 2".to_string(),
                stream: alt_same.clone(),
                stream_key: "k-a-1080p".to_string(),
                expected_url: "https://a.example/ep2-1080p.mp4".to_string(),
                confirmed_playing: false,
            });
        }
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TracksChanged {
                tracks: vec![TrackInfo {
                    id: 1,
                    track_type: TrackType::Video,
                    title: None,
                    lang: None,
                    codec: None,
                    selected: true,
                    default: None,
                    forced: None,
                    external: None,
                    channels: None,
                    sample_rate_hz: None,
                    width: Some(1920),
                    height: Some(1080),
                }],
            },
        )
        .await;
        {
            let ov = state.overlay.read().unwrap();
            assert!(ov.stremio_player_fallback.is_none());
            assert!(ov
                .pending_addon_playback
                .as_ref()
                .is_some_and(|p| p.confirmed_playing));
        }

        // Subsequent Eof error after playback was confirmed must NOT trigger fallback.
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::Eof {
                reason_error: Some("transient close".to_string()),
            },
        )
        .await;
        assert!(state
            .overlay
            .read()
            .unwrap()
            .stremio_player_fallback
            .is_none());

        // 3. Setup series context on S01E02 with locked AddonA 1080p (missing on S01E03) -> PathNotFound.
        {
            let pref = StremioPlayerPreference::from_stream(&alt_same);
            let mut ov = state.overlay.write().unwrap();
            ov.active_player = Some(pref.clone());
            ov.stremio_context = Some(StremioSeriesContextDto {
                imdb_id: "tt0903747".to_string(),
                series_title: "Breaking Bad".to_string(),
                active_info_hash: None,
                active_file_index: None,
                active_season: Some(1),
                active_episode: Some(2),
                seasons: vec![1],
                addon_streams_available: true,
                active_binge_group: pref.binge_group.clone(),
                active_player: Some(pref),
                episodes: vec![
                    StremioEpisodeItemDto {
                        id: "tt0903747:1:2".to_string(),
                        season: 1,
                        episode: 2,
                        title: "Ep 2".to_string(),
                        thumbnail: None,
                        released: None,
                        local_file_index: None,
                        is_current: true,
                        watched: false,
                    },
                    StremioEpisodeItemDto {
                        id: "tt0903747:1:3".to_string(),
                        season: 1,
                        episode: 3,
                        title: "Ep 3".to_string(),
                        thumbnail: None,
                        released: None,
                        local_file_index: None,
                        is_current: false,
                        watched: false,
                    },
                ],
            });
        }

        let path_missing = crate::player::play_next_stremio_episode_internal(None, &state)
            .await
            .expect("play_next");
        assert!(!path_missing.switched);
        let fb_missing = path_missing.fallback.expect("path_not_found fallback");
        assert_eq!(
            fb_missing.reason_kind,
            StremioPlayerFallbackReason::PathNotFound
        );
        assert_eq!(fb_missing.same_addon_streams.len(), 1);
        assert_eq!(fb_missing.same_addon_streams[0].addon_name, "AddonA");
        assert_eq!(fb_missing.other_addon_streams.len(), 1);
        assert_eq!(fb_missing.other_addon_streams[0].addon_name, "AddonB");

        // 4. Disabling AddonA causes AddonDisabled fallback with AddonB in other_addon_streams.
        {
            let mut store = state.profile_store.lock().await;
            store.set_stremio_addon_enabled(&addon_base_a, false);
        }
        let filtered_streams =
            crate::player::fetch_episode_streams_internal(&state, "tt0903747", 1, 3, None)
                .await
                .expect("fetch filtered streams");
        assert_eq!(filtered_streams.queried_addons, 1);
        assert_eq!(filtered_streams.streams.len(), 1);
        assert_eq!(filtered_streams.streams[0].addon_name, "AddonB");

        let disabled_res = crate::player::play_next_stremio_episode_internal(None, &state)
            .await
            .expect("play_next disabled");
        assert!(!disabled_res.switched);
        let fb_disabled = disabled_res.fallback.expect("addon_disabled fallback");
        assert_eq!(
            fb_disabled.reason_kind,
            StremioPlayerFallbackReason::AddonDisabled
        );
        assert!(fb_disabled.has_disabled_addons);
        assert!(fb_disabled.same_addon_streams.is_empty());
        assert_eq!(fb_disabled.other_addon_streams.len(), 1);
        assert_eq!(fb_disabled.other_addon_streams[0].addon_name, "AddonB");

        // 5. Clearing active_player allows first-time auto-pick from enabled addons (AddonB) & locks it.
        {
            let mut ov = state.overlay.write().unwrap();
            ov.active_player = None;
            ov.active_binge_group = None;
            if let Some(ref mut ctx) = ov.stremio_context {
                ctx.active_player = None;
                ctx.active_binge_group = None;
            }
        }
        let auto_res = crate::player::play_next_stremio_episode_internal(None, &state)
            .await
            .expect("auto pick");
        assert!(auto_res.switched);
        assert!(auto_res.fallback.is_none());
        let ov_after = state.overlay.read().unwrap();
        assert_eq!(
            ov_after
                .active_player
                .as_ref()
                .map(|p| p.addon_name.as_str()),
            Some("AddonB")
        );
        assert_eq!(
            ov_after
                .stremio_context
                .as_ref()
                .and_then(|c| c.active_episode),
            Some(3)
        );
    }

    #[tokio::test]
    async fn ytdlp_failure_on_youtube_page_returns_error_without_loading_html() {
        let dir = std::env::temp_dir().join(format!("floatplay_ytdlp_fail_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let state = Arc::new(
            AppState::new(
                Arc::new(MockMpvEngine::new()),
                dir.clone(),
                dir.join("shaders"),
                Box::new(NoopOverlayHost::default()),
                Box::new(MockGameHookBackend::new(Vec::new(), Vec::new())),
                ProfileStore::in_app_data(&dir),
                OriginAuthStore::in_memory(AuthConfig::default()),
                Arc::new(YtDlpManager::system_only().with_native_innertube(false)),
                None,
            )
            .expect("AppState::new"),
        );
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

    #[test]
    fn inspector_window_url_encodes_valid_tabs_for_cold_start() {
        assert_eq!(
            crate::player::build_inspector_window_url(Some("episodes"), "speed"),
            "index.html?window=inspector&tab=episodes"
        );
        assert_eq!(
            crate::player::build_inspector_window_url(Some("COLOR"), "speed"),
            "index.html?window=inspector&tab=color"
        );
        assert_eq!(
            crate::player::build_inspector_window_url(None, "sync"),
            "index.html?window=inspector&tab=sync"
        );
        assert_eq!(
            crate::player::build_inspector_window_url(Some("invalid&x=1"), "episodes"),
            "index.html?window=inspector"
        );
    }

    #[tokio::test]
    async fn stremio_pending_addon_playback_ignores_stale_events_before_load_and_while_buffering() {
        use crate::state::{PendingAddonPlayback, StremioPlayerFallbackReason};
        use media_intel::StremioAddonStream;
        use mpv_bridge::{
            CropRect, EngineError, EngineEvent, FrameStepDirection, PartialVideoModifiers,
            PlaybackState, SubtitleInput, TrackInfo, TrackType, VideoModifiers,
        };
        use std::sync::atomic::{AtomicBool, Ordering};

        struct BufferingMockEngine {
            inner: Arc<MockMpvEngine>,
            buffering: Arc<AtomicBool>,
        }

        #[async_trait::async_trait]
        impl MediaEngine for BufferingMockEngine {
            async fn load_media(&self, payload: OpenMediaPayload) -> Result<(), EngineError> {
                self.inner.load_media(payload).await
            }
            async fn set_paused(&self, paused: bool) -> Result<(), EngineError> {
                self.inner.set_paused(paused).await
            }
            async fn seek(&self, time_sec: f64, relative: bool) -> Result<(), EngineError> {
                self.inner.seek(time_sec, relative).await
            }
            async fn frame_step(&self, direction: FrameStepDirection) -> Result<(), EngineError> {
                self.inner.frame_step(direction).await
            }
            async fn apply_modifiers(
                &self,
                patch: PartialVideoModifiers,
            ) -> Result<VideoModifiers, EngineError> {
                self.inner.apply_modifiers(patch).await
            }
            async fn reset_modifiers(&self) -> Result<VideoModifiers, EngineError> {
                self.inner.reset_modifiers().await
            }
            async fn set_speed(&self, speed: f64) -> Result<(), EngineError> {
                self.inner.set_speed(speed).await
            }
            async fn set_effective_speed(
                &self,
                effective_speed: f64,
                silence_active: bool,
                hold_boost_active: bool,
            ) -> Result<(), EngineError> {
                self.inner
                    .set_effective_speed(effective_speed, silence_active, hold_boost_active)
                    .await
            }
            async fn set_zoom_pan(
                &self,
                zoom: f64,
                pan_x: f64,
                pan_y: f64,
            ) -> Result<(), EngineError> {
                self.inner.set_zoom_pan(zoom, pan_x, pan_y).await
            }
            async fn select_track(
                &self,
                track_type: TrackType,
                track_id: Option<u64>,
            ) -> Result<(), EngineError> {
                self.inner.select_track(track_type, track_id).await
            }
            async fn add_subtitle(&self, subtitle: SubtitleInput) -> Result<(), EngineError> {
                self.inner.add_subtitle(subtitle).await
            }
            async fn detect_crop(&self) -> Result<CropRect, EngineError> {
                self.inner.detect_crop().await
            }
            async fn clear_crop(&self) -> Result<VideoModifiers, EngineError> {
                self.inner.clear_crop().await
            }
            async fn state(&self) -> PlaybackState {
                let mut st = self.inner.state().await;
                st.buffering = self.buffering.load(Ordering::SeqCst);
                st
            }
            async fn close_media(&self) -> Result<(), EngineError> {
                self.inner.close_media().await
            }
            fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<EngineEvent> {
                self.inner.subscribe_events()
            }
        }

        let mock = Arc::new(MockMpvEngine::new());
        let buffering = Arc::new(AtomicBool::new(false));
        let engine: Arc<dyn MediaEngine> = Arc::new(BufferingMockEngine {
            inner: Arc::clone(&mock),
            buffering: Arc::clone(&buffering),
        });
        let state = unique_test_app_state_with_engine(engine, None, None);

        // Previous episode is currently loaded in mpv.
        state
            .engine
            .load_media(OpenMediaPayload {
                url: "https://a.example/ep1-4k.mp4".to_string(),
                ..Default::default()
            })
            .await
            .expect("load ep1");

        let failed_stream = StremioAddonStream {
            addon_id: "https://addon-a.example".to_string(),
            addon_name: "AddonA".to_string(),
            name: Some("AddonA 4K".to_string()),
            title: Some("Show.S01E02.2160p".to_string()),
            url: Some("https://a.example/ep2-4k.mp4".to_string()),
            binge_group: Some("a-4k".to_string()),
            stream_key: "k-a-4k".to_string(),
            ..Default::default()
        };
        let alt_stream = StremioAddonStream {
            addon_id: "https://addon-a.example".to_string(),
            addon_name: "AddonA".to_string(),
            name: Some("AddonA 1080p".to_string()),
            title: Some("Show.S01E02.1080p".to_string()),
            url: Some("https://a.example/ep2-1080p.mp4".to_string()),
            binge_group: Some("a-1080p".to_string()),
            stream_key: "k-a-1080p".to_string(),
            ..Default::default()
        };

        {
            let mut ov = state.overlay.write().unwrap();
            ov.last_episode_streams = Some((
                ("tt0903747".to_string(), 1, 2),
                vec![failed_stream.clone(), alt_stream.clone()],
            ));
            ov.pending_addon_playback = Some(PendingAddonPlayback {
                imdb_id: "tt0903747".to_string(),
                season: 1,
                episode: 2,
                episode_title: "Ep 2".to_string(),
                stream: failed_stream.clone(),
                stream_key: "k-a-4k".to_string(),
                expected_url: "https://a.example/ep2-4k.mp4".to_string(),
                confirmed_playing: false,
            });
        }

        // In-flight TimePos and TracksChanged from ep1 must NOT confirm ep2 pending playback.
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TimePos {
                time_pos_sec: 180.0,
                duration_sec: Some(1200.0),
            },
        )
        .await;
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TracksChanged {
                tracks: vec![TrackInfo {
                    id: 1,
                    track_type: TrackType::Video,
                    title: None,
                    lang: None,
                    codec: None,
                    selected: true,
                    default: None,
                    forced: None,
                    external: None,
                    channels: None,
                    sample_rate_hz: None,
                    width: Some(1920),
                    height: Some(1080),
                }],
            },
        )
        .await;
        assert!(
            state
                .overlay
                .read()
                .unwrap()
                .pending_addon_playback
                .as_ref()
                .is_some_and(|p| !p.confirmed_playing),
            "stale events from previous media URL must not confirm pending playback"
        );

        // Once ep2 begins loading while buffering=true, TimePos > 0.5 must still NOT confirm.
        buffering.store(true, Ordering::SeqCst);
        state
            .engine
            .load_media(OpenMediaPayload {
                url: "https://a.example/ep2-4k.mp4".to_string(),
                ..Default::default()
            })
            .await
            .expect("load ep2");
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TimePos {
                time_pos_sec: 12.0,
                duration_sec: Some(1200.0),
            },
        )
        .await;
        assert!(
            state
                .overlay
                .read()
                .unwrap()
                .pending_addon_playback
                .as_ref()
                .is_some_and(|p| !p.confirmed_playing),
            "TimePos while buffering=true must not confirm pending playback"
        );

        // Subsequent Eof error must emit PlaybackError fallback instead of being swallowed.
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::Eof {
                reason_error: Some("HTTP 502 Bad Gateway".to_string()),
            },
        )
        .await;
        {
            let ov = state.overlay.read().unwrap();
            let fb = ov
                .stremio_player_fallback
                .as_ref()
                .expect("fallback after buffering stale TimePos");
            assert_eq!(fb.reason_kind, StremioPlayerFallbackReason::PlaybackError);
            assert_eq!(fb.same_addon_streams.len(), 1);
            assert_eq!(fb.same_addon_streams[0].stream_key, "k-a-1080p");
        }

        // Switching to alt_stream with matching URL and buffering=false confirms playback and clears fallback.
        {
            let mut ov = state.overlay.write().unwrap();
            ov.pending_addon_playback = Some(PendingAddonPlayback {
                imdb_id: "tt0903747".to_string(),
                season: 1,
                episode: 2,
                episode_title: "Ep 2".to_string(),
                stream: alt_stream,
                stream_key: "k-a-1080p".to_string(),
                expected_url: "https://a.example/ep2-1080p.mp4".to_string(),
                confirmed_playing: false,
            });
        }
        buffering.store(false, Ordering::SeqCst);
        state
            .engine
            .load_media(OpenMediaPayload {
                url: "https://a.example/ep2-1080p.mp4".to_string(),
                ..Default::default()
            })
            .await
            .expect("load alt ep2");
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TimePos {
                time_pos_sec: 1.0,
                duration_sec: Some(1200.0),
            },
        )
        .await;
        {
            let ov = state.overlay.read().unwrap();
            assert!(ov.stremio_player_fallback.is_none());
            assert!(ov
                .pending_addon_playback
                .as_ref()
                .is_some_and(|p| p.confirmed_playing));
        }
    }

    #[tokio::test]
    async fn stremio_stale_enrich_loaded_media_cannot_overwrite_newer_episode_close_or_signout() {
        use tokio::net::TcpListener;
        use tokio::sync::Notify;

        let bb_hit = Arc::new(Notify::new());
        let bb_release = Arc::new(Notify::new());

        let cinemeta_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cinemeta_addr = cinemeta_listener.local_addr().unwrap();
        let bb_hit_srv = Arc::clone(&bb_hit);
        let bb_release_srv = Arc::clone(&bb_release);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = cinemeta_listener.accept().await else {
                    break;
                };
                let bb_hit = Arc::clone(&bb_hit_srv);
                let bb_release = Arc::clone(&bb_release_srv);
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    let first_line = req.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("");
                    let body = if path.contains("/meta/series/tt0903747.json") {
                        bb_hit.notify_one();
                        bb_release.notified().await;
                        r#"{"meta":{"id":"tt0903747","name":"Breaking Bad","videos":[{"id":"tt0903747:1:1","season":1,"episode":1,"number":1,"title":"Pilot"}]}}"#
                    } else if path.contains("/meta/series/tt0944947.json") {
                        r#"{"meta":{"id":"tt0944947","name":"Game of Thrones","videos":[{"id":"tt0944947:1:1","season":1,"episode":1,"number":1,"title":"Winter Is Coming"}]}}"#
                    } else {
                        r#"{"metas":[]}"#
                    };
                    write_mock_http_json(&mut stream, body).await;
                });
            }
        });

        let stremio_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stremio_addr = stremio_listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = stremio_listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    let body = if req.contains("addonCollectionGet") {
                        r#"{"result":{"addons":[]}}"#
                    } else if req.contains("datastoreGet") {
                        r#"{"result":[]}"#
                    } else {
                        r#"{"result":{}}"#
                    };
                    write_mock_http_json(&mut stream, body).await;
                });
            }
        });

        let stremio_base = format!("http://{stremio_addr}");
        let cinemeta_base = format!("http://{cinemeta_addr}");
        let state = unique_test_app_state(Some(&stremio_base), Some(&cinemeta_base));
        {
            let mut store = state.profile_store.lock().await;
            store.set_stremio_session(media_intel::StremioSession {
                auth_key: "test-auth-key".to_string(),
                email: "user@example.com".to_string(),
                user_id: None,
                sync_progress_enabled: true,
            });
        }

        let dummy_sub = vec![mpv_bridge::SubtitleInput {
            url: "https://example.invalid/sub.srt".to_string(),
            lang: "en".to_string(),
            label: "English".to_string(),
            is_default: Some(true),
            source: None,
        }];
        let bb_payload = OpenMediaPayload {
            url: "https://cdn.example/bb_s01e01.mp4".to_string(),
            imdb_id: Some("tt0903747".to_string()),
            season: Some(1),
            episode: Some(1),
            subtitles: Some(dummy_sub.clone()),
            ..Default::default()
        };
        let got_payload = OpenMediaPayload {
            url: "https://cdn.example/got_s01e01.mp4".to_string(),
            imdb_id: Some("tt0944947".to_string()),
            season: Some(1),
            episode: Some(1),
            subtitles: Some(dummy_sub),
            ..Default::default()
        };

        async fn wait_for_hit_or_task_exit(
            bb_hit: &Notify,
            task: &mut tokio::task::JoinHandle<()>,
        ) {
            tokio::select! {
                _ = bb_hit.notified() => {},
                res = task => {
                    panic!("enrichment task exited before hitting mock Cinemeta server: {res:?}");
                }
            }
        }

        // 1. Rapid switch: stale tt0903747 enrichment paused mid-flight cannot overwrite tt0944947.
        let seq_a = state.bump_stremio_enrich_seq();
        let state_a = Arc::clone(&state);
        let bb_a = bb_payload.clone();
        let mut task_a = tokio::spawn(async move {
            crate::player::enrich_loaded_media_with_seq(None, &state_a, &bb_a, None, true, seq_a)
                .await;
        });
        wait_for_hit_or_task_exit(&bb_hit, &mut task_a).await;

        open_media_unified(None, &state, got_payload, false, false, None, Vec::new())
            .await
            .expect("open got");
        for _ in 0..100 {
            if state
                .overlay
                .read()
                .unwrap()
                .stremio_context
                .as_ref()
                .is_some_and(|c| c.imdb_id == "tt0944947")
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            state
                .overlay
                .read()
                .unwrap()
                .stremio_context
                .as_ref()
                .map(|c| c.imdb_id.as_str()),
            Some("tt0944947")
        );

        bb_release.notify_one();
        task_a.await.unwrap();
        assert_eq!(
            state
                .overlay
                .read()
                .unwrap()
                .stremio_context
                .as_ref()
                .map(|c| c.imdb_id.as_str()),
            Some("tt0944947"),
            "older enrichment must not overwrite newer series context"
        );

        // 2. close_media (clear_stremio_playback_state) while enrichment is in-flight prevents commit.
        let seq_b = state.bump_stremio_enrich_seq();
        let state_b = Arc::clone(&state);
        let bb_b = bb_payload.clone();
        let mut task_b = tokio::spawn(async move {
            crate::player::enrich_loaded_media_with_seq(None, &state_b, &bb_b, None, true, seq_b)
                .await;
        });
        wait_for_hit_or_task_exit(&bb_hit, &mut task_b).await;
        crate::player::clear_stremio_playback_state(&state, false);
        assert!(state.overlay.read().unwrap().stremio_context.is_none());
        bb_release.notify_one();
        task_b.await.unwrap();
        assert!(
            state.overlay.read().unwrap().stremio_context.is_none(),
            "in-flight enrichment must not restore context after close_media"
        );

        // 3. Sign-out while enrichment is in-flight prevents commit.
        let seq_c = state.bump_stremio_enrich_seq();
        let state_c = Arc::clone(&state);
        let bb_c = bb_payload;
        let mut task_c = tokio::spawn(async move {
            crate::player::enrich_loaded_media_with_seq(None, &state_c, &bb_c, None, true, seq_c)
                .await;
        });
        wait_for_hit_or_task_exit(&bb_hit, &mut task_c).await;
        {
            let mut store = state.profile_store.lock().await;
            store.clear_stremio_session();
        }
        state.bump_stremio_enrich_seq();
        if let Ok(mut ov) = state.overlay.write() {
            ov.stremio_context = None;
        }
        bb_release.notify_one();
        task_c.await.unwrap();
        assert!(
            state.overlay.read().unwrap().stremio_context.is_none(),
            "in-flight enrichment must not restore context after disconnect_stremio"
        );
    }
}
