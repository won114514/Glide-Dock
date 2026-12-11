//! Monitor work areas and dock placement.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, HMONITOR,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MONITORINFOEXW, MonitorFromPoint,
    MonitorFromWindow,
};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::core::PCWSTR;

/// A monitor work area in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkArea {
    /// Left edge.
    pub left: i32,
    /// Top edge.
    pub top: i32,
    /// Right edge.
    pub right: i32,
    /// Bottom edge.
    pub bottom: i32,
}

impl WorkArea {
    /// Width in pixels.
    #[must_use]
    pub fn width(self) -> i32 {
        self.right - self.left
    }

    /// Height in pixels.
    #[must_use]
    pub fn height(self) -> i32 {
        self.bottom - self.top
    }
}

/// Monitor work area plus DPI scale for a window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorMetrics {
    /// Work area (taskbar excluded).
    pub work: WorkArea,
    /// Full physical monitor rectangle (including taskbar).
    pub screen: WorkArea,
    /// DPI scale, e.g. `1.25` for 125%.
    pub dpi_scale: f32,
    /// Best-effort monitor refresh rate in hertz.
    pub refresh_hz: u32,
}

/// Reads the work area and DPI for the monitor containing `hwnd`.
#[must_use]
pub fn metrics_for_window(hwnd: HWND) -> MonitorMetrics {
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    metrics_for_monitor(monitor, Some(hwnd))
}

/// Reads the work area and DPI for the monitor containing `point`.
#[must_use]
pub fn metrics_for_point(point: POINT) -> MonitorMetrics {
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    metrics_for_monitor(monitor, None)
}

fn metrics_for_monitor(monitor: HMONITOR, hwnd: Option<HWND>) -> MonitorMetrics {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        rcMonitor: RECT::default(),
        rcWork: RECT::default(),
        dwFlags: 0,
    };
    let mut work = WorkArea {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    let mut screen = work;
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.0 != 0 {
        work = WorkArea {
            left: info.rcWork.left,
            top: info.rcWork.top,
            right: info.rcWork.right,
            bottom: info.rcWork.bottom,
        };
        screen = WorkArea {
            left: info.rcMonitor.left,
            top: info.rcMonitor.top,
            right: info.rcMonitor.right,
            bottom: info.rcMonitor.bottom,
        };
    }
    // A desktop-band window may keep its old window DPI after the monitor
    // scale changes. The custom layout runs in physical pixels, so read the
    // scale from the monitor itself and fall back to the window if needed.
    let mut dpi_x = 0;
    let mut dpi_y = 0;
    let measured = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let dpi = if measured.is_ok() && dpi_x != 0 {
        dpi_x
    } else if let Some(hwnd) = hwnd {
        unsafe { GetDpiForWindow(hwnd) }
    } else {
        96
    };
    let dpi_scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };
    MonitorMetrics {
        work,
        screen,
        dpi_scale,
        refresh_hz: monitor_refresh_hz(monitor).unwrap_or_else(composition_refresh_hz),
    }
}

/// Returns `true` when another monitor exists directly below `screen`.
#[must_use]
pub fn has_monitor_below(screen: WorkArea) -> bool {
    let probe = POINT {
        x: screen.left + screen.width() / 2,
        y: screen.bottom + 8,
    };
    !unsafe { MonitorFromPoint(probe, MONITOR_DEFAULTTONULL) }
        .0
        .is_null()
}

fn monitor_refresh_hz(monitor: HMONITOR) -> Option<u32> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if !unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) }.as_bool() {
        return None;
    }
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let ok = unsafe {
        EnumDisplaySettingsW(
            PCWSTR(info.szDevice.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
        )
    };
    // A frequency of zero or one represents the hardware default.
    (ok.as_bool() && mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency)
}

fn composition_refresh_hz() -> u32 {
    let mut timing = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..DWM_TIMING_INFO::default()
    };
    let ok = unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut timing) }.is_ok();
    if ok && timing.rateCompose.uiDenominator != 0 {
        let hz =
            f64::from(timing.rateCompose.uiNumerator) / f64::from(timing.rateCompose.uiDenominator);
        if hz.is_finite() && hz >= 20.0 {
            return hz.round() as u32;
        }
    }
    60
}

/// Reads the work area of the primary monitor.
#[must_use]
pub fn primary_work_area() -> WorkArea {
    let point = POINT { x: 0, y: 0 };
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        rcMonitor: RECT::default(),
        rcWork: RECT::default(),
        dwFlags: 0,
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.0 != 0 {
        WorkArea {
            left: info.rcWork.left,
            top: info.rcWork.top,
            right: info.rcWork.right,
            bottom: info.rcWork.bottom,
        }
    } else {
        WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        }
    }
}

/// Computes the bottom-centered window position for the dock.
#[must_use]
pub fn place_dock(
    work: WorkArea,
    window_width: u32,
    window_height: u32,
    edge_margin: f32,
    offset: f32,
) -> (i32, i32) {
    let width = window_width as i32;
    let height = window_height as i32;
    let centered = work.left + (work.width() - width) / 2;
    let x = centered + offset.round() as i32;
    let x = x.clamp(work.left, (work.right - width).max(work.left));
    let margin = edge_margin.round() as i32;
    let y = work.bottom - margin - height;
    (x, y)
}

/// Clamps a window rectangle into the work area.
#[cfg(test)]
#[must_use]
pub fn clamp_window(x: i32, y: i32, width: u32, height: u32, work: WorkArea) -> (i32, i32) {
    let width = width as i32;
    let height = height as i32;
    let max_x = (work.right - width).max(work.left);
    let max_y = (work.bottom - height).max(work.top);
    (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
}

/// Screen placement for a shadowed popup menu window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuPlacement {
    /// Window outer X coordinate (including transparent shadow margin).
    pub x: i32,
    /// Window outer Y coordinate (including transparent shadow margin).
    pub y: i32,
    /// `true` when the menu flipped below `anchor_bottom` due to top-edge space.
    pub flipped: bool,
}

