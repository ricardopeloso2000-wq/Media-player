//! macOS AppKit/Cocoa overlay compositor (`MacOsOverlayHost`) managing a
//! layer-backed `NSView` positioned beneath Tauri's transparent `WKWebView`.

#![cfg(target_os = "macos")]

use core::ffi::c_void;

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSFloatingWindowLevel, NSNormalWindowLevel, NSView, NSWindow,
    NSWindowCollectionBehavior, NSWindowOrderingMode, NSWindowSharingType,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};

use crate::compositor::{clamp_opacity, opacity_to_alpha_u8, OverlayHost, WindowMode};
use crate::snap::Rect;
use crate::OverlayError;

/// Applies `NSWindow::setSharingType` (`NSWindowSharingNone` when `excluded` is
/// `true`, `NSWindowSharingReadOnly` otherwise) to an arbitrary raw `NSWindow*`.
pub fn apply_nswindow_sharing_type(
    ns_window_raw: isize,
    excluded: bool,
) -> Result<(), OverlayError> {
    if ns_window_raw == 0 {
        return Err(OverlayError::InvalidHandle(
            "NSWindow pointer cannot be null",
        ));
    }
    let _mtm = MainThreadMarker::new().ok_or(OverlayError::UnsupportedPlatform(
        "AppKit NSWindow operations must run on the macOS main thread",
    ))?;
    let window = unsafe { &*(ns_window_raw as *const NSWindow) };
    let sharing_type = if excluded {
        NSWindowSharingType::None
    } else {
        NSWindowSharingType::ReadOnly
    };
    window.setSharingType(sharing_type);
    Ok(())
}

/// Native macOS AppKit compositor host managing a layer-backed `NSView`
/// inserted below Tauri's transparent `WKWebView`.
#[derive(Debug)]
pub struct MacOsOverlayHost {
    ns_window_raw: isize,
    child_view_raw: isize,
    opacity_alpha: u8,
    window_mode: WindowMode,
    topmost: bool,
    exclude_from_capture: bool,
}

impl MacOsOverlayHost {
    /// Attaches a new layer-backed `NSView` to `ns_window_raw`'s `contentView`
    /// positioned below all existing subviews (including `WKWebView`).
    pub fn attach_to_nswindow(ns_window_raw: isize) -> Result<Self, OverlayError> {
        if ns_window_raw == 0 {
            return Err(OverlayError::InvalidHandle(
                "NSWindow pointer cannot be null",
            ));
        }
        let mtm = MainThreadMarker::new().ok_or(OverlayError::UnsupportedPlatform(
            "MacOsOverlayHost::attach_to_nswindow must run on the macOS main thread",
        ))?;

        let window = unsafe { &*(ns_window_raw as *const NSWindow) };
        let content_view = window
            .contentView()
            .ok_or(OverlayError::InvalidHandle("NSWindow has no contentView"))?;

        let bounds = content_view.bounds();
        let child_view = NSView::initWithFrame(NSView::alloc(mtm), bounds);
        child_view.setWantsLayer(true);
        child_view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );

        content_view.addSubview_positioned_relativeTo(
            &child_view,
            NSWindowOrderingMode::Below,
            None,
        );

        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary,
        );
        window.setLevel(NSFloatingWindowLevel);

        let child_view_raw = Retained::into_raw(child_view) as isize;
        Ok(Self {
            ns_window_raw,
            child_view_raw,
            opacity_alpha: 255,
            window_mode: WindowMode::Overlay,
            topmost: true,
            exclude_from_capture: false,
        })
    }

    fn window(&self) -> &NSWindow {
        unsafe { &*(self.ns_window_raw as *const NSWindow) }
    }

    fn child_view(&self) -> &NSView {
        unsafe { &*(self.child_view_raw as *const NSView) }
    }
}

impl Drop for MacOsOverlayHost {
    fn drop(&mut self) {
        if self.child_view_raw != 0 {
            if MainThreadMarker::new().is_some() {
                let retained = unsafe {
                    Retained::from_raw(self.child_view_raw as *mut c_void as *mut NSView)
                };
                if let Some(view) = retained {
                    view.removeFromSuperview();
                }
            }
            self.child_view_raw = 0;
        }
    }
}

impl OverlayHost for MacOsOverlayHost {
    fn child_hwnd(&self) -> Option<isize> {
        (self.child_view_raw != 0).then_some(self.child_view_raw)
    }

    fn sync_bounds(&mut self, width: i32, height: i32) -> Result<(), OverlayError> {
        let _mtm = MainThreadMarker::new().ok_or(OverlayError::UnsupportedPlatform(
            "NSView bounds update must run on the macOS main thread",
        ))?;
        let frame = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(width.max(1) as f64, height.max(1) as f64),
        );
        self.child_view().setFrame(frame);
        Ok(())
    }

    fn set_bounds(&mut self, rect: Rect) -> Result<(), OverlayError> {
        let _mtm = MainThreadMarker::new().ok_or(OverlayError::UnsupportedPlatform(
            "NSWindow bounds update must run on the macOS main thread",
        ))?;
        let safe_w = rect.width.max(1);
        let safe_h = rect.height.max(1);
        let frame = NSRect::new(
            NSPoint::new(rect.x as f64, rect.y as f64),
            NSSize::new(safe_w as f64, safe_h as f64),
        );
        self.window().setFrame_display(frame, true);
        self.sync_bounds(safe_w, safe_h)
    }

    fn set_window_mode(&mut self, mode: WindowMode) -> Result<(), OverlayError> {
        let _mtm = MainThreadMarker::new().ok_or(OverlayError::UnsupportedPlatform(
            "NSWindow mode update must run on the macOS main thread",
        ))?;
        self.window_mode = mode;
        let has_shadow = matches!(mode, WindowMode::Overlay | WindowMode::Standard);
        self.window().setHasShadow(has_shadow);
        let topmost = matches!(mode, WindowMode::Overlay | WindowMode::GameHook);
        self.set_always_on_top(topmost)
    }

    fn set_always_on_top(&mut self, topmost: bool) -> Result<(), OverlayError> {
        let _mtm = MainThreadMarker::new().ok_or(OverlayError::UnsupportedPlatform(
            "NSWindow level update must run on the macOS main thread",
        ))?;
        let level = if topmost {
            NSFloatingWindowLevel
        } else {
            NSNormalWindowLevel
        };
        self.window().setLevel(level);
        self.topmost = topmost;
        Ok(())
    }

    fn set_opacity(&mut self, opacity: f32) -> Result<(), OverlayError> {
        let _mtm = MainThreadMarker::new().ok_or(OverlayError::UnsupportedPlatform(
            "NSWindow alpha update must run on the macOS main thread",
        ))?;
        let clamped = clamp_opacity(opacity);
        self.window().setAlphaValue(clamped as f64);
        self.opacity_alpha = opacity_to_alpha_u8(clamped);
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
        let _mtm = MainThreadMarker::new().ok_or(OverlayError::UnsupportedPlatform(
            "NSView visibility update must run on the macOS main thread",
        ))?;
        self.child_view().setHidden(!visible);
        Ok(())
    }

    fn set_exclude_from_capture(&mut self, excluded: bool) -> Result<(), OverlayError> {
        apply_nswindow_sharing_type(self.ns_window_raw, excluded)?;
        self.exclude_from_capture = excluded;
        Ok(())
    }

    fn is_excluded_from_capture(&self) -> bool {
        self.exclude_from_capture
    }
}
