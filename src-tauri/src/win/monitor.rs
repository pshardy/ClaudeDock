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
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};

/// Work area (taskbar excluded) of the monitor hosting `hwnd`, as
/// `(x, y, width, height)` in physical pixels. `None` if the lookup fails.
pub fn work_area_of(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    let h = HWND(hwnd as *mut core::ffi::c_void);
    let mon = unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        rcMonitor: RECT::default(),
        rcWork: RECT::default(),
        dwFlags: 0,
    };
    if !unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool() {
        return None;
    }
    let w = mi.rcWork;
    Some((w.left, w.top, w.right - w.left, w.bottom - w.top))
}

/// Visible bounds of `hwnd` as `(x, y, width, height)` in physical pixels.
/// These are the DWM extended frame bounds, which exclude the invisible
/// resize border. Tao keeps that border on our undecorated windows: at 150%
/// scaling it is 0 px at the top and about 9 to 11 px on the other sides, so
/// `outer_position`/`outer_size` do not match what the user sees. `None` if
/// the DWM query fails.
pub fn visible_bounds_of(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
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
