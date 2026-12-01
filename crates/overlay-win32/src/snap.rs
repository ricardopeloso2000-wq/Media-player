//! DPI-aware monitor work-area and magnetic snapping geometry.
//!
//! All geometry types and snap calculations are platform-independent so unit
//! tests run on Linux, macOS, and Windows CI. Live monitor enumeration is gated
//! under `#[cfg(target_os = "windows")]`.

use serde::{Deserialize, Serialize};

use crate::OverlayError;

/// Default reference DPI on Windows (100% scale).
pub const BASE_DPI: u32 = 96;

/// Default magnetic snap threshold in logical pixels (96 DPI).
pub const DEFAULT_SNAP_THRESHOLD_PX: i32 = 20;

/// Default minimum margin kept from monitor work-area borders in logical pixels.
pub const DEFAULT_SCREEN_MARGIN_PX: i32 = 16;

/// Default width of the side-anchored Popover Inspector window in logical pixels.
pub const DEFAULT_INSPECTOR_WIDTH_PX: i32 = 340;

/// Default height of the side-anchored Popover Inspector window in logical pixels.
pub const DEFAULT_INSPECTOR_HEIGHT_PX: i32 = 440;

/// Default horizontal gap between the overlay window and the Popover Inspector.
pub const DEFAULT_INSPECTOR_GAP_PX: i32 = 8;

/// Axis-aligned rectangle in screen/virtual-desktop pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    /// Creates a new rectangle, clamping negative width/height to zero.
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width: if width < 0 { 0 } else { width },
            height: if height < 0 { 0 } else { height },
        }
    }

    /// Creates a rectangle from left/top/right/bottom bounds.
    pub const fn from_ltrb(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        let width = right.saturating_sub(left);
        let height = bottom.saturating_sub(top);
        Self::new(left, top, width, height)
    }

    pub const fn left(self) -> i32 {
        self.x
    }

    pub const fn top(self) -> i32 {
        self.y
    }

    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.width)
    }

    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.height)
    }

    pub const fn center_x(self) -> i32 {
        self.x.saturating_add(self.width / 2)
    }

    pub const fn center_y(self) -> i32 {
        self.y.saturating_add(self.height / 2)
    }

    pub fn area(self) -> i64 {
        i64::from(self.width.max(0)) * i64::from(self.height.max(0))
    }

    pub fn contains_point(self, px: i32, py: i32) -> bool {
        px >= self.left() && px < self.right() && py >= self.top() && py < self.bottom()
    }

    pub fn intersection_area(self, other: Self) -> i64 {
        let left = self.left().max(other.left());
        let top = self.top().max(other.top());
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right <= left || bottom <= top {
            0
        } else {
            i64::from(right - left) * i64::from(bottom - top)
        }
    }
}

/// Monitor work-area and DPI metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorWorkArea {
    pub id: String,
    pub work_area: Rect,
    pub monitor_area: Rect,
    pub dpi: u32,
    pub scale_factor: f64,
    pub is_primary: bool,
}

impl MonitorWorkArea {
    /// Constructs a monitor description from a work-area rectangle and DPI.
    pub fn from_work_area(work_area: Rect, dpi: u32, is_primary: bool) -> Self {
        let safe_dpi = dpi.max(1);
        Self {
            id: if is_primary {
                "primary".to_string()
            } else {
                "secondary".to_string()
            },
            work_area,
            monitor_area: work_area,
            dpi: safe_dpi,
            scale_factor: f64::from(safe_dpi) / f64::from(BASE_DPI),
            is_primary,
        }
    }

    /// Fallback 1920x1080 primary monitor at 96 DPI (100% scale).
    pub fn default_primary() -> Self {
        let rect = Rect::new(0, 0, 1920, 1040);
        let mut m = Self::from_work_area(rect, BASE_DPI, true);
        m.monitor_area = Rect::new(0, 0, 1920, 1080);
        m
    }
}

/// Magnetic snap edge or corner matched during overlay positioning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnapEdge {
    None,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Configuration for magnetic snapping and inspector placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapConfig {
    pub threshold_px: i32,
    pub margin_px: i32,
    pub inspector_width: i32,
    pub inspector_height: i32,
    pub inspector_gap_px: i32,
}

