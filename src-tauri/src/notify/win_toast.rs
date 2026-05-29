// Raise a Windows toast we fully own — tagged with our AUMID (see win_identity)
// so Windows attributes it to "ClaudeDock" with our icon instead of PowerShell.
//
// Threading: the WinRT toast APIs resolve their activation factory on the
// calling thread's COM apartment. The crate never initializes COM, relying on
// the process-wide *implicit MTA* a thread joins when it makes a COM call
// without having initialized an apartment (this is how notify_rust and the
// crate's own tests work). So we must NOT call this from the webview's STA main
// thread — a cross-apartment WinRT call there faults the whole process. We spawn
// a short-lived thread instead; it shows the toast and exits. Show() hands the
// toast to the system (out-of-process), so it persists after the thread ends.

use std::path::Path;
use tauri_winrt_notification::{Duration, IconCrop, Sound, Toast};

/// Spawn a thread that raises a toast for `aumid`. Returns immediately; any
/// failure inside the WinRT call is logged from the worker thread.
pub fn show(aumid: &'static str, title: &str, body: &str) -> Result<(), String> {
    let title = title.to_string();
    let body = body.to_string();
    let icon = super::win_identity::icon_path().map(|p| p.to_path_buf());

    std::thread::spawn(move || {
        if let Err(e) = build_and_show(aumid, &title, &body, icon.as_deref()) {
            crate::logging::log(&format!("NOTIFY winrt error: {e}"));
        }
    });
    Ok(())
}

fn build_and_show(aumid: &str, title: &str, body: &str, icon: Option<&Path>) -> Result<(), String> {
    let mut toast = Toast::new(aumid)
        .title(title)
        .text1(body)
        .duration(Duration::Short)
        .sound(Some(Sound::Default));
    if let Some(p) = icon {
        toast = toast.icon(p, IconCrop::Square, "ClaudeDock");
    }
    toast.show().map_err(|e| e.to_string())
}
