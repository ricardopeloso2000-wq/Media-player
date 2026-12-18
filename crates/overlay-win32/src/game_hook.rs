//! Opt-in fullscreen game overlay integration (`asdf-overlay` dynamic DLL bridge
//! + D3D11 `ID3D11Texture2D` shared-surface descriptors + `MockGameHookBackend`).
//!
//! Attachment is **strictly opt-in** and ALWAYS evaluates
//! [`crate::anticheat::evaluate_process_safety`] before loading or attaching to
//! any game process.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::anticheat::{evaluate_process_safety, ProcessSnapshot, ServiceStatus};
use crate::OverlayError;

/// Global hotkey label used to toggle in-game cursor/HUD input capture.
pub const HOTKEY_TOGGLE_GAME_CURSOR: &str = "Ctrl+Shift+Space";

/// Default Win32 `RegisterHotKey` identifier (`"FP"` in ASCII hex).
pub const GAME_CURSOR_HOTKEY_ID: i32 = 0x4650;

/// Detected graphics API of a candidate game process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GraphicsApi {
    Dx9,
    Dx11,
    Dx12,
    Opengl,
    Vulkan,
    #[default]
    Unknown,
}

impl GraphicsApi {
    /// Infers the most likely graphics API from a list of loaded DLL base names.
    pub fn detect_from_modules(modules: &[String]) -> Self {
        let has = |needle: &str| {
            modules.iter().any(|m| {
                m.rsplit(['\\', '/'])
                    .next()
                    .unwrap_or(m)
                    .eq_ignore_ascii_case(needle)
            })
        };

        if has("d3d12.dll") {
            Self::Dx12
        } else if has("d3d11.dll") {
            Self::Dx11
        } else if has("vulkan-1.dll") {
            Self::Vulkan
        } else if has("d3d9.dll") {
            Self::Dx9
        } else if has("opengl32.dll") {
            Self::Opengl
        } else {
            Self::Unknown
        }
    }
}

/// Input routing mode while attached to a fullscreen game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InGameInputMode {
    /// Game receives mouse/keyboard normally; overlay is click-through.
    #[default]
    PassThrough,
    /// `Ctrl+Shift+Space` toggled input capture on so clicks/scrolls hit FloatPlay HUD.
    Captured,
}

impl InGameInputMode {
    pub const fn toggled(self) -> Self {
        match self {
            Self::PassThrough => Self::Captured,
            Self::Captured => Self::PassThrough,
        }
    }
}

/// Configuration for opt-in game hook attachment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameHookConfig {
    pub dll_search_paths: Vec<PathBuf>,
    pub user_exclusions: Vec<String>,
    pub hotkey: String,
    pub initial_input_mode: InGameInputMode,
}

impl Default for GameHookConfig {
    fn default() -> Self {
        Self {
            dll_search_paths: Vec::new(),
            user_exclusions: Vec::new(),
            hotkey: HOTKEY_TOGGLE_GAME_CURSOR.to_string(),
            initial_input_mode: InGameInputMode::PassThrough,
        }
    }
}

/// Running game/window candidate matching `@floatplay/protocol` `GameProcessInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameCandidate {
    pub pid: u32,
    pub exe_name: String,
    pub window_title: String,
    pub graphics_api: GraphicsApi,
    pub is_fullscreen: bool,
    pub blocked_by_anti_cheat: bool,
    pub anti_cheat_reason: Option<String>,
    pub attached: bool,
}

/// GPU-resident D3D11 shared texture handle (`ID3D11Texture2D` NT/DXGI handle)
/// passed across the `asdf-overlay` IPC/FFI boundary with zero CPU copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedSurfaceHandle {
    pub raw_handle: u64,
    pub width: u32,
    pub height: u32,
    pub adapter_luid: u64,
}

/// C-ABI attachment request structure matching `asdf-overlay` client IPC layout.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AsdfOverlayAttachParams {
    pub struct_size: u32,
    pub target_pid: u32,
    pub graphics_api: u32,
    pub initial_capture_input: u8,
    pub reserved: [u8; 3],
}

impl AsdfOverlayAttachParams {
    pub fn new(pid: u32, api: GraphicsApi, input_mode: InGameInputMode) -> Self {
        let api_code = match api {
            GraphicsApi::Unknown => 0,
            GraphicsApi::Dx9 => 1,
            GraphicsApi::Dx11 => 2,
            GraphicsApi::Dx12 => 3,
            GraphicsApi::Opengl => 4,
            GraphicsApi::Vulkan => 5,
        };
        Self {
            struct_size: std::mem::size_of::<Self>() as u32,
            target_pid: pid,
            graphics_api: api_code,
            initial_capture_input: u8::from(matches!(input_mode, InGameInputMode::Captured)),
            reserved: [0; 3],
        }
    }
}

/// C-ABI shared D3D11 surface descriptor passed to `asdf-overlay`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AsdfSharedSurfaceDesc {
    pub struct_size: u32,
    pub shared_handle: u64,
    pub width: u32,
    pub height: u32,
    pub adapter_luid: u64,
}

