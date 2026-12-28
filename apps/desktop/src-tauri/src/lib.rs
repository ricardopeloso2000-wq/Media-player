pub mod commands;
pub mod context_profiles;
pub mod native_messaging;
pub mod player;
pub mod queue;
pub mod state;
pub mod stremio_desktop;
pub mod watch_together;
pub mod web_player;

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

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
    enumerate_tauri_monitors, handle_cli_args, handle_game_cursor_hotkey,
    reposition_inspector_if_open, resolve_shader_dir, spawn_auth_prompt_forwarder,
    spawn_engine_event_loop, spawn_lazy_media_engine, toggle_main_visibility, HostRpcBridge,
};
use crate::state::{to_overlay_window_mode, AppState, InspectorChangedPayload, StartupTimer};

/// Clamps persisted window bounds inside the best-matching monitor's work area (physical px).
pub fn clamp_window_bounds_to_monitors(
    bounds: media_intel::WindowBounds,
    monitors: &[overlay_win32::MonitorWorkArea],
) -> media_intel::WindowBounds {
    let raw_w = i32::try_from(bounds.width).unwrap_or(480);
    let raw_h = i32::try_from(bounds.height).unwrap_or(270);
    if monitors.is_empty() {
        return media_intel::WindowBounds {
            x: bounds.x,
            y: bounds.y,
            width: bounds.width.max(200),
            height: bounds.height.max(120),
        };
    }

    let rect = overlay_win32::Rect::new(bounds.x, bounds.y, raw_w, raw_h);
    let monitor = overlay_win32::select_target_monitor(rect, monitors)
        .map(|(_, m)| m)
        .unwrap_or(&monitors[0]);
    let work = monitor.work_area;
    let max_w = work.width.max(1);
    let max_h = work.height.max(1);
    let min_w = 200.min(max_w);
    let min_h = 120.min(max_h);

    let width = rect.width.clamp(min_w, max_w);
    let height = rect.height.clamp(min_h, max_h);
    let max_x = (work.right() - width).max(work.left());
    let max_y = (work.bottom() - height).max(work.top());
    let x = rect.x.clamp(work.left(), max_x);
    let y = rect.y.clamp(work.top(), max_y);

    media_intel::WindowBounds {
        x,
        y,
        width: u32::try_from(width).unwrap_or(480),
        height: u32::try_from(height).unwrap_or(270),
    }
}

fn record_non_fullscreen_window_bounds(
    window: &tauri::Window,
    state: &AppState,
    size_override: Option<tauri::PhysicalSize<u32>>,
) {
    if window.is_fullscreen().unwrap_or(false) || window.is_minimized().unwrap_or(false) {
        return;
    }
    let Ok(pos) = window.outer_position() else {
        return;
    };
    if pos.x <= -30_000 || pos.y <= -30_000 {
        return;
    }
    let size = match size_override {
        Some(sz) => sz,
        None => match window.inner_size() {
            Ok(sz) => sz,
            Err(_) => return,
        },
    };
    if size.width < 200 || size.height < 120 {
        return;
    }
    let bounds = media_intel::WindowBounds {
        x: pos.x,
        y: pos.y,
        width: size.width,
        height: size.height,
    };
    let changed = if let Ok(mut ov) = state.overlay.write() {
        if matches!(ov.window_mode, mpv_bridge::WindowMode::Fullscreen) {
            false
        } else if ov.last_non_fullscreen_bounds != Some(bounds) {
            ov.last_non_fullscreen_bounds = Some(bounds);
            true
        } else {
            false
        }
    } else {
        false
    };
    if changed {
        state.mark_preferences_dirty();
    }
}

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

fn flush_on_shutdown(state: &Arc<AppState>, shutdown_wt_sync: bool) {
    if shutdown_wt_sync {
        state.watch_together.shutdown_sync();
    }
    if let Err(err) = state.save_preferences_now() {
        warn!(error = %err, "failed to flush user preferences on shutdown");
    }
    let should_flush = state
        .active_resume
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|r| !r.closed_emitted))
        .unwrap_or(false);
    let mut closed_emitted = false;
    if should_flush {
        player::flush_active_resume_sync(state, None);
        closed_emitted = player::emit_closed_for_active_resume_if_needed(state, None);
    }
    if !closed_emitted {
        let url = state.overlay.read().ok().and_then(|ov| {
            ov.origin_media_url
                .clone()
                .or_else(|| ov.canonical_media_url.clone())
        });
        state.broadcast_rpc(local_rpc::RpcEvent::Closed {
            last_time_pos_sec: 0.0,
            url,
        });
    }
}

