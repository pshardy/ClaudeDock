// Is a given window the foreground (active) window?
//
// Used to suppress notifications: if the IDE that hosts a session is already the
// window the user is looking at, a "needs input" toast is noise. Compares the
// session's cached IDE HWND against `GetForegroundWindow()`.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// True iff `hwnd` (a raw handle as `isize`) is the current foreground window.
/// A zero/invalid handle is never foreground.
pub fn is_foreground(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    // SAFETY: GetForegroundWindow takes no args and returns a borrowed handle we
    // only compare by value.
    let fg: HWND = unsafe { GetForegroundWindow() };
    fg.0 as isize == hwnd
}
