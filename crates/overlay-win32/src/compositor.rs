//! Overlay window compositor abstraction (`OverlayHost`), Win32 child `HWND`
//! host (`Win32OverlayHost`), and cross-platform no-op host (`NoopOverlayHost`).

use serde::{Deserialize, Serialize};

use crate::snap::Rect;
use crate::OverlayError;

/// Minimum allowed overlay opacity (`15%`).
pub const OPACITY_MIN: f32 = 0.15;

/// Maximum allowed overlay opacity (`100%`).
pub const OPACITY_MAX: f32 = 1.0;

/// Window posture matching `@floatplay/protocol` `WindowMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowMode {
    #[default]
    Overlay,
    Standard,
    Fullscreen,
    GameHook,
}

/// Clamps an opacity ratio into `[OPACITY_MIN, OPACITY_MAX]` (`0.15..=1.0`),
/// treating non-finite inputs as `1.0`.
pub fn clamp_opacity(opacity: f32) -> f32 {
    if !opacity.is_finite() {
        return OPACITY_MAX;
    }
    opacity.clamp(OPACITY_MIN, OPACITY_MAX)
}

/// Converts a normalized opacity (`0.15..=1.0`) into a clamped Win32 `u8` alpha
/// (`38..=255`) suitable for `SetLayeredWindowAttributes(..., LWA_ALPHA)`.
pub fn opacity_to_alpha_u8(opacity: f32) -> u8 {
    let clamped = clamp_opacity(opacity);
    let scaled = (clamped * 255.0).round();
    scaled.clamp(0.0, 255.0) as u8
}

/// Platform-independent host interface for managing the native video child
/// surface behind WebView2, window posture, Z-order, and uniform opacity.
pub trait OverlayHost: Send + Sync {
    /// Returns the raw native child window handle (`HWND` on Windows) to pass
    /// as `wid` to `libmpv`, or `None` for headless/non-Win32 hosts.
    fn child_hwnd(&self) -> Option<isize>;

    /// Atomically resizes the native child surface to match the parent client area.
    fn sync_bounds(&mut self, width: i32, height: i32) -> Result<(), OverlayError>;

    /// Moves and resizes the host window in screen coordinates.
    fn set_bounds(&mut self, rect: Rect) -> Result<(), OverlayError>;

    /// Applies corner rounding, always-on-top posture, and window-mode state.
    fn set_window_mode(&mut self, mode: WindowMode) -> Result<(), OverlayError>;

    /// Toggles `HWND_TOPMOST` vs `HWND_NOTOPMOST` without stealing focus (`SWP_NOACTIVATE`).
    fn set_always_on_top(&mut self, topmost: bool) -> Result<(), OverlayError>;

    /// Applies uniform window opacity (`15%..=100%`) as a clamped `u8` alpha.
    fn set_opacity(&mut self, opacity: f32) -> Result<(), OverlayError>;

    /// Current clamped `u8` alpha (`38..=255`).
    fn opacity_alpha(&self) -> u8;

    /// Current window mode.
    fn window_mode(&self) -> WindowMode;

    /// Whether the host window is currently always-on-top.
    fn is_topmost(&self) -> bool;
}

/// Cross-platform deterministic stub implementing [`OverlayHost`] for Linux,
/// macOS, and unit tests.
#[derive(Debug, Clone)]
pub struct NoopOverlayHost {
    child_hwnd: Option<isize>,
    bounds: Rect,
    window_mode: WindowMode,
    topmost: bool,
    opacity_alpha: u8,
    sync_count: u64,
}

impl Default for NoopOverlayHost {
    fn default() -> Self {
        Self::new(None)
    }
}

impl NoopOverlayHost {
    /// Creates a new no-op host with an optional synthetic child handle ID.
    pub fn new(child_hwnd: Option<isize>) -> Self {
        Self {
            child_hwnd,
            bounds: Rect::new(0, 0, 480, 270),
            window_mode: WindowMode::Overlay,
            topmost: true,
            opacity_alpha: 255,
            sync_count: 0,
        }
    }

    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    pub fn sync_count(&self) -> u64 {
        self.sync_count
    }
}