impl Default for SnapConfig {
    fn default() -> Self {
        Self {
            threshold_px: DEFAULT_SNAP_THRESHOLD_PX,
            margin_px: DEFAULT_SCREEN_MARGIN_PX,
            inspector_width: DEFAULT_INSPECTOR_WIDTH_PX,
            inspector_height: DEFAULT_INSPECTOR_HEIGHT_PX,
            inspector_gap_px: DEFAULT_INSPECTOR_GAP_PX,
        }
    }
}

/// Result of snapping an overlay window to the nearest monitor work area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapResult {
    pub bounds: Rect,
    pub snapped_edge: SnapEdge,
    pub monitor_index: usize,
}

/// Side of the overlay window chosen for anchoring the Popover Inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InspectorSide {
    Left,
    Right,
}

/// Computed bounds and side for the Popover Inspector window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectorPlacement {
    pub bounds: Rect,
    pub side: InspectorSide,
    pub monitor_index: usize,
}

/// Scales a logical pixel measurement (authored at 96 DPI) to physical pixels
/// for the given monitor DPI.
pub fn scale_px_for_dpi(logical_px: i32, dpi: u32) -> i32 {
    let safe_dpi = dpi.max(1);
    ((f64::from(logical_px) * f64::from(safe_dpi)) / f64::from(BASE_DPI)).round() as i32
}

fn squared_distance_to_rect(px: i32, py: i32, rect: Rect) -> i64 {
    let dx = if px < rect.left() {
        i64::from(rect.left() - px)
    } else if px > rect.right() {
        i64::from(px - rect.right())
    } else {
        0
    };
    let dy = if py < rect.top() {
        i64::from(rect.top() - py)
    } else if py > rect.bottom() {
        i64::from(py - rect.bottom())
    } else {
        0
    };
    dx * dx + dy * dy
}

/// Selects the target monitor for `window` using largest intersection area,
/// falling back to the closest monitor work area if disjoint.
pub fn select_target_monitor(
    window: Rect,
    monitors: &[MonitorWorkArea],
) -> Option<(usize, &MonitorWorkArea)> {
    if monitors.is_empty() {
        return None;
    }

    let mut best_overlap_idx = None;
    let mut best_overlap_area = 0_i64;
    for (idx, monitor) in monitors.iter().enumerate() {
        let area = window.intersection_area(monitor.work_area);
        if area > best_overlap_area {
            best_overlap_area = area;
            best_overlap_idx = Some(idx);
        }
    }

    if let Some(idx) = best_overlap_idx {
        return Some((idx, &monitors[idx]));
    }

    let cx = window.center_x();
    let cy = window.center_y();
    let mut best_dist_idx = 0_usize;
    let mut best_dist = i64::MAX;
    for (idx, monitor) in monitors.iter().enumerate() {
        let dist = squared_distance_to_rect(cx, cy, monitor.work_area);
        if dist < best_dist {
            best_dist = dist;
            best_dist_idx = idx;
        }
    }
    Some((best_dist_idx, &monitors[best_dist_idx]))
}

