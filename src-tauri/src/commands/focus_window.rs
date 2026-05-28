// `focus_window` — bring a session's hosting IDE window to the foreground.
//
// The command takes only `session_id`. It resolves the *current* window from the
// shared session registry (the actor's read-only mirror) rather than trusting a
// handle from the frontend — so a window that closed and had its HWND recycled
// to another process can't trick us into focusing a stranger's window: we both
// re-read the live handle and verify it still belongs to the IDE process we
// resolved it from (GetWindowThreadProcessId == ide.pid).
//
// Phase 4 keeps the foreground call itself minimal. Windows' foreground lock
// means a raw SetForegroundWindow can be denied unless the caller recently
// handled input — which it just did (the user clicked our panel), so it
// generally succeeds. The deeper UIPI mitigation (AllowSetForegroundWindow /
// AttachThreadInput / elevated-IDE detection) is the next Phase 4 task.

use crate::state::SessionRegistry;
use tauri::State;

/// Focus the IDE window hosting `session_id`. Returns a user-facing error string
/// when the session has no window, the window is gone, the handle no longer
/// belongs to the session, or the OS refuses the foreground change.
#[tauri::command]
pub fn focus_window(session_id: String, registry: State<'_, SessionRegistry>) -> Result<(), String> {
    // Resolve the current IDE window for this session, server-side.
    let ide = {
        let guard = registry.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .iter()
            .find(|s| s.session_id == session_id)
            .and_then(|s| s.ide.clone())
    };
    let Some(ide) = ide else {
        return Err("This session has no focusable window.".into());
    };
    focus_impl(&session_id, ide.hwnd, ide.pid)
}

#[cfg(windows)]
fn focus_impl(session_id: &str, hwnd: isize, expected_pid: u32) -> Result<(), String> {
    use crate::logging;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowThreadProcessId, IsIconic, IsWindow, SetForegroundWindow, ShowWindow, SW_RESTORE,
    };

    if hwnd == 0 {
        return Err("This session has no focusable window.".into());
    }
    let h = HWND(hwnd as *mut core::ffi::c_void);

    // SAFETY: pure Win32 calls on a handle we only read and foreground. An
    // invalid/stale handle is rejected by IsWindow, and a recycled handle now
    // owned by a different process is rejected by the PID check, both before any
    // state-changing call.
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            logging::log(&format!(
                "FOCUS session={session_id} hwnd=0x{hwnd:X} -> stale (window gone)"
            ));
            return Err("That window no longer exists.".into());
        }
        // Identity guard against HWND recycling: confirm the handle still belongs
        // to the IDE process we resolved it from.
        let mut wpid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut wpid));
        if wpid != expected_pid {
            logging::log(&format!(
                "FOCUS session={session_id} hwnd=0x{hwnd:X} -> pid mismatch (got {wpid}, expected {expected_pid}); handle recycled"
            ));
            return Err("That window no longer belongs to the session.".into());
        }
        if IsIconic(h).as_bool() {
            // Restore a minimized window first, else SetForegroundWindow only
            // flashes the taskbar button.
            let _ = ShowWindow(h, SW_RESTORE);
        }
        let ok = SetForegroundWindow(h).as_bool();
        logging::log(&format!(
            "FOCUS session={session_id} hwnd=0x{hwnd:X} pid={expected_pid} -> set_foreground={ok}"
        ));
        if ok {
            Ok(())
        } else {
            Err("Windows denied the focus change.".into())
        }
    }
}

#[cfg(not(windows))]
fn focus_impl(_session_id: &str, _hwnd: isize, _expected_pid: u32) -> Result<(), String> {
    Err("Window focus is only supported on Windows.".into())
}