impl OverlayHost for NoopOverlayHost {
    fn child_hwnd(&self) -> Option<isize> {
        self.child_hwnd
    }

    fn sync_bounds(&mut self, width: i32, height: i32) -> Result<(), OverlayError> {
        self.bounds.width = width.max(1);
        self.bounds.height = height.max(1);
        self.sync_count += 1;
        Ok(())
    }

    fn set_bounds(&mut self, rect: Rect) -> Result<(), OverlayError> {
        self.bounds = Rect::new(rect.x, rect.y, rect.width.max(1), rect.height.max(1));
        self.sync_count += 1;
        Ok(())
    }

    fn set_window_mode(&mut self, mode: WindowMode) -> Result<(), OverlayError> {
        self.window_mode = mode;
        self.topmost = matches!(mode, WindowMode::Overlay | WindowMode::GameHook);
        Ok(())
    }

    fn set_always_on_top(&mut self, topmost: bool) -> Result<(), OverlayError> {
        self.topmost = topmost;
        Ok(())
    }

    fn set_opacity(&mut self, opacity: f32) -> Result<(), OverlayError> {
        self.opacity_alpha = opacity_to_alpha_u8(opacity);
        Ok(())
    }

    fn opacity_alpha(&self) -> u8 {
        self.opacity_alpha
    }

    fn window_mode(&self) -> WindowMode {
        self.window_mode
    }

    fn is_topmost(&self) -> bool {
        self.topmost
    }
}

/// Native Win32/DWM compositor host managing a `WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS`
/// child `HWND` layered beneath Tauri's transparent WebView2.
#[cfg(target_os = "windows")]
#[derive(Debug)]
pub struct Win32OverlayHost {
    parent_hwnd_raw: isize,
    mpv_child_hwnd_raw: isize,
    opacity_alpha: u8,
    window_mode: WindowMode,
    topmost: bool,
}

#[cfg(target_os = "windows")]
mod win32_impl {
    use core::ffi::c_void;
    use std::mem::size_of;
    use std::sync::OnceLock;