/// Applies DPI-aware magnetic edge/corner snapping and border margin clamping
/// to `window` against `monitors`.
pub fn snap_window_to_monitors(
    window: Rect,
    monitors: &[MonitorWorkArea],
    config: &SnapConfig,
) -> SnapResult {
    let fallback = MonitorWorkArea::default_primary();
    let (monitor_index, monitor) = match select_target_monitor(window, monitors) {
        Some(found) => found,
        None => (0, &fallback),
    };

    let work = monitor.work_area;
    let threshold = scale_px_for_dpi(config.threshold_px.max(0), monitor.dpi);
    let raw_margin = scale_px_for_dpi(config.margin_px.max(0), monitor.dpi);

    // Ensure margin never collapses the available region when work area is tiny.
    let margin_x = raw_margin.min((work.width - 1).max(0) / 2);
    let margin_y = raw_margin.min((work.height - 1).max(0) / 2);

    let safe_left = work.left() + margin_x;
    let safe_top = work.top() + margin_y;
    let safe_right = work.right() - margin_x;
    let safe_bottom = work.bottom() - margin_y;

    let safe_width = (safe_right - safe_left).max(1);
    let safe_height = (safe_bottom - safe_top).max(1);

    let width = window.width.clamp(1, safe_width);
    let height = window.height.clamp(1, safe_height);

    let max_x = (safe_right - width).max(safe_left);
    let max_y = (safe_bottom - height).max(safe_top);

    let mut x = window.x.clamp(safe_left, max_x);
    let mut y = window.y.clamp(safe_top, max_y);

    let dist_left = (x - safe_left).abs();
    let dist_right = (safe_right - (x + width)).abs();
    let snap_left = dist_left <= threshold;
    let snap_right = dist_right <= threshold;

    let snapped_h = if snap_left && (!snap_right || dist_left <= dist_right) {
        x = safe_left;
        Some(false)
    } else if snap_right {
        x = max_x;
        Some(true)
    } else {
        None
    };

    let dist_top = (y - safe_top).abs();
    let dist_bottom = (safe_bottom - (y + height)).abs();
    let snap_top = dist_top <= threshold;
    let snap_bottom = dist_bottom <= threshold;

    let snapped_v = if snap_top && (!snap_bottom || dist_top <= dist_bottom) {
        y = safe_top;
        Some(false)
    } else if snap_bottom {
        y = max_y;
        Some(true)
    } else {
        None
    };

    let snapped_edge = match (snapped_h, snapped_v) {
        (Some(false), Some(false)) => SnapEdge::TopLeft,
        (Some(true), Some(false)) => SnapEdge::TopRight,
        (Some(false), Some(true)) => SnapEdge::BottomLeft,
        (Some(true), Some(true)) => SnapEdge::BottomRight,
        (Some(false), None) => SnapEdge::Left,
        (Some(true), None) => SnapEdge::Right,
        (None, Some(false)) => SnapEdge::Top,
        (None, Some(true)) => SnapEdge::Bottom,
        (None, None) => SnapEdge::None,
    };

    SnapResult {
        bounds: Rect::new(x, y, width, height),
        snapped_edge,
        monitor_index,
    }
}

/// Computes side-anchored Popover Inspector bounds (`340x440` at 96 DPI) beside
/// `overlay`, choosing right vs left and clamping vertically/horizontally so it
/// never clips outside the active monitor's work area.
pub fn compute_inspector_bounds(
    overlay: Rect,
    monitors: &[MonitorWorkArea],
    config: &SnapConfig,
) -> InspectorPlacement {
    let fallback = MonitorWorkArea::default_primary();
    let (monitor_index, monitor) = match select_target_monitor(overlay, monitors) {
        Some(found) => found,
        None => (0, &fallback),
    };

    let work = monitor.work_area;
    let raw_margin = scale_px_for_dpi(config.margin_px.max(0), monitor.dpi);
    let margin_x = raw_margin.min((work.width - 1).max(0) / 2);
    let margin_y = raw_margin.min((work.height - 1).max(0) / 2);

    let safe_left = work.left() + margin_x;
    let safe_top = work.top() + margin_y;
    let safe_right = work.right() - margin_x;
    let safe_bottom = work.bottom() - margin_y;

    let safe_width = (safe_right - safe_left).max(1);
    let safe_height = (safe_bottom - safe_top).max(1);

    let insp_w = scale_px_for_dpi(config.inspector_width.max(1), monitor.dpi).min(safe_width);
    let insp_h = scale_px_for_dpi(config.inspector_height.max(1), monitor.dpi).min(safe_height);
    let gap = scale_px_for_dpi(config.inspector_gap_px.max(0), monitor.dpi);

    let right_x = overlay.right() + gap;
    let left_x = overlay.left() - gap - insp_w;

    let fits_right = right_x + insp_w <= safe_right;
    let fits_left = left_x >= safe_left;

    let (side, raw_x) = if fits_right {
        (InspectorSide::Right, right_x)
    } else if fits_left {
        (InspectorSide::Left, left_x)
    } else {
        let space_right = safe_right - overlay.right();
        let space_left = overlay.left() - safe_left;
        if space_right >= space_left {
            (InspectorSide::Right, right_x)
        } else {
            (InspectorSide::Left, left_x)
        }
    };

    let max_x = (safe_right - insp_w).max(safe_left);
    let max_y = (safe_bottom - insp_h).max(safe_top);
    let clamped_x = raw_x.clamp(safe_left, max_x);
    let clamped_y = overlay.top().clamp(safe_top, max_y);

    InspectorPlacement {
        bounds: Rect::new(clamped_x, clamped_y, insp_w, insp_h),
        side,
        monitor_index,
    }
}