impl From<SharedSurfaceHandle> for AsdfSharedSurfaceDesc {
    fn from(surface: SharedSurfaceHandle) -> Self {
        Self {
            struct_size: std::mem::size_of::<Self>() as u32,
            shared_handle: surface.raw_handle,
            width: surface.width,
            height: surface.height,
            adapter_luid: surface.adapter_luid,
        }
    }
}

/// Backend interface for enumerating games, enforcing anti-cheat checks, and
/// managing opt-in fullscreen game overlay attachment.
pub trait GameHookBackend: Send + Sync {
    /// Enumerates visible candidate processes and tags any anti-cheat blocks.
    fn list_candidates(
        &self,
        user_exclusions: &[String],
    ) -> Result<Vec<GameCandidate>, OverlayError>;

    /// Opt-in attach to `pid`. Always evaluates anti-cheat safety BEFORE
    /// touching the target process or loading hook libraries.
    fn attach(&mut self, pid: u32, config: &GameHookConfig) -> Result<GameCandidate, OverlayError>;

    /// Detaches from the currently attached game, if any.
    fn detach(&mut self) -> Result<(), OverlayError>;

    /// Submits an updated GPU-resident D3D11 shared texture handle.
    fn submit_shared_surface(&mut self, surface: SharedSurfaceHandle) -> Result<(), OverlayError>;

    /// Sets in-game cursor/input capture mode (`PassThrough` vs `Captured`).
    fn set_input_mode(&mut self, mode: InGameInputMode) -> Result<InGameInputMode, OverlayError>;

    /// Toggles in-game cursor/input capture (`Ctrl+Shift+Space`).
    fn toggle_input_mode(&mut self) -> Result<InGameInputMode, OverlayError> {
        let next = self.input_mode().toggled();
        self.set_input_mode(next)
    }

    /// Returns the current in-game input routing mode.
    fn input_mode(&self) -> InGameInputMode;

    /// Returns the currently attached game candidate, if attached.
    fn attached_game(&self) -> Option<&GameCandidate>;

    /// Returns the attached game's primary Win32 window handle (`HWND`), if known.
    fn target_window_hwnd(&self) -> Option<isize> {
        None
    }

    /// Returns `true` while an attached game process/window is still alive.
    fn is_attached_process_alive(&self) -> bool {
        self.attached_game().is_some()
    }
}

/// Registers the system-wide `Ctrl+Shift+Space` hotkey on Windows for toggling
/// in-game cursor capture.
#[cfg(target_os = "windows")]
pub fn register_toggle_cursor_hotkey(
    hwnd_raw: Option<isize>,
    hotkey_id: i32,
) -> Result<(), OverlayError> {
    use core::ffi::c_void;
    use windows::Win32::Foundation::{BOOL, HWND};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, VK_SPACE,
    };

    trait IntoWin32Unit {
        fn into_unit_result(self) -> windows::core::Result<()>;
    }
    impl IntoWin32Unit for windows::core::Result<()> {
        fn into_unit_result(self) -> windows::core::Result<()> {
            self
        }
    }
    impl IntoWin32Unit for BOOL {
        fn into_unit_result(self) -> windows::core::Result<()> {
            self.ok()
        }
    }

    let target_hwnd = hwnd_raw
        .filter(|&h| h != 0)
        .map_or_else(HWND::default, |h| HWND(h as *mut c_void));

    unsafe {
        RegisterHotKey(
            target_hwnd,
            hotkey_id,
            MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
            u32::from(VK_SPACE.0),
        )
    }
    .into_unit_result()
    .map_err(|e| OverlayError::win32("RegisterHotKey(Ctrl+Shift+Space)", e))
}

/// Non-Windows stub for registering `Ctrl+Shift+Space`.
#[cfg(not(target_os = "windows"))]
pub fn register_toggle_cursor_hotkey(
    _hwnd_raw: Option<isize>,
    _hotkey_id: i32,
) -> Result<(), OverlayError> {
    Err(OverlayError::UnsupportedPlatform(
        "Win32 RegisterHotKey is only available on Windows",
    ))
}

/// Unregisters the system-wide `Ctrl+Shift+Space` hotkey on Windows.
#[cfg(target_os = "windows")]
pub fn unregister_toggle_cursor_hotkey(
    hwnd_raw: Option<isize>,
    hotkey_id: i32,
) -> Result<(), OverlayError> {
    use core::ffi::c_void;
    use windows::Win32::Foundation::{BOOL, HWND};
    use windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey;

    trait IntoWin32Unit {
        fn into_unit_result(self) -> windows::core::Result<()>;
    }
    impl IntoWin32Unit for windows::core::Result<()> {
        fn into_unit_result(self) -> windows::core::Result<()> {
            self
        }
    }
    impl IntoWin32Unit for BOOL {
        fn into_unit_result(self) -> windows::core::Result<()> {
            self.ok()
        }
    }

    let target_hwnd = hwnd_raw
        .filter(|&h| h != 0)
        .map_or_else(HWND::default, |h| HWND(h as *mut c_void));

    unsafe { UnregisterHotKey(target_hwnd, hotkey_id) }
        .into_unit_result()
        .map_err(|e| OverlayError::win32("UnregisterHotKey", e))
}

