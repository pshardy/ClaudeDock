// Find the main top-level window of a process via EnumWindows.
//
// A single process can own several top-level windows (the real frame plus
// invisible/zero-title helper windows). We enumerate all of them, keep only the
// ones belonging to the target PID that are visible and have a non-empty title,
// and pick the longest title — the document/frame window rather than a tooltip
// or hidden message-only window.

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
};

struct Search {
    target_pid: u32,
    best: Option<(isize, String)>,
}

/// Return `(hwnd_as_isize, title)` of the target process's main window, or
/// `None` if it owns no visible titled top-level window.
pub fn main_window(pid: u32) -> Option<(isize, String)> {
    let mut search = Search {
        target_pid: pid,
        best: None,
    };
    unsafe {
        // EnumWindows runs `enum_proc` synchronously for every top-level window,
        // so the &mut borrow handed over as LPARAM is valid for the whole call.
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut search as *mut Search as isize));
    }
    search.best
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let search = &mut *(lparam.0 as *mut Search);

    let mut wpid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut wpid));
    if wpid != search.target_pid {
        return BOOL(1); // not ours — keep going
    }
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return BOOL(1);
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let got = GetWindowTextW(hwnd, &mut buf);
    if got <= 0 {
        return BOOL(1);
    }
    let title = String::from_utf16_lossy(&buf[..got as usize]);

    // Prefer the longest title — the main frame, not a helper window.
    let better = match &search.best {
        None => true,
        Some((_, best_title)) => title.len() > best_title.len(),
    };
    if better {
        search.best = Some((hwnd.0 as isize, title));
    }
    BOOL(1) // continue enumerating
}