    use windows::core::{w, HRESULT, PCWSTR};
    use windows::Win32::Foundation::{
        BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
    };
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND,
        DWM_WINDOW_CORNER_PREFERENCE,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        BeginDeferWindowPos, CreateWindowExW, DefWindowProcW, DeferWindowPos, DestroyWindow,
        EndDeferWindowPos, GetClientRect, GetWindowLongPtrW, RegisterClassExW,
        SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, HDWP,
        HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOPMOST, LWA_ALPHA, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, WINDOW_EX_STYLE, WNDCLASSEXW, WNDCLASS_STYLES,
        WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_VISIBLE,
    };

    use super::{opacity_to_alpha_u8, OverlayHost, Win32OverlayHost, WindowMode};
    use crate::snap::Rect;
    use crate::OverlayError;

    const CHILD_CLASS_NAME: PCWSTR = w!("FloatPlayMpvChildHost");
    const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;

    static CLASS_REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();

    trait IntoWin32Result<T> {
        fn into_win32_result(self) -> windows::core::Result<T>;
    }

    impl IntoWin32Result<()> for windows::core::Result<()> {
        #[inline]
        fn into_win32_result(self) -> windows::core::Result<()> {
            self
        }
    }

    impl IntoWin32Result<()> for BOOL {
        #[inline]
        fn into_win32_result(self) -> windows::core::Result<()> {
            self.ok()
        }
    }

    impl IntoWin32Result<()> for HRESULT {
        #[inline]
        fn into_win32_result(self) -> windows::core::Result<()> {
            self.ok()
        }
    }

    impl IntoWin32Result<HDWP> for windows::core::Result<HDWP> {
        #[inline]
        fn into_win32_result(self) -> windows::core::Result<HDWP> {
            self
        }
    }

    impl IntoWin32Result<HDWP> for HDWP {
        #[inline]
        fn into_win32_result(self) -> windows::core::Result<HDWP> {
            if self == HDWP::default() {
                Err(windows::core::Error::from_win32())
            } else {
                Ok(self)
            }
        }
    }

    unsafe extern "system" fn child_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    fn ensure_child_class_registered(hinstance: HINSTANCE) -> Result<(), OverlayError> {
        let res = CLASS_REGISTERED.get_or_init(|| {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: WNDCLASS_STYLES(0),
                lpfnWndProc: Some(child_wnd_proc),
                hInstance: hinstance,
                lpszClassName: CHILD_CLASS_NAME,
                ..Default::default()
            };
            let atom = unsafe { RegisterClassExW(&wc) };
            if atom == 0 {
                let err = windows::core::Error::from_win32();
                if err.code().0 as u32 != (0x8007_0000 | ERROR_CLASS_ALREADY_EXISTS) {
                    return Err(err.message());
                }
            }
            Ok(())
        });

        match res {
            Ok(()) => Ok(()),
            Err(msg) => Err(OverlayError::Win32 {
                operation: "RegisterClassExW",
                code: 0,
                message: msg.clone(),
            }),
        }
    }

    impl Win32OverlayHost {
        /// Creates a `WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS` child `HWND`
        /// inside `parent_hwnd_raw` and positions it at the bottom of the child Z-order
        /// behind WebView2.
        pub fn attach_new_child(parent_hwnd_raw: isize) -> Result<Self, OverlayError> {
            if parent_hwnd_raw == 0 {
                return Err(OverlayError::InvalidHandle("parent HWND cannot be null"));
            }

            let parent_hwnd = HWND(parent_hwnd_raw as *mut c_void);
            let hmodule = unsafe { GetModuleHandleW(None) }
                .map_err(|e| OverlayError::win32("GetModuleHandleW", e))?;
            let hinstance = HINSTANCE::from(hmodule);
            ensure_child_class_registered(hinstance)?;

            let mut client = RECT::default();
            unsafe { GetClientRect(parent_hwnd, &mut client) }
                .into_win32_result()
                .map_err(|e| OverlayError::win32("GetClientRect", e))?;

            let width = (client.right - client.left).max(1);
            let height = (client.bottom - client.top).max(1);

            let child_hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    CHILD_CLASS_NAME,
                    w!("FloatPlayMpvSurface"),
                    WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
                    0,
                    0,
                    width,
                    height,
                    parent_hwnd,
                    None,
                    hinstance,
                    None,
                )
            }
            .map_err(|e| OverlayError::win32("CreateWindowExW", e))?;

            if child_hwnd == HWND::default() {
                return Err(OverlayError::win32_last_error("CreateWindowExW"));
            }

            // Place libmpv's surface at Z-bottom so the transparent WebView2 HUD stays on top.
            unsafe {
                SetWindowPos(
                    child_hwnd,
                    HWND_BOTTOM,
                    0,
                    0,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                )
            }
            .into_win32_result()
            .map_err(|e| OverlayError::win32("SetWindowPos(HWND_BOTTOM)", e))?;

            let mut host = Self {
                parent_hwnd_raw,
                mpv_child_hwnd_raw: child_hwnd.0 as isize,
                opacity_alpha: 255,
                window_mode: WindowMode::Overlay,
                topmost: true,
            };
            host.apply_corner_preference(WindowMode::Overlay);
            host.set_always_on_top(true)?;
            Ok(host)
        }

        /// Wraps an already-existing parent/child `HWND` pair without creating a new child.
        pub fn from_existing(
            parent_hwnd_raw: isize,
            mpv_child_hwnd_raw: isize,
        ) -> Result<Self, OverlayError> {
            if parent_hwnd_raw == 0 || mpv_child_hwnd_raw == 0 {
                return Err(OverlayError::InvalidHandle(
                    "parent and child HWNDs must be non-null",
                ));
            }
            Ok(Self {
                parent_hwnd_raw,
                mpv_child_hwnd_raw,
                opacity_alpha: 255,
                window_mode: WindowMode::Overlay,
                topmost: false,
            })
        }

        pub fn parent_hwnd_raw(&self) -> isize {
            self.parent_hwnd_raw
        }

        fn parent_hwnd(&self) -> HWND {
            HWND(self.parent_hwnd_raw as *mut c_void)
        }

        fn child_hwnd_win32(&self) -> HWND {
            HWND(self.mpv_child_hwnd_raw as *mut c_void)
        }

        /// Atomically resizes `mpv_child_hwnd` and an optional sibling WebView2 `HWND`
        /// inside the same parent via `BeginDeferWindowPos`/`DeferWindowPos`/`EndDeferWindowPos`.
        pub fn defer_resize_children(
            &mut self,
            width: i32,
            height: i32,
            hud_sibling_hwnd_raw: Option<isize>,
        ) -> Result<(), OverlayError> {
            let safe_w = width.max(1);
            let safe_h = height.max(1);
            let count = if hud_sibling_hwnd_raw.is_some() { 2 } else { 1 };

            let hdwp = unsafe { BeginDeferWindowPos(count) }
                .into_win32_result()
                .map_err(|e| OverlayError::win32("BeginDeferWindowPos", e))?;

            let hdwp = unsafe {
                DeferWindowPos(
                    hdwp,
                    self.child_hwnd_win32(),
                    HWND_BOTTOM,
                    0,
                    0,
                    safe_w,
                    safe_h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                )
            }
            .into_win32_result()
            .map_err(|e| OverlayError::win32("DeferWindowPos(mpv_child)", e))?;

            let hdwp = if let Some(hud_raw) = hud_sibling_hwnd_raw.filter(|&h| h != 0) {
                let hud_hwnd = HWND(hud_raw as *mut c_void);
                unsafe {
                    DeferWindowPos(
                        hdwp,
                        hud_hwnd,
                        None,
                        0,
                        0,
                        safe_w,
                        safe_h,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                }
                .into_win32_result()
                .map_err(|e| OverlayError::win32("DeferWindowPos(hud_sibling)", e))?
            } else {
                hdwp
            };

            unsafe { EndDeferWindowPos(hdwp) }
                .into_win32_result()
                .map_err(|e| OverlayError::win32("EndDeferWindowPos", e))?;

            Ok(())
        }

        fn apply_corner_preference(&self, mode: WindowMode) {
            let pref: DWM_WINDOW_CORNER_PREFERENCE = match mode {
                WindowMode::Overlay => DWMWCP_ROUND,
                WindowMode::Standard | WindowMode::Fullscreen | WindowMode::GameHook => {
                    DWMWCP_DONOTROUND
                }
            };

            let res = unsafe {
                DwmSetWindowAttribute(
                    self.parent_hwnd(),
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    (&pref as *const DWM_WINDOW_CORNER_PREFERENCE).cast::<c_void>(),
                    size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
                )
            }
            .into_win32_result();

            if let Err(err) = res {
                // Supported on Windows 11 (build 22000+); log and ignore on Windows 10.
                tracing::debug!(error = %err, ?mode, "DwmSetWindowAttribute corner preference skipped");
            }
        }
    }

    impl Drop for Win32OverlayHost {
        fn drop(&mut self) {
            if self.mpv_child_hwnd_raw != 0 {
                let _ = unsafe { DestroyWindow(self.child_hwnd_win32()) };
            }
        }
    }

    impl OverlayHost for Win32OverlayHost {
        fn child_hwnd(&self) -> Option<isize> {
            (self.mpv_child_hwnd_raw != 0).then_some(self.mpv_child_hwnd_raw)
        }

        fn sync_bounds(&mut self, width: i32, height: i32) -> Result<(), OverlayError> {
            self.defer_resize_children(width, height, None)
        }

        fn set_bounds(&mut self, rect: Rect) -> Result<(), OverlayError> {
            let safe_w = rect.width.max(1);
            let safe_h = rect.height.max(1);

            unsafe {
                SetWindowPos(
                    self.parent_hwnd(),
                    None,
                    rect.x,
                    rect.y,
                    safe_w,
                    safe_h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            }
            .into_win32_result()
            .map_err(|e| OverlayError::win32("SetWindowPos(bounds)", e))?;

            let mut client = RECT::default();
            unsafe { GetClientRect(self.parent_hwnd(), &mut client) }
                .into_win32_result()
                .map_err(|e| OverlayError::win32("GetClientRect", e))?;

            let child_w = (client.right - client.left).max(1);
            let child_h = (client.bottom - client.top).max(1);
            self.sync_bounds(child_w, child_h)
        }

        fn set_window_mode(&mut self, mode: WindowMode) -> Result<(), OverlayError> {
            self.window_mode = mode;
            self.apply_corner_preference(mode);
            let topmost = matches!(mode, WindowMode::Overlay | WindowMode::GameHook);
            self.set_always_on_top(topmost)
        }

        fn set_always_on_top(&mut self, topmost: bool) -> Result<(), OverlayError> {
            let insert_after = if topmost {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };

            unsafe {
                SetWindowPos(
                    self.parent_hwnd(),
                    insert_after,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
            }
            .into_win32_result()
            .map_err(|e| OverlayError::win32("SetWindowPos(topmost)", e))?;

            self.topmost = topmost;
            Ok(())
        }

        fn set_opacity(&mut self, opacity: f32) -> Result<(), OverlayError> {
            let alpha = opacity_to_alpha_u8(opacity);
            let parent = self.parent_hwnd();

            let ex_style = unsafe { GetWindowLongPtrW(parent, GWL_EXSTYLE) };
            let layered_bit = WS_EX_LAYERED.0 as isize;
            if (ex_style & layered_bit) == 0 {
                unsafe { SetWindowLongPtrW(parent, GWL_EXSTYLE, ex_style | layered_bit) };
            }

            unsafe { SetLayeredWindowAttributes(parent, COLORREF(0), alpha, LWA_ALPHA) }
                .into_win32_result()
                .map_err(|e| OverlayError::win32("SetLayeredWindowAttributes", e))?;

            self.opacity_alpha = alpha;
            Ok(())
        }

        fn opacity_alpha(&self) -> u8 {
            self.opacity_alpha
        }

        fn window_mode(&self) -> WindowMode {
            self.window_mode
        }

        fn is_topmost(&self) -> bool {
            self.topmost
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opacity_clamps_to_15_percent_floor_and_maps_u8_alpha() {
        assert_eq!(opacity_to_alpha_u8(0.0), 38);
        assert_eq!(opacity_to_alpha_u8(0.15), 38);
        assert_eq!(opacity_to_alpha_u8(0.5), 128);
        assert_eq!(opacity_to_alpha_u8(1.0), 255);
        assert_eq!(opacity_to_alpha_u8(1.5), 255);
        assert_eq!(opacity_to_alpha_u8(f32::NAN), 255);
    }

    #[test]
    fn noop_overlay_host_tracks_mode_topmost_opacity_and_bounds() {
        let mut host = NoopOverlayHost::new(Some(0x1234));
        assert_eq!(host.child_hwnd(), Some(0x1234));
        assert_eq!(host.window_mode(), WindowMode::Overlay);
        assert!(host.is_topmost());

        host.set_window_mode(WindowMode::Standard).unwrap();
        assert_eq!(host.window_mode(), WindowMode::Standard);
        assert!(!host.is_topmost());

        host.set_window_mode(WindowMode::Fullscreen).unwrap();
        assert!(!host.is_topmost());

        host.set_always_on_top(true).unwrap();
        assert!(host.is_topmost());

        host.set_opacity(0.05).unwrap();
        assert_eq!(host.opacity_alpha(), 38);

        host.sync_bounds(1280, 720).unwrap();
        assert_eq!(host.bounds().width, 1280);
        assert_eq!(host.bounds().height, 720);
        assert_eq!(host.sync_count(), 1);
    }
}