/// Non-Windows stub for unregistering `Ctrl+Shift+Space`.
#[cfg(not(target_os = "windows"))]
pub fn unregister_toggle_cursor_hotkey(
    _hwnd_raw: Option<isize>,
    _hotkey_id: i32,
) -> Result<(), OverlayError> {
    Err(OverlayError::UnsupportedPlatform(
        "Win32 UnregisterHotKey is only available on Windows",
    ))
}

/// Returns the owning PID of the current Windows foreground window, if any.
#[cfg(target_os = "windows")]
pub fn foreground_window_pid() -> Option<u32> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd == HWND::default() {
        return None;
    }
    let mut pid = 0_u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

/// Non-Windows stub returning `None`.
#[cfg(not(target_os = "windows"))]
pub fn foreground_window_pid() -> Option<u32> {
    None
}

/// Focuses an arbitrary Win32 `HWND` when it is still a valid window.
#[cfg(target_os = "windows")]
pub fn focus_window_hwnd(hwnd_raw: isize) -> bool {
    use core::ffi::c_void;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SetForegroundWindow};

    if hwnd_raw == 0 {
        return false;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    if !unsafe { IsWindow(hwnd).as_bool() } {
        return false;
    }
    unsafe { SetForegroundWindow(hwnd).as_bool() }
}

/// Non-Windows stub returning `false`.
#[cfg(not(target_os = "windows"))]
pub fn focus_window_hwnd(_hwnd_raw: isize) -> bool {
    false
}

/// Windows `asdf-overlay` dynamic DLL bridge and live candidate scanner.
#[cfg(target_os = "windows")]
pub use win32_backend::Win32GameHookBackend;

#[cfg(target_os = "windows")]
mod win32_backend {
    use core::ffi::c_void;
    use std::collections::HashSet;
    use std::path::PathBuf;

    use windows::core::{PCSTR, PCWSTR};
    use windows::Win32::Foundation::{
        CloseHandle, FreeLibrary, BOOL, HANDLE, HMODULE, HWND, LPARAM, RECT, TRUE,
    };
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Threading::{
        GetCurrentProcessId, GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindow,
        IsWindowVisible,
    };

    use super::{
        AsdfOverlayAttachParams, AsdfSharedSurfaceDesc, GameCandidate, GameHookBackend,
        GameHookConfig, GraphicsApi, InGameInputMode, SharedSurfaceHandle,
    };
    use crate::anticheat::{
        enumerate_active_services, evaluate_pid_safety, evaluate_process_safety,
        inspect_process_modules, query_process_image_path, ProcessSnapshot,
    };
    use crate::snap::{enumerate_monitors, Rect};
    use crate::OverlayError;

    type FnAttach = unsafe extern "C" fn(*const AsdfOverlayAttachParams) -> i32;
    type FnDetach = unsafe extern "C" fn(u32) -> i32;
    type FnSetInputCapture = unsafe extern "C" fn(u32, u8) -> i32;
    type FnSubmitSurface = unsafe extern "C" fn(u32, *const AsdfSharedSurfaceDesc) -> i32;

    trait IntoWin32Unit {
        fn into_unit_result(self) -> windows::core::Result<()>;
    }
    impl IntoWin32Unit for windows::core::Result<()> {
        fn into_unit_result(self) -> windows::core::Result<()> {
            self
        }
    }
    impl IntoWin32Unit for BOOL {
        fn into_unit_result(self) -> windows::core::Result<()> {
            self.ok()
        }
    }

    #[derive(Debug)]
    struct AsdfOverlayLibrary {
        hmodule_raw: isize,
        attach_fn: FnAttach,
        detach_fn: FnDetach,
        set_input_capture_fn: FnSetInputCapture,
        submit_surface_fn: FnSubmitSurface,
    }

    impl AsdfOverlayLibrary {
        fn discover_and_load(search_paths: &[PathBuf]) -> Result<Self, OverlayError> {
            let mut candidates: Vec<PathBuf> = Vec::new();
            for dir in search_paths {
                candidates.push(dir.join("asdf_overlay_client.dll"));
                candidates.push(dir.join("asdf_overlay.dll"));
            }
            if let Ok(exe) = std::env::current_exe() {
                if let Some(dir) = exe.parent() {
                    candidates.push(dir.join("asdf_overlay_client.dll"));
                    candidates.push(dir.join("asdf_overlay.dll"));
                }
            }
            candidates.push(PathBuf::from("asdf_overlay_client.dll"));
            candidates.push(PathBuf::from("asdf_overlay.dll"));

            for path in &candidates {
                let path_str = path.to_string_lossy();
                let wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
                let loaded = unsafe { LoadLibraryW(PCWSTR::from_raw(wide.as_ptr())) };
                if let Ok(hmodule) = loaded {
                    if hmodule == HMODULE::default() {
                        continue;
                    }
                    match unsafe { Self::resolve_symbols(hmodule) } {
                        Ok(lib) => return Ok(lib),
                        Err(err) => {
                            let _ = unsafe { FreeLibrary(hmodule) };
                            return Err(err);
                        }
                    }
                }
            }

            Err(OverlayError::HookLibraryUnavailable(
                "asdf_overlay_client.dll not found in search paths or PATH".to_string(),
            ))
        }