/// Places a shadowed menu bubble cleanly inside `work`, aligning its visible
/// card (excluding transparent shadow margins) to the anchor and flipping below
/// when space above is insufficient.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn place_menu_bubble(
    anchor_x: i32,
    anchor_top: i32,
    anchor_bottom: i32,
    bubble_offset: (f32, f32),
    bubble_size: (f32, f32),
    work: WorkArea,
    edge_pad: f32,
) -> MenuPlacement {
    let pad = edge_pad.max(0.0).round() as i32;
    let bw = bubble_size.0.ceil().max(1.0) as i32;
    let bh = bubble_size.1.ceil().max(1.0) as i32;
    let off_x = bubble_offset.0.round() as i32;
    let off_y = bubble_offset.1.round() as i32;

    let safe_left = if work.width() > bw + 2 * pad {
        work.left + pad
    } else {
        work.left
    };
    let safe_right = if work.width() > bw + 2 * pad {
        work.right - pad
    } else {
        work.right
    };
    let safe_top = if work.height() > bh + 2 * pad {
        work.top + pad
    } else {
        work.top
    };
    let safe_bottom = if work.height() > bh + 2 * pad {
        work.bottom - pad
    } else {
        work.bottom
    };

    let ideal_left = anchor_x - bw / 2;
    let max_left = (safe_right - bw).max(safe_left);
    let bubble_left = ideal_left.clamp(safe_left, max_left);

    let above_top = anchor_top - bh;
    let below_top = anchor_bottom;
    let max_top = (safe_bottom - bh).max(safe_top);
    let (bubble_top, flipped) = if above_top >= safe_top {
        (above_top.min(max_top), false)
    } else if below_top + bh <= safe_bottom {
        (below_top.max(safe_top), true)
    } else if (anchor_top - safe_top) >= (safe_bottom - anchor_bottom) {
        (above_top.clamp(safe_top, max_top), false)
    } else {
        (below_top.clamp(safe_top, max_top), true)
    };

    MenuPlacement {
        x: bubble_left - off_x,
        y: bubble_top - off_y,
        flipped,
    }
}

/// Paces an animation loop to the DWM vertical refresh, falling back to a
/// high-resolution waitable timer when `DwmFlush` is unavailable or returns
/// immediately (for example in headless or RDP sessions).
pub struct VsyncPacer {
    timer: Option<HANDLE>,
    frame_period: Duration,
}

impl VsyncPacer {
    /// Creates a pacer aligned to the refresh rate of the monitor containing
    /// `hwnd`.
    #[must_use]
    pub fn for_window(hwnd: HWND) -> Self {
        let hz = metrics_for_window(hwnd).refresh_hz.clamp(30, 240);
        let frame_period = Duration::from_secs_f64(1.0 / f64::from(hz));
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .ok();
        Self {
            timer,
            frame_period,
        }
    }

    /// Blocks until the next DWM composition tick (or one display frame period).
    pub fn wait_next_frame(&self) {
        let start = Instant::now();
        let flushed = unsafe { DwmFlush() }.is_ok();
        let elapsed = start.elapsed();
        if flushed && elapsed >= Duration::from_millis(2) {
            return;
        }
        let remaining = self.frame_period.saturating_sub(elapsed);
        if remaining.is_zero() {
            return;
        }
        if let Some(timer) = self.timer {
            let due_time = -(remaining.as_nanos().div_ceil(100).max(1) as i64);
            if unsafe { SetWaitableTimer(timer, &due_time, 0, None, None, false) }.is_ok() {
                let _ = unsafe { WaitForSingleObject(timer, INFINITE) };
                return;
            }
        }
        std::thread::sleep(remaining);
    }
}

impl Drop for VsyncPacer {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.take() {
            unsafe {
                let _ = CloseHandle(timer);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work() -> WorkArea {
        WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        }
    }

    #[test]
    fn dock_is_horizontally_centered() {
        let (x, y) = place_dock(work(), 800, 120, 10.0, 0.0);
        assert_eq!(x, (1920 - 800) / 2);
        assert_eq!(y, 1040 - 10 - 120);
    }

    #[test]
    fn negative_offset_is_clamped() {
        let (x, _) = place_dock(work(), 800, 120, 10.0, -1000.0);
        assert_eq!(x, 0);
    }

    #[test]
    fn menu_window_clamps_inside_work_area() {
        let (x, y) = clamp_window(-50, -50, 200, 100, work());
        assert_eq!((x, y), (0, 0));
        let (x, y) = clamp_window(3000, 3000, 200, 100, work());
        assert_eq!((x, y), (1720, 940));
    }

    #[test]
    fn menu_bubble_aligns_visible_edges_and_flips_near_top() {
        // 22px shadow margin, 180x140 visible bubble, 8px edge pad.
        let placed = place_menu_bubble(10, 900, 960, (22.0, 22.0), (180.0, 140.0), work(), 8.0);
        // Visible bubble left should stop at work.left + 8 = 8, so window x = 8 - 22 = -14.
        assert_eq!(placed.x + 22, 8);
        assert!(!placed.flipped);
        assert_eq!(placed.y + 22 + 140, 900);

        // Near top edge: insufficient room above (anchor_top = 80), flips below anchor_bottom (120).
        let flipped = place_menu_bubble(500, 80, 120, (22.0, 22.0), (180.0, 140.0), work(), 8.0);
        assert!(flipped.flipped);
        assert_eq!(flipped.y + 22, 120);
    }
}
