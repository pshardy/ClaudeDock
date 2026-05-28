// Windows PID-liveness check.
//
// `~/.claude/sessions/<pid>.json` files are NOT reliably cleaned up when a
// session exits, so a file's existence does not imply a running process.
// We confirm liveness directly via the Win32 API rather than scanning the
// full process table (the plan's reason for preferring `windows` over
// `sysinfo` on this hot path).
//
// Caveat: PIDs are recycled by the OS, so "this PID is alive" does not prove it
// is still *our* claude process. The watcher keys sessions by the stable
// sessionId (not the PID) to avoid carrying a recycled PID's identity forward,
// and re-reads the session file each cycle. Acceptable residual risk for v1.

#[cfg(windows)]
pub fn is_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_ACCESS_RIGHTS,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // Standard SYNCHRONIZE right (0x0010_0000) — required by WaitForSingleObject,
    // which PROCESS_QUERY_LIMITED_INFORMATION alone does not grant. OR the raw
    // bit rather than pin a specific constant path in the windows crate.
    const SYNCHRONIZE: u32 = 0x0010_0000;
    // Win32 ERROR_ACCESS_DENIED, recovered from the failed-open HRESULT.
    const ERROR_ACCESS_DENIED: i32 = 5;

    if pid == 0 {
        return false;
    }

    let access = PROCESS_ACCESS_RIGHTS(PROCESS_QUERY_LIMITED_INFORMATION.0 | SYNCHRONIZE);

    unsafe {
        let handle: HANDLE = match OpenProcess(access, false, pid) {
            Ok(h) => h,
            Err(e) => {
                // ACCESS_DENIED means the process EXISTS but is more privileged
                // than us (e.g. an elevated session vs a non-elevated tray): keep
                // it rather than emit a false ENDED. A genuinely gone PID fails
                // with ERROR_INVALID_PARAMETER instead, which is correctly "dead".
                return (e.code().0 & 0xFFFF) == ERROR_ACCESS_DENIED;
            }
        };

        // WAIT_TIMEOUT ⇒ the process handle is NOT signaled ⇒ still running.
        // (GetExitCodeProcess would misread a process that genuinely exited with
        // code 259 == STILL_ACTIVE as alive forever — this avoids that footgun.)
        let still_running = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
        let _ = CloseHandle(handle);
        still_running
    }
}

#[cfg(not(windows))]
pub fn is_alive(_pid: u32) -> bool {
    // ClaudeDock is Windows-only for v1; treat everything as alive elsewhere
    // so the rest of the watcher can still be exercised in tests.
    true
}