        unsafe fn resolve_symbols(hmodule: HMODULE) -> Result<Self, OverlayError> {
            unsafe fn load_sym<T>(
                hmodule: HMODULE,
                name: &'static [u8],
            ) -> Result<T, OverlayError> {
                let proc =
                    GetProcAddress(hmodule, PCSTR::from_raw(name.as_ptr())).ok_or_else(|| {
                        let sym = String::from_utf8_lossy(name)
                            .trim_end_matches('\0')
                            .to_string();
                        OverlayError::HookLibraryUnavailable(format!(
                            "Missing symbol '{sym}' in asdf-overlay library"
                        ))
                    })?;
                Ok(std::mem::transmute_copy(&proc))
            }

            let attach_fn: FnAttach = load_sym(hmodule, b"asdf_overlay_attach\0")?;
            let detach_fn: FnDetach = load_sym(hmodule, b"asdf_overlay_detach\0")?;
            let set_input_capture_fn: FnSetInputCapture =
                load_sym(hmodule, b"asdf_overlay_set_input_capture\0")?;
            let submit_surface_fn: FnSubmitSurface =
                load_sym(hmodule, b"asdf_overlay_submit_surface\0")?;

            Ok(Self {
                hmodule_raw: hmodule.0 as isize,
                attach_fn,
                detach_fn,
                set_input_capture_fn,
                submit_surface_fn,
            })
        }
    }

    impl Drop for AsdfOverlayLibrary {
        fn drop(&mut self) {
            if self.hmodule_raw != 0 {
                let _ = unsafe { FreeLibrary(HMODULE(self.hmodule_raw as *mut c_void)) };
            }
        }
    }

    const STILL_ACTIVE_EXIT_CODE: u32 = 259;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ActiveAttachmentKind {
        ExternalDll,
        NativeOverlay,
    }

    struct RawWindowInfo {
        pid: u32,
        hwnd_raw: isize,
        title: String,
        rect: Rect,
    }

    /// Live Windows backend supporting both optional `asdf-overlay` DLL hooks
    /// and built-in native Win32 overlay attachment with anti-cheat gating.
    #[derive(Debug, Default)]
    pub struct Win32GameHookBackend {
        library: Option<AsdfOverlayLibrary>,
        attached: Option<GameCandidate>,
        attachment_kind: Option<ActiveAttachmentKind>,
        target_hwnd_raw: Option<isize>,
        input_mode: InGameInputMode,
    }

    impl Win32GameHookBackend {
        pub fn new() -> Self {
            Self::default()
        }

        fn find_primary_window_for_pid(pid: u32) -> Option<RawWindowInfo> {
            let windows = Self::enumerate_visible_windows().ok()?;
            windows
                .into_iter()
                .filter(|w| w.pid == pid)
                .max_by_key(|w| w.rect.width.saturating_mul(w.rect.height))
        }

        fn is_pid_running(pid: u32) -> bool {
            struct HandleGuard(HANDLE);
            impl Drop for HandleGuard {
                fn drop(&mut self) {
                    unsafe {
                        let _ = CloseHandle(self.0);
                    }
                }
            }

            if pid == 0 {
                return false;
            }
            let handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            {
                Ok(h) => h,
                Err(_) => return false,
            };
            let _guard = HandleGuard(handle);
            let mut exit_code = 0_u32;
            unsafe { GetExitCodeProcess(handle, &mut exit_code) }
                .into_unit_result()
                .is_ok()
                && exit_code == STILL_ACTIVE_EXIT_CODE
        }

        fn enumerate_visible_windows() -> Result<Vec<RawWindowInfo>, OverlayError> {
            unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
                if !IsWindowVisible(hwnd).as_bool() {
                    return TRUE;
                }

                let mut title_buf = [0_u16; 256];
                let len = GetWindowTextW(hwnd, &mut title_buf);
                if len <= 0 {
                    return TRUE;
                }
                let title = String::from_utf16_lossy(&title_buf[..len as usize]);
                if title.trim().is_empty() {
                    return TRUE;
                }

                let mut pid = 0_u32;
                let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid == 0 {
                    return TRUE;
                }

                let mut rect = RECT::default();
                let bounds = if GetWindowRect(hwnd, &mut rect).into_unit_result().is_ok() {
                    Rect::from_ltrb(rect.left, rect.top, rect.right, rect.bottom)
                } else {
                    Rect::default()
                };

                if bounds.width < 320 || bounds.height < 200 {
                    return TRUE;
                }

                let list = &mut *(lparam.0 as *mut Vec<RawWindowInfo>);
                list.push(RawWindowInfo {
                    pid,
                    hwnd_raw: hwnd.0 as isize,
                    title,
                    rect: bounds,
                });
                TRUE
            }

