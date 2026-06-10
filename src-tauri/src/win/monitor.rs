// Monitor work-area lookup for window placement.
//
// The terminal viewport positions itself beside the dock panel on whichever
// side of the panel's monitor has more room. That needs the monitor's *work*
// rect (excludes the taskbar) in physical pixels — the same coordinate space
// `outer_position`/`outer_size` report, so placement math is DPI-correct
// without any scale-factor conversion.

use windows::Win32::Foundation::{HWND, RECT};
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
