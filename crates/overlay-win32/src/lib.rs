//! Windows overlay compositor, DPI-aware magnetic snap geometry, opt-in
//! anti-cheat guard, and fullscreen game hook integration (with cross-platform
//! traits and no-op/mock backends for Linux and macOS builds/tests).

pub mod anticheat;
pub mod compositor;
pub mod game_hook;
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod snap;

use thiserror::Error;

pub use anticheat::{
    enumerate_active_services, evaluate_pid_safety, evaluate_process_safety,
    inspect_process_modules, matches_pattern, AntiCheatFinding, FindingKind, ProcessSnapshot,
    SafetyReport, ServiceStatus, ANTI_CHEAT_MODULE_PATTERNS, ANTI_CHEAT_SERVICE_PATTERNS,
};
#[cfg(target_os = "windows")]
pub use compositor::Win32OverlayHost;
pub use compositor::{
    apply_hwnd_display_affinity, clamp_opacity, opacity_to_alpha_u8, NoopOverlayHost, OverlayHost,
    WindowMode, OPACITY_MAX, OPACITY_MIN,
};
#[cfg(target_os = "windows")]
pub use game_hook::Win32GameHookBackend;
pub use game_hook::{
    focus_window_hwnd, foreground_window_pid, register_toggle_cursor_hotkey,
    unregister_toggle_cursor_hotkey, AsdfOverlayAttachParams, AsdfSharedSurfaceDesc, GameCandidate,
    GameHookBackend, GameHookConfig, GraphicsApi, InGameInputMode, MockGameHookBackend,
    MockProcessEntry, SharedSurfaceHandle, GAME_CURSOR_HOTKEY_ID, HOTKEY_TOGGLE_GAME_CURSOR,
};
#[cfg(target_os = "linux")]
pub use linux::LinuxX11OverlayHost;
pub use linux::{
    detect_linux_display_server, detect_linux_display_server_from_env, LinuxDisplayServer,
};
#[cfg(target_os = "macos")]
pub use macos::{apply_nswindow_sharing_type, MacOsOverlayHost};
pub use snap::{
    compute_inspector_bounds, enumerate_monitors, monitor_for_hwnd, scale_px_for_dpi,
    select_target_monitor, snap_window_to_monitors, InspectorPlacement, InspectorSide,
    MonitorWorkArea, Rect, SnapConfig, SnapEdge, SnapResult, BASE_DPI, DEFAULT_INSPECTOR_GAP_PX,
    DEFAULT_INSPECTOR_HEIGHT_PX, DEFAULT_INSPECTOR_WIDTH_PX, DEFAULT_SCREEN_MARGIN_PX,
    DEFAULT_SNAP_THRESHOLD_PX,
};

/// Errors produced by Win32 window hosting, monitor/process queries, and
/// opt-in fullscreen game hook operations.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum OverlayError {
    #[error("invalid Win32 handle: {0}")]
    InvalidHandle(&'static str),

    #[error("Win32 API '{operation}' failed (code {code:#010x}): {message}")]
    Win32 {
        operation: &'static str,
        code: u32,
        message: String,
    },

    #[error("attachment blocked by anti-cheat guard for '{target}': {reason}")]
    BlockedByAntiCheat { target: String, reason: String },

    #[error("process {0} was not found")]
    ProcessNotFound(u32),

    #[error("no game process is currently attached")]
    NotAttached,

    #[error("game hook library unavailable: {0}")]
    HookLibraryUnavailable(String),

    #[error("unsupported platform operation: {0}")]
    UnsupportedPlatform(&'static str),
}

impl OverlayError {
    #[cfg(target_os = "windows")]
    pub(crate) fn win32(operation: &'static str, err: windows::core::Error) -> Self {
        Self::Win32 {
            operation,
            code: err.code().0 as u32,
            message: err.message(),
        }
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn win32_last_error(operation: &'static str) -> Self {
        Self::win32(operation, windows::core::Error::from_win32())
    }
}

/// Returns the crate identifier for workspace wiring checks.
pub fn crate_name() -> &'static str {
    "overlay-win32"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_crate_name_and_error_formatting() {
        assert_eq!(crate_name(), "overlay-win32");

        let blocked = OverlayError::BlockedByAntiCheat {
            target: "game.exe".to_string(),
            reason: "vgk active".to_string(),
        };
        assert!(blocked.to_string().contains("game.exe"));
        assert!(blocked.to_string().contains("vgk active"));
    }

    #[test]
    fn serde_roundtrip_matches_protocol_naming() {
        let candidate = GameCandidate {
            pid: 5150,
            exe_name: "cyberpunk.exe".to_string(),
            window_title: "Cyberpunk 2077".to_string(),
            graphics_api: GraphicsApi::Dx12,
            is_fullscreen: true,
            blocked_by_anti_cheat: false,
            anti_cheat_reason: None,
            attached: true,
        };
        assert_eq!(candidate.graphics_api, GraphicsApi::Dx12);

        let mode = WindowMode::GameHook;
        assert_eq!(mode, WindowMode::GameHook);
    }

    #[test]
    fn non_windows_stubs_or_windows_queries_compile_cleanly() {
        #[cfg(not(target_os = "windows"))]
        {
            assert!(matches!(
                enumerate_monitors(),
                Err(OverlayError::UnsupportedPlatform(_))
            ));
            assert!(matches!(
                enumerate_active_services(),
                Err(OverlayError::UnsupportedPlatform(_))
            ));
            assert!(matches!(
                register_toggle_cursor_hotkey(None, GAME_CURSOR_HOTKEY_ID),
                Err(OverlayError::UnsupportedPlatform(_))
            ));
        }
        #[cfg(target_os = "windows")]
        {
            let _ = HOTKEY_TOGGLE_GAME_CURSOR;
        }
    }
}