            let mut windows_list: Vec<RawWindowInfo> = Vec::new();
            let ptr = (&mut windows_list as *mut Vec<RawWindowInfo>) as isize;
            unsafe { EnumWindows(Some(enum_proc), LPARAM(ptr)) }
                .into_unit_result()
                .map_err(|e| OverlayError::win32("EnumWindows", e))?;
            Ok(windows_list)
        }
    }

    impl GameHookBackend for Win32GameHookBackend {
        fn list_candidates(
            &self,
            user_exclusions: &[String],
        ) -> Result<Vec<GameCandidate>, OverlayError> {
            let self_pid = unsafe { GetCurrentProcessId() };
            let raw_windows = Self::enumerate_visible_windows()?;
            let active_services = enumerate_active_services().unwrap_or_default();
            let monitors = enumerate_monitors().unwrap_or_default();

            let mut seen_pids = HashSet::new();
            let mut candidates = Vec::new();

            for win in raw_windows {
                if win.pid == self_pid || !seen_pids.insert(win.pid) {
                    continue;
                }

                let exe_path = query_process_image_path(win.pid);
                let exe_name = exe_path
                    .as_deref()
                    .and_then(|p| p.rsplit(['\\', '/']).next())
                    .unwrap_or("unknown.exe")
                    .to_string();

                let loaded_modules = inspect_process_modules(win.pid).unwrap_or_default();
                let graphics_api = GraphicsApi::detect_from_modules(&loaded_modules);

                let is_fullscreen = monitors.iter().any(|m| {
                    win.rect.width >= m.monitor_area.width
                        && win.rect.height >= m.monitor_area.height
                });

                let snapshot = ProcessSnapshot {
                    pid: win.pid,
                    exe_name: exe_name.clone(),
                    exe_path,
                    window_title: win.title.clone(),
                    loaded_modules,
                };
                let report = evaluate_process_safety(&snapshot, &active_services, user_exclusions);

                let is_attached = self
                    .attached
                    .as_ref()
                    .is_some_and(|attached| attached.pid == win.pid);

                candidates.push(GameCandidate {
                    pid: win.pid,
                    exe_name,
                    window_title: win.title,
                    graphics_api,
                    is_fullscreen,
                    blocked_by_anti_cheat: report.blocked_by_anti_cheat,
                    anti_cheat_reason: report.reason,
                    attached: is_attached,
                });
            }

            Ok(candidates)
        }

        fn attach(
            &mut self,
            pid: u32,
            config: &GameHookConfig,
        ) -> Result<GameCandidate, OverlayError> {
            let primary_win = Self::find_primary_window_for_pid(pid);
            let exe_path = query_process_image_path(pid);
            if primary_win.is_none() && exe_path.is_none() && !Self::is_pid_running(pid) {
                return Err(OverlayError::ProcessNotFound(pid));
            }

            // Mandatory anti-cheat safety verification BEFORE loading DLL or touching PID.
            let exe_name = exe_path
                .as_deref()
                .and_then(|p| p.rsplit(['\\', '/']).next())
                .unwrap_or("unknown.exe")
                .to_string();
            let window_title = primary_win
                .as_ref()
                .map(|w| w.title.clone())
                .unwrap_or_default();

            let report =
                evaluate_pid_safety(pid, &exe_name, &window_title, &config.user_exclusions)?;
            if !report.safe {
                return Err(OverlayError::BlockedByAntiCheat {
                    target: exe_name,
                    reason: report
                        .reason
                        .unwrap_or_else(|| "Flagged by anti-cheat safety guard".to_string()),
                });
            }

            if self.attached.is_some() {
                let _ = self.detach();
            }

            let modules = inspect_process_modules(pid).unwrap_or_default();
            let graphics_api = GraphicsApi::detect_from_modules(&modules);
            let monitors = enumerate_monitors().unwrap_or_default();
            let is_fullscreen = primary_win.as_ref().is_some_and(|w| {
                monitors.iter().any(|m| {
                    w.rect.width >= m.monitor_area.width && w.rect.height >= m.monitor_area.height
                })
            });

            if self.library.is_none() {
                match AsdfOverlayLibrary::discover_and_load(&config.dll_search_paths) {
                    Ok(lib) => self.library = Some(lib),
                    Err(OverlayError::HookLibraryUnavailable(reason)) => {
                        tracing::info!(
                            pid,
                            exe = %exe_name,
                            reason = %reason,
                            "external game hook DLL unavailable; attaching via native Win32 overlay mode"
                        );
                    }
                    Err(err) => return Err(err),
                }
            }

            let attachment_kind = if let Some(lib) = self.library.as_ref() {
                let params =
                    AsdfOverlayAttachParams::new(pid, graphics_api, config.initial_input_mode);
                let status = unsafe { (lib.attach_fn)(&params) };
                if status != 0 {
                    return Err(OverlayError::Win32 {
                        operation: "asdf_overlay_attach",
                        code: status as u32,
                        message: format!("asdf_overlay_attach returned non-zero status {status}"),
                    });
                }
                ActiveAttachmentKind::ExternalDll
            } else {
                ActiveAttachmentKind::NativeOverlay
            };

            self.input_mode = config.initial_input_mode;
            self.attachment_kind = Some(attachment_kind);
            self.target_hwnd_raw = primary_win.as_ref().map(|w| w.hwnd_raw);
            let candidate = GameCandidate {
                pid,
                exe_name,
                window_title,
                graphics_api,
                is_fullscreen,
                blocked_by_anti_cheat: false,
                anti_cheat_reason: None,
                attached: true,
            };
            self.attached = Some(candidate.clone());
            Ok(candidate)
        }

        fn detach(&mut self) -> Result<(), OverlayError> {
            let Some(attached) = self.attached.take() else {
                self.attachment_kind = None;
                self.target_hwnd_raw = None;
                self.input_mode = InGameInputMode::PassThrough;
                return Ok(());
            };
            let kind = self.attachment_kind.take();
            self.target_hwnd_raw = None;
            self.input_mode = InGameInputMode::PassThrough;
            if let (Some(ActiveAttachmentKind::ExternalDll), Some(lib)) =
                (kind, self.library.as_ref())
            {
                let status = unsafe { (lib.detach_fn)(attached.pid) };
                if status != 0 {
                    return Err(OverlayError::Win32 {
                        operation: "asdf_overlay_detach",
                        code: status as u32,
                        message: format!("asdf_overlay_detach returned status {status}"),
                    });
                }
            }
            Ok(())
        }

        fn submit_shared_surface(
            &mut self,
            surface: SharedSurfaceHandle,
        ) -> Result<(), OverlayError> {
            let attached = self.attached.as_ref().ok_or(OverlayError::NotAttached)?;
            if self.attachment_kind == Some(ActiveAttachmentKind::NativeOverlay) {
                return Ok(());
            }
            let lib = self.library.as_ref().ok_or_else(|| {
                OverlayError::HookLibraryUnavailable("asdf-overlay library not loaded".to_string())
            })?;

            let desc = AsdfSharedSurfaceDesc::from(surface);
            let status = unsafe { (lib.submit_surface_fn)(attached.pid, &desc) };
            if status != 0 {
                return Err(OverlayError::Win32 {
                    operation: "asdf_overlay_submit_surface",
                    code: status as u32,
                    message: format!("asdf_overlay_submit_surface returned status {status}"),
                });
            }
            Ok(())
        }

        fn set_input_mode(
            &mut self,
            mode: InGameInputMode,
        ) -> Result<InGameInputMode, OverlayError> {
            let attached = self.attached.as_ref().ok_or(OverlayError::NotAttached)?;
            if self.attachment_kind == Some(ActiveAttachmentKind::ExternalDll) {
                let lib = self.library.as_ref().ok_or_else(|| {
                    OverlayError::HookLibraryUnavailable(
                        "asdf-overlay library not loaded".to_string(),
                    )
                })?;

                let flag = u8::from(matches!(mode, InGameInputMode::Captured));
                let status = unsafe { (lib.set_input_capture_fn)(attached.pid, flag) };
                if status != 0 {
                    return Err(OverlayError::Win32 {
                        operation: "asdf_overlay_set_input_capture",
                        code: status as u32,
                        message: format!("asdf_overlay_set_input_capture returned status {status}"),
                    });
                }
            }
            self.input_mode = mode;
            Ok(mode)
        }

        fn input_mode(&self) -> InGameInputMode {
            self.input_mode
        }

        fn attached_game(&self) -> Option<&GameCandidate> {
            self.attached.as_ref()
        }

        fn target_window_hwnd(&self) -> Option<isize> {
            self.target_hwnd_raw
        }

        fn is_attached_process_alive(&self) -> bool {
            let Some(attached) = self.attached.as_ref() else {
                return false;
            };
            if let Some(hwnd_raw) = self.target_hwnd_raw {
                if hwnd_raw != 0 && unsafe { IsWindow(HWND(hwnd_raw as *mut c_void)).as_bool() } {
                    return true;
                }
            }
            Self::is_pid_running(attached.pid)
        }
    }
}