/// Enumerates all active display monitors and their DPI-aware work areas.
#[cfg(target_os = "windows")]
pub fn enumerate_monitors() -> Result<Vec<MonitorWorkArea>, OverlayError> {
    use std::mem::size_of;
    use windows::Win32::Foundation::{BOOL, LPARAM, RECT, TRUE};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    unsafe extern "system" fn enum_monitor_proc(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _lprc: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let out = &mut *(lparam.0 as *mut Vec<MonitorWorkArea>);
        if let Some(area) = query_monitor_work_area(hmonitor) {
            out.push(area);
        }
        TRUE
    }

    pub(crate) unsafe fn query_monitor_work_area(hmonitor: HMONITOR) -> Option<MonitorWorkArea> {
        let mut info = MONITORINFOEXW {
            monitorInfo: MONITORINFO {
                cbSize: size_of::<MONITORINFOEXW>() as u32,
                ..Default::default()
            },
            ..Default::default()
        };

        if !GetMonitorInfoW(hmonitor, &mut info.monitorInfo).as_bool() {
            return None;
        }

        let mut dpi_x = BASE_DPI;
        let mut dpi_y = BASE_DPI;
        let dpi_res = GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let effective_dpi = if dpi_res.is_ok() && dpi_x > 0 {
            dpi_x
        } else {
            BASE_DPI
        };

        let dev_len = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        let id = String::from_utf16_lossy(&info.szDevice[..dev_len]);

        let rc_work = info.monitorInfo.rcWork;
        let rc_mon = info.monitorInfo.rcMonitor;
        let is_primary = (info.monitorInfo.dwFlags & 1) != 0;

        Some(MonitorWorkArea {
            id,
            work_area: Rect::from_ltrb(rc_work.left, rc_work.top, rc_work.right, rc_work.bottom),
            monitor_area: Rect::from_ltrb(rc_mon.left, rc_mon.top, rc_mon.right, rc_mon.bottom),
            dpi: effective_dpi,
            scale_factor: f64::from(effective_dpi) / f64::from(BASE_DPI),
            is_primary,
        })
    }

    let mut monitors: Vec<MonitorWorkArea> = Vec::new();
    let ptr = (&mut monitors as *mut Vec<MonitorWorkArea>) as isize;
    let ok = unsafe { EnumDisplayMonitors(None, None, Some(enum_monitor_proc), LPARAM(ptr)) };
    if !ok.as_bool() {
        return Err(OverlayError::win32_last_error("EnumDisplayMonitors"));
    }

    if monitors.is_empty() {
        monitors.push(MonitorWorkArea::default_primary());
    }
    Ok(monitors)
}

/// Non-Windows stub for monitor enumeration.
#[cfg(not(target_os = "windows"))]
pub fn enumerate_monitors() -> Result<Vec<MonitorWorkArea>, OverlayError> {
    Err(OverlayError::UnsupportedPlatform(
        "Win32 monitor enumeration is only available on Windows",
    ))
}

