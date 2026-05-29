// Phase 4 focus polish: bring an IDE window to the foreground, working around
// Windows' foreground-lock rules, and classify why a focus attempt was denied.
//
// A plain SetForegroundWindow is refused unless the calling process "owns" the
// foreground (it recently handled user input). A click on our panel usually
// grants that, but not always — e.g. focus driven from a notification, or a
// foreground shift caused by restoring a minimized window. For those cases we
// fall back to the documented bypass: attach our input queue to the current
// foreground thread's queue for the duration of the call, which lifts the lock,
// then detach.
//
// If the call is still refused and the target IDE is running elevated while we
// are not, that's a User Interface Privilege Isolation (UIPI) block that no API
// dance can defeat — the honest fix is relaunching ClaudeDock elevated. We probe
// the two process tokens to detect exactly that case so the UI can say so.

use super::FocusOutcome;
use core::ffi::c_void;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId,
    IsIconic, IsWindow, SetForegroundWindow, ShowWindow, ASFW_ANY, SW_RESTORE,
};

/// Attempt to foreground the window `hwnd`, which must still belong to
/// `expected_pid`. Pure Win32; never panics.
pub fn bring_to_foreground(hwnd: isize, expected_pid: u32) -> FocusOutcome {
    if hwnd == 0 {
        return FocusOutcome::NoWindow;
    }
    let h = HWND(hwnd as *mut c_void);

    // SAFETY: read-only/foreground Win32 calls. A stale handle is caught by
    // IsWindow and a recycled handle by the PID identity check, both before any
    // state-changing call. Process/token handles are always closed.
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return FocusOutcome::Gone;
        }
        // Identity guard against HWND recycling: confirm the handle still belongs
        // to the IDE process we resolved it from.
        let mut wpid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut wpid));
        if wpid != expected_pid {
            return FocusOutcome::Recycled;
        }

        // Restore a minimized window first, else SetForegroundWindow only flashes
        // the taskbar button.
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }

        // Best-effort: relax the foreground-lock restriction for any process.
        let _ = AllowSetForegroundWindow(ASFW_ANY);

        if SetForegroundWindow(h).as_bool() {
            return FocusOutcome::Ok;
        }

        // Fallback: attach to the foreground thread's input queue. While attached,
        // SetForegroundWindow is treated as coming from the foreground app, so the
        // lock no longer blocks us. Always detach afterwards.
        let fg = GetForegroundWindow();
        if !fg.0.is_null() {
            let mut fg_pid = 0u32;
            let fg_thread = GetWindowThreadProcessId(fg, Some(&mut fg_pid));
            let our_thread = GetCurrentThreadId();
            if fg_thread != 0 && fg_thread != our_thread {
                let attached = AttachThreadInput(our_thread, fg_thread, true).as_bool();
                let _ = BringWindowToTop(h);
                let ok = SetForegroundWindow(h).as_bool();
                if attached {
                    let _ = AttachThreadInput(our_thread, fg_thread, false);
                }
                if ok {
                    return FocusOutcome::Ok;
                }
            }
        }

        // Still refused. Distinguish a UIPI block (elevated IDE, ordinary tray)
        // from a plain foreground-lock loss so the UI can advise relaunching.
        if target_elevated_beyond_us(expected_pid) {
            FocusOutcome::DeniedElevated
        } else {
            FocusOutcome::Denied
        }
    }
}

/// True only when the target process is elevated and ours is not — the one case
/// where relaunching ClaudeDock as administrator would actually help. Any
/// uncertainty (probe failure) returns false so we don't misattribute a plain
/// foreground-lock denial to elevation.
unsafe fn target_elevated_beyond_us(pid: u32) -> bool {
    matches!(
        (process_is_elevated(pid), current_is_elevated()),
        (Some(true), Some(false))
    )
}

unsafe fn current_is_elevated() -> Option<bool> {
    let mut token = HANDLE::default();
    if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
        return None;
    }
    let result = token_is_elevated(token);
    let _ = CloseHandle(token);
    result
}

unsafe fn process_is_elevated(pid: u32) -> Option<bool> {
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut token = HANDLE::default();
    let opened = OpenProcessToken(handle, TOKEN_QUERY, &mut token).is_ok();
    let result = if opened { token_is_elevated(token) } else { None };
    if opened {
        let _ = CloseHandle(token);
    }
    let _ = CloseHandle(handle);
    result
}

unsafe fn token_is_elevated(token: HANDLE) -> Option<bool> {
    let mut elevation = TOKEN_ELEVATION::default();
    let mut ret_len = 0u32;
    let ok = GetTokenInformation(
        token,
        TokenElevation,
        Some(&mut elevation as *mut _ as *mut c_void),
        core::mem::size_of::<TOKEN_ELEVATION>() as u32,
        &mut ret_len,
    )
    .is_ok();
    if ok {
        Some(elevation.TokenIsElevated != 0)
    } else {
        None
    }
}