/// Entry stored in [`MockGameHookBackend`] representing a simulated running game.
#[derive(Debug, Clone)]
pub struct MockProcessEntry {
    pub snapshot: ProcessSnapshot,
    pub is_fullscreen: bool,
}

/// Cross-platform deterministic [`GameHookBackend`] for unit tests and non-Windows dev.
#[derive(Debug, Default)]
pub struct MockGameHookBackend {
    processes: Vec<MockProcessEntry>,
    active_services: Vec<ServiceStatus>,
    attached: Option<GameCandidate>,
    input_mode: InGameInputMode,
    submitted_surfaces: Vec<SharedSurfaceHandle>,
}

impl MockGameHookBackend {
    pub fn new(processes: Vec<MockProcessEntry>, active_services: Vec<ServiceStatus>) -> Self {
        Self {
            processes,
            active_services,
            attached: None,
            input_mode: InGameInputMode::PassThrough,
            submitted_surfaces: Vec::new(),
        }
    }

    pub fn submitted_surfaces(&self) -> &[SharedSurfaceHandle] {
        &self.submitted_surfaces
    }

    fn build_candidate(
        &self,
        entry: &MockProcessEntry,
        user_exclusions: &[String],
    ) -> GameCandidate {
        let report =
            evaluate_process_safety(&entry.snapshot, &self.active_services, user_exclusions);
        let graphics_api = GraphicsApi::detect_from_modules(&entry.snapshot.loaded_modules);
        let is_attached = self
            .attached
            .as_ref()
            .is_some_and(|a| a.pid == entry.snapshot.pid);

        GameCandidate {
            pid: entry.snapshot.pid,
            exe_name: entry.snapshot.exe_name.clone(),
            window_title: entry.snapshot.window_title.clone(),
            graphics_api,
            is_fullscreen: entry.is_fullscreen,
            blocked_by_anti_cheat: report.blocked_by_anti_cheat,
            anti_cheat_reason: report.reason,
            attached: is_attached,
        }
    }
}

