// Monitor work-area lookup for window placement.
//
// The terminal viewport positions itself beside the dock panel on whichever
// side of the panel's monitor has more room. That needs the monitor's *work*
// rect (excludes the taskbar) in physical pixels — the same coordinate space
// `outer_position`/`outer_size` report, so placement math is DPI-correct
// without any scale-factor conversion.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, MonitorFromWindow, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};

/// A screen rectangle as `(x, y, width, height)` in physical pixels.
pub type PixelRect = (i32, i32, i32, i32);

/// Work area (taskbar excluded) of the monitor hosting `hwnd`, as
/// `(x, y, width, height)` in physical pixels. `None` if the lookup fails.
pub fn work_area_of(hwnd: isize) -> Option<PixelRect> {
    let h = HWND(hwnd as *mut core::ffi::c_void);
    work_area_of_monitor(unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) })
}

/// Work area of the monitor that holds most of the rect `(x, y, width,
/// height)`, or the nearest monitor when the rect is on none. Physical pixels.
/// Used for a rect that no window occupies yet: the position a window is being
/// dragged to, or a remembered position.
pub fn work_area_of_rect(x: i32, y: i32, w: i32, h: i32) -> Option<PixelRect> {
    monitor_of_rect(x, y, w, h).map(|(_, work)| work)
}

/// Full bounds and work area of the monitor that holds most of the rect
/// `(x, y, width, height)`, or of the nearest monitor when the rect is on
/// none. Both are `(x, y, width, height)` in physical pixels. The full bounds
/// include the taskbar.
pub fn monitor_of_rect(x: i32, y: i32, w: i32, h: i32) -> Option<(PixelRect, PixelRect)> {
    let r = RECT { left: x, top: y, right: x + w, bottom: y + h };
    monitor_info(unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST) })
}

fn work_area_of_monitor(mon: HMONITOR) -> Option<PixelRect> {
    monitor_info(mon).map(|(_, work)| work)
}

/// The full bounds and the work area of `mon`.
fn monitor_info(mon: HMONITOR) -> Option<(PixelRect, PixelRect)> {
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        rcMonitor: RECT::default(),
        rcWork: RECT::default(),
        dwFlags: 0,
    };
    if !unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool() {
        return None;
    }
    let xywh = |r: RECT| (r.left, r.top, r.right - r.left, r.bottom - r.top);
    Some((xywh(mi.rcMonitor), xywh(mi.rcWork)))
}

/// Visible bounds of `hwnd` as `(x, y, width, height)` in physical pixels.
/// These are the DWM extended frame bounds, which exclude the invisible
/// resize border. Tao keeps that border on our undecorated windows: at 150%
/// scaling it is 0 px at the top and about 9 to 11 px on the other sides, so
/// `outer_position`/`outer_size` do not match what the user sees. `None` if
/// the DWM query fails.
pub fn visible_bounds_of(hwnd: isize) -> Option<PixelRect> {
    let h = HWND(hwnd as *mut core::ffi::c_void);
    let mut r = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut core::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .ok()?;
    Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
}
