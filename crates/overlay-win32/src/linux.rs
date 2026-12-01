//! Linux X11/XWayland overlay compositor (`LinuxX11OverlayHost`) and
//! cross-platform Linux display server detection helpers.

/// Active Linux display server detected from environment variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinuxDisplayServer {
    X11,
    Wayland,
    #[default]
    Unknown,
}

/// Detects the Linux display server from explicit environment variable values.
///
/// Precedence:
/// 1. `GDK_BACKEND` (`x11` or `wayland`)
/// 2. `XDG_SESSION_TYPE` (`x11` or `wayland`)
/// 3. `WAYLAND_DISPLAY` (non-empty => `Wayland`)
/// 4. `DISPLAY` (non-empty => `X11`)
pub fn detect_linux_display_server_from_env(
    gdk_backend: Option<&str>,
    xdg_session_type: Option<&str>,
    wayland_display: Option<&str>,
    display: Option<&str>,
) -> LinuxDisplayServer {
    if let Some(backend) = gdk_backend.map(str::trim).filter(|s| !s.is_empty()) {
        if backend.eq_ignore_ascii_case("x11") {
            return LinuxDisplayServer::X11;
        }
        if backend.eq_ignore_ascii_case("wayland") {
            return LinuxDisplayServer::Wayland;
        }
    }

    if let Some(session) = xdg_session_type.map(str::trim).filter(|s| !s.is_empty()) {
        if session.eq_ignore_ascii_case("x11") {
            return LinuxDisplayServer::X11;
        }
        if session.eq_ignore_ascii_case("wayland") {
            return LinuxDisplayServer::Wayland;
        }
    }

    if wayland_display
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
    {
        return LinuxDisplayServer::Wayland;
    }

    if display.map(str::trim).is_some_and(|s| !s.is_empty()) {
        return LinuxDisplayServer::X11;
    }

    LinuxDisplayServer::Unknown
}

/// Detects the active Linux display server from the current process environment.
pub fn detect_linux_display_server() -> LinuxDisplayServer {
    detect_linux_display_server_from_env(
        std::env::var("GDK_BACKEND").ok().as_deref(),
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
        std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
        std::env::var("DISPLAY").ok().as_deref(),
    )
}

#[cfg(target_os = "linux")]
mod linux_impl {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{
        AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt, CreateWindowAux,
        EventMask, PropMode, WindowClass,
    };
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;
    use x11rb::COPY_DEPTH_FROM_PARENT;

    use crate::compositor::{clamp_opacity, opacity_to_alpha_u8, OverlayHost, WindowMode};
    use crate::snap::Rect;
    use crate::OverlayError;

    /// Native Linux X11/XWayland compositor host managing a child X11 window
    /// parented to Tauri's GTK/X11 window XID for `libmpv` `wid` embedding.
    pub struct LinuxX11OverlayHost {
        conn: RustConnection,
        screen_root: u32,
        parent_xid: u32,
        child_xid: u32,
        opacity_alpha: u8,
        window_mode: WindowMode,
        topmost: bool,
    }