impl GameHookBackend for MockGameHookBackend {
    fn list_candidates(
        &self,
        user_exclusions: &[String],
    ) -> Result<Vec<GameCandidate>, OverlayError> {
        Ok(self
            .processes
            .iter()
            .map(|entry| self.build_candidate(entry, user_exclusions))
            .collect())
    }

    fn attach(&mut self, pid: u32, config: &GameHookConfig) -> Result<GameCandidate, OverlayError> {
        let entry = self
            .processes
            .iter()
            .find(|p| p.snapshot.pid == pid)
            .ok_or(OverlayError::ProcessNotFound(pid))?;

        // Always evaluate anti-cheat safety BEFORE allowing attachment.
        let report = evaluate_process_safety(
            &entry.snapshot,
            &self.active_services,
            &config.user_exclusions,
        );
        if !report.safe {
            return Err(OverlayError::BlockedByAntiCheat {
                target: entry.snapshot.exe_name.clone(),
                reason: report
                    .reason
                    .unwrap_or_else(|| "Flagged by anti-cheat safety guard".to_string()),
            });
        }

        let graphics_api = GraphicsApi::detect_from_modules(&entry.snapshot.loaded_modules);
        let candidate = GameCandidate {
            pid,
            exe_name: entry.snapshot.exe_name.clone(),
            window_title: entry.snapshot.window_title.clone(),
            graphics_api,
            is_fullscreen: entry.is_fullscreen,
            blocked_by_anti_cheat: false,
            anti_cheat_reason: None,
            attached: true,
        };
        self.input_mode = config.initial_input_mode;
        self.attached = Some(candidate.clone());
        Ok(candidate)
    }

    fn detach(&mut self) -> Result<(), OverlayError> {
        self.attached = None;
        self.input_mode = InGameInputMode::PassThrough;
        Ok(())
    }

    fn submit_shared_surface(&mut self, surface: SharedSurfaceHandle) -> Result<(), OverlayError> {
        if self.attached.is_none() {
            return Err(OverlayError::NotAttached);
        }
        self.submitted_surfaces.push(surface);
        Ok(())
    }

    fn set_input_mode(&mut self, mode: InGameInputMode) -> Result<InGameInputMode, OverlayError> {
        if self.attached.is_none() {
            return Err(OverlayError::NotAttached);
        }
        self.input_mode = mode;
        Ok(mode)
    }

    fn input_mode(&self) -> InGameInputMode {
        self.input_mode
    }