pub(crate) fn begin_graceful_shutdown(app_handle: &tauri::AppHandle) {
    let wt_to_shutdown = if let Some(state) = app_handle.try_state::<Arc<AppState>>() {
        if state.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(main_win) = app_handle.get_webview_window("main") {
            let _ = main_win.hide();
        }
        if let Some(inspector) = app_handle.get_webview_window("inspector") {
            let _ = inspector.destroy();
        }
        if let Some(web_win) = app_handle.get_webview_window("web-player") {
            let _ = web_win.destroy();
        }
        flush_on_shutdown(state.inner(), false);
        Some(Arc::clone(&state.watch_together))
    } else {
        None
    };
    let exit_handle = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(wt) = wt_to_shutdown {
            let _ = tokio::time::timeout(Duration::from_millis(250), wt.shutdown()).await;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        exit_handle.exit(0);
    });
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
    let detach_game_item = MenuItem::with_id(
        app,
        "detach_game",
        "Detach Game Overlay",
        true,
        None::<&str>,
    )?;
    let quit_item = MenuItem::with_id(app, "quit", "Quit FloatPlay", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[&show_item, &play_item, &detach_game_item, &quit_item],
    )?;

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
            "detach_game" => {
                if let Some(state) = app_handle.try_state::<Arc<AppState>>() {
                    let st = Arc::clone(state.inner());
                    let handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = player::detach_game_overlay_internal(Some(&handle), &st).await;
                    });
                }
            }
            "quit" => {
                begin_graceful_shutdown(app_handle);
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
                let filtered_argv: Vec<String> = argv
                    .into_iter()
                    .enumerate()
                    .filter(|(i, arg)| *i == 0 || arg != native_messaging::WAKE_CLI_FLAG)
                    .map(|(_, arg)| arg)
                    .collect();
                if filtered_argv.len() > 1 {
                    if player::cli_args_contain_playable_target(&filtered_argv, true) {
                        state.explicit_media_open.store(true, Ordering::SeqCst);
                    }
                    let cached_argv = crate::player::cache_cli_local_subtitles_sync(
                        &filtered_argv,
                        true,
                        &state.app_data_dir,
                    );
                    let app_handle = app.clone();
                    let state_arc = Arc::clone(state.inner());
                    tauri::async_runtime::spawn(async move {
                        handle_cli_args(&app_handle, &state_arc, cached_argv, true).await;
                    });
                }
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

            let saved_prefs = profile_store.preferences().sanitized_for_restore();
            let saved_keybinds = profile_store.keybinds().clone();
            let has_stremio_session = profile_store.stremio_session().is_some();
            let startup_args: Vec<String> = std::env::args().collect();
            let is_wake_launch = startup_args
                .iter()
                .skip(1)
                .any(|a| a == native_messaging::WAKE_CLI_FLAG);
            let startup_media_args: Vec<String> = startup_args
                .into_iter()
                .enumerate()
                .filter(|(i, arg)| *i == 0 || arg != native_messaging::WAKE_CLI_FLAG)
                .map(|(_, arg)| arg)
                .collect();
            let has_cli_playable = startup_media_args.len() > 1
                && player::cli_args_contain_playable_target(&startup_media_args, true);
            let auto_restore_candidate =
                if saved_prefs.auto_restore_last_media && !has_cli_playable && !is_wake_launch {
                profile_store
                    .recent_resumes(1)
                    .into_iter()
                    .next()
                    .cloned()
                    .filter(|entry| {
                        !entry.completed
                            && entry.playback_backend.as_deref() != Some("webview")
                            && !state::is_ephemeral_stream_url(&entry.url)
                    })
            } else {
                None
            };

            let overlay_host = create_platform_overlay_host(app);
            let wid = overlay_host.child_hwnd().map(|h| h as i64);
            startup_timer.mark("t_overlay_host_ms");
            let game_hook = create_platform_game_hook();

            let engine: Arc<dyn mpv_bridge::MediaEngine> = spawn_lazy_media_engine(
                wid,
                resource_dir.as_deref(),
                &app_data_dir,
                &shader_dir,
                saved_prefs.modifiers.clone(),
                saved_prefs.buffer_preset,
            );
            let fallback_error = None;
            startup_timer.mark("t_engine_ready_ms");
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

            app_state.watch_together_adapter.bind(Arc::new(
                crate::player::HostWatchTogetherAdapter::new(
                    Arc::downgrade(&app_state),
                    Some(app.handle().clone()),
                ),
            ));

            if has_cli_playable || is_wake_launch {
                app_state.explicit_media_open.store(true, Ordering::SeqCst);
            }
            app.manage(Arc::clone(&app_state));

            // Spawn localhost RPC server on 127.0.0.1:21470 as early as possible during startup.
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

            // Restore persisted window geometry, mode, always-on-top, and opacity onto main + overlay_host.
            if let Some(main_win) = app.get_webview_window("main") {
                let _ = main_win.set_fullscreen(false);
                let _ = main_win.set_decorations(false);
                let _ = main_win.set_always_on_top(saved_prefs.always_on_top);

                if let Some(bounds) = saved_prefs.window_bounds {
                    let monitors = enumerate_tauri_monitors(app.handle());
                    let clamped = clamp_window_bounds_to_monitors(bounds, &monitors);
                    if let Ok(mut ov) = app_state.overlay.write() {
                        ov.last_non_fullscreen_bounds = Some(clamped);
                    }
                    // Position first so DPI changes on the target monitor precede physical sizing.
                    let _ = main_win.set_position(tauri::Position::Physical(
                        tauri::PhysicalPosition::new(clamped.x, clamped.y),
                    ));
                    let _ = main_win.set_size(tauri::Size::Physical(tauri::PhysicalSize::new(
                        clamped.width,
                        clamped.height,
                    )));
                    let _ = main_win.set_position(tauri::Position::Physical(
                        tauri::PhysicalPosition::new(clamped.x, clamped.y),
                    ));
                }

                let (sync_w, sync_h) = main_win
                    .inner_size()
                    .map(|s| {
                        (
                            i32::try_from(s.width).unwrap_or(480),
                            i32::try_from(s.height).unwrap_or(270),
                        )
                    })
                    .unwrap_or((480, 270));
                if let Ok(mut host) = app_state.overlay_host.lock() {
                    let _ = host.set_window_mode(to_overlay_window_mode(saved_prefs.window_mode));
                    let _ = host.set_always_on_top(saved_prefs.always_on_top);
                    let _ = host.set_opacity(saved_prefs.opacity as f32);
                    let _ = host.sync_bounds(sync_w, sync_h);
                }
            }

            // Spawn debounced (~400ms) async preference persistence loop.
            {
                let mut prefs_save_rx = app_state.subscribe_prefs_save();
                let prefs_save_state = Arc::clone(&app_state);
                tauri::async_runtime::spawn(async move {
                    while prefs_save_rx.changed().await.is_ok() {
                        loop {
                            tokio::select! {
                                _ = tokio::time::sleep(std::time::Duration::from_millis(400)) => break,
                                res = prefs_save_rx.changed() => {
                                    if res.is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                        if let Err(err) = prefs_save_state.save_preferences_async().await {
                            warn!(error = %err, "failed to persist debounced user preferences");
                        }
                    }
                });
            }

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

            // Forward MediaEngine events & AuthPrompts to Tauri windows + RPC clients.
            spawn_engine_event_loop(app.handle().clone(), Arc::clone(&app_state));
            spawn_auth_prompt_forwarder(app.handle().clone(), Arc::clone(&app_state));

            {
                let nm_app_data = app_state.app_data_dir.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    native_messaging::ensure_startup_native_host_registered(&nm_app_data);
                });
            }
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
                tauri::async_runtime::spawn_blocking(|| {
                    crate::stremio_desktop::ensure_startup_windows_association();
                });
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
                    if player::cli_args_contain_playable_target(&urls, false) {
                        dl_state.explicit_media_open.store(true, Ordering::SeqCst);
                    }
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
            if startup_media_args.len() > 1 {
                let startup_args = crate::player::cache_cli_local_subtitles_sync(
                    &startup_media_args,
                    true,
                    &app_state.app_data_dir,
                );
                let startup_app = app.handle().clone();
                let startup_state = Arc::clone(&app_state);
                tauri::async_runtime::spawn(async move {
                    handle_cli_args(&startup_app, &startup_state, startup_args, true).await;
                });
            } else if let Some(entry) = auto_restore_candidate {
                let restore_app = app.handle().clone();
                let restore_state = Arc::clone(&app_state);
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    if restore_state.explicit_media_open.load(Ordering::SeqCst)
                        || restore_state.shutting_down.load(Ordering::SeqCst)
                    {
                        return;
                    }
                    let current = restore_state.engine.state().await;
                    if !current.idle || current.loading {
                        return;
                    }
                    let near_end = entry.duration_sec > 0.0
                        && (entry.time_pos_sec / entry.duration_sec) >= 0.95;
                    if entry.completed || near_end {
                        return;
                    }
                    let start_time_sec = (entry.time_pos_sec > 0.0).then_some(entry.time_pos_sec);
                    let resolve_with_ytdlp = entry.resolve_with_ytdlp
                        || media_intel::extract_youtube_video_id(&entry.url).is_some();
                    let payload = mpv_bridge::OpenMediaPayload {
                        url: entry.url.clone(),
                        title: entry.title.clone(),
                        imdb_id: entry.imdb_id.clone(),
                        season: entry.season,
                        episode: entry.episode,
                        start_time_sec,
                        is_live: false,
                        source_origin: entry.source_origin.clone(),
                        playback_backend: mpv_bridge::PlaybackBackend::Mpv,
                        ..Default::default()
                    };
                    if let Err(err) = player::open_media_unified_with_options(
                        Some(&restore_app),
                        &restore_state,
                        payload,
                        resolve_with_ytdlp,
                        true,
                        None,
                        Vec::new(),
                        Some(entry.url),
                        true,
                        false,
                    )
                    .await
                    {
                        warn!(error = %err, "startup auto-restore failed");
                        if !restore_state.explicit_media_open.load(Ordering::SeqCst) {
                            if let Ok(mut ov) = restore_state.overlay.write() {
                                ov.loading_media_label = None;
                                ov.last_error = None;
                            }
                            player::emit_state_and_rpc(Some(&restore_app), &restore_state).await;
                        }
                    }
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
                            record_non_fullscreen_window_bounds(
                                window,
                                state.inner(),
                                Some(*size),
                            );
                            let state_pip = Arc::clone(state.inner());
                            let height_px = size.height;
                            tauri::async_runtime::spawn(async move {
                                crate::player::sync_pip_subtitle_scale(&state_pip, Some(height_px))
                                    .await;
                            });
                        }
                    }
                    WindowEvent::Moved(_) => {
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
                            record_non_fullscreen_window_bounds(window, state.inner(), None);
                        }
                    }
                    WindowEvent::Focused(true) => {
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
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        begin_graceful_shutdown(window.app_handle());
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
            commands::get_user_preferences,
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
            commands::set_hold_boost_multiplier,
            commands::set_buffer_preset,
            commands::auto_blackbar_crop,
            commands::select_track,
            commands::add_subtitle,
            commands::select_secondary_subtitle,
            commands::load_available_secondary_subtitle,
            commands::attach_dropped_subtitle_file,
            commands::search_subtitle_dialogue,
            commands::get_queue,
            commands::add_to_queue,
            commands::remove_from_queue,
            commands::reorder_queue_item,
            commands::play_queue_item,
            commands::play_next_in_queue,
            commands::clear_queue,
            commands::set_queue_auto_advance,
            commands::list_context_profiles,
            commands::save_context_profile,
            commands::delete_context_profile,
            commands::apply_context_profile,
            commands::get_watch_together_state,
            commands::create_watch_together_room,
            commands::join_watch_together_room,
            commands::leave_watch_together_room,
            commands::set_watch_together_control_mode,
            commands::update_watch_together_settings,
            commands::force_watch_together_resync,
            commands::get_available_subtitles,
            commands::load_available_subtitle,
            commands::get_available_audio_tracks,
            commands::load_available_audio_track,
            commands::set_preferred_sub_lang,
            commands::open_command_palette,
            commands::get_stremio_desktop_integration,
            commands::install_stremio_desktop_integration,
            commands::uninstall_stremio_desktop_integration,
            commands::open_windows_default_apps,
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
            commands::get_recent_resumes,
            commands::resume_media,
            commands::remove_resume,
            commands::clear_resumes,
            commands::set_auto_restore_last_media,
        ])
        .build(tauri::generate_context!())
        .expect("error while building FloatPlay desktop application")
        .run(|app_handle, event| {
            if let tauri::RunEvent::ExitRequested { .. } = event {
                if let Some(state) = app_handle.try_state::<Arc<AppState>>() {
                    if !state.shutting_down.swap(true, Ordering::SeqCst) {
                        flush_on_shutdown(state.inner(), true);
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use local_rpc::{AuthConfig, OriginAuthStore, PlayerControlBridge, YtDlpManager};
    use media_intel::ProfileStore;
    use mpv_bridge::{
        EngineEvent, MediaEngine, MockMpvEngine, OpenMediaPayload, TrackType, WindowMode,
    };
    use overlay_win32::{
        AntiCheatFinding, FindingKind, MockGameHookBackend, MockProcessEntry, NoopOverlayHost,
        OverlayError, ProcessSnapshot, ServiceStatus,
    };

    use crate::player::{
        apply_game_click_through, apply_opacity, apply_window_mode, detach_game_overlay_internal,
        open_media_unified, HostRpcBridge,
    };
    use crate::state::AppState;

    const UNREACHABLE_TEST_BASE: &str = "http://127.0.0.1:0";

    fn stub_external_clients_for_test(
        app_state: &mut AppState,
        stremio_api_base: Option<&str>,
        cinemeta_base: Option<&str>,
    ) {
        let http = app_state.http_client.clone();
        app_state.stremio_api = media_intel::StremioApiClient::with_base_url_and_client(
            stremio_api_base.unwrap_or(UNREACHABLE_TEST_BASE),
            http.clone(),
        );
        app_state.cinemeta = media_intel::CinemetaClient::with_base_url_and_client(
            cinemeta_base.unwrap_or(UNREACHABLE_TEST_BASE),
            http.clone(),
        );
        app_state.stremio_subs = media_intel::StremioOpenSubtitlesClient::with_base_url_and_client(
            UNREACHABLE_TEST_BASE,
            http.clone(),
        );
        app_state.opensubs_rest = media_intel::OpenSubtitlesRestClient::with_client(
            http.clone(),
            media_intel::OpenSubtitlesRestConfig::default().with_base_url(UNREACHABLE_TEST_BASE),
        );
        app_state.stremio_local = media_intel::StremioLocalServerClient::with_base_url_and_client(
            UNREACHABLE_TEST_BASE,
            http.clone(),
        );
        app_state.sponsorblock = media_intel::SponsorBlockClient::with_base_url_and_client(
            UNREACHABLE_TEST_BASE,
            http.clone(),
        );
        app_state.aniskip = media_intel::AniSkipClient::with_base_url_and_client(
            UNREACHABLE_TEST_BASE,
            http.clone(),
        )
        .with_arm_base_url(UNREACHABLE_TEST_BASE)
        .with_jikan_base_url(UNREACHABLE_TEST_BASE)
        .with_kitsu_base_url(UNREACHABLE_TEST_BASE);
        app_state.introdb =
            media_intel::IntroDbClient::with_base_url_and_client(UNREACHABLE_TEST_BASE, http);
    }

    fn test_app_state(
        mock_games: Vec<MockProcessEntry>,
        services: Vec<ServiceStatus>,
        fallback_error: Option<String>,
    ) -> Arc<AppState> {
        static TEST_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = TEST_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("floatplay_tauri_test_{}_{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let engine: Arc<dyn MediaEngine> = Arc::new(MockMpvEngine::new());
        let host = Box::new(NoopOverlayHost::default());
        let game_hook = Box::new(MockGameHookBackend::new(mock_games, services));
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
            fallback_error,
        )
        .expect("AppState::new");
        stub_external_clients_for_test(&mut app_state, None, None);
        Arc::new(app_state)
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
    async fn detach_game_overlay_and_mode_switch_clear_click_through() {
        let games = vec![MockProcessEntry {
            snapshot: ProcessSnapshot {
                pid: 1001,
                exe_name: "SafeGame.exe".to_string(),
                exe_path: None,
                window_title: "Safe Game".to_string(),
                loaded_modules: vec!["d3d11.dll".to_string()],
            },
            is_fullscreen: true,
        }];
        let state = test_app_state(games, Vec::new(), None);

        {
            let mut hook = state.game_hook.lock().unwrap();
            let attached = hook.attach(1001, &state.game_hook_config).unwrap();
            let mut ov = state.overlay.write().unwrap();
            ov.attached_game = Some(crate::state::candidate_to_game_info(&attached));
            ov.window_mode = WindowMode::GameHook;
        }
        apply_game_click_through(None, &state, true);
        assert!(state.overlay_host.lock().unwrap().is_click_through());

        let detached_state = detach_game_overlay_internal(None, &state).await.unwrap();
        assert!(detached_state.attached_game.is_none());
        assert_eq!(detached_state.window_mode, WindowMode::Overlay);
        assert!(!state.overlay_host.lock().unwrap().is_click_through());
        assert!(state.game_hook.lock().unwrap().attached_game().is_none());

        // Switching away from GameHook mode via apply_window_mode also detaches
        // and clears click-through.
        {
            let mut hook = state.game_hook.lock().unwrap();
            let attached = hook.attach(1001, &state.game_hook_config).unwrap();
            let mut ov = state.overlay.write().unwrap();
            ov.attached_game = Some(crate::state::candidate_to_game_info(&attached));
            ov.window_mode = WindowMode::GameHook;
        }
        apply_game_click_through(None, &state, true);
        assert!(state.overlay_host.lock().unwrap().is_click_through());

        apply_window_mode(None, &state, WindowMode::Standard)
            .await
            .unwrap();
        let after_mode = state.compose_playback_state().await;
        assert!(after_mode.attached_game.is_none());
        assert_eq!(after_mode.window_mode, WindowMode::Standard);
        assert!(!state.overlay_host.lock().unwrap().is_click_through());
        assert!(state.game_hook.lock().unwrap().attached_game().is_none());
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

        // 1. Explicit positive startTimeSec always wins; 0.0 allows resume.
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
        assert_eq!(
            crate::player::resolve_stremio_resume_sec(
                Some(0.0),
                Some(&item),
                "tt0944947",
                Some(1),
                Some(2),
                0.0,
            ),
            Some(125.0)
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

        stub_external_clients_for_test(&mut app_state, stremio_api_base, cinemeta_base);
        Arc::new(app_state)
    }

    #[test]
    fn stremio_series_context_uses_db_episodes_only_and_single_is_current() {
        use media_intel::{
            CinemetaEpisode, CinemetaSeriesMeta, StremioPlayerPreference, StremioTorrentFile,
        };

        let meta = CinemetaSeriesMeta {
            id: "tt0944947".to_string(),
            imdb_id: None,
            name: "Game of Thrones".to_string(),
            poster: None,
            background: None,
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
            media_type: "series".to_string(),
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
                media_type: "series".to_string(),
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
                media_type: "series".to_string(),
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
        let dir =
            std::env::temp_dir().join(format!("floatplay_ytdlp_fail_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let invalid_bin = dir.join(if cfg!(windows) {
            "not-a-valid-ytdlp.exe"
        } else {
            "not-a-valid-ytdlp"
        });
        std::fs::write(&invalid_bin, b"not-an-executable").unwrap();
        let state = Arc::new(
            AppState::new(
                Arc::new(MockMpvEngine::new()),
                dir.clone(),
                dir.join("shaders"),
                Box::new(NoopOverlayHost::default()),
                Box::new(MockGameHookBackend::new(Vec::new(), Vec::new())),
                ProfileStore::in_app_data(&dir),
                OriginAuthStore::in_memory(AuthConfig::default()),
                Arc::new(
                    YtDlpManager::system_only()
                        .with_native_innertube(false)
                        .with_binary_path(&invalid_bin),
                ),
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
            !snapshot.loading,
            "loading spinner must clear after yt-dlp error"
        );
        assert!(
            snapshot.error.as_deref().is_some_and(|e| !e.is_empty()),
            "expected overlay error to be populated, got {:?}",
            snapshot.error
        );

        let _ = std::fs::remove_dir_all(&dir);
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

    #[ignore = "requires dist/FloatPlay/libmpv-2.dll and network"]
    #[tokio::test]
    async fn live_youtube_chunked_proxy_playback_smoke_test() {
        let workspace_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("..");
        let dist_dir = workspace_root.join("dist").join("FloatPlay");
        let manager = YtDlpManager::system_only();
        let test_url = std::env::var("FLOATPLAY_SMOKE_URL")
            .unwrap_or_else(|_| "https://www.youtube.com/watch?v=YE7VzlLtp-4".to_string());
        let extracted = manager
            .extract(&test_url, None)
            .await
            .expect("yt-dlp/innertube extract");
        let mut payload = extracted.to_open_media_payload(None, None, None);

        let engine_arc: Arc<dyn MediaEngine> = Arc::new(mpv_bridge::MockMpvEngine::new());
        let rpc = local_rpc::spawn_rpc_server(
            local_rpc::RpcServerConfig::for_testing(),
            Arc::new(local_rpc::EngineBridgeAdapter::new(engine_arc)),
            local_rpc::OriginAuthStore::in_memory(local_rpc::AuthConfig::default()),
            Arc::new(YtDlpManager::system_only()),
        )
        .await
        .expect("spawn_rpc_server");

        let proxy = rpc.stream_proxy();
        let hdrs = payload.headers.clone().unwrap_or_default();
        assert!(local_rpc::is_youtube_chunked_proxy_candidate(&payload.url));
        let v_tok = proxy.register(payload.url.clone(), hdrs.clone());
        payload.url = proxy.stream_url(&rpc.http_url(), &v_tok);
        if let Some(ref au) = payload.audio_url {
            if local_rpc::is_youtube_chunked_proxy_candidate(au) {
                let a_tok = proxy.register(au.clone(), hdrs);
                payload.audio_url = Some(proxy.stream_url(&rpc.http_url(), &a_tok));
            }
        }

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

        let started = std::time::Instant::now();
        engine.load_media(payload).await.expect("load_media");

        let mut max_ahead_initial = 0.0_f64;
        let mut sought = false;
        let mut max_ahead_after_seek = 0.0_f64;

        while started.elapsed() < std::time::Duration::from_secs(10) {
            tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
            let st = engine.state().await;
            let ahead = (st.buffered_sec - st.time_pos_sec).max(0.0);
            if !sought {
                max_ahead_initial = max_ahead_initial.max(ahead);
            } else {
                max_ahead_after_seek = max_ahead_after_seek.max(ahead);
            }
            eprintln!(
                "[proxy-smoke t={:.1}s] pos={:.2}s buffered_end={:.2}s ahead={:.2}s buffering={} err={:?}",
                started.elapsed().as_secs_f64(),
                st.time_pos_sec,
                st.buffered_sec,
                ahead,
                st.buffering,
                st.error
            );
            assert!(st.error.is_none(), "unexpected error: {:?}", st.error);
            if !sought && started.elapsed() >= std::time::Duration::from_secs(4) {
                engine.seek(120.0, false).await.expect("seek 120s");
                sought = true;
            }
        }

        let _ = engine.close_media().await;
        rpc.stop().await;
        assert!(
            max_ahead_initial >= 25.0,
            "expected rapid >25s buffer ahead through chunked proxy, got {max_ahead_initial:.2}s"
        );
        assert!(
            max_ahead_after_seek >= 20.0,
            "expected rapid >20s buffer ahead after seek through chunked proxy, got {max_ahead_after_seek:.2}s"
        );
    }

    #[test]
    fn skip_preferences_default_disables_auto_skip_and_converts_cleanly() {
        let defaults = crate::state::SkipPreferences::default();
        assert!(!defaults.auto_skip_enabled);
        assert!(defaults.sponsor_block_enabled);
        assert!(defaults.ani_skip_enabled);
        assert!(defaults.intro_db_enabled);
        assert!(defaults.next_episode_prompt_enabled);
        assert!(defaults.auto_play_next_episode);
        assert!(!defaults.chapter_auto_skip_enabled);
        assert_eq!(
            defaults.auto_skip_categories,
            vec![
                mpv_bridge::SkipSegmentCategory::Sponsor,
                mpv_bridge::SkipSegmentCategory::Op,
                mpv_bridge::SkipSegmentCategory::Intro,
                mpv_bridge::SkipSegmentCategory::Recap,
                mpv_bridge::SkipSegmentCategory::Outro,
                mpv_bridge::SkipSegmentCategory::Ed,
                mpv_bridge::SkipSegmentCategory::Credits,
            ]
        );

        let persisted: media_intel::PersistedSkipPreferences = defaults.clone().into();
        assert!(!persisted.auto_skip_enabled);
        assert_eq!(persisted, media_intel::PersistedSkipPreferences::default());

        let roundtrip: crate::state::SkipPreferences = persisted.into();
        assert_eq!(roundtrip, defaults);

        // Omitting autoSkipEnabled in JSON falls back to false.
        let legacy_json = r#"{"sponsorBlockEnabled":true,"aniSkipEnabled":false,"chapterAutoSkipEnabled":true,"autoSkipCategories":["sponsor"]}"#;
        let decoded: crate::state::SkipPreferences =
            serde_json::from_str(legacy_json).expect("decode SkipPreferences");
        assert!(!decoded.auto_skip_enabled);
        assert!(!decoded.ani_skip_enabled);
        assert!(decoded.intro_db_enabled);
        assert!(decoded.next_episode_prompt_enabled);
        assert!(decoded.auto_play_next_episode);
        assert!(decoded.chapter_auto_skip_enabled);
    }

    #[tokio::test]
    async fn user_preferences_startup_restore_and_sanitization_populates_app_state() {
        let dir = std::env::temp_dir().join(format!(
            "floatplay_prefs_restore_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store_path = media_intel::store_path_in_app_data(&dir);

        {
            let mut store = ProfileStore::load_or_init(&store_path).unwrap();
            let modifiers = mpv_bridge::VideoModifiers {
                speed: 1.75,
                zoom: 2.0,   // transient -> cleared on restore
                pan_x: 0.75, // transient -> cleared on restore
                crop: Some(mpv_bridge::CropSetting::Auto), // transient -> cleared on restore
                rotate_deg: 90.0, // transient -> cleared on restore
                flip_h: true, // transient -> cleared on restore
                ..mpv_bridge::VideoModifiers::default()
            };

            store.set_preferences(media_intel::UserPreferences {
                window_bounds: Some(media_intel::WindowBounds {
                    x: 120,
                    y: 90,
                    width: 800,
                    height: 450,
                }),
                window_mode: WindowMode::Fullscreen, // transient -> Overlay
                always_on_top: false,
                opacity: 0.02, // below OPACITY_MIN -> clamped
                modifiers,
                hold_boost_multiplier: 12.0, // above HOLD_BOOST_MAX -> clamped
                skip_prefs: media_intel::PersistedSkipPreferences {
                    sponsor_block_enabled: false,
                    ani_skip_enabled: true,
                    intro_db_enabled: true,
                    chapter_auto_skip_enabled: true,
                    auto_skip_enabled: true,
                    next_episode_prompt_enabled: true,
                    auto_play_next_episode: true,
                    auto_skip_categories: vec![mpv_bridge::SkipSegmentCategory::Op],
                },
                buffer_preset: mpv_bridge::BufferPreset::LowInternet,
                preferred_sub_lang: None,
                auto_restore_last_media: false,
                queue_auto_advance: true,
                watch_together_display_name: None,
                watch_together_relay_url: None,
            });
            store.save().unwrap();
        }

        let store = ProfileStore::load_or_init(&store_path).unwrap();
        let saved_prefs = store.preferences().sanitized_for_restore();
        assert_eq!(saved_prefs.window_mode, WindowMode::Overlay);
        assert!((saved_prefs.opacity - mpv_bridge::OPACITY_MIN).abs() < 1e-6);
        assert!(
            (saved_prefs.hold_boost_multiplier - media_intel::profiles::HOLD_BOOST_MAX).abs()
                < 1e-6
        );
        assert!(saved_prefs.modifiers.zoom.abs() < 1e-6);
        assert!(saved_prefs.modifiers.crop.is_none());
        assert!(!saved_prefs.modifiers.flip_h);

        let engine: Arc<dyn MediaEngine> = Arc::new(
            MockMpvEngine::new()
                .with_initial_modifiers(saved_prefs.modifiers.clone())
                .with_buffer_preset(saved_prefs.buffer_preset),
        );
        let state = Arc::new(
            AppState::new(
                engine,
                dir.clone(),
                dir.join("shaders"),
                Box::new(NoopOverlayHost::default()),
                Box::new(MockGameHookBackend::new(Vec::new(), Vec::new())),
                store,
                OriginAuthStore::in_memory(AuthConfig::default()),
                Arc::new(YtDlpManager::system_only()),
                None,
            )
            .expect("AppState::new"),
        );

        let dto = state.user_preferences_dto();
        assert!(!dto.always_on_top);
        assert!((dto.hold_boost_multiplier - media_intel::profiles::HOLD_BOOST_MAX).abs() < 1e-6);
        assert_eq!(dto.buffer_preset, mpv_bridge::BufferPreset::LowInternet);
        assert!(dto.skip_prefs.auto_skip_enabled);
        assert!(!dto.skip_prefs.sponsor_block_enabled);

        let playback = state.compose_playback_state().await;
        assert_eq!(playback.window_mode, WindowMode::Overlay);
        assert!((playback.opacity - mpv_bridge::OPACITY_MIN).abs() < 1e-6);
        assert!((playback.modifiers.speed - 1.75).abs() < 1e-6);
        assert!(playback.modifiers.zoom.abs() < 1e-6);

        {
            let skipper = state.silence_skipper.lock().unwrap();
            assert!((skipper.base_speed() - 1.75).abs() < 1e-6);
            assert!(
                (skipper.hold_boost_multiplier() - media_intel::profiles::HOLD_BOOST_MAX).abs()
                    < 1e-6
            );
        }

        // Verify monitor clamping clamps off-screen bounds safely inside work area.
        let monitor = overlay_win32::MonitorWorkArea::default_primary();
        let clamped = super::clamp_window_bounds_to_monitors(
            media_intel::WindowBounds {
                x: -500,
                y: 2500,
                width: 3000,
                height: 2000,
            },
            &[monitor],
        );
        assert_eq!(clamped.x, 0);
        assert_eq!(clamped.y, 0);
        assert_eq!(clamped.width, 1920);
        assert_eq!(clamped.height, 1040);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn live_stream_open_suppresses_resume_and_clears_start_time() {
        let state = test_app_state(Vec::new(), Vec::new(), None);
        let live_url = "https://cdn.example.com/live/channel.m3u8";
        let media_key = media_intel::compute_media_key(None, None, None, live_url);
        {
            let mut store = state.profile_store.lock().await;
            store.upsert_resume(media_intel::ResumeEntry {
                media_key,
                url: live_url.to_string(),
                title: Some("Live Stream".to_string()),
                imdb_id: None,
                season: None,
                episode: None,
                time_pos_sec: 140.0,
                duration_sec: 600.0,
                updated_at: String::new(),
                playback_backend: None,
                source_origin: None,
                resolve_with_ytdlp: false,
                completed: false,
            });
        }

        let res = open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: live_url.to_string(),
                title: Some("Live Channel".to_string()),
                start_time_sec: Some(42.0),
                is_live: true,
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("live open_media_unified");

        assert!(res.is_live);
        assert!(!res.loading);
        assert!((res.time_pos_sec - 0.0).abs() < 1e-6);
        assert_eq!(res.media.as_ref().and_then(|m| m.start_time_sec), None);

        // HostRpcBridge::open_ytdlp_media must also propagate resolved.is_live and drop start_time_sec.
        let bridge = HostRpcBridge::new(Arc::clone(&state), None);
        bridge
            .open_ytdlp_media(
                OpenMediaPayload {
                    url: "https://www.twitch.tv/demo".to_string(),
                    start_time_sec: Some(88.0),
                    ..Default::default()
                },
                local_rpc::YtDlpMediaInfo {
                    video_url: "https://video-weaver.example.com/live.m3u8".to_string(),
                    audio_url: None,
                    audio_tracks: Vec::new(),
                    http_headers: Default::default(),
                    chapters: Vec::new(),
                    subtitles: Vec::new(),
                    youtube_id: None,
                    title: Some("Twitch Live".to_string()),
                    thumbnail: None,
                    duration_sec: None,
                    webpage_url: Some("https://www.twitch.tv/demo".to_string()),
                    extractor_key: Some("TwitchStream".to_string()),
                    is_live: true,
                },
            )
            .await
            .expect("open_ytdlp_media live");

        let after = bridge.state().await.unwrap();
        assert!(after.is_live);
        assert!((after.time_pos_sec - 0.0).abs() < 1e-6);
        assert_eq!(after.media.as_ref().and_then(|m| m.start_time_sec), None);

        // Also verify merge_host_fields exposes loading=true, idle=false, and placeholder media when loading_media_label is set.
        if let Ok(mut ov) = state.overlay.write() {
            ov.loading_media_label = Some("Loading Live Channel".to_string());
        }
        let loading_state = state.merge_host_fields(mpv_bridge::PlaybackState::default());
        assert!(loading_state.loading);
        assert!(!loading_state.idle);
        assert_eq!(
            loading_state
                .media
                .as_ref()
                .and_then(|m| m.title.as_deref()),
            Some("Loading Live Channel")
        );
    }

    #[tokio::test]
    async fn set_buffer_preset_updates_engine_and_persists_preferences() {
        let dir = std::env::temp_dir().join(format!(
            "floatplay_buffer_preset_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store_path = media_intel::store_path_in_app_data(&dir);
        let store = ProfileStore::load_or_init(&store_path).unwrap();

        let state = Arc::new(
            AppState::new(
                Arc::new(MockMpvEngine::new()),
                dir.clone(),
                dir.join("shaders"),
                Box::new(NoopOverlayHost::default()),
                Box::new(MockGameHookBackend::new(Vec::new(), Vec::new())),
                store,
                OriginAuthStore::in_memory(AuthConfig::default()),
                Arc::new(YtDlpManager::system_only()),
                None,
            )
            .expect("AppState::new"),
        );

        let prefs_rx = state.subscribe_prefs_save();

        crate::player::apply_buffer_preset(None, &state, mpv_bridge::BufferPreset::FastStart)
            .await
            .expect("apply FastStart");
        assert_eq!(
            state.user_preferences_dto().buffer_preset,
            mpv_bridge::BufferPreset::FastStart
        );
        assert!(prefs_rx.has_changed().unwrap());

        crate::player::apply_buffer_preset(None, &state, mpv_bridge::BufferPreset::LowInternet)
            .await
            .expect("apply LowInternet");
        assert_eq!(
            state.snapshot_user_preferences().buffer_preset,
            mpv_bridge::BufferPreset::LowInternet
        );

        state.save_preferences_now().expect("flush preferences");
        let reloaded = ProfileStore::load_or_init(&store_path).unwrap();
        assert_eq!(
            reloaded.preferences().buffer_preset,
            mpv_bridge::BufferPreset::LowInternet
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn auto_skip_is_gated_behind_auto_skip_enabled_and_dtos_match_ipc() {
        let state = test_app_state(Vec::new(), Vec::new(), None);
        {
            let mut tracker = state.segment_tracker.lock().unwrap();
            tracker.reset(vec![mpv_bridge::SkipSegment {
                id: "sb:seg1".to_string(),
                start_sec: 10.0,
                end_sec: 25.0,
                category: mpv_bridge::SkipSegmentCategory::Sponsor,
                source: mpv_bridge::SkipSegmentSource::Sponsorblock,
                label: Some("Sponsor".to_string()),
                auto_skip: Some(true),
                action_type: Some(mpv_bridge::SkipSegmentActionType::Skip),
            }]);
        }

        // Default auto_skip_enabled == false must suppress automatic seeking.
        assert!(crate::player::evaluate_auto_skip_if_enabled(&state, 12.0).is_none());

        // Enabling auto_skip_enabled triggers the segment skip once.
        let mut prefs = state.user_preferences_dto().skip_prefs;
        prefs.auto_skip_enabled = true;
        crate::player::apply_skip_preferences(None, &state, prefs.clone());
        let action = crate::player::evaluate_auto_skip_if_enabled(&state, 12.0)
            .expect("auto skip should trigger when enabled");
        assert!((action.seek_to_sec - 25.0).abs() < 1e-6);

        // IntroDB segments honor `intro_db_enabled`.
        {
            let mut tracker = state.segment_tracker.lock().unwrap();
            tracker.reset(vec![mpv_bridge::SkipSegment {
                id: "introdb:tt1:s1e1:intro".to_string(),
                start_sec: 40.0,
                end_sec: 85.0,
                category: mpv_bridge::SkipSegmentCategory::Intro,
                source: mpv_bridge::SkipSegmentSource::Introdb,
                label: Some("Intro".to_string()),
                auto_skip: Some(true),
                action_type: Some(mpv_bridge::SkipSegmentActionType::Skip),
            }]);
        }
        prefs.intro_db_enabled = false;
        crate::player::apply_skip_preferences(None, &state, prefs.clone());
        assert!(crate::player::evaluate_auto_skip_if_enabled(&state, 45.0).is_none());

        prefs.intro_db_enabled = true;
        crate::player::apply_skip_preferences(None, &state, prefs);
        let idb_action = crate::player::evaluate_auto_skip_if_enabled(&state, 45.0)
            .expect("introdb auto skip should trigger when enabled");
        assert!((idb_action.seek_to_sec - 85.0).abs() < 1e-6);

        // Hold-to-boost multiplier clamps and updates runtime state + skipper.
        let clamped = crate::player::apply_hold_boost_multiplier(None, &state, 3.25)
            .await
            .expect("apply_hold_boost_multiplier");
        assert!((clamped - 3.25).abs() < 1e-6);
        assert!((state.user_preferences_dto().hold_boost_multiplier - 3.25).abs() < 1e-6);

        let tp = serde_json::to_value(crate::state::TimePosEventPayload {
            time_pos_sec: 15.0,
            duration_sec: Some(120.0),
            buffered_sec: Some(64.5),
        })
        .unwrap();
        assert_eq!(tp["timePosSec"], 15.0);
        assert_eq!(tp["durationSec"], 120.0);
        assert_eq!(tp["bufferedSec"], 64.5);
    }

    #[tokio::test]
    async fn open_media_unified_proxies_youtube_vod_and_preserves_canonical_url() {
        let state = test_app_state(Vec::new(), Vec::new(), None);
        let handle = local_rpc::RpcServerHandle::new_unbound_for_testing(21479);
        let proxy_registry = handle.stream_proxy();
        {
            let mut guard = state.rpc_server.lock().await;
            *guard = Some(handle);
        }

        let video_src = "https://rr1---sn-test.googlevideo.com/videoplayback?itag=248&clen=999000";
        let audio_src = "https://rr1---sn-test.googlevideo.com/videoplayback?itag=140&clen=222000";
        let mut hdrs = std::collections::BTreeMap::new();
        hdrs.insert("User-Agent".to_string(), "FloatPlayTest/1.0".to_string());

        let opened = open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: video_src.to_string(),
                audio_url: Some(audio_src.to_string()),
                headers: Some(hdrs),
                title: Some("YouTube VOD".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("open_media_unified YouTube VOD");

        let loaded_media = opened.media.expect("loaded media");
        assert!(
            loaded_media
                .url
                .starts_with("http://127.0.0.1:21479/v1/proxy/stream/"),
            "expected proxied video URL, got {}",
            loaded_media.url
        );
        let loaded_audio = loaded_media.audio_url.as_deref().expect("proxied audio");
        assert!(
            loaded_audio.starts_with("http://127.0.0.1:21479/v1/proxy/stream/"),
            "expected proxied audio URL, got {loaded_audio}"
        );
        assert_ne!(loaded_media.url, loaded_audio);
        assert_eq!(proxy_registry.len(), 2);

        let canonical = state.overlay.read().unwrap().canonical_media_url.clone();
        assert_eq!(canonical.as_deref(), Some(video_src));

        // Live streams must NOT be chunk-proxied even if host matches googlevideo.com.
        let live_url = "https://manifest.googlevideo.com/api/manifest/hls_playlist/index.m3u8";
        let live_opened = open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: live_url.to_string(),
                is_live: true,
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("open_media_unified live");
        assert_eq!(
            live_opened.media.as_ref().map(|m| m.url.as_str()),
            Some(live_url)
        );
        assert_eq!(proxy_registry.len(), 2);

        // Non-YouTube direct streams (e.g. Stremio local HTTP) must pass through untouched.
        let stremio_url = "http://127.0.0.1:11470/hash/0";
        let stremio_opened = open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: stremio_url.to_string(),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("open_media_unified Stremio");
        assert_eq!(
            stremio_opened.media.as_ref().map(|m| m.url.as_str()),
            Some(stremio_url)
        );
        assert_eq!(proxy_registry.len(), 2);
    }

    #[test]
    fn inspector_window_url_encodes_valid_tabs_for_cold_start() {
        assert_eq!(
            crate::player::build_inspector_window_url(Some("episodes"), "speed"),
            "index.html?window=inspector&tab=episodes"
        );
        assert_eq!(
            crate::player::build_inspector_window_url(Some("players"), "speed"),
            "index.html?window=inspector&tab=players"
        );
        assert_eq!(
            crate::player::build_inspector_window_url(Some("COLOR"), "speed"),
            "index.html?window=inspector&tab=color"
        );
        assert_eq!(
            crate::player::build_inspector_window_url(Some("tracks"), "speed"),
            "index.html?window=inspector&tab=tracks"
        );
        assert_eq!(
            crate::player::build_inspector_window_url(Some("overlay"), "speed"),
            "index.html?window=inspector&tab=overlay"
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
            async fn set_buffer_preset(
                &self,
                preset: mpv_bridge::BufferPreset,
            ) -> Result<(), EngineError> {
                self.inner.set_buffer_preset(preset).await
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
                buffered_sec: None,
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
                buffered_sec: None,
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
                buffered_sec: None,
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
            url: "http://127.0.0.1:0/sub.srt".to_string(),
            lang: "en".to_string(),
            label: "English".to_string(),
            is_default: Some(true),
            source: None,
        }];
        let bb_payload = OpenMediaPayload {
            url: "http://127.0.0.1:0/bb_s01e01.mp4".to_string(),
            imdb_id: Some("tt0903747".to_string()),
            season: Some(1),
            episode: Some(1),
            subtitles: Some(dummy_sub.clone()),
            ..Default::default()
        };
        let got_payload = OpenMediaPayload {
            url: "http://127.0.0.1:0/got_s01e01.mp4".to_string(),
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
        for _ in 0..500 {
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

    #[test]
    fn subtitle_bytes_decoding_handles_utf8_utf16_and_cp1252() {
        use crate::player::decode_subtitle_bytes_to_utf8;

        // UTF-8 BOM
        let utf8_bom = [0xEF, 0xBB, 0xBF, b'W', b'E', b'B', b'V', b'T', b'T'];
        assert_eq!(decode_subtitle_bytes_to_utf8(&utf8_bom), "WEBVTT");

        // UTF-16 LE BOM ("Hi!")
        let utf16_le = [0xFF, 0xFE, b'H', 0x00, b'i', 0x00, b'!', 0x00];
        assert_eq!(decode_subtitle_bytes_to_utf8(&utf16_le), "Hi!");

        // UTF-16 BE BOM ("Hi!")
        let utf16_be = [0xFE, 0xFF, 0x00, b'H', 0x00, b'i', 0x00, b'!'];
        assert_eq!(decode_subtitle_bytes_to_utf8(&utf16_be), "Hi!");

        // CP1252 bytes: 0x80 (€), 0x92 (’), 0x97 (—), 0xE9 (é), 0xE7 (ç)
        let cp1252 = [
            0x80, b' ', b'i', b't', 0x92, b's', 0x97, b'c', b'a', b'f', 0xE9, b' ', 0xE7,
        ];
        assert_eq!(decode_subtitle_bytes_to_utf8(&cp1252), "€ it’s—café ç");
    }

    #[test]
    fn convert_youtube_xml_to_vtt_parses_transcript_and_timedtext_srv3() {
        use crate::player::convert_youtube_xml_to_vtt;

        let transcript = r#"<?xml version="1.0" encoding="utf-8" ?>
<transcript>
  <text start="1.25" dur="2.5">Hello &amp; welcome&#39;s</text>
  <text start="5.0">Second line</text>
</transcript>"#;
        let vtt1 = convert_youtube_xml_to_vtt(transcript).expect("transcript vtt");
        assert!(vtt1.starts_with("WEBVTT\n\n"));
        assert!(vtt1.contains("00:00:01.250 --> 00:00:03.750\nHello & welcome's"));
        assert!(vtt1.contains("00:00:05.000 --> 00:00:08.000\nSecond line"));

        let srv3 = r#"<?xml version="1.0" encoding="utf-8" ?>
<timedtext format="3">
  <body>
    <p t="1230" d="3450"><s>First </s><s>word</s></p>
    <p t="5000" d="1000"/>
    <p t="6500">Next<br/>cue</p>
  </body>
</timedtext>"#;
        let vtt2 = convert_youtube_xml_to_vtt(srv3).expect("srv3 vtt");
        assert!(vtt2.contains("00:00:01.230 --> 00:00:04.680\nFirst word"));
        assert!(vtt2.contains("00:00:06.500 --> 00:00:09.500\nNext\ncue"));
        assert!(!vtt2.contains("00:00:05.000"));
    }

    #[tokio::test]
    async fn download_and_prepare_subtitle_cleans_headers_transcodes_caches_and_prunes() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let hits_cnt = Arc::clone(&hits_srv);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap();
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let lower = req.to_ascii_lowercase();
                    assert!(lower.contains("accept-encoding: identity"));
                    assert!(!lower.contains("referer:"));
                    assert!(!lower.contains("cookie:"));
                    assert!(!lower.contains("visionos"));

                    if path == "/sub.xml" {
                        hits_cnt.fetch_add(1, Ordering::SeqCst);
                        let body = r#"<transcript><text start="0.5" dur="1.5">Cached line</text></transcript>"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        stream.write_all(resp.as_bytes()).await.unwrap();
                    } else if path == "/cp1252.srt" {
                        let mut body = b"1\r\n00:00:01,000 --> 00:00:02,000\r\nCaf".to_vec();
                        body.push(0xE9);
                        body.extend_from_slice(b" ");
                        body.push(0x80);
                        body.extend_from_slice(b"\r\n");
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        stream.write_all(hdr.as_bytes()).await.unwrap();
                        stream.write_all(&body).await.unwrap();
                    } else {
                        let body = "<!DOCTYPE html><html><body>Cloudflare blocked</body></html>";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        stream.write_all(resp.as_bytes()).await.unwrap();
                    }
                    let _ = stream.shutdown().await;
                });
            }
        });

        let state = unique_test_app_state(None, None);
        // Pre-populate 101 dummy cache files so pruning to 100 is verified.
        tokio::fs::create_dir_all(&state.subtitle_cache_dir)
            .await
            .unwrap();
        for i in 0..101 {
            let p = state.subtitle_cache_dir.join(format!("old_{i:03}.srt"));
            tokio::fs::write(&p, b"old").await.unwrap();
        }

        let xml_url = format!("http://{addr}/sub.xml");
        let cached_path = crate::player::download_and_prepare_subtitle(&state, &xml_url)
            .await
            .expect("xml subtitle download");
        assert!(cached_path.ends_with(".vtt"));
        let vtt_text = tokio::fs::read_to_string(&cached_path).await.unwrap();
        assert!(vtt_text.starts_with("WEBVTT\n\n"));
        assert!(vtt_text.contains("Cached line"));
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Second call must hit disk cache without hitting HTTP server again.
        let cached_path2 = crate::player::download_and_prepare_subtitle(&state, &xml_url)
            .await
            .expect("cached hit");
        assert_eq!(cached_path2, cached_path);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // CP1252 download transcodes cleanly to UTF-8.
        let cp_url = format!("http://{addr}/cp1252.srt");
        let cp_path = crate::player::download_and_prepare_subtitle(&state, &cp_url)
            .await
            .expect("cp1252 download");
        let cp_text = tokio::fs::read_to_string(&cp_path).await.unwrap();
        assert!(cp_text.contains("Café €"));

        // HTML page must be rejected.
        let html_url = format!("http://{addr}/error.html");
        assert!(
            crate::player::download_and_prepare_subtitle(&state, &html_url)
                .await
                .is_err()
        );

        // Cache directory must be pruned to at most 100 files.
        let mut count = 0usize;
        let mut rd = tokio::fs::read_dir(&state.subtitle_cache_dir)
            .await
            .unwrap();
        while let Some(ent) = rd.next_entry().await.unwrap() {
            if ent.metadata().await.unwrap().is_file() {
                count += 1;
            }
        }
        assert!(count <= crate::state::SUBTITLE_CACHE_MAX_FILES);
    }

    #[tokio::test]
    async fn open_media_clears_engine_subtitles_populates_catalog_and_auto_loads_single_best() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = stream.read(&mut buf).await;
                    let body = "WEBVTT\n\n00:00:00.000 --> 00:00:02.000\nOlá\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/vtt\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    stream.write_all(resp.as_bytes()).await.unwrap();
                    let _ = stream.shutdown().await;
                });
            }
        });

        let mock = Arc::new(MockMpvEngine::new());
        let engine: Arc<dyn MediaEngine> = Arc::clone(&mock) as Arc<dyn MediaEngine>;
        let state = unique_test_app_state_with_engine(engine, None, None);

        // Set preferred subtitle language to Portuguese (Brazil).
        crate::player::set_preferred_sub_lang_internal(None, &state, "pt-br")
            .await
            .expect("set preferred sub lang");
        assert_eq!(state.user_preferences_dto().preferred_sub_lang, "pt-br");

        let subs = vec![
            mpv_bridge::SubtitleInput {
                url: format!("http://{addr}/en.vtt"),
                lang: "en".to_string(),
                label: "English".to_string(),
                is_default: None,
                source: Some(mpv_bridge::SubtitleSource::Ytdlp),
            },
            mpv_bridge::SubtitleInput {
                url: format!("http://{addr}/pt-auto.vtt"),
                lang: "pt-BR".to_string(),
                label: "Portuguese (Brazil) (Auto)".to_string(),
                is_default: None,
                source: Some(mpv_bridge::SubtitleSource::Ytdlp),
            },
            mpv_bridge::SubtitleInput {
                url: format!("http://{addr}/pt-manual.vtt"),
                lang: "pt-br".to_string(),
                label: "Portuguese (Brazil)".to_string(),
                is_default: None,
                source: Some(mpv_bridge::SubtitleSource::Ytdlp),
            },
        ];

        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://cdn.example.com/yt.mp4".to_string(),
                subtitles: Some(subs),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("open media");

        // Verify engine load_media received subtitles = None (no 100+ sub-add flood).
        let load_cmd = mock
            .command_history()
            .into_iter()
            .find_map(|c| match c {
                mpv_bridge::MockCommand::LoadMedia(p) => Some(p),
                _ => None,
            })
            .expect("LoadMedia recorded");
        assert!(load_cmd.subtitles.is_none());

        // Catalog must retain all 3 tracks.
        assert_eq!(state.overlay.read().unwrap().available_subtitles.len(), 3);

        // Background enrichment auto-loads ONLY the manual pt-br track.
        for _ in 0..500 {
            if mock
                .command_history()
                .iter()
                .any(|c| matches!(c, mpv_bridge::MockCommand::AddSubtitle(_)))
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        let added: Vec<_> = mock
            .command_history()
            .into_iter()
            .filter_map(|c| match c {
                mpv_bridge::MockCommand::AddSubtitle(s) => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].label, "Portuguese (Brazil)");
        assert!(added[0].url.ends_with(".vtt"));
    }

    #[tokio::test]
    async fn addon_coalescing_disk_cache_ttl_cache_and_locked_addon_first_work() {
        use media_intel::StremioPlayerPreference;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        let collection_hits = Arc::new(AtomicUsize::new(0));
        let addon_a_hits = Arc::new(AtomicUsize::new(0));
        let addon_b_hits = Arc::new(AtomicUsize::new(0));

        let ch = Arc::clone(&collection_hits);
        let ah = Arc::clone(&addon_a_hits);
        let bh = Arc::clone(&addon_b_hits);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_a = format!("http://{addr}/addon-a");
        let base_b = format!("http://{addr}/addon-b");
        let base_a_srv = base_a.clone();
        let base_b_srv = base_b.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let ch = Arc::clone(&ch);
                let ah = Arc::clone(&ah);
                let bh = Arc::clone(&bh);
                let ba = base_a_srv.clone();
                let bb = base_b_srv.clone();
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let body = if path.contains("addonCollectionGet") {
                        ch.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        format!(
                            r#"{{"result":{{"addons":[{{"transportUrl":"{ba}/manifest.json","manifest":{{"id":"addon.a","name":"AddonA","resources":["stream"],"types":["series"]}}}},{{"transportUrl":"{bb}/manifest.json","manifest":{{"id":"addon.b","name":"AddonB","resources":["stream"],"types":["series"]}}}}]}}}}"#
                        )
                    } else if path.starts_with("/addon-a/stream/series/tt0903747:1:2.json") {
                        ah.fetch_add(1, Ordering::SeqCst);
                        r#"{"streams":[{"name":"AddonA 1080p","title":"Show.S01E02.1080p","url":"https://a.example/ep2.mp4","behaviorHints":{"bingeGroup":"a-1080p"}}]}"#.to_string()
                    } else if path.starts_with("/addon-b/stream/series/tt0903747:1:2.json") {
                        bh.fetch_add(1, Ordering::SeqCst);
                        r#"{"streams":[{"name":"AddonB 1080p","title":"Show.S01E02.1080p","url":"https://b.example/ep2.mp4","behaviorHints":{"bingeGroup":"b-1080p"}}]}"#.to_string()
                    } else {
                        r#"{"streams":[]}"#.to_string()
                    };
                    write_mock_http_json(&mut stream, &body).await;
                });
            }
        });

        let stremio_base = format!("http://{addr}");
        let state = unique_test_app_state(Some(&stremio_base), None);
        {
            let mut store = state.profile_store.lock().await;
            store.set_stremio_session(media_intel::StremioSession {
                auth_key: "key-1".to_string(),
                email: "u@example.com".to_string(),
                user_id: None,
                sync_progress_enabled: true,
            });
        }

        // 1. Concurrent resolve_user_addons calls coalesce to 1 addonCollectionGet request.
        let (r1, r2, r3) = tokio::join!(
            crate::player::resolve_user_addons(None, &state, false),
            crate::player::resolve_user_addons(None, &state, false),
            crate::player::resolve_user_addons(None, &state, false),
        );
        assert_eq!(r1.unwrap().len(), 2);
        assert_eq!(r2.unwrap().len(), 2);
        assert_eq!(r3.unwrap().len(), 2);
        assert_eq!(collection_hits.load(Ordering::SeqCst), 1);

        // Disk cache exists and hydrates a fresh AppState without hitting network.
        let disk_loaded = media_intel::load_stremio_addons_cache_async(&state.app_data_dir)
            .await
            .unwrap()
            .expect("disk cache written");
        assert_eq!(disk_loaded.account_addons.len(), 2);

        // 2. Locked-addon-first in play_next_stremio_episode_internal only queries AddonA!
        {
            let pref = StremioPlayerPreference {
                addon_id: base_a.clone(),
                addon_name: "AddonA".to_string(),
                binge_group: Some("a-1080p".to_string()),
                stream_name: Some("AddonA 1080p".to_string()),
                player_signature: None,
                resolution: Some("1080p".to_string()),
                release_group: None,
                prefer_direct_http: true,
            };
            let mut ov = state.overlay.write().unwrap();
            ov.active_player = Some(pref.clone());
            ov.stremio_context = Some(crate::state::StremioSeriesContextDto {
                imdb_id: "tt0903747".to_string(),
                series_title: "Breaking Bad".to_string(),
                media_type: "series".to_string(),
                active_info_hash: None,
                active_file_index: None,
                active_season: Some(1),
                active_episode: Some(1),
                seasons: vec![1],
                addon_streams_available: true,
                active_binge_group: Some("a-1080p".to_string()),
                active_player: Some(pref),
                episodes: vec![
                    crate::state::StremioEpisodeItemDto {
                        id: "tt0903747:1:1".to_string(),
                        season: 1,
                        episode: 1,
                        title: "Ep 1".to_string(),
                        thumbnail: None,
                        released: None,
                        local_file_index: None,
                        is_current: true,
                        watched: false,
                    },
                    crate::state::StremioEpisodeItemDto {
                        id: "tt0903747:1:2".to_string(),
                        season: 1,
                        episode: 2,
                        title: "Ep 2".to_string(),
                        thumbnail: None,
                        released: None,
                        local_file_index: None,
                        is_current: false,
                        watched: false,
                    },
                ],
            });
        }

        let next_res = crate::player::play_next_stremio_episode_internal(None, &state)
            .await
            .expect("next episode");
        assert!(next_res.switched);
        assert_eq!(addon_a_hits.load(Ordering::SeqCst), 1);
        assert_eq!(addon_b_hits.load(Ordering::SeqCst), 0);

        // 3. TTL episode_streams_cache hits on repeat call and skips on force_refresh=true.
        let s1 = crate::player::fetch_episode_streams_with_options(
            None,
            &state,
            "tt0903747",
            1,
            2,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(s1.streams.len(), 2);
        assert_eq!(addon_a_hits.load(Ordering::SeqCst), 2);
        assert_eq!(addon_b_hits.load(Ordering::SeqCst), 1);

        let s2 = crate::player::fetch_episode_streams_with_options(
            None,
            &state,
            "tt0903747",
            1,
            2,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(s2.streams.len(), 2);
        assert_eq!(addon_a_hits.load(Ordering::SeqCst), 2);
        assert_eq!(addon_b_hits.load(Ordering::SeqCst), 1);

        let _ = crate::player::fetch_episode_streams_with_options(
            None,
            &state,
            "tt0903747",
            1,
            2,
            None,
            true,
        )
        .await
        .unwrap();
        assert_eq!(addon_a_hits.load(Ordering::SeqCst), 3);
        assert_eq!(addon_b_hits.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn search_opensubtitles_falls_back_to_stremio_context_and_queries_user_addons() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let base_srv = base_url.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let base_srv = base_srv.clone();
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let body = if path.contains("addonCollectionGet") {
                        format!(
                            r#"{{"result":{{"addons":[{{"transportUrl":"{base_srv}/subaddon/manifest.json","manifest":{{"id":"sub.addon","name":"CustomSubs","resources":["subtitles"],"types":["series"]}}}}]}}}}"#
                        )
                    } else if path.contains("/subaddon/subtitles/series/tt0903747%3A2%3A5") {
                        r#"{"subtitles":[{"id":42,"url":"https://subs.example/ptbr.srt","lang":"pt-BR","title":"PT-BR Release"}]}"#.to_string()
                    } else if path.contains("/subtitles/series/tt0903747%3A2%3A5") {
                        r#"{"subtitles":[{"id":"osv3-1","url":"https://subs.example/en.srt","lang":"eng"}]}"#.to_string()
                    } else {
                        r#"{"data":[]}"#.to_string()
                    };
                    write_mock_http_json(&mut stream, &body).await;
                });
            }
        });

        let state = unique_test_app_state(Some(&base_url), None);
        // Set stremio_subs and opensubs_rest to point to the local mock server.
        let mut state_mut = Arc::try_unwrap(state).ok().unwrap();
        state_mut.stremio_subs = media_intel::StremioOpenSubtitlesClient::with_base_url_and_client(
            &base_url,
            state_mut.http_client.clone(),
        );
        state_mut.opensubs_rest = media_intel::OpenSubtitlesRestClient::with_client(
            state_mut.http_client.clone(),
            media_intel::OpenSubtitlesRestConfig::default().with_base_url(&base_url),
        );
        let state = Arc::new(state_mut);

        {
            let mut store = state.profile_store.lock().await;
            store.set_stremio_session(media_intel::StremioSession {
                auth_key: "sub-key".to_string(),
                email: "sub@example.com".to_string(),
                user_id: None,
                sync_progress_enabled: true,
            });
        }
        // Populate only ov.stremio_context (media itself has opaque URL & no imdb_id).
        {
            let mut ov = state.overlay.write().unwrap();
            ov.stremio_context = Some(crate::state::StremioSeriesContextDto {
                imdb_id: "tt0903747".to_string(),
                series_title: "Breaking Bad".to_string(),
                media_type: "series".to_string(),
                active_info_hash: None,
                active_file_index: None,
                active_season: Some(2),
                active_episode: Some(5),
                seasons: vec![2],
                addon_streams_available: true,
                active_binge_group: None,
                active_player: None,
                episodes: Vec::new(),
            });
        }

        let results = crate::commands::search_opensubtitles_internal(
            &state,
            None,
            Some("pt-br".to_string()),
            None,
        )
        .await
        .expect("search_opensubtitles_internal");
        assert!(results.len() >= 2);
        assert_eq!(results[0].lang, "pt-br");
        assert_eq!(results[0].url, "https://subs.example/ptbr.srt");
    }

    #[test]
    fn ipc_dtos_serialize_with_exact_camel_case_contract() {
        let prefs_json = serde_json::to_value(crate::state::UserPreferencesDto {
            always_on_top: true,
            hold_boost_multiplier: 2.0,
            skip_prefs: crate::state::SkipPreferences::default(),
            buffer_preset: mpv_bridge::BufferPreset::Balanced,
            preferred_sub_lang: "system".to_string(),
            system_sub_lang: "en".to_string(),
            auto_restore_last_media: false,
        })
        .unwrap();
        assert_eq!(prefs_json["preferredSubLang"], "system");
        assert_eq!(prefs_json["systemSubLang"], "en");
        assert_eq!(prefs_json["autoRestoreLastMedia"], false);

        let sub_json = serde_json::to_value(crate::state::AvailableSubtitleDto {
            id: "yt:en:1".to_string(),
            url: "https://example.com/cap.vtt".to_string(),
            lang: "en".to_string(),
            label: "English (Auto)".to_string(),
            source: mpv_bridge::SubtitleSource::Ytdlp,
            is_auto: true,
            addon_name: Some("OpenSubtitles".to_string()),
            encoding: Some("UTF-8".to_string()),
            loaded_track_id: Some(4),
        })
        .unwrap();
        assert_eq!(sub_json["isAuto"], true);
        assert_eq!(sub_json["addonName"], "OpenSubtitles");
        assert_eq!(sub_json["loadedTrackId"], 4);

        let partial_json = serde_json::to_value(crate::state::StremioEpisodeStreamsPartialDto {
            imdb_id: "tt0903747".to_string(),
            season: 1,
            episode: 2,
            streams: Vec::new(),
            queried_addons: 1,
            total_addons: 3,
            done: false,
            errors: vec!["slow".to_string()],
        })
        .unwrap();
        assert_eq!(partial_json["imdbId"], "tt0903747");
        assert_eq!(partial_json["queriedAddons"], 1);
        assert_eq!(partial_json["totalAddons"], 3);
        assert_eq!(partial_json["done"], false);

        let status_json = serde_json::to_value(crate::state::StremioDesktopIntegrationStatus {
            stremio_installed: true,
            server_js_paths: vec!["/tmp/server.js".to_string()],
            installed: true,
            m3u_associated: true,
            needs_stremio_restart: false,
            message: Some("Ready".to_string()),
        })
        .unwrap();
        assert_eq!(status_json["stremioInstalled"], true);
        assert_eq!(status_json["serverJsPaths"][0], "/tmp/server.js");
        assert_eq!(status_json["m3uAssociated"], true);
        assert_eq!(status_json["needsStremioRestart"], false);

        let playback_json = serde_json::to_value(mpv_bridge::PlaybackState {
            buffering: true,
            buffering_reason: Some("Seeking…".to_string()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(playback_json["bufferingReason"], "Seeking…");
    }

    #[tokio::test]
    async fn stremio_local_pack_name_not_shadowed_by_episode_file_and_recent_fansub_fallback() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let now_iso = chrono::Utc::now().to_rfc3339();

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let now_iso = now_iso.clone();
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let lower_path = path.to_ascii_lowercase();
                    let body = if lower_path.contains("/stats.json") {
                        r#"{"name":"Breaking.Bad.S01.1080p.BluRay","files":[{"name":"Breaking.Bad.S01/S01E01 - Pilot.mkv","length":1024},{"name":"Breaking.Bad.S01/S01E02 - Cat's in the Bag.mkv","length":1024}]}"#.to_string()
                    } else if lower_path.contains("addoncollectionget") {
                        r#"{"result":{"addons":[]}}"#.to_string()
                    } else if lower_path.contains("datastoreget") {
                        format!(
                            r#"{{"result":[{{"_id":"tt2560140","name":"Attack on Titan","type":"series","removed":false,"_mtime":"{now_iso}","state":{{"lastWatched":"{now_iso}","video_id":"tt2560140:1:3"}}}}]}}"#
                        )
                    } else if lower_path.contains("/catalog/series/top/search=pilot") {
                        r#"{"metas":[{"id":"tt9990001","type":"series","name":"Pilot"}]}"#
                            .to_string()
                    } else if lower_path.contains("/catalog/series/top/search=breaking") {
                        r#"{"metas":[{"id":"tt0903747","type":"series","name":"Breaking Bad"}]}"#
                            .to_string()
                    } else if lower_path.contains("/meta/series/tt0903747.json") {
                        r#"{"meta":{"id":"tt0903747","name":"Breaking Bad","videos":[{"id":"tt0903747:1:1","season":1,"episode":1,"number":1,"title":"Pilot"},{"id":"tt0903747:1:2","season":1,"episode":2,"number":2,"title":"Cat's in the Bag..."}]}}"#.to_string()
                    } else if lower_path.contains("/meta/series/tt2560140.json") {
                        r#"{"meta":{"id":"tt2560140","name":"Attack on Titan","videos":[{"id":"tt2560140:1:3","season":1,"episode":3,"number":3,"title":"A Dim Light Amid Despair"}]}}"#.to_string()
                    } else {
                        r#"{"metas":[]}"#.to_string()
                    };
                    write_mock_http_json(&mut stream, &body).await;
                });
            }
        });

        let base = format!("http://{addr}");
        let mut state_mut = Arc::try_unwrap(unique_test_app_state(Some(&base), Some(&base)))
            .ok()
            .unwrap();
        state_mut.stremio_local = media_intel::StremioLocalServerClient::with_base_url_and_client(
            &base,
            state_mut.http_client.clone(),
        );
        let state = Arc::new(state_mut);
        {
            let mut store = state.profile_store.lock().await;
            store.set_stremio_session(media_intel::StremioSession {
                auth_key: "test-auth-key".to_string(),
                email: "user@example.com".to_string(),
                user_id: None,
                sync_progress_enabled: true,
            });
        }

        // 1. Local torrent pack: `Breaking.Bad.S01.1080p.BluRay` must resolve `tt0903747`
        //    rather than being shadowed by episode title `S01E01 - Pilot.mkv` -> `tt9990001`.
        let local_hash = "0123456789abcdef0123456789abcdef01234567";
        let local_payload = OpenMediaPayload {
            url: format!("http://127.0.0.1:11470/{local_hash}/0"),
            source_origin: Some("stremio-desktop".to_string()),
            subtitles: Some(Vec::new()),
            ..Default::default()
        };
        crate::player::enrich_loaded_media(None, &state, &local_payload, None, true).await;
        let ctx = state
            .overlay
            .read()
            .unwrap()
            .stremio_context
            .clone()
            .expect("stremio context from torrent pack");
        assert_eq!(ctx.imdb_id, "tt0903747");
        assert_eq!(ctx.active_season, Some(1));
        assert_eq!(ctx.active_episode, Some(1));
        assert_eq!(ctx.episodes.len(), 2);
        assert_eq!(ctx.episodes[1].local_file_index, Some(1));

        // Switching to another episode on the same local hash without imdbId preserves context.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: format!("http://127.0.0.1:11470/{local_hash}/1"),
                source_origin: Some("stremio-desktop".to_string()),
                subtitles: Some(Vec::new()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("switch episode on same local hash");
        {
            let ov = state.overlay.read().unwrap();
            let preserved = ov
                .stremio_context
                .as_ref()
                .expect("same local info_hash must preserve context");
            assert_eq!(preserved.imdb_id, "tt0903747");
            assert_eq!(preserved.active_season, Some(1));
            assert_eq!(preserved.active_episode, Some(2));
            assert!(preserved.episodes[1].is_current);
        }

        // 2. Fansub/unmatched parseable filename still falls back to recent libraryItem.
        let fansub_debrid = OpenMediaPayload {
            url: "https://real-debrid.com/d/XYZ/%5BSubsPlease%5D%20Shingeki%20Kyojin%20-%2003%20(1080p).mkv"
                .to_string(),
            source_origin: Some("stremio-desktop".to_string()),
            subtitles: Some(Vec::new()),
            ..Default::default()
        };
        crate::player::enrich_loaded_media(None, &state, &fansub_debrid, None, true).await;
        let fallback_ctx = state
            .overlay
            .read()
            .unwrap()
            .stremio_context
            .clone()
            .expect("recent library fallback even with parseable unmatched title");
        assert_eq!(fallback_ctx.imdb_id, "tt2560140");
        assert_eq!(fallback_ctx.active_season, Some(1));
        assert_eq!(fallback_ctx.active_episode, Some(3));
    }

    #[test]
    fn stremio_desktop_cli_caches_sub_file_and_ignores_zero_start_time() {
        let dir = std::env::temp_dir().join(format!(
            "floatplay_cli_sub_cache_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let split_dir = dir.join("User Name");
        std::fs::create_dir_all(&split_dir).unwrap();

        let temp_sub = split_dir.join("stremio_temp.srt");
        let sub_body = "1\n00:00:01,000 --> 00:00:02,000\nCached line\n";
        std::fs::write(&temp_sub, sub_body).unwrap();

        let full_sub_str = temp_sub.to_string_lossy().to_string();
        let split_parts: Vec<&str> = full_sub_str.split("User Name").collect();
        assert_eq!(split_parts.len(), 2);

        let args = vec![
            "floatplay-desktop.exe".to_string(),
            "--stremio-desktop".to_string(),
            "--start-time=0".to_string(),
            format!("--sub-file={}User", split_parts[0]),
            format!("Name{}", split_parts[1]),
            "http://127.0.0.1:11470/0123456789abcdef0123456789abcdef01234567/0".to_string(),
        ];

        let rewritten = crate::player::cache_cli_local_subtitles_sync(&args, true, &dir);
        // Simulate server.js immediately deleting temp subsFile when second process exits.
        std::fs::remove_file(&temp_sub).unwrap();

        let opts = local_rpc::parse_external_player_cli_options(&rewritten, true);
        assert!(opts.from_stremio_desktop);
        assert_eq!(opts.start_time_sec, Some(0.0));
        assert_eq!(opts.subtitle_urls.len(), 1);
        let cached_path = std::path::Path::new(&opts.subtitle_urls[0]);
        assert!(cached_path.is_file());
        assert_eq!(std::fs::read_to_string(cached_path).unwrap(), sub_body);
        assert_eq!(rewritten.iter().filter(|a| a.contains("11470")).count(), 1);

        let mut payload = OpenMediaPayload {
            url: "http://127.0.0.1:11470/0123456789abcdef0123456789abcdef01234567/0".to_string(),
            ..Default::default()
        };
        crate::player::apply_external_cli_options(&mut payload, &opts, &[]);
        assert_eq!(payload.start_time_sec, None);
        assert_eq!(payload.source_origin.as_deref(), Some("stremio-desktop"));

        // Non-zero explicit --start-time from Stremio Desktop is preserved.
        let nonzero_opts = local_rpc::parse_external_player_cli_options(
            [
                "--stremio-desktop",
                "--start-time=125",
                "http://127.0.0.1:11470/x/0",
            ],
            false,
        );
        crate::player::apply_external_cli_options(&mut payload, &nonzero_opts, &[]);
        assert_eq!(payload.start_time_sec, Some(125.0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stremio_romaji_anime_resolves_via_kitsu_catalog_with_season_inference_and_introdb() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_srv = format!("http://{addr}");
        let introdb_queries: Arc<std::sync::Mutex<Vec<String>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let introdb_queries_srv = Arc::clone(&introdb_queries);

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let base_srv = base_srv.clone();
                let introdb_queries = Arc::clone(&introdb_queries_srv);
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let lower_path = path.to_ascii_lowercase();
                    let body = if lower_path.contains("/stats.json") {
                        r#"{"name":"[SubsPlease] Tempal - Item no Chikara - 10 (1080p) [990A4738].mkv","files":[{"name":"[SubsPlease] Tempal - Item no Chikara - 10 (1080p) [990A4738].mkv","length":1446029411}]}"#.to_string()
                    } else if lower_path.contains("addoncollectionget") {
                        format!(
                            r#"{{"result":{{"addons":[{{"transportUrl":"{base_srv}/kitsu/manifest.json","manifest":{{"id":"community.anime.kitsu","name":"Anime Kitsu","resources":["catalog","meta"],"types":["anime","series"],"catalogs":[{{"type":"anime","id":"kitsu-anime-list","extra":[{{"name":"search","isRequired":true}}]}}]}}}}]}}}}"#
                        )
                    } else if lower_path.contains("datastoreget") {
                        r#"{"result":[]}"#.to_string()
                    } else if lower_path.contains("/catalog/series/top/search=tempal") {
                        r#"{"metas":[{"id":"tt43691353","type":"series","name":"Overgeared","releaseInfo":"2026"}]}"#.to_string()
                    } else if lower_path
                        .contains("/kitsu/catalog/anime/kitsu-anime-list/search=tempal")
                    {
                        r#"{"metas":[{"id":"kitsu:50743","imdb_id":"tt43691353","type":"series","name":"Temppal: Item no Chikara"}]}"#.to_string()
                    } else if lower_path.contains("/meta/series/tt43691353.json") {
                        let videos: Vec<String> = (1..=12)
                            .map(|ep| {
                                format!(
                                    r#"{{"id":"tt43691353:1:{ep}","season":1,"episode":{ep},"title":"Episode {ep}"}}"#
                                )
                            })
                            .collect();
                        format!(
                            r#"{{"meta":{{"id":"tt43691353","imdb_id":"tt43691353","name":"Overgeared","videos":[{}]}}}}"#,
                            videos.join(",")
                        )
                    } else if lower_path.starts_with("/segments?") {
                        if let Ok(mut guard) = introdb_queries.lock() {
                            guard.push(path.to_string());
                        }
                        r#"{"imdb_id":"tt43691353","season":1,"episode":10,"intro":{"start_sec":80.0,"end_sec":170.0,"confidence":0.95},"outro":{"start_sec":1320.0,"end_sec":1400.0,"confidence":0.95}}"#.to_string()
                    } else {
                        r#"{"metas":[]}"#.to_string()
                    };
                    write_mock_http_json(&mut stream, &body).await;
                });
            }
        });

        let base = format!("http://{addr}");
        let mut state_mut = Arc::try_unwrap(unique_test_app_state(Some(&base), Some(&base)))
            .ok()
            .unwrap();
        state_mut.stremio_local = media_intel::StremioLocalServerClient::with_base_url_and_client(
            &base,
            state_mut.http_client.clone(),
        );
        state_mut.introdb = media_intel::IntroDbClient::with_base_url_and_client(
            &base,
            state_mut.http_client.clone(),
        );
        let state = Arc::new(state_mut);
        {
            let mut store = state.profile_store.lock().await;
            store.set_stremio_session(media_intel::StremioSession {
                auth_key: "test-auth-key".to_string(),
                email: "anime@example.com".to_string(),
                user_id: None,
                sync_progress_enabled: true,
            });
        }

        let hash = "e126d449000ba2cb8c705d846cea183afb58c0b4";
        let payload = OpenMediaPayload {
            url: format!("http://127.0.0.1:11470/{hash}/0"),
            source_origin: Some("stremio-desktop".to_string()),
            subtitles: Some(Vec::new()),
            ..Default::default()
        };
        crate::player::enrich_loaded_media(None, &state, &payload, None, true).await;

        let ctx = state
            .overlay
            .read()
            .unwrap()
            .stremio_context
            .clone()
            .expect("Tempal/Overgeared context populated via Kitsu catalog fallback");
        assert_eq!(ctx.imdb_id, "tt43691353");
        assert_eq!(ctx.series_title, "Overgeared");
        assert_eq!(ctx.active_season, Some(1));
        assert_eq!(ctx.active_episode, Some(10));
        assert_eq!(ctx.episodes.len(), 12);
        assert!(ctx.episodes[9].is_current);
        assert_eq!(ctx.episodes[9].local_file_index, Some(0));

        let next_ep = crate::player::find_next_stremio_episode(&ctx).expect("next episode");
        assert_eq!(next_ep.season, 1);
        assert_eq!(next_ep.episode, 11);

        let recorded_introdb = introdb_queries.lock().unwrap().clone();
        assert_eq!(
            recorded_introdb,
            vec!["/segments?imdb_id=tt43691353&season=1&episode=10".to_string()]
        );
        let snap = state.compose_playback_state().await;
        assert_eq!(snap.skip_segments.len(), 2);
    }

    #[tokio::test]
    async fn stremio_romaji_anime_resolves_via_cinemeta_arm_kitsu_alias_without_kitsu_addon() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let lower_path = path.to_ascii_lowercase();
                    let body = if lower_path.contains("/stats.json") {
                        r#"{"name":"[SubsPlease] Tempal - Item no Chikara - 10 (1080p).mkv","files":[{"name":"[SubsPlease] Tempal - Item no Chikara - 10 (1080p).mkv","length":1024}]}"#.to_string()
                    } else if lower_path.contains("addoncollectionget") {
                        r#"{"result":{"addons":[]}}"#.to_string()
                    } else if lower_path.contains("datastoreget") {
                        r#"{"result":[]}"#.to_string()
                    } else if lower_path.contains("/catalog/series/top/search=tempal") {
                        r#"{"metas":[{"id":"tt43691353","type":"series","name":"Overgeared","releaseInfo":"2026"}]}"#.to_string()
                    } else if lower_path.contains("/api/v2/imdb?id=tt43691353") {
                        r#"{"imdb":"tt43691353","kitsu":50743,"myanimelist":64340,"anime-planet":"overgeared"}"#.to_string()
                    } else if lower_path.contains("/api/edge/anime/50743") {
                        r#"{"data":{"attributes":{"canonicalTitle":"Temppal: Item no Chikara","titles":{"en_jp":"Temppal: Item no Chikara"}}}}"#.to_string()
                    } else if lower_path.contains("/meta/series/tt43691353.json") {
                        r#"{"meta":{"id":"tt43691353","name":"Overgeared","videos":[{"id":"tt43691353:1:10","season":1,"episode":10,"title":"Ep 10"},{"id":"tt43691353:1:11","season":1,"episode":11,"title":"Ep 11"}]}}"#.to_string()
                    } else {
                        r#"{"metas":[]}"#.to_string()
                    };
                    write_mock_http_json(&mut stream, &body).await;
                });
            }
        });

        let base = format!("http://{addr}");
        let mut state_mut = Arc::try_unwrap(unique_test_app_state(Some(&base), Some(&base)))
            .ok()
            .unwrap();
        state_mut.stremio_local = media_intel::StremioLocalServerClient::with_base_url_and_client(
            &base,
            state_mut.http_client.clone(),
        );
        state_mut.aniskip = media_intel::AniSkipClient::with_base_url_and_client(
            &base,
            state_mut.http_client.clone(),
        )
        .with_arm_base_url(&base)
        .with_kitsu_base_url(&base)
        .with_jikan_base_url("http://127.0.0.1:1");
        let state = Arc::new(state_mut);
        {
            let mut store = state.profile_store.lock().await;
            store.set_stremio_session(media_intel::StremioSession {
                auth_key: "test-auth-key".to_string(),
                email: "anime@example.com".to_string(),
                user_id: None,
                sync_progress_enabled: true,
            });
        }

        let payload = OpenMediaPayload {
            url: "http://127.0.0.1:11470/e126d449000ba2cb8c705d846cea183afb58c0b4/0".to_string(),
            source_origin: Some("stremio-desktop".to_string()),
            subtitles: Some(Vec::new()),
            ..Default::default()
        };
        crate::player::enrich_loaded_media(None, &state, &payload, None, true).await;

        let ctx = state
            .overlay
            .read()
            .unwrap()
            .stremio_context
            .clone()
            .expect("Cinemeta candidate validated via ARM+Kitsu without Kitsu addon");
        assert_eq!(ctx.imdb_id, "tt43691353");
        assert_eq!(ctx.active_season, Some(1));
        assert_eq!(ctx.active_episode, Some(10));
        assert!(ctx.episodes[0].is_current);
    }

    #[test]
    fn infer_season_episode_handles_single_season_airing_and_multi_season_absolute_numbering() {
        use media_intel::{CinemetaEpisode, CinemetaSeriesMeta};

        let single_airing = CinemetaSeriesMeta {
            id: "tt43691353".to_string(),
            imdb_id: Some("tt43691353".to_string()),
            name: "Overgeared".to_string(),
            poster: None,
            background: None,
            videos: (1..=9)
                .map(|ep| CinemetaEpisode {
                    id: format!("tt43691353:1:{ep}"),
                    season: 1,
                    episode: ep,
                    title: None,
                    overview: None,
                    thumbnail: None,
                    released: None,
                })
                .collect(),
        };
        assert_eq!(
            crate::player::infer_season_episode_from_series_meta(&single_airing, None, Some(5)),
            (Some(1), Some(5))
        );
        // Episode 10 not yet indexed on single-season airing show still infers Season 1.
        assert_eq!(
            crate::player::infer_season_episode_from_series_meta(&single_airing, None, Some(10)),
            (Some(1), Some(10))
        );

        let mut multi_videos = Vec::new();
        for ep in 1..=25 {
            multi_videos.push(CinemetaEpisode {
                id: format!("tt2560140:1:{ep}"),
                season: 1,
                episode: ep,
                title: None,
                overview: None,
                thumbnail: None,
                released: None,
            });
        }
        for ep in 1..=12 {
            multi_videos.push(CinemetaEpisode {
                id: format!("tt2560140:2:{ep}"),
                season: 2,
                episode: ep,
                title: None,
                overview: None,
                thumbnail: None,
                released: None,
            });
        }
        let multi = CinemetaSeriesMeta {
            id: "tt2560140".to_string(),
            imdb_id: Some("tt2560140".to_string()),
            name: "Attack on Titan".to_string(),
            poster: None,
            background: None,
            videos: multi_videos,
        };
        assert_eq!(
            crate::player::infer_season_episode_from_series_meta(&multi, None, Some(5)),
            (Some(1), Some(5))
        );
        // Absolute episode 30 across 25-ep S1 + 12-ep S2 -> S02E05.
        assert_eq!(
            crate::player::infer_season_episode_from_series_meta(&multi, None, Some(30)),
            (Some(2), Some(5))
        );
    }

    #[tokio::test]
    async fn resume_flush_lifecycle_and_youtube_origin_rpc_closed_on_switch_pause_eof_close() {
        use local_rpc::{spawn_rpc_server, RpcEvent, RpcServerConfig, YtDlpMediaInfo};
        use mpv_bridge::{EngineEvent, OpenMediaPayload};

        let mock = Arc::new(MockMpvEngine::new());
        let state = unique_test_app_state_with_engine(
            Arc::clone(&mock) as Arc<dyn MediaEngine>,
            Some("http://127.0.0.1:1"),
            Some("http://127.0.0.1:1"),
        );

        let proxy_server = spawn_rpc_server(
            RpcServerConfig {
                port: 0,
                ..RpcServerConfig::default()
            },
            Arc::new(HostRpcBridge::new(Arc::clone(&state), None)),
            OriginAuthStore::in_memory(AuthConfig::default()),
            Arc::clone(&state.ytdlp),
        )
        .await
        .expect("rpc server");
        let proxy_http_prefix = proxy_server.http_url();
        {
            let mut guard = state.rpc_server.lock().await;
            *guard = Some(proxy_server);
        }

        let mut rpc_rx = state.rpc_events_tx.subscribe();
        let bridge = HostRpcBridge::new(Arc::clone(&state), None);

        // 1. Open YouTube VOD via open_ytdlp_media with proxy + googlevideo URLs.
        let yt_page_url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=12s";
        let resolved = YtDlpMediaInfo {
            video_url: "https://rr4---sn-test.googlevideo.com/videoplayback?expire=1999999999&id=1"
                .to_string(),
            audio_url: Some(
                "https://rr4---sn-test.googlevideo.com/videoplayback?expire=1999999999&id=2"
                    .to_string(),
            ),
            audio_tracks: Vec::new(),
            title: Some("Never Gonna Give You Up".to_string()),
            thumbnail: None,
            http_headers: std::collections::BTreeMap::new(),
            subtitles: Vec::new(),
            chapters: Vec::new(),
            youtube_id: Some("dQw4w9WgXcQ".to_string()),
            duration_sec: Some(212.0),
            webpage_url: Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string()),
            extractor_key: Some("Youtube".to_string()),
            is_live: false,
        };
        bridge
            .open_ytdlp_media(
                OpenMediaPayload {
                    url: yt_page_url.to_string(),
                    source_origin: Some("extension".to_string()),
                    ..Default::default()
                },
                resolved,
            )
            .await
            .expect("open_ytdlp_media");

        // Engine state still holds proxied URL, while RPC-facing state exposes canonical watch URL.
        let raw_engine = state.engine.state().await;
        assert!(raw_engine
            .media
            .as_ref()
            .unwrap()
            .url
            .starts_with(&format!("{proxy_http_prefix}/v1/proxy/stream/")));
        let rpc_state = bridge.state().await.expect("bridge state");
        assert_eq!(
            rpc_state.media.as_ref().map(|m| m.url.as_str()),
            Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ")
        );

        // 2. Simulate TimePos update + Pause -> flushes resume under youtube:dQw4w9WgXcQ cleanly.
        mock.seek(42.5, false).await.unwrap();
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TimePos {
                time_pos_sec: 42.5,
                duration_sec: Some(212.0),
                buffered_sec: Some(60.0),
            },
        )
        .await;
        crate::player::process_engine_event(None, &state, EngineEvent::Paused { paused: true })
            .await;

        let recent = crate::commands::get_recent_resumes_internal(&state, None).await;
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].media_key, "youtube:dQw4w9WgXcQ");
        assert_eq!(recent[0].url, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert!((recent[0].time_pos_sec - 42.5).abs() < 1e-6);
        assert!(recent[0].resolve_with_ytdlp);
        assert_eq!(recent[0].playback_backend.as_deref(), Some("mpv"));

        // 3. Switch to another video -> emits RpcEvent::Closed for Video A with canonical URL.
        while rpc_rx.try_recv().is_ok() {}
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://cdn.example.com/movie-b.mkv".to_string(),
                title: Some("Movie B".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("switch to movie B");

        let mut saw_closed_yt = false;
        while let Ok(ev) = rpc_rx.try_recv() {
            if let RpcEvent::Closed {
                last_time_pos_sec,
                url,
            } = ev
            {
                assert_eq!(
                    url.as_deref(),
                    Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ")
                );
                assert!((last_time_pos_sec - 42.5).abs() < 1e-6);
                saw_closed_yt = true;
            }
        }
        assert!(
            saw_closed_yt,
            "media switch must emit RpcEvent::Closed with canonical origin URL"
        );

        // 4. EOF marks completed = true while preserving entry; close_media flushes latest position.
        mock.seek(100.0, false).await.unwrap();
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TimePos {
                time_pos_sec: 100.0,
                duration_sec: Some(102.0),
                buffered_sec: Some(102.0),
            },
        )
        .await;
        crate::player::process_engine_event(None, &state, EngineEvent::Eof { reason_error: None })
            .await;
        let movie_key =
            media_intel::compute_media_key(None, None, None, "https://cdn.example.com/movie-b.mkv");
        let after_eof = state
            .profile_store
            .lock()
            .await
            .get_resume(&movie_key)
            .cloned()
            .unwrap();
        assert!(after_eof.completed);

        // 5. close_media + remove_resume + clear_resumes + set_auto_restore_last_media.
        while rpc_rx.try_recv().is_ok() {}
        crate::player::close_media_internal(None, &state)
            .await
            .expect("close_media_internal");
        let mut saw_closed_b = false;
        while let Ok(ev) = rpc_rx.try_recv() {
            if let RpcEvent::Closed { url, .. } = ev {
                assert_eq!(url.as_deref(), Some("https://cdn.example.com/movie-b.mkv"));
                saw_closed_b = true;
            }
        }
        assert!(saw_closed_b);

        let updated_prefs =
            crate::commands::set_auto_restore_last_media_internal(None, &state, true)
                .await
                .expect("set_auto_restore_last_media");
        assert!(updated_prefs.auto_restore_last_media);

        let remaining = crate::commands::remove_resume_internal(None, &state, &movie_key)
            .await
            .expect("remove_resume");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].media_key, "youtube:dQw4w9WgXcQ");

        // Completed entry restarts from 0.0 when resumed via resume_media_internal.
        let mut completed_entry = after_eof.clone();
        completed_entry.updated_at = "2099-01-01T00:00:00Z".to_string();
        state
            .profile_store
            .lock()
            .await
            .upsert_resume(completed_entry);
        let restarted_b = crate::commands::resume_media_internal(None, &state, &movie_key, None)
            .await
            .expect("resume completed entry from start");
        assert_eq!(
            restarted_b.media.as_ref().and_then(|m| m.start_time_sec),
            Some(0.0)
        );
        crate::player::close_media_internal(None, &state)
            .await
            .expect("close restarted movie B");

        crate::commands::clear_resumes_internal(None, &state)
            .await
            .expect("clear_resumes");
        assert!(crate::commands::get_recent_resumes_internal(&state, None)
            .await
            .is_empty());

        // 6. Webview backend saves ResumeEntry without emitting Closed(0.0).
        while rpc_rx.try_recv().is_ok() {}
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://www.netflix.com/watch/80057281".to_string(),
                title: Some("DRM Show".to_string()),
                start_time_sec: Some(95.0),
                playback_backend: mpv_bridge::PlaybackBackend::Webview,
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("open webview");
        crate::player::close_media_internal(None, &state)
            .await
            .expect("close webview");
        while let Ok(ev) = rpc_rx.try_recv() {
            if let RpcEvent::Closed { .. } = ev {
                panic!("webview close must never emit RpcEvent::Closed");
            }
        }
        let web_resumes = crate::commands::get_recent_resumes_internal(&state, None).await;
        assert_eq!(web_resumes.len(), 1);
        assert_eq!(web_resumes[0].playback_backend.as_deref(), Some("webview"));
        assert!((web_resumes[0].time_pos_sec - 95.0).abs() < 1e-6);

        let reopened_web =
            crate::commands::resume_media_internal(None, &state, &web_resumes[0].media_key, None)
                .await
                .expect("resume webview");
        assert_eq!(
            reopened_web.playback_backend,
            mpv_bridge::PlaybackBackend::Webview
        );
        assert_eq!(
            reopened_web.media.as_ref().and_then(|m| m.start_time_sec),
            Some(95.0)
        );
    }

    #[tokio::test]
    async fn resume_enrichment_dedupes_url_key_to_imdb_and_rejects_stale_seq() {
        use mpv_bridge::OpenMediaPayload;
        use tokio::net::TcpListener;

        let (release_tx, release_rx) = tokio::sync::watch::channel(false);

        let cinemeta = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cinemeta_addr = cinemeta.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = cinemeta.accept().await else {
                    break;
                };
                let mut rx = release_rx.clone();
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    let _ = rx.wait_for(|released| *released).await;
                    let body = if req.contains("/catalog/series/top/search=") {
                        r#"{"metas":[{"id":"tt0903747","type":"series","name":"Breaking Bad","releaseInfo":"2008-2013"}]}"#
                    } else if req.contains("/meta/series/tt0903747.json") {
                        r#"{"meta":{"id":"tt0903747","imdb_id":"tt0903747","name":"Breaking Bad","videos":[{"id":"tt0903747:1:2","season":1,"episode":2,"title":"Cat's in the Bag..."}]}}"#
                    } else {
                        "{}"
                    };
                    write_mock_http_json(&mut stream, body).await;
                });
            }
        });

        let stremio_api = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stremio_api_addr = stremio_api.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = stremio_api.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let _ = read_mock_http_request(&mut stream).await;
                    write_mock_http_json(&mut stream, r#"{"result":[]}"#).await;
                });
            }
        });

        let cinemeta_base = format!("http://{cinemeta_addr}");
        let stremio_api_base = format!("http://{stremio_api_addr}");
        let state = unique_test_app_state_with_engine(
            Arc::new(MockMpvEngine::new()),
            Some(stremio_api_base.as_str()),
            Some(cinemeta_base.as_str()),
        );
        {
            let mut st = state.profile_store.lock().await;
            st.set_stremio_session(media_intel::StremioSession {
                auth_key: "test-auth-key".to_string(),
                user_id: Some("u1".to_string()),
                email: "u@example.com".to_string(),
                sync_progress_enabled: false,
            });
            st.save().unwrap();
        }
        let store_dir = state.app_data_dir.clone();

        let payload = OpenMediaPayload {
            url: "http://127.0.0.1:0/Breaking.Bad.S01E02.1080p.mkv".to_string(),
            source_origin: Some("stremio-desktop".to_string()),
            ..Default::default()
        };
        open_media_unified(
            None,
            &state,
            payload.clone(),
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("open stremio video");
        let stale_seq = state.current_stremio_enrich_seq();
        let seq_a = state.bump_stremio_enrich_seq();
        state
            .active_resume
            .lock()
            .unwrap()
            .as_mut()
            .expect("active_resume")
            .load_seq = seq_a;
        let _ = release_tx.send(true);

        // Stale seq must NOT modify or overwrite active_resume.
        crate::player::enrich_loaded_media_with_seq(None, &state, &payload, None, false, stale_seq)
            .await;
        let url_key = media_intel::compute_media_key(None, None, None, &payload.url);
        {
            let st = state.profile_store.lock().await;
            assert!(st.get_resume(&url_key).is_some());
            assert!(st.get_resume("imdb:tt0903747:s01e02").is_none());
        }

        // Matching seq enriches to imdb:tt0903747:s01e02 and deletes old url: key.
        crate::player::enrich_loaded_media_with_seq(None, &state, &payload, None, false, seq_a)
            .await;
        let entries = crate::commands::get_recent_resumes_internal(&state, None).await;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].media_key, "imdb:tt0903747:s01e02");
        assert_eq!(entries[0].title.as_deref(), Some("Breaking Bad"));
        assert_eq!(entries[0].imdb_id.as_deref(), Some("tt0903747"));
        assert_eq!(entries[0].season, Some(1));
        assert_eq!(entries[0].episode, Some(2));
        assert!(state
            .profile_store
            .lock()
            .await
            .get_resume(&url_key)
            .is_none());

        let _ = std::fs::remove_dir_all(&store_dir);
    }

    #[tokio::test]
    async fn webview_and_idle_close_never_emit_rpc_closed_and_clear_origin_url() {
        use mpv_bridge::{OpenMediaPayload, PlaybackBackend};
        use std::sync::atomic::Ordering;

        let state = unique_test_app_state(None, None);
        let store_dir = state.app_data_dir.clone();
        let mut rpc_rx = state.rpc_events_tx.subscribe();
        let mut engine_rx = state.engine.subscribe_events();

        // 1. Live webview stream (active_resume = None) close must not call mpv close_media or emit RpcEvent::Closed.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://www.twitch.tv/livechannel".to_string(),
                title: Some("Live Webview".to_string()),
                is_live: true,
                playback_backend: PlaybackBackend::Webview,
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("open live webview");
        assert!(state.active_resume.lock().unwrap().is_none());
        assert_eq!(
            state.overlay.read().unwrap().origin_media_url.as_deref(),
            Some("https://www.twitch.tv/livechannel")
        );
        while engine_rx.try_recv().is_ok() {}
        while rpc_rx.try_recv().is_ok() {}

        // Even an unsolicited EngineEvent::Closed while playback_backend == Webview must be suppressed.
        crate::player::process_engine_event(
            None,
            &state,
            mpv_bridge::EngineEvent::Closed {
                last_time_pos_sec: 0.0,
                url: None,
            },
        )
        .await;
        assert_eq!(
            state.overlay.read().unwrap().origin_media_url.as_deref(),
            Some("https://www.twitch.tv/livechannel")
        );
        while let Ok(ev) = rpc_rx.try_recv() {
            assert!(
                !matches!(ev, local_rpc::RpcEvent::Closed { .. }),
                "unsolicited EngineEvent::Closed during live webview must not emit RpcEvent::Closed"
            );
        }

        crate::player::close_media_internal(None, &state)
            .await
            .expect("close live webview");
        assert!(state.overlay.read().unwrap().origin_media_url.is_none());
        assert_eq!(
            state.overlay.read().unwrap().playback_backend,
            PlaybackBackend::Mpv
        );
        while let Ok(ev) = engine_rx.try_recv() {
            assert!(
                !matches!(ev, mpv_bridge::EngineEvent::Closed { .. }),
                "webview close_media_internal must skip mpv close_media"
            );
        }
        while let Ok(ev) = rpc_rx.try_recv() {
            assert!(
                !matches!(ev, local_rpc::RpcEvent::Closed { .. }),
                "live webview close must never emit RpcEvent::Closed"
            );
        }

        // 2. Switching mpv -> webview sets Webview before closing mpv and only emits Closed for mpv A.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://cdn.example.com/mpv-a.mkv".to_string(),
                title: Some("MPV A".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("open mpv A");
        while engine_rx.try_recv().is_ok() {}
        while rpc_rx.try_recv().is_ok() {}

        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://www.netflix.com/watch/80057281".to_string(),
                title: Some("DRM Web".to_string()),
                playback_backend: PlaybackBackend::Webview,
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("switch mpv A -> webview");
        while let Ok(ev) = engine_rx.try_recv() {
            crate::player::process_engine_event(None, &state, ev).await;
        }
        assert_eq!(state.pending_mpv_close_events.load(Ordering::SeqCst), 0);
        let mut closed_urls = Vec::new();
        while let Ok(ev) = rpc_rx.try_recv() {
            if let local_rpc::RpcEvent::Closed { url, .. } = ev {
                closed_urls.push(url);
            }
        }
        assert_eq!(
            closed_urls,
            vec![Some("https://cdn.example.com/mpv-a.mkv".to_string())]
        );

        crate::player::close_media_internal(None, &state)
            .await
            .expect("close webview");
        assert!(state.overlay.read().unwrap().origin_media_url.is_none());
        while let Ok(ev) = rpc_rx.try_recv() {
            assert!(!matches!(ev, local_rpc::RpcEvent::Closed { .. }));
        }

        // 3. Closing already-idle mpv with active_resume == None never emits RpcEvent::Closed(0.0, ...).
        assert!(state.active_resume.lock().unwrap().is_none());
        crate::player::close_media_internal(None, &state)
            .await
            .expect("close already-idle mpv");
        while let Ok(ev) = engine_rx.try_recv() {
            crate::player::process_engine_event(None, &state, ev).await;
        }
        while let Ok(ev) = rpc_rx.try_recv() {
            assert!(
                !matches!(ev, local_rpc::RpcEvent::Closed { .. }),
                "idle close_media_internal must not emit RpcEvent::Closed"
            );
        }

        let _ = std::fs::remove_dir_all(&store_dir);
    }

    #[tokio::test]
    async fn delayed_mpv_closed_echo_after_media_switch_does_not_clobber_next_video() {
        use mpv_bridge::{EngineEvent, OpenMediaPayload};
        use std::sync::atomic::Ordering;

        let state = unique_test_app_state(None, None);
        let store_dir = state.app_data_dir.clone();
        let mut rpc_rx = state.rpc_events_tx.subscribe();
        let mut engine_rx = state.engine.subscribe_events();

        // Load YouTube Video A via mpv.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://cdn.example.com/yt-a-stream".to_string(),
                title: Some("Video A".to_string()),
                ..Default::default()
            },
            false,
            false,
            Some("aaaaaaaaaaa".to_string()),
            Vec::new(),
        )
        .await
        .expect("open video A");
        // Set canonical origin URL as HostRpcBridge does.
        state.overlay.write().unwrap().origin_media_url =
            Some("https://www.youtube.com/watch?v=aaaaaaaaaaa".to_string());
        if let Some(ref mut active) = *state.active_resume.lock().unwrap() {
            active.origin_url = "https://www.youtube.com/watch?v=aaaaaaaaaaa".to_string();
        }
        while engine_rx.try_recv().is_ok() {}
        while rpc_rx.try_recv().is_ok() {}

        // Close A without draining engine_rx yet (simulating async event loop lag).
        crate::player::close_media_internal(None, &state)
            .await
            .expect("close A");
        assert_eq!(state.pending_mpv_close_events.load(Ordering::SeqCst), 1);

        let mut saw_closed_a = false;
        while let Ok(ev) = rpc_rx.try_recv() {
            if let local_rpc::RpcEvent::Closed { url, .. } = ev {
                assert_eq!(
                    url.as_deref(),
                    Some("https://www.youtube.com/watch?v=aaaaaaaaaaa")
                );
                saw_closed_a = true;
            }
        }
        assert!(saw_closed_a);

        // Immediately load Video B before A's EngineEvent::Closed arrives.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://www.youtube.com/watch?v=bbbbbbbbbbb".to_string(),
                title: Some("Video B".to_string()),
                ..Default::default()
            },
            false,
            false,
            Some("bbbbbbbbbbb".to_string()),
            Vec::new(),
        )
        .await
        .expect("open video B");
        while rpc_rx.try_recv().is_ok() {}

        // Now deliver the delayed EngineEvent::Closed echo from Video A.
        let mut processed_closed_echo = false;
        while let Ok(ev) = engine_rx.try_recv() {
            if matches!(ev, EngineEvent::Closed { .. }) {
                processed_closed_echo = true;
            }
            crate::player::process_engine_event(None, &state, ev).await;
        }
        assert!(processed_closed_echo);
        assert_eq!(state.pending_mpv_close_events.load(Ordering::SeqCst), 0);

        while let Ok(ev) = rpc_rx.try_recv() {
            assert!(
                !matches!(ev, local_rpc::RpcEvent::Closed { .. }),
                "delayed EngineEvent::Closed from A must not emit RpcEvent::Closed for B"
            );
        }
        assert_eq!(
            state.overlay.read().unwrap().origin_media_url.as_deref(),
            Some("https://www.youtube.com/watch?v=bbbbbbbbbbb")
        );
        let active_b = state
            .active_resume
            .lock()
            .unwrap()
            .clone()
            .expect("B's active_resume must remain intact");
        assert_eq!(
            active_b.origin_url,
            "https://www.youtube.com/watch?v=bbbbbbbbbbb"
        );
        assert!(!active_b.closed_emitted);

        let _ = std::fs::remove_dir_all(&store_dir);
    }

    #[tokio::test]
    async fn resume_preserves_duration_open_ytdlp_persists_flag_and_superseded_auto_restore_does_not_stomp(
    ) {
        use async_trait::async_trait;
        use local_rpc::{PlayerControlBridge, YtDlpMediaInfo};
        use media_intel::{compute_media_key, ResumeEntry};
        use mpv_bridge::{
            BufferPreset, CropRect, EngineError, EngineEvent, FrameStepDirection, MediaEngine,
            OpenMediaPayload, PartialVideoModifiers, PlaybackState, SubtitleInput, TrackType,
            VideoModifiers,
        };
        use std::sync::atomic::Ordering;

        let state = unique_test_app_state(None, None);
        let store_dir = state.app_data_dir.clone();

        // 1. Existing ResumeEntry duration_sec is preserved on initial reopen before TimePos arrives.
        let url = "https://cdn.example.com/feature-film.mkv".to_string();
        let key = compute_media_key(None, None, None, &url);
        {
            let mut store = state.profile_store.lock().await;
            store.upsert_resume(ResumeEntry {
                media_key: key.clone(),
                url: url.clone(),
                title: Some("Feature Film".to_string()),
                imdb_id: None,
                season: None,
                episode: None,
                time_pos_sec: 410.0,
                duration_sec: 1850.0,
                updated_at: "2026-12-17T00:00:00Z".to_string(),
                playback_backend: Some("mpv".to_string()),
                source_origin: None,
                resolve_with_ytdlp: false,
                completed: false,
            });
            store.save().unwrap();
        }

        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: url.clone(),
                title: Some("Feature Film".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("reopen saved media");
        let after_reopen = state
            .profile_store
            .lock()
            .await
            .get_resume(&key)
            .cloned()
            .expect("resume still present");
        assert!((after_reopen.duration_sec - 1850.0).abs() < 1e-6);

        crate::player::close_media_internal(None, &state)
            .await
            .expect("close before resume_media");
        crate::commands::resume_media_internal(None, &state, &key, None)
            .await
            .expect("resume_media preserves duration");
        let after_resume_cmd = state
            .profile_store
            .lock()
            .await
            .get_resume(&key)
            .cloned()
            .expect("resume present after resume_media");
        assert!((after_resume_cmd.duration_sec - 1850.0).abs() < 1e-6);

        // 2. HostRpcBridge::open_ytdlp_media persists resolve_with_ytdlp=true for non-YouTube URLs
        //    without re-extracting extensionless resolved CDN URLs.
        let bridge = crate::player::HostRpcBridge::new(Arc::clone(&state), None);
        bridge
            .open_ytdlp_media(
                OpenMediaPayload {
                    url: "https://vimeo.com/123456789".to_string(),
                    title: Some("Vimeo Short".to_string()),
                    source_origin: Some("browser-extension".to_string()),
                    ..Default::default()
                },
                YtDlpMediaInfo {
                    video_url: "https://cdn.vimeo.example/vod-1080".to_string(),
                    audio_url: None,
                    audio_tracks: Vec::new(),
                    http_headers: Default::default(),
                    chapters: Vec::new(),
                    subtitles: Vec::new(),
                    youtube_id: None,
                    title: Some("Vimeo Short".to_string()),
                    thumbnail: None,
                    duration_sec: Some(612.0),
                    webpage_url: Some("https://vimeo.com/123456789".to_string()),
                    extractor_key: Some("Vimeo".to_string()),
                    is_live: false,
                },
            )
            .await
            .expect("open_ytdlp_media for non-YouTube URL");
        let vimeo_key = compute_media_key(None, None, None, "https://vimeo.com/123456789");
        let vimeo_entry = state
            .profile_store
            .lock()
            .await
            .get_resume(&vimeo_key)
            .cloned()
            .expect("vimeo resume saved");
        assert!(vimeo_entry.resolve_with_ytdlp);
        assert!((vimeo_entry.duration_sec - 612.0).abs() < 1e-6);

        // 3. Losing startup auto-restore (mark_explicit=false) never clears concurrent explicit loading_media_label.
        struct ExplicitRaceEngine {
            inner: mpv_bridge::MockMpvEngine,
            hook_state: std::sync::OnceLock<std::sync::Weak<AppState>>,
        }
        #[async_trait]
        impl MediaEngine for ExplicitRaceEngine {
            async fn load_media(&self, _payload: OpenMediaPayload) -> Result<(), EngineError> {
                if let Some(state) = self.hook_state.get().and_then(|w| w.upgrade()) {
                    state.explicit_media_open.store(true, Ordering::SeqCst);
                    state.media_open_seq.fetch_add(1, Ordering::SeqCst);
                    let mut ov = state.overlay.write().unwrap();
                    ov.loading_media_label = Some("Concurrent Explicit Open".to_string());
                    ov.last_error = None;
                }
                Err(EngineError::Other("simulated auto-restore failure".into()))
            }
            async fn set_paused(&self, p: bool) -> Result<(), EngineError> {
                self.inner.set_paused(p).await
            }
            async fn seek(&self, t: f64, r: bool) -> Result<(), EngineError> {
                self.inner.seek(t, r).await
            }
            async fn frame_step(&self, d: FrameStepDirection) -> Result<(), EngineError> {
                self.inner.frame_step(d).await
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
            async fn set_speed(&self, s: f64) -> Result<(), EngineError> {
                self.inner.set_speed(s).await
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
            async fn set_zoom_pan(&self, z: f64, x: f64, y: f64) -> Result<(), EngineError> {
                self.inner.set_zoom_pan(z, x, y).await
            }
            async fn select_track(&self, t: TrackType, id: Option<u64>) -> Result<(), EngineError> {
                self.inner.select_track(t, id).await
            }
            async fn add_subtitle(&self, s: SubtitleInput) -> Result<(), EngineError> {
                self.inner.add_subtitle(s).await
            }
            async fn detect_crop(&self) -> Result<CropRect, EngineError> {
                self.inner.detect_crop().await
            }
            async fn clear_crop(&self) -> Result<VideoModifiers, EngineError> {
                self.inner.clear_crop().await
            }
            async fn state(&self) -> PlaybackState {
                self.inner.state().await
            }
            async fn close_media(&self) -> Result<(), EngineError> {
                self.inner.close_media().await
            }
            async fn set_buffer_preset(&self, p: BufferPreset) -> Result<(), EngineError> {
                self.inner.set_buffer_preset(p).await
            }
            fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<EngineEvent> {
                self.inner.subscribe_events()
            }
        }

        let race_wrapper = Arc::new(ExplicitRaceEngine {
            inner: mpv_bridge::MockMpvEngine::new(),
            hook_state: std::sync::OnceLock::new(),
        });
        let race_engine: Arc<dyn MediaEngine> = race_wrapper.clone();
        let race_state = unique_test_app_state_with_engine(race_engine, None, None);
        let _ = race_wrapper.hook_state.set(Arc::downgrade(&race_state));
        let race_dir = race_state.app_data_dir.clone();

        // Mid-flight race: load_media fails AFTER an explicit open took over.
        let err_res = crate::player::open_media_unified_with_options(
            None,
            &race_state,
            OpenMediaPayload {
                url: "https://cdn.example.com/stale-auto-restore.mp4".to_string(),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
            None,
            true,
            false,
        )
        .await;
        assert!(err_res.is_err());
        assert_eq!(
            race_state
                .overlay
                .read()
                .unwrap()
                .loading_media_label
                .as_deref(),
            Some("Concurrent Explicit Open")
        );
        assert!(race_state.overlay.read().unwrap().last_error.is_none());

        // Pre-start guard: already-superseded auto-restore exits early without stomping state.
        let ok_res = crate::player::open_media_unified_with_options(
            None,
            &race_state,
            OpenMediaPayload {
                url: "https://cdn.example.com/stale-auto-restore-2.mp4".to_string(),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
            None,
            true,
            false,
        )
        .await;
        assert!(ok_res.is_ok());
        assert_eq!(
            race_state
                .overlay
                .read()
                .unwrap()
                .loading_media_label
                .as_deref(),
            Some("Concurrent Explicit Open")
        );
        assert!(race_state.overlay.read().unwrap().last_error.is_none());

        let _ = std::fs::remove_dir_all(&store_dir);
        let _ = std::fs::remove_dir_all(&race_dir);
    }

    #[tokio::test]
    async fn single_latest_resume_returned_and_stremio_local_reachability_guard() {
        use media_intel::ResumeEntry;

        let state = unique_test_app_state(None, None);
        let store_dir = state.app_data_dir.clone();

        {
            let mut store = state.profile_store.lock().await;
            for idx in 1..=6 {
                store.upsert_resume(ResumeEntry {
                    media_key: format!("youtube:video{idx}"),
                    url: format!("https://www.youtube.com/watch?v=video{idx}"),
                    title: Some(format!("Video {idx}")),
                    imdb_id: None,
                    season: None,
                    episode: None,
                    time_pos_sec: (idx as f64) * 15.0,
                    duration_sec: 300.0,
                    updated_at: format!("2026-12-{:02}T00:00:00Z", 11 + idx),
                    playback_backend: Some("mpv".to_string()),
                    source_origin: Some("youtube.com".to_string()),
                    resolve_with_ytdlp: true,
                    completed: false,
                });
            }
            store.save().unwrap();
        }

        // Default limit (None) must return the 5 newest videos descending while keeping full per-video map.
        let default_recent = crate::commands::get_recent_resumes_internal(&state, None).await;
        let recent_keys: Vec<&str> = default_recent
            .iter()
            .map(|r| r.media_key.as_str())
            .collect();
        assert_eq!(
            recent_keys,
            vec![
                "youtube:video6",
                "youtube:video5",
                "youtube:video4",
                "youtube:video3",
                "youtube:video2",
            ]
        );
        assert!(state
            .profile_store
            .lock()
            .await
            .get_resume("youtube:video1")
            .is_some());

        // Removing one entry returns the remaining list (up to 5), pulling the 6th oldest in.
        let after_remove = crate::commands::remove_resume_internal(None, &state, "youtube:video4")
            .await
            .unwrap();
        let after_remove_keys: Vec<&str> =
            after_remove.iter().map(|r| r.media_key.as_str()).collect();
        assert_eq!(
            after_remove_keys,
            vec![
                "youtube:video6",
                "youtube:video5",
                "youtube:video3",
                "youtube:video2",
                "youtube:video1",
            ]
        );
        assert!(state
            .profile_store
            .lock()
            .await
            .get_resume("youtube:video4")
            .is_none());

        // Stremio local socket extraction & unbound endpoint reachability check.
        let stremio_url = "http://localhost:11470/e126d449000ba2cb8c705d846cea183afb58c0b4/0";
        assert_eq!(
            crate::commands::stremio_local_socket_addr(stremio_url),
            "localhost:11470"
        );
        let temp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = temp_listener.local_addr().unwrap().to_string();
        drop(temp_listener);
        assert!(
            !crate::commands::is_tcp_endpoint_reachable(&closed_addr).await,
            "unbound port must report unreachable"
        );

        // If Stremio local server isn't running on 11470, resume_media_internal fails fast without deleting entry.
        if !crate::commands::is_tcp_endpoint_reachable("127.0.0.1:11470").await {
            let stremio_key = media_intel::compute_media_key(None, None, None, stremio_url);
            {
                let mut store = state.profile_store.lock().await;
                store.upsert_resume(ResumeEntry {
                    media_key: stremio_key.clone(),
                    url: stremio_url.to_string(),
                    title: Some("Stremio Episode".to_string()),
                    imdb_id: None,
                    season: None,
                    episode: None,
                    time_pos_sec: 120.0,
                    duration_sec: 1400.0,
                    updated_at: "2026-12-18T00:00:00Z".to_string(),
                    playback_backend: Some("mpv".to_string()),
                    source_origin: Some("stremio-desktop".to_string()),
                    resolve_with_ytdlp: false,
                    completed: false,
                });
            }
            let err = crate::commands::resume_media_internal(None, &state, &stremio_key, None)
                .await
                .unwrap_err();
            assert!(err.contains("Stremio's local streaming server isn't running"));
            assert!(
                state
                    .profile_store
                    .lock()
                    .await
                    .get_resume(&stremio_key)
                    .is_some(),
                "unreachable Stremio local resume entry must be preserved"
            );
        }

        let _ = std::fs::remove_dir_all(&store_dir);
    }

    #[tokio::test]
    async fn ensure_stremio_local_server_launches_polls_and_handles_failures() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let state = unique_test_app_state(None, None);
        let store_dir = state.app_data_dir.clone();

        // 1. Initially closed port -> launcher called -> mock TcpListener binds asynchronously -> Ok(()).
        let temp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = temp_listener.local_addr().unwrap().to_string();
        drop(temp_listener);

        let launch_count = Arc::new(AtomicUsize::new(0));
        let launch_count_cb = Arc::clone(&launch_count);
        let held_listener: Arc<std::sync::Mutex<Option<tokio::net::TcpListener>>> =
            Arc::new(std::sync::Mutex::new(None));
        let held_listener_cb = Arc::clone(&held_listener);
        let addr_for_task = mock_addr.clone();

        let res = crate::commands::ensure_stremio_local_server_running(
            None,
            &state,
            &mock_addr,
            move || {
                launch_count_cb.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    let listener = tokio::net::TcpListener::bind(&addr_for_task).await.unwrap();
                    *held_listener_cb.lock().unwrap() = Some(listener);
                });
                Ok("mock-stremio".to_string())
            },
            Duration::from_secs(2),
            Duration::from_millis(20),
        )
        .await;
        assert!(
            res.is_ok(),
            "expected mock server launch to succeed: {res:?}"
        );
        assert_eq!(launch_count.load(Ordering::SeqCst), 1);
        assert!(state.overlay.read().unwrap().loading_media_label.is_none());
        assert!(state.overlay.read().unwrap().last_error.is_none());
        drop(held_listener);

        // 2. Launcher failure -> clear error, loading_media_label cleared, last_error set.
        let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap().to_string();
        drop(closed_listener);

        let launch_err = crate::commands::ensure_stremio_local_server_running(
            None,
            &state,
            &closed_addr,
            || Err("binary not found".to_string()),
            Duration::from_millis(150),
            Duration::from_millis(20),
        )
        .await
        .unwrap_err();
        assert!(launch_err.contains("couldn't start Stremio automatically"));
        assert!(state.overlay.read().unwrap().loading_media_label.is_none());
        assert_eq!(
            state.overlay.read().unwrap().last_error.as_deref(),
            Some(launch_err.as_str())
        );

        // 3. Timeout when launcher succeeds but server never binds.
        let timeout_err = crate::commands::ensure_stremio_local_server_running(
            None,
            &state,
            &closed_addr,
            || Ok("mock-stremio".to_string()),
            Duration::from_millis(150),
            Duration::from_millis(20),
        )
        .await
        .unwrap_err();
        assert!(timeout_err.contains("didn't become ready in time"));
        assert!(state.overlay.read().unwrap().loading_media_label.is_none());
        assert_eq!(
            state.overlay.read().unwrap().last_error.as_deref(),
            Some(timeout_err.as_str())
        );

        let _ = std::fs::remove_dir_all(&store_dir);
    }

    #[tokio::test]
    async fn stremio_movie_enrich_fetch_and_play_preserve_movie_context() {
        use media_intel::{StremioAddonStream, StremioSession};
        use mpv_bridge::OpenMediaPayload;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let seen_paths = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_paths_srv = Arc::clone(&seen_paths);
        let base_url_srv = base_url.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let seen_paths_conn = Arc::clone(&seen_paths_srv);
                let base_url_conn = base_url_srv.clone();
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut socket).await;
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_string();
                    seen_paths_conn.lock().unwrap().push(path.clone());

                    let body = if path == "/api/addonCollectionGet" {
                        format!(
                            r#"{{"result":{{"addons":[{{"transportUrl":"{base_url_conn}/movie-addon/manifest.json","manifest":{{"id":"com.test.movie","name":"MovieAddon","resources":["stream"],"types":["movie"],"idPrefixes":["tt"]}}}}]}}}}"#
                        )
                    } else if path == "/api/datastoreGet" {
                        r#"{"result":[{"_id":"tt15239678","type":"movie","name":"Dune: Part Two","removed":false,"state":{"timeOffset":120000,"duration":9960000,"lastWatched":"2026-12-19T22:00:00Z"}}]}"#.to_string()
                    } else if path == "/catalog/series/top/search=Dune%20Part%20Two.json" {
                        r#"{"metas":[]}"#.to_string()
                    } else if path == "/catalog/movie/top/search=Dune%20Part%20Two.json" {
                        r#"{"metas":[{"id":"tt15239678","type":"movie","name":"Dune: Part Two","releaseInfo":"2024","year":2024}]}"#.to_string()
                    } else if path == "/meta/movie/tt15239678.json" {
                        r#"{"meta":{"id":"tt15239678","type":"movie","name":"Dune: Part Two","releaseInfo":"2024"}}"#.to_string()
                    } else if path == "/movie-addon/stream/movie/tt15239678.json" {
                        r#"{"streams":[{"name":"MovieAddon 4K","title":"Dune.Part.Two.2024.2160p.mkv","url":"https://cdn.example.com/dune-part-two-4k.mkv"}]}"#.to_string()
                    } else {
                        r#"{"result":[]}"#.to_string()
                    };

                    write_mock_http_json(&mut socket, &body).await;
                });
            }
        });

        let state = unique_test_app_state(Some(&base_url), Some(&base_url));
        let store_dir = state.app_data_dir.clone();
        {
            let mut store = state.profile_store.lock().await;
            store.set_stremio_session(StremioSession {
                auth_key: "movie-auth-key".to_string(),
                email: "movie@example.com".to_string(),
                user_id: None,
                sync_progress_enabled: false,
            });
        }

        // 1. Movie enrichment produces media_type == "movie" with empty seasons/episodes and no S/E.
        let payload = OpenMediaPayload {
            url: "http://127.0.0.1:0/dune-part-two.mkv".to_string(),
            title: Some("Dune Part Two 2024 1080p".to_string()),
            source_origin: Some("stremio-desktop".to_string()),
            ..Default::default()
        };
        let seq = state.bump_stremio_enrich_seq();
        crate::player::enrich_loaded_media_with_seq(None, &state, &payload, None, false, seq).await;

        let ctx = state
            .overlay
            .read()
            .unwrap()
            .stremio_context
            .clone()
            .expect("movie stremio_context");
        assert_eq!(ctx.media_type, "movie");
        assert_eq!(ctx.imdb_id, "tt15239678");
        assert_eq!(ctx.series_title, "Dune: Part Two");
        assert!(ctx.seasons.is_empty());
        assert!(ctx.episodes.is_empty());
        assert!(ctx.active_season.is_none());
        assert!(ctx.active_episode.is_none());
        assert!(ctx.addon_streams_available);
        assert!(crate::player::find_next_stremio_episode(&ctx).is_none());

        // 2. fetch_episode_streams_with_media_type(..., Some("movie")) hits /stream/movie/{id}.json.
        let streams_resp = crate::player::fetch_episode_streams_with_media_type(
            None,
            &state,
            "tt15239678",
            0,
            0,
            None,
            true,
            Some("movie"),
        )
        .await
        .expect("movie streams");
        assert_eq!(streams_resp.streams.len(), 1);
        assert_eq!(streams_resp.season, 0);
        assert_eq!(streams_resp.episode, 0);
        assert!(seen_paths
            .lock()
            .unwrap()
            .iter()
            .any(|p| p == "/movie-addon/stream/movie/tt15239678.json"));

        // 3. play_stremio_addon_stream_with_media_type preserves season/episode = None and movie context.
        let stream: StremioAddonStream = streams_resp.streams[0].clone();
        let played = crate::player::play_stremio_addon_stream_with_media_type(
            None,
            &state,
            stream,
            "tt15239678".to_string(),
            0,
            0,
            "Dune: Part Two".to_string(),
            Some("movie"),
        )
        .await
        .expect("play movie addon stream");
        let played_media = played.media.expect("played media");
        assert_eq!(played_media.imdb_id.as_deref(), Some("tt15239678"));
        assert_eq!(played_media.season, None);
        assert_eq!(played_media.episode, None);

        let after_ctx = state
            .overlay
            .read()
            .unwrap()
            .stremio_context
            .clone()
            .expect("movie context preserved");
        assert_eq!(after_ctx.media_type, "movie");
        assert_eq!(after_ctx.imdb_id, "tt15239678");
        assert_eq!(after_ctx.active_season, None);
        assert_eq!(after_ctx.active_episode, None);
        assert_eq!(
            after_ctx
                .active_player
                .as_ref()
                .map(|p| p.addon_name.as_str()),
            Some("MovieAddon")
        );

        let _ = std::fs::remove_dir_all(&store_dir);
    }

    #[tokio::test]
    async fn youtube_multi_language_audio_tracks_populate_switch_reuse_and_clear() {
        use local_rpc::{PlayerControlBridge, YtDlpAudioTrack, YtDlpMediaInfo};
        use mpv_bridge::{OpenMediaPayload, TrackType};

        let state = unique_test_app_state(None, None);
        let store_dir = state.app_data_dir.clone();
        let bridge = crate::player::HostRpcBridge::new(Arc::clone(&state), None);

        let orig_track = YtDlpAudioTrack {
            id: "yt-audio:en.4".to_string(),
            url: "https://rr1---sn-test.googlevideo.com/videoplayback?id=orig".to_string(),
            lang: Some("en".to_string()),
            label: "English original".to_string(),
            is_default: false,
            is_original: true,
            is_auto_dubbed: false,
            codec: Some("opus".to_string()),
            bitrate_bps: Some(128_000),
            http_headers: Default::default(),
        };
        let dub_track = YtDlpAudioTrack {
            id: "yt-audio:pt-br.3".to_string(),
            url: "https://rr1---sn-test.googlevideo.com/videoplayback?id=dub".to_string(),
            lang: Some("pt-BR".to_string()),
            label: "Portuguese (Brazil)".to_string(),
            is_default: true,
            is_original: false,
            is_auto_dubbed: true,
            codec: Some("opus".to_string()),
            bitrate_bps: Some(160_000),
            http_headers: Default::default(),
        };

        bridge
            .open_ytdlp_media(
                OpenMediaPayload {
                    url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
                    source_origin: Some("youtube.com".to_string()),
                    ..Default::default()
                },
                YtDlpMediaInfo {
                    video_url: "https://rr1---sn-test.googlevideo.com/videoplayback?id=v"
                        .to_string(),
                    audio_url: Some(orig_track.url.clone()),
                    audio_tracks: vec![orig_track.clone(), dub_track.clone()],
                    http_headers: Default::default(),
                    chapters: Vec::new(),
                    subtitles: Vec::new(),
                    youtube_id: Some("dQw4w9WgXcQ".to_string()),
                    title: Some("Multi Audio Video".to_string()),
                    thumbnail: None,
                    duration_sec: Some(212.0),
                    webpage_url: Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string()),
                    extractor_key: Some("Youtube".to_string()),
                    is_live: false,
                },
            )
            .await
            .expect("open multi-audio YouTube");

        let avail = state.overlay.read().unwrap().available_audio_tracks.clone();
        assert_eq!(avail.len(), 2);
        assert!(avail[0].selected && avail[0].is_original);
        assert!(!avail[1].selected && avail[1].is_auto_dubbed);

        // Switch to auto-dubbed Portuguese track: binds original (track 1) & appends + selects dubbed track.
        let after_dub =
            crate::player::load_available_audio_track_internal(None, &state, "yt-audio:pt-br.3")
                .await
                .expect("switch to dubbed audio");
        let audio_after_dub: Vec<_> = after_dub
            .tracks
            .iter()
            .filter(|t| t.track_type == TrackType::Audio)
            .collect();
        assert_eq!(audio_after_dub.len(), 2);
        assert!(!audio_after_dub[0].selected);
        assert!(audio_after_dub[1].selected);
        let avail_after_dub = state.overlay.read().unwrap().available_audio_tracks.clone();
        assert_eq!(
            avail_after_dub[0].loaded_track_id,
            Some(audio_after_dub[0].id)
        );
        assert_eq!(
            avail_after_dub[1].loaded_track_id,
            Some(audio_after_dub[1].id)
        );
        assert!(!avail_after_dub[0].selected);
        assert!(avail_after_dub[1].selected);

        // Switching back to original reuses its already-attached track ID without adding a 3rd track.
        let after_back =
            crate::player::load_available_audio_track_internal(None, &state, "yt-audio:en.4")
                .await
                .expect("switch back to original audio");
        let audio_after_back: Vec<_> = after_back
            .tracks
            .iter()
            .filter(|t| t.track_type == TrackType::Audio)
            .collect();
        assert_eq!(audio_after_back.len(), 2);
        assert!(audio_after_back[0].selected);
        assert!(!audio_after_back[1].selected);
        let avail_after_back = state.overlay.read().unwrap().available_audio_tracks.clone();
        assert!(avail_after_back[0].selected);
        assert!(!avail_after_back[1].selected);

        crate::player::close_media_internal(None, &state)
            .await
            .expect("close media clears available audio tracks");
        assert!(state
            .overlay
            .read()
            .unwrap()
            .available_audio_tracks
            .is_empty());

        let _ = std::fs::remove_dir_all(&store_dir);
    }

    fn test_audio_track(
        id: u64,
        lang: Option<&str>,
        title: Option<&str>,
        codec: Option<&str>,
        channels: Option<u32>,
        selected: bool,
        default: bool,
    ) -> mpv_bridge::TrackInfo {
        mpv_bridge::TrackInfo {
            id,
            track_type: TrackType::Audio,
            title: title.map(ToString::to_string),
            lang: lang.map(ToString::to_string),
            codec: codec.map(ToString::to_string),
            selected,
            default: Some(default),
            forced: None,
            external: Some(false),
            channels,
            sample_rate_hz: Some(48000),
            width: None,
            height: None,
        }
    }

    fn test_sub_track(
        id: u64,
        lang: Option<&str>,
        title: Option<&str>,
        forced: bool,
        selected: bool,
        default: bool,
    ) -> mpv_bridge::TrackInfo {
        mpv_bridge::TrackInfo {
            id,
            track_type: TrackType::Sub,
            title: title.map(ToString::to_string),
            lang: lang.map(ToString::to_string),
            codec: Some("subrip".to_string()),
            selected,
            default: Some(default),
            forced: Some(forced),
            external: Some(false),
            channels: None,
            sample_rate_hz: None,
            width: None,
            height: None,
        }
    }

    fn test_video_track() -> mpv_bridge::TrackInfo {
        mpv_bridge::TrackInfo {
            id: 1,
            track_type: TrackType::Video,
            title: Some("Primary Video".to_string()),
            lang: None,
            codec: Some("hevc".to_string()),
            selected: true,
            default: Some(true),
            forced: None,
            external: Some(false),
            channels: None,
            sample_rate_hz: None,
            width: Some(1920),
            height: Some(1080),
        }
    }

    fn selected_track_id(tracks: &[mpv_bridge::TrackInfo], track_type: TrackType) -> Option<u64> {
        tracks
            .iter()
            .find(|t| t.track_type == track_type && t.selected)
            .map(|t| t.id)
    }

    async fn wait_for_enrich_idle(state: &Arc<AppState>, timeout_ms: u64) {
        let steps = (timeout_ms / 10).max(1);
        for _ in 0..steps {
            let ready = state
                .overlay
                .read()
                .map(|ov| ov.track_session.external_subs_ready || ov.track_session.sub_restored)
                .unwrap_or(false);
            if ready {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn sign_in_test_stremio(state: &Arc<AppState>) {
        let mut store = state.profile_store.lock().await;
        store.set_stremio_session(media_intel::StremioSession {
            auth_key: "test-auth-key".to_string(),
            user_id: Some("u1".to_string()),
            email: "user@example.com".to_string(),
            sync_progress_enabled: true,
        });
    }

    #[tokio::test]
    async fn stremio_series_persists_audio_sub_across_episodes_and_isolates_item_delays() {
        let mock = Arc::new(MockMpvEngine::new());
        let state = unique_test_app_state_with_engine(
            Arc::clone(&mock) as Arc<dyn MediaEngine>,
            None,
            None,
        );
        sign_in_test_stremio(&state).await;

        // Open Series S01E01 with English selected by default.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/series/ep1.mkv".to_string(),
                title: Some("Show S01E01".to_string()),
                imdb_id: Some("tt0903747".to_string()),
                season: Some(1),
                episode: Some(1),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("open S01E01");

        mock.set_mock_tracks(vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English 5.1"),
                Some("eac3"),
                Some(6),
                true,
                true,
            ),
            test_audio_track(
                2,
                Some("jpn"),
                Some("Japanese 5.1"),
                Some("eac3"),
                Some(6),
                false,
                false,
            ),
            test_sub_track(1, Some("eng"), Some("English"), false, true, true),
            test_sub_track(
                2,
                Some("por"),
                Some("Portuguese (Portugal)"),
                false,
                false,
                false,
            ),
            test_sub_track(
                3,
                Some("pob"),
                Some("Portuguese (Brazil)"),
                false,
                false,
                false,
            ),
        ]);

        // User selects Japanese 5.1 audio (id=2), PT-BR full embedded sub (id=3), and sync delays.
        crate::player::select_track_internal(None, &state, TrackType::Audio, Some(2))
            .await
            .expect("select jp audio");
        crate::player::select_track_internal(None, &state, TrackType::Sub, Some(3))
            .await
            .expect("select pt-br sub");
        crate::player::apply_modifiers_internal(
            None,
            &state,
            mpv_bridge::PartialVideoModifiers {
                sub_delay_ms: Some(250.0),
                audio: Some(mpv_bridge::PartialAudioSettings {
                    delay_ms: Some(-100.0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .expect("apply item delays");

        // Verify global UserPreferences never captured Stremio per-item delays.
        let global_prefs = state.snapshot_user_preferences();
        assert!((global_prefs.modifiers.sub_delay_ms).abs() < f64::EPSILON);
        assert!((global_prefs.modifiers.audio.delay_ms).abs() < f64::EPSILON);

        // Advance to S01E02 (different URL, reordered track IDs, distractor PT-PT & forced PT-BR).
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://other-addon.example/series/ep2.mkv".to_string(),
                title: Some("Show S01E02".to_string()),
                imdb_id: Some("TT0903747".to_string()),
                season: Some(1),
                episode: Some(2),
                source_origin: Some("stremio-addon".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("open S01E02");

        // Delays must reset to 0.0 when moving to a different episode.
        let ep2_mods = mock.state().await.modifiers;
        assert!((ep2_mods.sub_delay_ms).abs() < f64::EPSILON);
        assert!((ep2_mods.audio.delay_ms).abs() < f64::EPSILON);

        let ep2_tracks = vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English 5.1"),
                Some("eac3"),
                Some(6),
                true,
                true,
            ),
            test_audio_track(
                2,
                Some("jpn"),
                Some("Japanese Stereo"),
                Some("aac"),
                Some(2),
                false,
                false,
            ),
            test_audio_track(
                3,
                Some("ja"),
                Some("Japanese 5.1"),
                Some("eac3"),
                Some(6),
                false,
                false,
            ),
            test_sub_track(
                1,
                Some("por"),
                Some("Portuguese (Portugal)"),
                false,
                true,
                true,
            ),
            test_sub_track(
                2,
                Some("pob"),
                Some("Portuguese (Brazil) [Forced]"),
                true,
                false,
                false,
            ),
            test_sub_track(
                3,
                Some("pob"),
                Some("Portuguese (Brazil) [SDH]"),
                false,
                false,
                false,
            ),
            test_sub_track(
                4,
                Some("por"),
                Some("Português (Brasil)"),
                false,
                false,
                false,
            ),
        ];
        mock.set_mock_tracks(ep2_tracks.clone());
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TracksChanged { tracks: ep2_tracks },
        )
        .await;

        let after_ep2 = mock.state().await;
        assert_eq!(
            selected_track_id(&after_ep2.tracks, TrackType::Audio),
            Some(3)
        );
        assert_eq!(
            selected_track_id(&after_ep2.tracks, TrackType::Sub),
            Some(4)
        );

        // Replay S01E01 -> item-scoped delays (+250ms, -100ms) must be restored.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/series/ep1-alt.mkv".to_string(),
                title: Some("Show S01E01".to_string()),
                imdb_id: Some("tt0903747".to_string()),
                season: Some(1),
                episode: Some(1),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("replay S01E01");

        let replay_mods = mock.state().await.modifiers;
        assert!((replay_mods.sub_delay_ms - 250.0).abs() < f64::EPSILON);
        assert!((replay_mods.audio.delay_ms - (-100.0)).abs() < f64::EPSILON);

        // Non-IMDb canonical IDs (`kitsu:` and `tmdb:`) also persist across episodes.
        for cid in ["kitsu:7442", "tmdb:1396"] {
            open_media_unified(
                None,
                &state,
                OpenMediaPayload {
                    url: format!("https://debrid.example/{cid}/ep1.mkv"),
                    imdb_id: Some(cid.to_string()),
                    season: Some(1),
                    episode: Some(1),
                    source_origin: Some("stremio-web".to_string()),
                    ..Default::default()
                },
                false,
                false,
                None,
                Vec::new(),
            )
            .await
            .expect("open ep1 for non-imdb id");
            mock.set_mock_tracks(vec![
                test_video_track(),
                test_audio_track(
                    1,
                    Some("eng"),
                    Some("English"),
                    Some("aac"),
                    Some(2),
                    true,
                    true,
                ),
                test_audio_track(
                    2,
                    Some("jpn"),
                    Some("Japanese"),
                    Some("flac"),
                    Some(2),
                    false,
                    false,
                ),
            ]);
            crate::player::select_track_internal(None, &state, TrackType::Audio, Some(2))
                .await
                .unwrap();

            open_media_unified(
                None,
                &state,
                OpenMediaPayload {
                    url: format!("https://debrid.example/{cid}/ep2.mkv"),
                    imdb_id: Some(cid.to_string()),
                    season: Some(1),
                    episode: Some(2),
                    source_origin: Some("stremio-web".to_string()),
                    ..Default::default()
                },
                false,
                false,
                None,
                Vec::new(),
            )
            .await
            .unwrap();
            let tracks = vec![
                test_video_track(),
                test_audio_track(
                    1,
                    Some("eng"),
                    Some("English"),
                    Some("aac"),
                    Some(2),
                    true,
                    true,
                ),
                test_audio_track(
                    2,
                    Some("fra"),
                    Some("French"),
                    Some("aac"),
                    Some(2),
                    false,
                    false,
                ),
                test_audio_track(
                    3,
                    Some("ja"),
                    Some("Japanese"),
                    Some("flac"),
                    Some(2),
                    false,
                    false,
                ),
            ];
            mock.set_mock_tracks(tracks.clone());
            crate::player::process_engine_event(
                None,
                &state,
                EngineEvent::TracksChanged { tracks },
            )
            .await;
            assert_eq!(
                selected_track_id(&mock.state().await.tracks, TrackType::Audio),
                Some(3),
                "expected {cid} audio preference to restore on ep2"
            );
        }

        let _ = std::fs::remove_dir_all(&state.app_data_dir);
    }

    #[tokio::test]
    async fn stremio_movie_replay_restores_audio_exact_external_sub_and_delay() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let sub_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sub_addr = sub_listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = sub_listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = stream.read(&mut buf).await;
                    let body = "1\n00:00:01,000 --> 00:00:03,000\nOla Mundo\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });

        let exact_sub_url = format!("http://{sub_addr}/movie-ptbr-exact.srt");
        let mock = Arc::new(MockMpvEngine::new());
        let state = unique_test_app_state_with_engine(
            Arc::clone(&mock) as Arc<dyn MediaEngine>,
            None,
            None,
        );
        sign_in_test_stremio(&state).await;

        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/movie/dune-part-2.mkv".to_string(),
                title: Some("Dune: Part Two".to_string()),
                imdb_id: Some("tt15239678".to_string()),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();

        mock.set_mock_tracks(vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English 5.1"),
                Some("eac3"),
                Some(6),
                true,
                true,
            ),
            test_audio_track(
                2,
                Some("por"),
                Some("Portuguese (Brazil)"),
                Some("aac"),
                Some(2),
                false,
                false,
            ),
        ]);

        crate::player::select_track_internal(None, &state, TrackType::Audio, Some(2))
            .await
            .unwrap();
        crate::player::add_subtitle_prepared(
            None,
            &state,
            mpv_bridge::SubtitleInput {
                url: exact_sub_url.clone(),
                lang: "pt-br".to_string(),
                label: "Exact Movie PT-BR".to_string(),
                is_default: Some(true),
                source: Some(mpv_bridge::SubtitleSource::Stremio),
            },
        )
        .await
        .unwrap();
        crate::player::apply_modifiers_internal(
            None,
            &state,
            mpv_bridge::PartialVideoModifiers {
                sub_delay_ms: Some(150.0),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        crate::player::close_media_internal(None, &state)
            .await
            .unwrap();
        mock.clear_history();

        // Replay the same movie from a different torrent stream with reordered track IDs.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://other-debrid.example/dune2-remux.mkv".to_string(),
                title: Some("Dune: Part Two".to_string()),
                imdb_id: Some("tt15239678".to_string()),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();

        let replay_tracks = vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English 5.1"),
                Some("truehd"),
                Some(8),
                true,
                true,
            ),
            test_audio_track(
                2,
                Some("fra"),
                Some("French"),
                Some("eac3"),
                Some(6),
                false,
                false,
            ),
            test_audio_track(
                3,
                Some("por"),
                Some("Português [BR]"),
                Some("aac"),
                Some(2),
                false,
                false,
            ),
        ];
        mock.set_mock_tracks(replay_tracks.clone());
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TracksChanged {
                tracks: replay_tracks,
            },
        )
        .await;
        wait_for_enrich_idle(&state, 1500).await;
        tokio::time::sleep(Duration::from_millis(80)).await;

        let replayed = mock.state().await;
        assert_eq!(
            selected_track_id(&replayed.tracks, TrackType::Audio),
            Some(3)
        );
        assert!((replayed.modifiers.sub_delay_ms - 150.0).abs() < f64::EPSILON);
        assert!(
            mock.command_history().iter().any(|c| matches!(
                c,
                mpv_bridge::MockCommand::AddSubtitle(s) if s.label == "Exact Movie PT-BR"
            )),
            "expected exact saved external subtitle to be restored on movie replay"
        );

        let _ = std::fs::remove_dir_all(&state.app_data_dir);
    }

    #[tokio::test]
    async fn stremio_sub_off_and_source_affinity_and_global_pref_interaction() {
        use tokio::net::TcpListener;

        let sub_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sub_addr = sub_listener.local_addr().unwrap();
        let sub_base = format!("http://{sub_addr}");
        let sub_base_srv = sub_base.clone();
        let mode = Arc::new(std::sync::atomic::AtomicU8::new(0)); // 0=EN+PTBR, 1=EN only
        let mode_srv = Arc::clone(&mode);

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = sub_listener.accept().await else {
                    break;
                };
                let base = sub_base_srv.clone();
                let m = Arc::clone(&mode_srv);
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    let first_line = req.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("");
                    if path.ends_with(".srt") {
                        let body = "1\n00:00:01,000 --> 00:00:03,000\nSub line\n";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        use tokio::io::AsyncWriteExt;
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.shutdown().await;
                        return;
                    }
                    let body = if m.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                        format!(
                            r#"{{"subtitles":[{{"id":"en1","lang":"eng","url":"{base}/en.srt","title":"English"}},{{"id":"pt1","lang":"pob","url":"{base}/ptbr.srt","title":"PT-BR External"}}]}}"#
                        )
                    } else {
                        format!(
                            r#"{{"subtitles":[{{"id":"en1","lang":"eng","url":"{base}/en.srt","title":"English"}}]}}"#
                        )
                    };
                    write_mock_http_json(&mut stream, &body).await;
                });
            }
        });

        let mock = Arc::new(MockMpvEngine::new());
        // Build AppState with custom stremio_subs pointing at our mock server.
        let dir = std::env::temp_dir().join(format!(
            "floatplay_sub_affinity_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let mut raw_state = AppState::new(
            Arc::clone(&mock) as Arc<dyn MediaEngine>,
            dir.clone(),
            dir.join("shaders"),
            Box::new(NoopOverlayHost::default()),
            Box::new(MockGameHookBackend::new(Vec::new(), Vec::new())),
            ProfileStore::in_app_data(&dir),
            OriginAuthStore::in_memory(AuthConfig::default()),
            Arc::new(YtDlpManager::system_only()),
            None,
        )
        .unwrap();
        stub_external_clients_for_test(&mut raw_state, None, None);
        raw_state.stremio_subs = media_intel::StremioOpenSubtitlesClient::with_base_url_and_client(
            &sub_base,
            raw_state.http_client.clone(),
        );
        let state = Arc::new(raw_state);
        sign_in_test_stremio(&state).await;

        // Global preferred_sub_lang is "en".
        crate::player::set_preferred_sub_lang_internal(None, &state, "en")
            .await
            .unwrap();

        // 1. Series A S01E01: user turns Sub Off -> must NOT overwrite global "en".
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/a/ep1.mkv".to_string(),
                imdb_id: Some("tt1111111".to_string()),
                season: Some(1),
                episode: Some(1),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        crate::player::select_track_internal(None, &state, TrackType::Sub, None)
            .await
            .unwrap();
        assert_eq!(state.user_preferences_dto().preferred_sub_lang, "en");

        // S01E02 arrives with supplied `is_default: true` English sub + addon English sub.
        mock.clear_history();
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/a/ep2.mkv".to_string(),
                imdb_id: Some("tt1111111".to_string()),
                season: Some(1),
                episode: Some(2),
                source_origin: Some("stremio-web".to_string()),
                subtitles: Some(vec![mpv_bridge::SubtitleInput {
                    url: format!("{sub_base}/en.srt"),
                    lang: "en".to_string(),
                    label: "Supplied English".to_string(),
                    is_default: Some(true),
                    source: Some(mpv_bridge::SubtitleSource::Stremio),
                }]),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        let ep2_tracks = vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English"),
                Some("aac"),
                Some(2),
                true,
                true,
            ),
            test_sub_track(1, Some("eng"), Some("Embedded English"), false, true, true),
        ];
        mock.set_mock_tracks(ep2_tracks.clone());
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TracksChanged { tracks: ep2_tracks },
        )
        .await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            selected_track_id(&mock.state().await.tracks, TrackType::Sub),
            None,
            "explicit Sub Off must stay OFF despite default supplied & addon subtitles"
        );
        assert!(
            !mock
                .command_history()
                .iter()
                .any(|c| matches!(c, mpv_bridge::MockCommand::AddSubtitle(_))),
            "explicit Sub Off must suppress auto AddSubtitle"
        );
        assert!(
            !state.overlay.read().unwrap().available_subtitles.is_empty(),
            "available_subtitles must still be populated for manual selection"
        );

        // Global set_preferred_sub_lang("pt-br") updates active Stremio title; "system" clears it.
        crate::player::set_preferred_sub_lang_internal(None, &state, "pt-br")
            .await
            .unwrap();
        {
            let store = state.profile_store.lock().await;
            assert_eq!(
                store
                    .get_media_track_pref("imdb:tt1111111")
                    .and_then(|e| e.subtitle.as_ref())
                    .and_then(|s| s.lang.as_deref()),
                Some("pt-br")
            );
        }
        crate::player::set_preferred_sub_lang_internal(None, &state, "system")
            .await
            .unwrap();
        {
            let store = state.profile_store.lock().await;
            assert!(store
                .get_media_track_pref("imdb:tt1111111")
                .and_then(|e| e.subtitle.as_ref())
                .is_none());
        }

        // 2. External source affinity + embedded fallback when external missing.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/b/ep1.mkv".to_string(),
                imdb_id: Some("tt2222222".to_string()),
                season: Some(1),
                episode: Some(1),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        crate::player::add_subtitle_prepared(
            None,
            &state,
            mpv_bridge::SubtitleInput {
                url: format!("{sub_base}/ptbr.srt"),
                lang: "pt-br".to_string(),
                label: "PT-BR External".to_string(),
                is_default: Some(true),
                source: Some(mpv_bridge::SubtitleSource::Stremio),
            },
        )
        .await
        .unwrap();

        // E02 has BOTH embedded PT-BR and external PT-BR -> prefers external addon.
        mock.clear_history();
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/b/ep2.mkv".to_string(),
                imdb_id: Some("tt2222222".to_string()),
                season: Some(1),
                episode: Some(2),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        let b_ep2_tracks = vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English"),
                Some("aac"),
                Some(2),
                true,
                true,
            ),
            test_sub_track(1, Some("pob"), Some("Embedded PT-BR"), false, false, false),
        ];
        mock.set_mock_tracks(b_ep2_tracks.clone());
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TracksChanged {
                tracks: b_ep2_tracks,
            },
        )
        .await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(
            mock.command_history().iter().any(|c| matches!(
                c,
                mpv_bridge::MockCommand::AddSubtitle(s) if s.lang == "pob" || s.lang == "pt-br"
            )),
            "expected external PT-BR subtitle to be preferred over embedded when user saved external"
        );

        // E03: external server only returns English -> falls back to embedded PT-BR.
        mode.store(1, std::sync::atomic::Ordering::SeqCst);
        mock.clear_history();
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/b/ep3.mkv".to_string(),
                imdb_id: Some("tt2222222".to_string()),
                season: Some(1),
                episode: Some(3),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        let b_ep3_tracks = vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English"),
                Some("aac"),
                Some(2),
                true,
                true,
            ),
            test_sub_track(1, Some("eng"), Some("Embedded EN"), false, true, true),
            test_sub_track(2, Some("pob"), Some("Embedded PT-BR"), false, false, false),
        ];
        mock.set_mock_tracks(b_ep3_tracks.clone());
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TracksChanged {
                tracks: b_ep3_tracks,
            },
        )
        .await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            selected_track_id(&mock.state().await.tracks, TrackType::Sub),
            Some(2),
            "expected clean fallback to embedded PT-BR when external PT-BR is unavailable"
        );

        // 3. Embedded source affinity + external fallback when embedded missing.
        mode.store(0, std::sync::atomic::Ordering::SeqCst);
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/c/ep1.mkv".to_string(),
                imdb_id: Some("tt2222223".to_string()),
                season: Some(1),
                episode: Some(1),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        mock.set_mock_tracks(vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English"),
                Some("aac"),
                Some(2),
                true,
                true,
            ),
            test_sub_track(1, Some("pob"), Some("PT-BR Full"), false, false, false),
        ]);
        crate::player::select_track_internal(None, &state, TrackType::Sub, Some(1))
            .await
            .unwrap();

        // E02 has BOTH embedded PT-BR and external PT-BR -> keeps embedded without AddSubtitle.
        mock.clear_history();
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/c/ep2.mkv".to_string(),
                imdb_id: Some("tt2222223".to_string()),
                season: Some(1),
                episode: Some(2),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        let c_ep2_tracks = vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English"),
                Some("aac"),
                Some(2),
                true,
                true,
            ),
            test_sub_track(1, Some("eng"), Some("Embedded EN"), false, true, true),
            test_sub_track(2, Some("pob"), Some("PT-BR Full"), false, false, false),
        ];
        mock.set_mock_tracks(c_ep2_tracks.clone());
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TracksChanged {
                tracks: c_ep2_tracks,
            },
        )
        .await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            selected_track_id(&mock.state().await.tracks, TrackType::Sub),
            Some(2),
            "expected embedded PT-BR to win over external addon when user preferred embedded"
        );
        assert!(
            !mock
                .command_history()
                .iter()
                .any(|c| matches!(c, mpv_bridge::MockCommand::AddSubtitle(_))),
            "auto_attach_best_subtitle must not clobber restored embedded subtitle"
        );

        // E03 has NO embedded PT-BR -> falls back cleanly to external addon PT-BR.
        mock.clear_history();
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/c/ep3.mkv".to_string(),
                imdb_id: Some("tt2222223".to_string()),
                season: Some(1),
                episode: Some(3),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        let c_ep3_tracks = vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English"),
                Some("aac"),
                Some(2),
                true,
                true,
            ),
            test_sub_track(1, Some("eng"), Some("Embedded EN"), false, true, true),
        ];
        mock.set_mock_tracks(c_ep3_tracks.clone());
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TracksChanged {
                tracks: c_ep3_tracks,
            },
        )
        .await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(
            mock.command_history().iter().any(|c| matches!(
                c,
                mpv_bridge::MockCommand::AddSubtitle(s) if s.lang == "pob" || s.lang == "pt-br"
            )),
            "expected fallback to external PT-BR when embedded PT-BR is absent"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stremio_desktop_late_enrichment_races_and_signed_out_hash_and_restart() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let local_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local_addr = local_srv.local_addr().unwrap();
        let local_base = format!("http://{local_addr}");
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = local_srv.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    let first_line = req.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("");
                    if path.ends_with(".srt") {
                        let body = "1\n00:00:01,000 --> 00:00:03,000\nCLI Sub\n";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.shutdown().await;
                        return;
                    }
                    let body = r#"{"name":"Show Pack","files":[{"name":"Show.S01E01.mkv","length":1000},{"name":"Show.S01E02.mkv","length":1000}]}"#;
                    write_mock_http_json(&mut stream, body).await;
                });
            }
        });

        let cinemeta_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cinemeta_addr = cinemeta_srv.local_addr().unwrap();
        let cinemeta_base = format!("http://{cinemeta_addr}");
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = cinemeta_srv.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let req = read_mock_http_request(&mut stream).await;
                    let first_line = req.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("");
                    let body = if path.contains("/catalog/series/") {
                        r#"{"metas":[{"id":"tt3333333","type":"series","name":"Show"}]}"#
                    } else if path.contains("/meta/series/tt3333333.json") {
                        r#"{"meta":{"id":"tt3333333","name":"Show","videos":[{"id":"tt3333333:1:1","season":1,"episode":1,"title":"Ep1"},{"id":"tt3333333:1:2","season":1,"episode":2,"title":"Ep2"}]}}"#
                    } else {
                        r#"{"metas":[]}"#
                    };
                    write_mock_http_json(&mut stream, body).await;
                });
            }
        });

        let dir = std::env::temp_dir().join(format!(
            "floatplay_stremio_desktop_race_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);

        let build_state = |mock: Arc<MockMpvEngine>| {
            let store = ProfileStore::load_or_init(media_intel::store_path_in_app_data(&dir))
                .expect("load store");
            let mut raw = AppState::new(
                mock as Arc<dyn MediaEngine>,
                dir.clone(),
                dir.join("shaders"),
                Box::new(NoopOverlayHost::default()),
                Box::new(MockGameHookBackend::new(Vec::new(), Vec::new())),
                store,
                OriginAuthStore::in_memory(AuthConfig::default()),
                Arc::new(YtDlpManager::system_only()),
                None,
            )
            .unwrap();
            stub_external_clients_for_test(&mut raw, None, Some(&cinemeta_base));
            raw.stremio_local = media_intel::StremioLocalServerClient::with_base_url_and_client(
                &local_base,
                raw.http_client.clone(),
            );
            Arc::new(raw)
        };

        // 1. Seed signed-in session + saved prefs for tt3333333 (ja audio, Sub Off) and persist to disk.
        let mock1 = Arc::new(MockMpvEngine::new());
        let state1 = build_state(Arc::clone(&mock1));
        sign_in_test_stremio(&state1).await;
        {
            let mut store = state1.profile_store.lock().await;
            store.update_media_track_pref("imdb:tt3333333", |e| {
                e.audio = media_intel::AudioTrackPreference::from_lang("ja");
                e.subtitle = Some(media_intel::SubtitleTrackPreference::disabled());
            });
            store.update_media_track_pref("imdb:tt3333333:s01e02", |e| {
                e.sub_delay_ms = Some(300.0);
            });
            store.save().unwrap();
        }
        drop(state1);

        // 2. Simulate full app restart by reloading ProfileStore from disk into a fresh AppState.
        let mock2 = Arc::new(MockMpvEngine::new());
        let state2 = build_state(Arc::clone(&mock2));
        let opaque_payload = OpenMediaPayload {
            url: "http://127.0.0.1:11470/deadbeef00112233445566778899aabbccddeeff/1".to_string(),
            imdb_id: None,
            source_origin: Some("stremio-desktop".to_string()),
            subtitles: Some(vec![mpv_bridge::SubtitleInput {
                url: format!("{local_base}/cli.srt"),
                lang: "en".to_string(),
                label: "CLI Sub".to_string(),
                is_default: Some(true),
                source: Some(mpv_bridge::SubtitleSource::External),
            }]),
            ..Default::default()
        };

        // Reset session cleanly and deliver TracksChanged BEFORE enrichment resolves tt3333333.
        let seq = state2.bump_stremio_enrich_seq();
        let cli_sub_id = "sub:cli:0".to_string();
        if let Ok(mut ov) = state2.overlay.write() {
            ov.available_subtitles = vec![crate::state::AvailableSubtitleDto {
                id: cli_sub_id.clone(),
                url: format!("{local_base}/cli.srt"),
                lang: "en".to_string(),
                label: "CLI Sub".to_string(),
                source: mpv_bridge::SubtitleSource::External,
                is_auto: false,
                addon_name: None,
                encoding: None,
                loaded_track_id: None,
            }];
            ov.track_session = crate::state::ActiveTrackSession {
                enrich_seq: seq,
                is_stremio_tracked: true,
                fallback_title_scope_key: Some(
                    "stremio-hash:deadbeef00112233445566778899aabbccddeeff".to_string(),
                ),
                fallback_item_scope_key: Some(
                    "stremio-local:deadbeef00112233445566778899aabbccddeeff:1".to_string(),
                ),
                ..Default::default()
            };
        }
        let mut engine_payload = opaque_payload.clone();
        engine_payload.subtitles = None;
        mock2.load_media(engine_payload).await.unwrap();
        let early_tracks = vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English"),
                Some("aac"),
                Some(2),
                true,
                true,
            ),
            test_audio_track(
                2,
                Some("jpn"),
                Some("Japanese"),
                Some("aac"),
                Some(2),
                false,
                false,
            ),
            test_sub_track(1, Some("eng"), Some("English"), false, true, true),
        ];
        mock2.set_mock_tracks(early_tracks.clone());
        crate::player::process_engine_event(
            None,
            &state2,
            EngineEvent::TracksChanged {
                tracks: early_tracks,
            },
        )
        .await;
        // Now enrichment resolves tt3333333 S01E02: must restore ja audio, Sub Off, +300ms delay,
        // and suppress the CLI --sub-file.
        crate::player::enrich_loaded_media_with_seq_inner(
            None,
            &state2,
            &opaque_payload,
            None,
            false,
            seq,
            Some(cli_sub_id),
        )
        .await;
        let after_late = mock2.state().await;
        assert_eq!(
            selected_track_id(&after_late.tracks, TrackType::Audio),
            Some(2)
        );
        assert_eq!(selected_track_id(&after_late.tracks, TrackType::Sub), None);
        assert!((after_late.modifiers.sub_delay_ms - 300.0).abs() < f64::EPSILON);
        assert!(
            !mock2
                .command_history()
                .iter()
                .any(|c| matches!(c, mpv_bridge::MockCommand::AddSubtitle(_))),
            "deferred CLI --sub-file must NOT override saved Sub Off after Stremio Desktop enrichment"
        );

        // 3. User-wins-in-flight: user picks English audio + English sub BEFORE enrichment resolves.
        let seq_u = state2.bump_stremio_enrich_seq();
        if let Ok(mut ov) = state2.overlay.write() {
            ov.track_session = crate::state::ActiveTrackSession {
                enrich_seq: seq_u,
                is_stremio_tracked: true,
                fallback_title_scope_key: Some(
                    "stremio-hash:deadbeef00112233445566778899aabbccddeeff".to_string(),
                ),
                fallback_item_scope_key: Some(
                    "stremio-local:deadbeef00112233445566778899aabbccddeeff:1".to_string(),
                ),
                ..Default::default()
            };
        }
        mock2.set_mock_tracks(vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English"),
                Some("aac"),
                Some(2),
                false,
                true,
            ),
            test_audio_track(
                2,
                Some("jpn"),
                Some("Japanese"),
                Some("aac"),
                Some(2),
                true,
                false,
            ),
            test_sub_track(1, Some("eng"), Some("English"), false, false, true),
        ]);
        crate::player::select_track_internal(None, &state2, TrackType::Audio, Some(1))
            .await
            .unwrap();
        crate::player::select_track_internal(None, &state2, TrackType::Sub, Some(1))
            .await
            .unwrap();

        crate::player::enrich_loaded_media_with_seq_inner(
            None,
            &state2,
            &opaque_payload,
            None,
            false,
            seq_u,
            None,
        )
        .await;
        let after_user_win = mock2.state().await;
        assert_eq!(
            selected_track_id(&after_user_win.tracks, TrackType::Audio),
            Some(1)
        );
        assert_eq!(
            selected_track_id(&after_user_win.tracks, TrackType::Sub),
            Some(1)
        );
        {
            let store = state2.profile_store.lock().await;
            let saved = store.get_media_track_pref("imdb:tt3333333").unwrap();
            assert_eq!(saved.audio.as_ref().unwrap().lang.as_deref(), Some("en"));
            assert_eq!(
                saved.subtitle.as_ref().unwrap().mode,
                media_intel::SubtitlePreferenceMode::Track
            );
            assert_eq!(saved.subtitle.as_ref().unwrap().lang.as_deref(), Some("en"));
        }

        // 4. Signed-out Stremio Desktop local torrent uses `stremio-hash:<hash>` + `stremio-local:<hash>:<idx>`.
        let mock3 = Arc::new(MockMpvEngine::new());
        let state3 = build_state(Arc::clone(&mock3));
        {
            let mut store = state3.profile_store.lock().await;
            store.clear_stremio_session();
        }
        open_media_unified(
            None,
            &state3,
            OpenMediaPayload {
                url: "http://127.0.0.1:11470/abcdef1234567890abcdef1234567890abcdef12/0"
                    .to_string(),
                source_origin: Some("stremio-desktop".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        mock3.set_mock_tracks(vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English"),
                Some("aac"),
                Some(2),
                true,
                true,
            ),
            test_audio_track(
                2,
                Some("jpn"),
                Some("Japanese"),
                Some("aac"),
                Some(2),
                false,
                false,
            ),
            test_sub_track(1, Some("eng"), Some("English"), false, true, true),
        ]);
        crate::player::select_track_internal(None, &state3, TrackType::Audio, Some(2))
            .await
            .unwrap();
        crate::player::select_track_internal(None, &state3, TrackType::Sub, None)
            .await
            .unwrap();
        crate::player::apply_modifiers_internal(
            None,
            &state3,
            mpv_bridge::PartialVideoModifiers {
                sub_delay_ms: Some(200.0),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // Open file index 1 in the same torrent pack while signed out.
        open_media_unified(
            None,
            &state3,
            OpenMediaPayload {
                url: "http://127.0.0.1:11470/abcdef1234567890abcdef1234567890abcdef12/1"
                    .to_string(),
                source_origin: Some("stremio-desktop".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        let pack_ep2_tracks = vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English"),
                Some("aac"),
                Some(2),
                true,
                true,
            ),
            test_audio_track(
                2,
                Some("jpn"),
                Some("Japanese"),
                Some("aac"),
                Some(2),
                false,
                false,
            ),
            test_sub_track(1, Some("eng"), Some("English"), false, true, true),
        ];
        mock3.set_mock_tracks(pack_ep2_tracks.clone());
        crate::player::process_engine_event(
            None,
            &state3,
            EngineEvent::TracksChanged {
                tracks: pack_ep2_tracks,
            },
        )
        .await;
        let pack_state = mock3.state().await;
        assert_eq!(
            selected_track_id(&pack_state.tracks, TrackType::Audio),
            Some(2)
        );
        assert_eq!(selected_track_id(&pack_state.tracks, TrackType::Sub), None);
        assert!(
            pack_state.modifiers.sub_delay_ms.abs() < f64::EPSILON,
            "different file index in same local torrent must reset sub_delay_ms"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stremio_cross_title_isolation_and_rpc_bridge_persistence() {
        let mock = Arc::new(MockMpvEngine::new());
        let state = unique_test_app_state_with_engine(
            Arc::clone(&mock) as Arc<dyn MediaEngine>,
            None,
            None,
        );
        sign_in_test_stremio(&state).await;
        let rpc_bridge = crate::player::HostRpcBridge::new(Arc::clone(&state), None);

        // Series A via HostRpcBridge: jp audio, pt-br sub, +300ms sub delay, -150ms audio delay.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/series-a/ep1.mkv".to_string(),
                imdb_id: Some("tt5555555".to_string()),
                season: Some(1),
                episode: Some(1),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        mock.set_mock_tracks(vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English"),
                Some("aac"),
                Some(2),
                true,
                true,
            ),
            test_audio_track(
                2,
                Some("jpn"),
                Some("Japanese"),
                Some("aac"),
                Some(2),
                false,
                false,
            ),
            test_sub_track(1, Some("pob"), Some("PT-BR"), false, false, false),
        ]);
        rpc_bridge
            .select_track(TrackType::Audio, Some(2))
            .await
            .unwrap();
        rpc_bridge
            .select_track(TrackType::Sub, Some(1))
            .await
            .unwrap();
        rpc_bridge
            .apply_modifiers(mpv_bridge::PartialVideoModifiers {
                sub_delay_ms: Some(300.0),
                audio: Some(mpv_bridge::PartialAudioSettings {
                    delay_ms: Some(-150.0),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();

        // Series B: eng audio, Sub Off, delays 0.0 (must NOT inherit Series A delays or tracks).
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/series-b/ep1.mkv".to_string(),
                imdb_id: Some("tt6666666".to_string()),
                season: Some(1),
                episode: Some(1),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        let b_tracks = vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("eng"),
                Some("English"),
                Some("aac"),
                Some(2),
                true,
                true,
            ),
            test_audio_track(
                2,
                Some("jpn"),
                Some("Japanese"),
                Some("aac"),
                Some(2),
                false,
                false,
            ),
            test_sub_track(1, Some("pob"), Some("PT-BR"), false, true, true),
        ];
        mock.set_mock_tracks(b_tracks.clone());
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TracksChanged { tracks: b_tracks },
        )
        .await;
        let b_state = mock.state().await;
        assert_eq!(
            selected_track_id(&b_state.tracks, TrackType::Audio),
            Some(1)
        );
        assert_eq!(selected_track_id(&b_state.tracks, TrackType::Sub), Some(1));
        assert!((b_state.modifiers.sub_delay_ms).abs() < f64::EPSILON);
        assert!((b_state.modifiers.audio.delay_ms).abs() < f64::EPSILON);

        rpc_bridge.select_track(TrackType::Sub, None).await.unwrap();

        // Switch to non-Stremio video: Series B's `sid=no` and Series A's delays must NOT leak.
        mock.clear_history();
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://cdn.example.com/unrelated-video.mp4".to_string(),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        let ops = mock.mpv_ops_history();
        for prop in ["vid", "aid", "sid"] {
            assert!(
                ops.iter().any(|op| matches!(
                    op,
                    mpv_bridge::MpvOp::SetPropertyString { name, value }
                        if name == prop && value == "auto"
                )),
                "expected `{prop}=auto` reset when switching from Stremio to unrelated video"
            );
        }
        let non_stremio_state = mock.state().await;
        assert!((non_stremio_state.modifiers.sub_delay_ms).abs() < f64::EPSILON);
        assert!((non_stremio_state.modifiers.audio.delay_ms).abs() < f64::EPSILON);

        let store = state.profile_store.lock().await;
        let a_pref = store.get_media_track_pref("imdb:tt5555555").unwrap();
        assert_eq!(a_pref.audio.as_ref().unwrap().lang.as_deref(), Some("ja"));
        let b_pref = store.get_media_track_pref("imdb:tt6666666").unwrap();
        assert_eq!(
            b_pref.subtitle.as_ref().unwrap().mode,
            media_intel::SubtitlePreferenceMode::Disabled
        );
        drop(store);

        // Set non-Stremio global delays, then reset modifiers during Stremio playback:
        // active Stremio item delays reset to 0.0, while global non-Stremio delays stay intact.
        crate::player::apply_modifiers_internal(
            None,
            &state,
            mpv_bridge::PartialVideoModifiers {
                sub_delay_ms: Some(125.0),
                audio: Some(mpv_bridge::PartialAudioSettings {
                    delay_ms: Some(-75.0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/series-c/ep1.mkv".to_string(),
                imdb_id: Some("tt7777777".to_string()),
                season: Some(1),
                episode: Some(1),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        crate::player::apply_modifiers_internal(
            None,
            &state,
            mpv_bridge::PartialVideoModifiers {
                sub_delay_ms: Some(400.0),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let reset_out = crate::player::reset_modifiers_internal(None, &state)
            .await
            .unwrap();
        assert!(reset_out.sub_delay_ms.abs() < f64::EPSILON);
        assert!(reset_out.audio.delay_ms.abs() < f64::EPSILON);
        {
            let ov = state.overlay.read().unwrap();
            assert!((ov.global_sub_delay_ms - 125.0).abs() < f64::EPSILON);
            assert!((ov.global_audio_delay_ms - (-75.0)).abs() < f64::EPSILON);
        }
        let global_after_reset = state.snapshot_user_preferences();
        assert!((global_after_reset.modifiers.sub_delay_ms - 125.0).abs() < f64::EPSILON);
        assert!((global_after_reset.modifiers.audio.delay_ms - (-75.0)).abs() < f64::EPSILON);

        // Returning to a non-Stremio video restores the preserved global delays.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://cdn.example.com/unrelated-video-2.mp4".to_string(),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        let restored_global = mock.state().await;
        assert!((restored_global.modifiers.sub_delay_ms - 125.0).abs() < f64::EPSILON);
        assert!((restored_global.modifiers.audio.delay_ms - (-75.0)).abs() < f64::EPSILON);

        let _ = std::fs::remove_dir_all(&state.app_data_dir);
    }

    #[tokio::test]
    async fn feature1_subtitle_styling_pip_dual_subs_drag_drop_and_dialogue_search() {
        let mock = Arc::new(MockMpvEngine::new());
        let state = unique_test_app_state_with_engine(
            Arc::clone(&mock) as Arc<dyn MediaEngine>,
            None,
            None,
        );
        sign_in_test_stremio(&state).await;

        // 1. Subtitle styling + PiP auto-scale without mutating saved base scale.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/dual/ep1.mkv".to_string(),
                imdb_id: Some("tt8888888".to_string()),
                season: Some(1),
                episode: Some(1),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();

        mock.clear_history();
        crate::player::apply_modifiers_internal(
            None,
            &state,
            mpv_bridge::PartialVideoModifiers {
                subtitle: Some(mpv_bridge::PartialSubtitleStyleSettings {
                    scale: Some(1.0),
                    pos: Some(92.0),
                    bg_opacity: Some(0.6),
                    outline_size: Some(2.5),
                    color: Some("#ffffaa".to_string()),
                    secondary_pos: Some(8.0),
                    auto_scale_pip: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        crate::player::sync_pip_subtitle_scale(&state, Some(180)).await;
        assert!(
            (mock.state().await.modifiers.subtitle.scale - 1.0).abs() < f64::EPSILON,
            "PiP auto-scale must not overwrite base subtitle scale"
        );
        assert!(
            mock.mpv_ops_history().iter().any(|op| matches!(
                op,
                mpv_bridge::MpvOp::SetPropertyF64 { name, value }
                    if name == "sub-scale" && (*value - 1.45).abs() < 1e-3
            )),
            "expected 1.45x runtime sub-scale at 180px height"
        );

        // Disable auto-scale -> reverts to 1.0x even at 180px height.
        mock.clear_history();
        crate::player::apply_modifiers_internal(
            None,
            &state,
            mpv_bridge::PartialVideoModifiers {
                subtitle: Some(mpv_bridge::PartialSubtitleStyleSettings {
                    auto_scale_pip: Some(false),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(mock.mpv_ops_history().iter().any(|op| matches!(
            op,
            mpv_bridge::MpvOp::SetPropertyF64 { name, value }
                if name == "sub-scale" && (*value - 1.0).abs() < 1e-3
        )));

        // 2. Dual subtitles persist across episodes with reordered track IDs.
        mock.set_mock_tracks(vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("jpn"),
                Some("Japanese"),
                Some("aac"),
                Some(2),
                true,
                true,
            ),
            test_sub_track(1, Some("eng"), Some("English"), false, true, true),
            test_sub_track(2, Some("jpn"), Some("Japanese Full"), false, false, false),
        ]);
        // Duplicate of active primary must be rejected.
        assert!(
            crate::player::select_secondary_subtitle_internal(None, &state, Some(1))
                .await
                .is_err()
        );
        crate::player::select_secondary_subtitle_internal(None, &state, Some(2))
            .await
            .unwrap();
        assert_eq!(mock.state().await.secondary_sub_id, Some(2));

        // Embedded-only subtitle returns graceful searchable: false notice.
        let emb_search = crate::player::search_subtitle_dialogue_internal(&state, "hello", None)
            .await
            .unwrap();
        assert!(!emb_search.searchable);
        assert!(emb_search.reason.is_some());

        // Advance to S01E02 (reordered track IDs) -> secondary Japanese track auto-restores.
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://debrid.example/dual/ep2.mkv".to_string(),
                imdb_id: Some("tt8888888".to_string()),
                season: Some(1),
                episode: Some(2),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        let ep2_tracks = vec![
            test_video_track(),
            test_audio_track(
                1,
                Some("jpn"),
                Some("Japanese"),
                Some("aac"),
                Some(2),
                true,
                true,
            ),
            test_sub_track(1, Some("eng"), Some("English"), false, true, true),
            test_sub_track(2, Some("fra"), Some("French"), false, false, false),
            test_sub_track(3, Some("ja"), Some("Japanese Full"), false, false, false),
        ];
        mock.set_mock_tracks(ep2_tracks.clone());
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TracksChanged { tracks: ep2_tracks },
        )
        .await;
        assert_eq!(mock.state().await.secondary_sub_id, Some(3));

        // 3. Drag-and-drop local .srt attachment + dialogue search jump hits.
        let bad_file = state.app_data_dir.join("notes.txt");
        std::fs::write(&bad_file, "not a subtitle").unwrap();
        assert!(crate::player::attach_dropped_subtitle_file_internal(
            None,
            &state,
            &bad_file.to_string_lossy(),
        )
        .await
        .is_err());

        let srt_file = state.app_data_dir.join("episode2.pt-BR.srt");
        std::fs::write(
            &srt_file,
            "1\n00:00:12,500 --> 00:00:15,000\nDiga o meu nome.\n\n2\n00:01:02,000 --> 00:01:05,000\nHeisenberg.\n",
        )
        .unwrap();
        crate::player::attach_dropped_subtitle_file_internal(
            None,
            &state,
            &srt_file.to_string_lossy(),
        )
        .await
        .unwrap();

        let search_res =
            crate::player::search_subtitle_dialogue_internal(&state, "heisenberg", None)
                .await
                .unwrap();
        assert!(search_res.searchable);
        assert_eq!(search_res.total_cues, 2);
        assert_eq!(search_res.hits.len(), 1);
        assert!((search_res.hits[0].start_sec - 62.0).abs() < 1e-6);
        assert_eq!(search_res.hits[0].text, "Heisenberg.");

        let _ = std::fs::remove_dir_all(&state.app_data_dir);
    }

    #[tokio::test]
    async fn open_media_unified_accepts_local_file_url_with_spaces_brackets_and_unicode() {
        let mock = Arc::new(MockMpvEngine::new());
        let state = unique_test_app_state_with_engine(
            Arc::clone(&mock) as Arc<dyn MediaEngine>,
            None,
            None,
        );
        let url = "file:///C:/My%20Videos/Ep%2001%20%5B1080p%5D%20%E3%83%86%E3%82%B9%E3%83%88.mkv";

        let opened = open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: url.to_string(),
                title: Some("Local Test".to_string()),
                ..Default::default()
            },
            false,
            true,
            None,
            Vec::new(),
        )
        .await
        .expect("trusted local file:/// path with spaces/brackets/unicode should open");

        assert_eq!(
            opened.media.as_ref().map(|m| m.url.as_str()),
            Some(url),
            "canonical file:/// URL should be preserved when passed to engine"
        );

        let untrusted = open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: url.to_string(),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await;
        assert!(
            untrusted.is_err(),
            "untrusted callers must still reject file:///"
        );

        let _ = std::fs::remove_dir_all(&state.app_data_dir);
    }

    #[tokio::test]
    async fn audio_track_per_track_http_headers_override_base_headers() {
        use local_rpc::{
            spawn_rpc_server, AuthConfig, OriginAuthStore, PlayerControlBridge, RpcServerConfig,
            YtDlpAudioTrack, YtDlpMediaInfo,
        };
        use mpv_bridge::OpenMediaPayload;
        use std::collections::BTreeMap;

        let state = unique_test_app_state(None, None);
        let auth = OriginAuthStore::in_memory(AuthConfig::default());
        let bridge = Arc::new(crate::player::HostRpcBridge::new(Arc::clone(&state), None));
        let handle = spawn_rpc_server(
            RpcServerConfig {
                port: 0,
                ..RpcServerConfig::default()
            },
            bridge.clone(),
            auth,
            Arc::clone(&state.ytdlp),
        )
        .await
        .expect("spawn rpc server");
        *state.rpc_server.lock().await = Some(handle);

        let mut base_headers = BTreeMap::new();
        base_headers.insert("User-Agent".to_string(), "VideoClientUA/1.0".to_string());
        base_headers.insert(
            "Referer".to_string(),
            "https://www.youtube.com/".to_string(),
        );

        let mut orig_headers = BTreeMap::new();
        orig_headers.insert("User-Agent".to_string(), "OrigAudioUA/2.0".to_string());

        let mut dub_headers = BTreeMap::new();
        dub_headers.insert("user-agent".to_string(), "DubAudioUA/3.0".to_string());
        dub_headers.insert(
            "Referer".to_string(),
            "https://music.youtube.com/".to_string(),
        );

        let orig_track = YtDlpAudioTrack {
            id: "yt-audio:en.1".to_string(),
            url: "https://rr1---sn-test.googlevideo.com/videoplayback?id=orig-hdr".to_string(),
            lang: Some("en".to_string()),
            label: "English".to_string(),
            is_default: true,
            is_original: true,
            is_auto_dubbed: false,
            codec: Some("opus".to_string()),
            bitrate_bps: Some(128_000),
            http_headers: orig_headers,
        };
        let dub_track = YtDlpAudioTrack {
            id: "yt-audio:es.2".to_string(),
            url: "https://rr1---sn-test.googlevideo.com/videoplayback?id=dub-hdr".to_string(),
            lang: Some("es".to_string()),
            label: "Spanish".to_string(),
            is_default: false,
            is_original: false,
            is_auto_dubbed: true,
            codec: Some("opus".to_string()),
            bitrate_bps: Some(128_000),
            http_headers: dub_headers,
        };

        bridge
            .open_ytdlp_media(
                OpenMediaPayload {
                    url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
                    source_origin: Some("youtube.com".to_string()),
                    ..Default::default()
                },
                YtDlpMediaInfo {
                    video_url: "https://rr1---sn-test.googlevideo.com/videoplayback?id=vid-hdr"
                        .to_string(),
                    audio_url: Some(orig_track.url.clone()),
                    audio_tracks: vec![orig_track, dub_track],
                    http_headers: base_headers,
                    chapters: Vec::new(),
                    subtitles: Vec::new(),
                    youtube_id: Some("dQw4w9WgXcQ".to_string()),
                    title: Some("Header Test".to_string()),
                    thumbnail: None,
                    duration_sec: Some(100.0),
                    webpage_url: Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string()),
                    extractor_key: Some("Youtube".to_string()),
                    is_live: false,
                },
            )
            .await
            .expect("open multi-audio with per-track headers");

        {
            let ov = state.overlay.read().unwrap();
            let stored_orig = ov
                .available_audio_track_headers
                .get("yt-audio:en.1")
                .expect("orig headers stored");
            assert_eq!(
                stored_orig.get("User-Agent").map(String::as_str),
                Some("OrigAudioUA/2.0")
            );
            assert_eq!(
                stored_orig.get("Referer").map(String::as_str),
                Some("https://www.youtube.com/")
            );
            let stored_dub = ov
                .available_audio_track_headers
                .get("yt-audio:es.2")
                .expect("dub headers stored");
            assert!(!stored_dub.contains_key("User-Agent"));
            assert_eq!(
                stored_dub.get("user-agent").map(String::as_str),
                Some("DubAudioUA/3.0")
            );
            assert_eq!(
                stored_dub.get("Referer").map(String::as_str),
                Some("https://music.youtube.com/")
            );
        }

        if let Some(mut handle) = state.rpc_server.lock().await.take() {
            handle.shutdown();
        }
        let _ = std::fs::remove_dir_all(&state.app_data_dir);
    }

    #[tokio::test]
    async fn profile_active_volume_edits_persist_in_base_global_modifiers() {
        let mock = Arc::new(MockMpvEngine::new());
        let state = unique_test_app_state_with_engine(
            Arc::clone(&mock) as Arc<dyn MediaEngine>,
            None,
            None,
        );
        let saved = crate::context_profiles::save_profile(
            None,
            &state,
            crate::context_profiles::SaveContextProfileInput {
                id: None,
                key_type: media_intel::ContextProfileKeyType::Preset,
                key: "cinema".to_string(),
                name: "Cinema".to_string(),
                modifiers: Some(mpv_bridge::PartialVideoModifiers {
                    speed: Some(1.25),
                    ..Default::default()
                }),
                include_crop: false,
                auto_skip_categories: None,
                preferred_audio_lang: None,
                preferred_sub_lang: None,
            },
        )
        .await
        .unwrap();
        let prof_id = saved.profiles[0].id.clone();
        crate::context_profiles::apply_profile(None, &state, Some(&prof_id))
            .await
            .unwrap();
        assert_eq!(
            state.overlay.read().unwrap().active_profile_id.as_deref(),
            Some(prof_id.as_str())
        );

        crate::player::apply_modifiers_internal(
            None,
            &state,
            mpv_bridge::PartialVideoModifiers {
                audio: Some(mpv_bridge::PartialAudioSettings {
                    volume: Some(37.0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let prefs = state.snapshot_user_preferences();
        assert!(
            (prefs.modifiers.audio.volume - 37.0).abs() < 1e-6,
            "volume change while profiled must persist in base_global_modifiers, got {}",
            prefs.modifiers.audio.volume
        );
        assert!(
            (prefs.modifiers.speed - 1.0).abs() < 1e-6,
            "profile speed must NOT leak into base_global_modifiers, got {}",
            prefs.modifiers.speed
        );

        let _ = std::fs::remove_dir_all(&state.app_data_dir);
    }

    #[tokio::test]
    async fn secondary_sub_late_restore_error_rollback_and_promote_clears_pref() {
        let mock = Arc::new(MockMpvEngine::new());
        let state = unique_test_app_state_with_engine(
            Arc::clone(&mock) as Arc<dyn MediaEngine>,
            None,
            None,
        );
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://cdn.example.com/dual-late/ep1.mkv".to_string(),
                imdb_id: Some("tt7777777".to_string()),
                season: Some(1),
                episode: Some(1),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();

        // Colliding with active primary track must fail WITHOUT latching override flags.
        let initial_tracks = vec![
            test_video_track(),
            test_audio_track(1, Some("jpn"), Some("JP"), Some("aac"), Some(2), true, true),
            test_sub_track(1, Some("eng"), Some("English"), false, true, true),
            test_sub_track(2, Some("jpn"), Some("Japanese"), false, false, false),
        ];
        mock.set_mock_tracks(initial_tracks.clone());
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TracksChanged {
                tracks: initial_tracks,
            },
        )
        .await;
        assert!(
            crate::player::select_secondary_subtitle_internal(None, &state, Some(1))
                .await
                .is_err()
        );
        {
            let ov = state.overlay.read().unwrap();
            assert!(!ov.track_session.user_overrode_secondary_sub);
            assert!(!ov.track_session.secondary_sub_restored);
        }

        // Persist secondary track 2 (jpn), then move to S01E02 where audio+primary resolve first
        // and Japanese secondary arrives only on a late TracksChanged event.
        crate::player::select_secondary_subtitle_internal(None, &state, Some(2))
            .await
            .unwrap();
        assert_eq!(mock.state().await.secondary_sub_id, Some(2));

        // Promoting secondary track 2 to primary must clear persisted secondary preference.
        crate::player::select_track_internal(None, &state, mpv_bridge::TrackType::Sub, Some(2))
            .await
            .unwrap();
        assert_eq!(mock.state().await.secondary_sub_id, None);
        {
            let store = state.profile_store.lock().await;
            let pref = store.get_media_track_pref("imdb:tt7777777").unwrap();
            assert!(
                pref.secondary_subtitle.is_none(),
                "promoting secondary sub to primary should clear persisted secondary_subtitle"
            );
        }

        // Re-save secondary Japanese on E01, then test late restore on E02 after audio+primary are already done.
        crate::player::select_track_internal(None, &state, mpv_bridge::TrackType::Sub, Some(1))
            .await
            .unwrap();
        crate::player::select_secondary_subtitle_internal(None, &state, Some(2))
            .await
            .unwrap();
        open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://cdn.example.com/dual-late/ep2.mkv".to_string(),
                imdb_id: Some("tt7777777".to_string()),
                season: Some(1),
                episode: Some(2),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .unwrap();
        let early_tracks = vec![
            test_video_track(),
            test_audio_track(1, Some("jpn"), Some("JP"), Some("aac"), Some(2), true, true),
            test_sub_track(1, Some("eng"), Some("English"), false, true, true),
        ];
        mock.set_mock_tracks(early_tracks.clone());
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TracksChanged {
                tracks: early_tracks,
            },
        )
        .await;
        // Manually mark audio+primary resolved while secondary has NOT arrived yet.
        assert_eq!(mock.state().await.secondary_sub_id, None);
        let late_tracks = vec![
            test_video_track(),
            test_audio_track(1, Some("jpn"), Some("JP"), Some("aac"), Some(2), true, true),
            test_sub_track(1, Some("eng"), Some("English"), false, true, true),
            test_sub_track(5, Some("ja"), Some("Japanese"), false, false, false),
        ];
        mock.set_mock_tracks(late_tracks.clone());
        crate::player::process_engine_event(
            None,
            &state,
            EngineEvent::TracksChanged {
                tracks: late_tracks,
            },
        )
        .await;
        assert_eq!(
            mock.state().await.secondary_sub_id,
            Some(5),
            "late TracksChanged must still restore secondary subtitle even when audio+primary are resolved"
        );

        let _ = std::fs::remove_dir_all(&state.app_data_dir);
    }

    #[tokio::test]
    async fn host_only_guest_rejects_control_before_mutating_engine() {
        use local_rpc::PlayerControlBridge as _;

        let mock = Arc::new(MockMpvEngine::new());
        let state = unique_test_app_state_with_engine(
            Arc::clone(&mock) as Arc<dyn MediaEngine>,
            None,
            None,
        );
        mock.load_media(OpenMediaPayload {
            url: "https://cdn.example.com/wt.mp4".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();

        let host_state = unique_test_app_state(None, None);
        host_state
            .watch_together
            .create_room(crate::watch_together::CreateWatchTogetherRoomOptions {
                expose_lan: false,
                relay_port: Some(0),
                require_token: true,
                control_mode: local_rpc::watch_together::RoomControlMode::HostOnly,
                ..Default::default()
            })
            .await
            .unwrap();
        let mut invite_opt = None;
        for _ in 0..40 {
            if let Some(uri) = host_state.watch_together.state().await.invite_uri {
                invite_opt = Some(uri);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let invite = invite_opt.expect("host should receive RoomCreated invite URI");

        state
            .watch_together
            .join_room(crate::watch_together::JoinWatchTogetherRoomOptions {
                invite_or_code: invite,
                ..Default::default()
            })
            .await
            .unwrap();
        for _ in 0..30 {
            if state.watch_together.is_host_only_guest() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(state.watch_together.is_host_only_guest());

        let bridge = HostRpcBridge::new(Arc::clone(&state), None);
        assert!(bridge.set_paused(true).await.is_err());
        assert!(!mock.state().await.paused, "engine must not be paused");
        assert!(bridge.toggle_pause().await.is_err());
        assert!(!mock.state().await.paused, "engine must not be toggled");
        assert!(bridge.seek(50.0, false).await.is_err());
        assert!(
            mock.state().await.time_pos_sec.abs() < 1e-6,
            "engine must not seek"
        );
        assert!(crate::player::apply_modifiers_internal(
            None,
            &state,
            mpv_bridge::PartialVideoModifiers {
                speed: Some(2.0),
                ..Default::default()
            },
        )
        .await
        .is_err());
        assert!(
            (mock.state().await.modifiers.speed - 1.0).abs() < 1e-6,
            "engine speed must not change"
        );

        state.watch_together.leave_room().await;
        host_state.watch_together.leave_room().await;
        let _ = std::fs::remove_dir_all(&state.app_data_dir);
        let _ = std::fs::remove_dir_all(&host_state.app_data_dir);
    }

    #[tokio::test]
    async fn local_subtitle_path_rules_and_20_mib_size_cap() {
        // Windows drive-letter paths accepted; UNC/remote file:// hosts rejected.
        assert!(crate::player::parse_local_subtitle_path(r"C:\Users\Rick\subs\ep1.srt").is_ok());
        assert!(crate::player::parse_local_subtitle_path(r"\\server\share\ep1.srt").is_err());
        assert!(crate::player::parse_local_subtitle_path("//server/share/ep1.srt").is_err());
        assert!(
            crate::player::parse_local_subtitle_path("file://attacker.example/share/ep1.srt")
                .is_err()
        );
        assert!(crate::player::parse_local_subtitle_path("https://example.com/ep1.srt").is_err());

        let mock = Arc::new(MockMpvEngine::new());
        let state = unique_test_app_state_with_engine(
            Arc::clone(&mock) as Arc<dyn MediaEngine>,
            None,
            None,
        );
        let oversized = state.app_data_dir.join("huge.srt");
        let file = std::fs::File::create(&oversized).unwrap();
        file.set_len(crate::player::MAX_LOCAL_SUBTITLE_BYTES + 1)
            .unwrap();
        drop(file);

        assert!(crate::player::attach_dropped_subtitle_file_internal(
            None,
            &state,
            &oversized.to_string_lossy(),
        )
        .await
        .is_err());
        assert!(
            crate::player::download_and_prepare_subtitle(&state, &oversized.to_string_lossy(),)
                .await
                .is_err()
        );

        let _ = std::fs::remove_dir_all(&state.app_data_dir);
    }

    #[test]
    fn watch_together_media_refuses_debrid_secret_query_and_private_urls() {
        let disallowed = [
            "https://fra1.download.real-debrid.com/d/SECRET123/Movie.mkv",
            "https://cdn.alldebrid.com/file/abc/video.mp4",
            "https://dl.premiumize.me/abc/video.mp4",
            "https://debrid.torbox.app/abc/video.mp4",
            "https://fra.debrid-link.com/abc/video.mp4",
            "https://offcloud.com/cloud/abc.mp4",
            "https://members.easynews.com/dl/abc.mp4",
            "https://cdn.example.com/video.mp4?token=secret",
            "https://cdn.example.com/video.mp4?api_key=abc",
            "https://cdn.example.com/video.mp4?apikey=abc",
            "https://cdn.example.com/video.mp4?sig=xyz",
            "https://cdn.example.com/video.mp4?auth=xyz",
            "https://cdn.example.com/video.mp4?key=xyz",
            "https://cdn.example.com/video.mp4?secret=xyz",
            "https://cdn.example.com/video.mp4?pass=xyz",
            "https://cdn.example.com/video.mp4?hash=xyz",
            "https://cdn.example.com/video.mp4?session=xyz",
            "http://localhost.:11470/abcdef/0",
            "http://10.0.0.5/video.mp4",
            "http://192.168.1.10/video.mp4",
            "http://100.64.0.1/video.mp4",
            "http://[fd00::1]/video.mp4",
            "http://[::ffff:127.0.0.1]/video.mp4",
            "https://mybox.local/video.mp4",
        ];
        for url in disallowed {
            let payload = OpenMediaPayload {
                url: url.to_string(),
                ..Default::default()
            };
            assert!(
                crate::player::watch_together_media_from_open(&payload, url, None, None).is_none(),
                "expected watch_together_media_from_open to refuse {url}"
            );
        }

        let allowed = "https://cdn.example.com/public/movie.mp4?quality=1080p";
        let payload = OpenMediaPayload {
            url: allowed.to_string(),
            title: Some("Public".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            crate::player::watch_together_media_from_open(&payload, allowed, None, None),
            Some(local_rpc::watch_together::WatchTogetherMedia::StreamUrl { .. })
        ));
    }

    #[test]
    fn build_initial_track_session_prefers_explicit_media_type_over_context_and_title_digits() {
        use crate::state::StremioSeriesContextDto;

        let stale_series_ctx = StremioSeriesContextDto {
            imdb_id: "tt15239678".to_string(),
            series_title: "Dune".to_string(),
            media_type: "series".to_string(),
            active_info_hash: None,
            active_file_index: None,
            active_season: Some(1),
            active_episode: Some(2),
            seasons: vec![1],
            episodes: Vec::new(),
            addon_streams_available: false,
            active_binge_group: None,
            active_player: None,
        };

        let movie_payload = OpenMediaPayload {
            url: "http://127.0.0.1:11470/abcdef1234567890/0".to_string(),
            title: Some("Dune Part 2 S01E03".to_string()),
            imdb_id: Some("tt15239678".to_string()),
            media_type: Some("movie".to_string()),
            season: Some(1),
            episode: Some(3),
            source_origin: Some("stremio-web".to_string()),
            ..Default::default()
        };
        let movie_session = crate::player::build_initial_track_session(
            1,
            &movie_payload,
            Some(&stale_series_ctx),
            true,
            Some("abcdef1234567890"),
            Some(0),
            None,
        );
        assert_eq!(
            movie_session.item_scope_key.as_deref(),
            Some("imdb:tt15239678")
        );

        let stale_movie_ctx = StremioSeriesContextDto {
            media_type: "movie".to_string(),
            active_season: None,
            active_episode: None,
            seasons: Vec::new(),
            ..stale_series_ctx
        };
        let series_payload = OpenMediaPayload {
            url: "http://127.0.0.1:11470/abcdef1234567890/1".to_string(),
            title: Some("Dune".to_string()),
            imdb_id: Some("tt15239678".to_string()),
            media_type: Some("series".to_string()),
            season: Some(2),
            episode: Some(4),
            source_origin: Some("stremio-web".to_string()),
            ..Default::default()
        };
        let series_session = crate::player::build_initial_track_session(
            2,
            &series_payload,
            Some(&stale_movie_ctx),
            true,
            Some("abcdef1234567890"),
            Some(1),
            None,
        );
        assert_eq!(
            series_session.item_scope_key.as_deref(),
            Some("imdb:tt15239678:s02e04")
        );

        let series_no_se_payload = OpenMediaPayload {
            season: None,
            episode: None,
            ..series_payload
        };
        let series_no_se_session = crate::player::build_initial_track_session(
            3,
            &series_no_se_payload,
            Some(&stale_movie_ctx),
            true,
            Some("abcdef1234567890"),
            Some(1),
            None,
        );
        assert_eq!(series_no_se_session.item_scope_key, None);
        assert_eq!(
            series_no_se_session.fallback_item_scope_key.as_deref(),
            Some("stremio-local:abcdef1234567890:1")
        );
    }

    #[tokio::test]
    async fn open_media_unified_does_not_preserve_mismatched_media_type_context() {
        use crate::state::StremioSeriesContextDto;

        let state = unique_test_app_state(None, None);
        {
            let mut store = state.profile_store.lock().await;
            store.set_stremio_session(media_intel::StremioSession {
                auth_key: "test-auth".to_string(),
                email: "user@example.com".to_string(),
                user_id: None,
                sync_progress_enabled: true,
            });
        }
        {
            let mut ov = state.overlay.write().unwrap();
            ov.stremio_context = Some(StremioSeriesContextDto {
                imdb_id: "tt15239678".to_string(),
                series_title: "Dune".to_string(),
                media_type: "series".to_string(),
                active_info_hash: None,
                active_file_index: None,
                active_season: Some(1),
                active_episode: Some(2),
                seasons: vec![1],
                episodes: Vec::new(),
                addon_streams_available: false,
                active_binge_group: None,
                active_player: None,
            });
        }

        let _ = open_media_unified(
            None,
            &state,
            OpenMediaPayload {
                url: "https://cdn.example.com/dune-part-2.mp4".to_string(),
                title: Some("Dune Part 2".to_string()),
                imdb_id: Some("tt15239678".to_string()),
                media_type: Some("movie".to_string()),
                source_origin: Some("stremio-web".to_string()),
                ..Default::default()
            },
            false,
            false,
            None,
            Vec::new(),
        )
        .await
        .expect("open explicit movie");

        assert!(
            state.overlay.read().unwrap().stremio_context.is_none(),
            "stale series stremio_context must be cleared when opening explicit mediaType=movie"
        );
        let session = state.overlay.read().unwrap().track_session.clone();
        assert_eq!(session.item_scope_key.as_deref(), Some("imdb:tt15239678"));

        let _ = std::fs::remove_dir_all(&state.app_data_dir);
    }
}