    impl std::fmt::Debug for LinuxX11OverlayHost {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("LinuxX11OverlayHost")
                .field("parent_xid", &self.parent_xid)
                .field("child_xid", &self.child_xid)
                .field("opacity_alpha", &self.opacity_alpha)
                .field("window_mode", &self.window_mode)
                .field("topmost", &self.topmost)
                .finish()
        }
    }

    fn x11_err(operation: &'static str, err: impl std::fmt::Display) -> OverlayError {
        OverlayError::Win32 {
            operation,
            code: 0,
            message: err.to_string(),
        }
    }

    impl LinuxX11OverlayHost {
        /// Creates a borderless X11 child window under `parent_xid_raw` for `libmpv`.
        pub fn attach_to_xid(parent_xid_raw: isize) -> Result<Self, OverlayError> {
            let parent_xid = u32::try_from(parent_xid_raw)
                .ok()
                .filter(|&id| id != 0)
                .ok_or(OverlayError::InvalidHandle(
                    "X11 parent XID must be non-zero",
                ))?;

            let (conn, screen_num) =
                x11rb::connect(None).map_err(|e| x11_err("x11rb::connect", e))?;
            let screen = &conn.setup().roots[screen_num];
            let screen_root = screen.root;
            let root_visual = screen.root_visual;
            let black_pixel = screen.black_pixel;

            let child_xid = conn
                .generate_id()
                .map_err(|e| x11_err("x11rb::generate_id", e))?;

            conn.create_window(
                COPY_DEPTH_FROM_PARENT,
                child_xid,
                parent_xid,
                0,
                0,
                480,
                270,
                0,
                WindowClass::INPUT_OUTPUT,
                root_visual,
                &CreateWindowAux::new().background_pixel(black_pixel),
            )
            .map_err(|e| x11_err("x11rb::create_window", e))?;

            conn.map_window(child_xid)
                .map_err(|e| x11_err("x11rb::map_window", e))?;
            conn.flush().map_err(|e| x11_err("x11rb::flush", e))?;

            let mut host = Self {
                conn,
                screen_root,
                parent_xid,
                child_xid,
                opacity_alpha: 255,
                window_mode: WindowMode::Overlay,
                topmost: true,
            };
            host.set_always_on_top(true)?;
            Ok(host)
        }

        fn intern_atom(&self, name: &[u8]) -> Result<u32, OverlayError> {
            let cookie = self
                .conn
                .intern_atom(false, name)
                .map_err(|e| x11_err("x11rb::intern_atom", e))?;
            let reply = cookie
                .reply()
                .map_err(|e| x11_err("x11rb::intern_atom_reply", e))?;
            Ok(reply.atom)
        }
    }

    impl Drop for LinuxX11OverlayHost {
        fn drop(&mut self) {
            let _ = self.conn.destroy_window(self.child_xid);
            let _ = self.conn.flush();
        }
    }

    impl OverlayHost for LinuxX11OverlayHost {
        fn child_hwnd(&self) -> Option<isize> {
            Some(self.child_xid as isize)
        }

        fn sync_bounds(&mut self, width: i32, height: i32) -> Result<(), OverlayError> {
            let aux = ConfigureWindowAux::new()
                .x(0)
                .y(0)
                .width(width.max(1) as u32)
                .height(height.max(1) as u32);
            self.conn
                .configure_window(self.child_xid, &aux)
                .map_err(|e| x11_err("x11rb::configure_window(child)", e))?;
            self.conn.flush().map_err(|e| x11_err("x11rb::flush", e))
        }

        fn set_bounds(&mut self, rect: Rect) -> Result<(), OverlayError> {
            let safe_w = rect.width.max(1);
            let safe_h = rect.height.max(1);
            let aux = ConfigureWindowAux::new()
                .x(rect.x)
                .y(rect.y)
                .width(safe_w as u32)
                .height(safe_h as u32);
            self.conn
                .configure_window(self.parent_xid, &aux)
                .map_err(|e| x11_err("x11rb::configure_window(parent)", e))?;
            self.sync_bounds(safe_w, safe_h)
        }

        fn set_window_mode(&mut self, mode: WindowMode) -> Result<(), OverlayError> {
            self.window_mode = mode;
            let topmost = matches!(mode, WindowMode::Overlay | WindowMode::GameHook);
            self.set_always_on_top(topmost)
        }

        fn set_always_on_top(&mut self, topmost: bool) -> Result<(), OverlayError> {
            let net_wm_state = self.intern_atom(b"_NET_WM_STATE")?;
            let net_wm_state_above = self.intern_atom(b"_NET_WM_STATE_ABOVE")?;
            let action = if topmost { 1 } else { 0 };
            let event = ClientMessageEvent::new(
                32,
                self.parent_xid,
                net_wm_state,
                [action, net_wm_state_above, 0, 1, 0],
            );
            self.conn
                .send_event(
                    false,
                    self.screen_root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    event,
                )
                .map_err(|e| x11_err("x11rb::send_event(_NET_WM_STATE_ABOVE)", e))?;
            self.conn.flush().map_err(|e| x11_err("x11rb::flush", e))?;
            self.topmost = topmost;
            Ok(())
        }

        fn set_opacity(&mut self, opacity: f32) -> Result<(), OverlayError> {
            let clamped = clamp_opacity(opacity);
            let alpha = opacity_to_alpha_u8(clamped);
            let cardinal = ((clamped as f64) * (u32::MAX as f64)).round() as u32;
            let net_wm_window_opacity = self.intern_atom(b"_NET_WM_WINDOW_OPACITY")?;
            self.conn
                .change_property32(
                    PropMode::REPLACE,
                    self.parent_xid,
                    net_wm_window_opacity,
                    AtomEnum::CARDINAL,
                    &[cardinal],
                )
                .map_err(|e| x11_err("x11rb::change_property32(_NET_WM_WINDOW_OPACITY)", e))?;
            self.conn.flush().map_err(|e| x11_err("x11rb::flush", e))?;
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

        fn set_visible(&mut self, visible: bool) -> Result<(), OverlayError> {
            if visible {
                self.conn
                    .map_window(self.child_xid)
                    .map_err(|e| x11_err("x11rb::map_window", e))?;
            } else {
                self.conn
                    .unmap_window(self.child_xid)
                    .map_err(|e| x11_err("x11rb::unmap_window", e))?;
            }
            self.conn.flush().map_err(|e| x11_err("x11rb::flush", e))
        }

        fn set_exclude_from_capture(&mut self, _excluded: bool) -> Result<(), OverlayError> {
            Err(OverlayError::UnsupportedPlatform(
                "Linux X11/Wayland does not support OS-level screen-capture exclusion",
            ))
        }

        fn set_screen_share_mode(&mut self, _enabled: bool) -> Result<(), OverlayError> {
            Err(OverlayError::UnsupportedPlatform(
                "Single-window screen-share mode is only applicable on Windows",
            ))
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux_impl::LinuxX11OverlayHost;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_linux_display_server_prefers_gdk_backend_then_session_then_display() {
        // Explicit GDK_BACKEND overrides WAYLAND_DISPLAY.
        assert_eq!(
            detect_linux_display_server_from_env(
                Some("x11"),
                Some("wayland"),
                Some("wayland-0"),
                Some(":0"),
            ),
            LinuxDisplayServer::X11
        );
        assert_eq!(
            detect_linux_display_server_from_env(Some("wayland"), Some("x11"), None, Some(":0"),),
            LinuxDisplayServer::Wayland
        );

        // XDG_SESSION_TYPE is checked when GDK_BACKEND is unset/unrecognized.
        assert_eq!(
            detect_linux_display_server_from_env(None, Some("x11"), None, None),
            LinuxDisplayServer::X11
        );
        assert_eq!(
            detect_linux_display_server_from_env(Some(""), Some("wayland"), None, Some(":0")),
            LinuxDisplayServer::Wayland
        );

        // Fallback to WAYLAND_DISPLAY then DISPLAY.
        assert_eq!(
            detect_linux_display_server_from_env(None, None, Some("wayland-0"), Some(":0")),
            LinuxDisplayServer::Wayland
        );
        assert_eq!(
            detect_linux_display_server_from_env(None, None, None, Some(":0")),
            LinuxDisplayServer::X11
        );
        assert_eq!(
            detect_linux_display_server_from_env(None, None, Some("  "), None),
            LinuxDisplayServer::Unknown
        );
    }
}