    fn attached_game(&self) -> Option<&GameCandidate> {
        self.attached.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_processes() -> Vec<MockProcessEntry> {
        vec![
            MockProcessEntry {
                snapshot: ProcessSnapshot {
                    pid: 1001,
                    exe_name: "eldenring_offline.exe".to_string(),
                    exe_path: Some(r"C:\Games\eldenring_offline.exe".to_string()),
                    window_title: "ELDEN RING".to_string(),
                    loaded_modules: vec!["d3d12.dll".to_string(), "dxgi.dll".to_string()],
                },
                is_fullscreen: true,
            },
            MockProcessEntry {
                snapshot: ProcessSnapshot {
                    pid: 2002,
                    exe_name: "valorant.exe".to_string(),
                    exe_path: Some(r"C:\Riot Games\VALORANT\valorant.exe".to_string()),
                    window_title: "VALORANT".to_string(),
                    loaded_modules: vec!["d3d11.dll".to_string(), "vgc.exe".to_string()],
                },
                is_fullscreen: true,
            },
        ]
    }

    #[test]
    fn mock_attach_toggle_surface_and_detach_lifecycle() {
        let mut backend = MockGameHookBackend::new(sample_processes(), Vec::new());
        let cfg = GameHookConfig::default();
        assert_eq!(cfg.hotkey, HOTKEY_TOGGLE_GAME_CURSOR);

        let candidates = backend.list_candidates(&[]).unwrap();
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].graphics_api, GraphicsApi::Dx12);
        assert!(!candidates[0].blocked_by_anti_cheat);
        assert!(candidates[1].blocked_by_anti_cheat);

        let attached = backend.attach(1001, &cfg).unwrap();
        assert!(attached.attached);
        assert_eq!(backend.input_mode(), InGameInputMode::PassThrough);

        let captured = backend.toggle_input_mode().unwrap();
        assert_eq!(captured, InGameInputMode::Captured);

        let passthrough = backend.toggle_input_mode().unwrap();
        assert_eq!(passthrough, InGameInputMode::PassThrough);

        let surface = SharedSurfaceHandle {
            raw_handle: 0xDEAD_BEEF,
            width: 1920,
            height: 1080,
            adapter_luid: 0x1234,
        };
        backend.submit_shared_surface(surface).unwrap();
        assert_eq!(backend.submitted_surfaces(), &[surface]);

        backend.detach().unwrap();
        assert!(backend.attached_game().is_none());
        assert!(matches!(
            backend.toggle_input_mode(),
            Err(OverlayError::NotAttached)
        ));
    }

    #[test]
    fn refuses_attachment_when_anticheat_or_exclusion_matches() {
        let mut backend = MockGameHookBackend::new(sample_processes(), Vec::new());
        let err = backend
            .attach(2002, &GameHookConfig::default())
            .unwrap_err();
        assert!(matches!(err, OverlayError::BlockedByAntiCheat { .. }));
        assert!(backend.attached_game().is_none());

        // Even a clean process is refused when an active kernel anti-cheat service is running.
        let mut svc_backend = MockGameHookBackend::new(
            vec![sample_processes().remove(0)],
            vec![ServiceStatus {
                name: "vgk".to_string(),
                display_name: "Vanguard".to_string(),
                active: true,
                pid: None,
            }],
        );
        let svc_err = svc_backend
            .attach(1001, &GameHookConfig::default())
            .unwrap_err();
        assert!(matches!(svc_err, OverlayError::BlockedByAntiCheat { .. }));

        // User-configured exclusion also blocks attachment.
        let cfg = GameHookConfig {
            user_exclusions: vec!["eldenring_offline.exe".to_string()],
            ..GameHookConfig::default()
        };
        let excl_err = backend.attach(1001, &cfg).unwrap_err();
        assert!(matches!(excl_err, OverlayError::BlockedByAntiCheat { .. }));
    }

    #[test]
    fn abi_structs_record_expected_sizes() {
        let params = AsdfOverlayAttachParams::new(42, GraphicsApi::Dx11, InGameInputMode::Captured);
        assert_eq!(
            params.struct_size as usize,
            std::mem::size_of::<AsdfOverlayAttachParams>()
        );
        assert_eq!(params.target_pid, 42);
        assert_eq!(params.graphics_api, 2);
        assert_eq!(params.initial_capture_input, 1);

        let desc = AsdfSharedSurfaceDesc::from(SharedSurfaceHandle {
            raw_handle: 99,
            width: 1280,
            height: 720,
            adapter_luid: 7,
        });
        assert_eq!(
            desc.struct_size as usize,
            std::mem::size_of::<AsdfSharedSurfaceDesc>()
        );
        assert_eq!(desc.shared_handle, 99);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn win32_backend_attaches_without_external_dll() {
        let mut backend = Win32GameHookBackend::new();
        let pid = std::process::id();
        match backend.attach(pid, &GameHookConfig::default()) {
            Ok(candidate) => {
                assert_eq!(candidate.pid, pid);
                assert!(candidate.attached);
                assert!(backend.is_attached_process_alive());
                assert_eq!(backend.input_mode(), InGameInputMode::PassThrough);
                assert_eq!(
                    backend.toggle_input_mode().unwrap(),
                    InGameInputMode::Captured
                );
                assert_eq!(
                    backend.toggle_input_mode().unwrap(),
                    InGameInputMode::PassThrough
                );
                backend.detach().unwrap();
                assert!(backend.attached_game().is_none());
                assert!(!backend.is_attached_process_alive());
            }
            Err(OverlayError::BlockedByAntiCheat { .. }) => {
                // Acceptable if the host test runner has an active anti-cheat service.
            }
            Err(err) => panic!("unexpected attach error without external DLL: {err:?}"),
        }
    }
}