/// Queries the monitor work area nearest to the provided raw `HWND`.
#[cfg(target_os = "windows")]
pub fn monitor_for_hwnd(hwnd_raw: isize) -> Result<MonitorWorkArea, OverlayError> {
    use core::ffi::c_void;
    use std::mem::size_of;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    if hwnd_raw == 0 {
        return Err(OverlayError::InvalidHandle("parent HWND cannot be null"));
    }

    let hwnd = HWND(hwnd_raw as *mut c_void);
    let hmonitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if hmonitor == windows::Win32::Graphics::Gdi::HMONITOR::default() {
        return Err(OverlayError::win32_last_error("MonitorFromWindow"));
    }

    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(hmonitor, &mut info.monitorInfo).as_bool() } {
        return Err(OverlayError::win32_last_error("GetMonitorInfoW"));
    }

    let mut dpi_x = BASE_DPI;
    let mut dpi_y = BASE_DPI;
    let dpi_res = unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let effective_dpi = if dpi_res.is_ok() && dpi_x > 0 {
        dpi_x
    } else {
        BASE_DPI
    };

    let dev_len = info
        .szDevice
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.szDevice.len());
    let id = String::from_utf16_lossy(&info.szDevice[..dev_len]);

    let rc_work = info.monitorInfo.rcWork;
    let rc_mon = info.monitorInfo.rcMonitor;

    Ok(MonitorWorkArea {
        id,
        work_area: Rect::from_ltrb(rc_work.left, rc_work.top, rc_work.right, rc_work.bottom),
        monitor_area: Rect::from_ltrb(rc_mon.left, rc_mon.top, rc_mon.right, rc_mon.bottom),
        dpi: effective_dpi,
        scale_factor: f64::from(effective_dpi) / f64::from(BASE_DPI),
        is_primary: (info.monitorInfo.dwFlags & 1) != 0,
    })
}

