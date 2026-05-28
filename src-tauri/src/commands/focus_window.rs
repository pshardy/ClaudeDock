// `focus_window` — bring a session's hosting IDE window to the foreground.
//
// The frontend already holds each session's resolved HWND (it rides along in the
// emitted snapshot as `ide.hwnd`), so the click handler passes it straight back
// here instead of the backend re-resolving. We validate the handle still names a
// live window, restore it if minimized, then SetForegroundWindow.
//
// Phase 3 keeps this deliberately minimal. Windows' foreground lock means a raw
// SetForegroundWindow can be denied unless the caller recently handled input —
// which it just did (the user clicked our panel), so it generally succeeds here.
// The UIPI mitigation (AllowSetForegroundWindow / AttachThreadInput / elevated-
// IDE detection) is Phase 4; until then a denial is reported honestly.

/// Focus the IDE window hosting `session_id`. `hwnd` is the raw handle the
/// frontend received in the session snapshot. Returns a user-facing error string
/// when the window is gone or the OS refuses the foreground change.
#[tauri::command]
pub fn focus_window(session_id: String, hwnd: i64) -> Result<(), String> {
    focus_impl(&session_id, hwnd)
}

#[cfg(windows)]
fn focus_impl(session_id: &str, hwnd: i64) -> Result<(), String> {
    use crate::logging;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, IsWindow, SetForegroundWindow, ShowWindow, SW_RESTORE,
    };

    if hwnd == 0 {
        return Err("This session has no focusable window.".into());
    }
    let h = HWND(hwnd as *mut core::ffi::c_void);

    // SAFETY: pure Win32 calls on a handle we only read and foreground. An
    // invalid/stale handle is rejected by IsWindow before any other call.
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            logging::log(&format!(
                "FOCUS session={session_id} hwnd=0x{hwnd:X} -> stale (window gone)"
            ));
            return Err("That window no longer exists.".into());
        }
        if IsIconic(h).as_bool() {
            // Restore a minimized window first, else SetForegroundWindow only
            // flashes the taskbar button.
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let ok = SetForegroundWindow(h).as_bool();
        logging::log(&format!(
            "FOCUS session={session_id} hwnd=0x{hwnd:X} -> set_foreground={ok}"
        ));
        if ok {
            Ok(())
        } else {
            Err("Windows denied the focus change.".into())
        }
    }
}

#[cfg(not(windows))]
fn focus_impl(_session_id: &str, _hwnd: i64) -> Result<(), String> {
    Err("Window focus is only supported on Windows.".into())
}