/// Non-Windows stub for querying the monitor nearest to an `HWND`.
#[cfg(not(target_os = "windows"))]
pub fn monitor_for_hwnd(_hwnd_raw: isize) -> Result<MonitorWorkArea, OverlayError> {
    Err(OverlayError::UnsupportedPlatform(
        "Win32 monitor_for_hwnd is only available on Windows",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn single_1080p_monitor() -> Vec<MonitorWorkArea> {
        vec![MonitorWorkArea::from_work_area(
            Rect::new(0, 0, 1920, 1040),
            96,
            true,
        )]
    }

    #[test]
    fn corner_snaps_enforce_16px_margin_at_96_dpi() {
        let monitors = single_1080p_monitor();
        let cfg = SnapConfig::default();

        // Top-left within 20px of (16, 16)
        let tl = snap_window_to_monitors(Rect::new(28, 30, 480, 270), &monitors, &cfg);
        assert_eq!(tl.snapped_edge, SnapEdge::TopLeft);
        assert_eq!(tl.bounds, Rect::new(16, 16, 480, 270));

        // Top-right within 20px of (1920 - 16 - 480 = 1424, 16)
        let tr = snap_window_to_monitors(Rect::new(1410, 20, 480, 270), &monitors, &cfg);
        assert_eq!(tr.snapped_edge, SnapEdge::TopRight);
        assert_eq!(tr.bounds, Rect::new(1424, 16, 480, 270));

        // Bottom-left within 20px of (16, 1040 - 16 - 270 = 754)
        let bl = snap_window_to_monitors(Rect::new(5, 742, 480, 270), &monitors, &cfg);
        assert_eq!(bl.snapped_edge, SnapEdge::BottomLeft);
        assert_eq!(bl.bounds, Rect::new(16, 754, 480, 270));

        // Bottom-right within 20px of (1424, 754)
        let br = snap_window_to_monitors(Rect::new(1440, 770, 480, 270), &monitors, &cfg);
        assert_eq!(br.snapped_edge, SnapEdge::BottomRight);
        assert_eq!(br.bounds, Rect::new(1424, 754, 480, 270));
    }

    #[test]
    fn edge_snaps_and_free_positions_work() {
        let monitors = single_1080p_monitor();
        let cfg = SnapConfig::default();

        // Left edge only
        let left = snap_window_to_monitors(Rect::new(34, 300, 480, 270), &monitors, &cfg);
        assert_eq!(left.snapped_edge, SnapEdge::Left);
        assert_eq!(left.bounds, Rect::new(16, 300, 480, 270));

        // Right edge only
        let right = snap_window_to_monitors(Rect::new(1408, 300, 480, 270), &monitors, &cfg);
        assert_eq!(right.snapped_edge, SnapEdge::Right);
        assert_eq!(right.bounds, Rect::new(1424, 300, 480, 270));

        // Top edge only
        let top = snap_window_to_monitors(Rect::new(600, 35, 480, 270), &monitors, &cfg);
        assert_eq!(top.snapped_edge, SnapEdge::Top);
        assert_eq!(top.bounds, Rect::new(600, 16, 480, 270));

        // Bottom edge only
        let bottom = snap_window_to_monitors(Rect::new(600, 740, 480, 270), &monitors, &cfg);
        assert_eq!(bottom.snapped_edge, SnapEdge::Bottom);
        assert_eq!(bottom.bounds, Rect::new(600, 754, 480, 270));

        // Center (beyond 20px threshold)
        let free = snap_window_to_monitors(Rect::new(500, 300, 480, 270), &monitors, &cfg);
        assert_eq!(free.snapped_edge, SnapEdge::None);
        assert_eq!(free.bounds, Rect::new(500, 300, 480, 270));
    }

    #[test]
    fn dpi_scales_threshold_and_margin() {
        // 192 DPI = 2.0x scale => 20px -> 40px threshold, 16px -> 32px margin
        let monitors = vec![MonitorWorkArea::from_work_area(
            Rect::new(0, 0, 3840, 2100),
            192,
            true,
        )];
        let cfg = SnapConfig::default();

        // 70 - 32 = 38 <= 40 => snaps to (32, 32)
        let snapped = snap_window_to_monitors(Rect::new(70, 68, 960, 540), &monitors, &cfg);
        assert_eq!(snapped.snapped_edge, SnapEdge::TopLeft);
        assert_eq!(snapped.bounds, Rect::new(32, 32, 960, 540));

        // 80 - 32 = 48 > 40 => does not snap
        let unsnapped = snap_window_to_monitors(Rect::new(80, 300, 960, 540), &monitors, &cfg);
        assert_eq!(unsnapped.snapped_edge, SnapEdge::None);
        assert_eq!(unsnapped.bounds, Rect::new(80, 300, 960, 540));
    }

    #[test]
    fn multi_monitor_selection_and_clamping() {
        let monitors = vec![
            MonitorWorkArea::from_work_area(Rect::new(0, 0, 1920, 1040), 96, true),
            MonitorWorkArea::from_work_area(Rect::new(-1920, 0, 1920, 1080), 96, false),
        ];
        let cfg = SnapConfig::default();

        // Window mostly on left secondary monitor, pushed past its left border
        let res = snap_window_to_monitors(Rect::new(-1950, -20, 480, 270), &monitors, &cfg);
        assert_eq!(res.monitor_index, 1);
        assert_eq!(res.snapped_edge, SnapEdge::TopLeft);
        assert_eq!(res.bounds, Rect::new(-1904, 16, 480, 270));
    }

    #[test]
    fn inspector_placement_chooses_right_or_left_and_clamps_vertically() {
        let monitors = single_1080p_monitor();
        let cfg = SnapConfig::default();

        // Overlay on the left -> Inspector fits on the right
        let right = compute_inspector_bounds(Rect::new(100, 200, 480, 270), &monitors, &cfg);
        assert_eq!(right.side, InspectorSide::Right);
        assert_eq!(right.bounds, Rect::new(588, 200, 340, 440));

        // Overlay near right border -> Inspector flips to the left
        let left = compute_inspector_bounds(Rect::new(1424, 200, 480, 270), &monitors, &cfg);
        assert_eq!(left.side, InspectorSide::Left);
        assert_eq!(left.bounds, Rect::new(1076, 200, 340, 440));

        // Overlay near bottom-right corner -> Inspector flips left AND clamps y so bottom <= 1040 - 16 = 1024
        let clamped_bottom =
            compute_inspector_bounds(Rect::new(1424, 754, 480, 270), &monitors, &cfg);
        assert_eq!(clamped_bottom.side, InspectorSide::Left);
        assert_eq!(clamped_bottom.bounds.width, 340);
        assert_eq!(clamped_bottom.bounds.height, 440);
        assert_eq!(clamped_bottom.bounds.y, 1040 - 16 - 440);
        assert!(clamped_bottom.bounds.bottom() <= 1040 - 16);
        assert!(clamped_bottom.bounds.top() >= 16);
    }
}
