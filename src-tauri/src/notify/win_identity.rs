// Windows toast identity.
//
// Out of the box, `tauri-plugin-notification` only stamps an AppUserModelID
// (AUMID) onto its toasts for *installed* builds; running the loose `target/*`
// exe (dev) it sets none, so `notify_rust` falls back to PowerShell's AUMID and
// every toast reads "PowerShell". We sidestep the plugin entirely on Windows
// (see win_toast.rs) and own the AUMID instead.
//
// For an unpackaged Win32 app, Windows resolves a toast's displayed name + icon
// by looking the AUMID up under HKCU\Software\Classes\AppUserModelId\<AUMID>
// (DisplayName + IconUri). We also stamp the AUMID onto the process so taskbar
// grouping and Action Center attribute us correctly. Everything here is
// best-effort: a failed registry write only costs us the custom name, never the
// notification, so we log and carry on.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tauri::{AppHandle, Manager, Runtime};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE,
    REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;

/// The toast logo, embedded so it is available however the app is launched (dev
/// exe, bundled, packaged). Spilled to disk because Windows wants a file path
/// for the icon, not bytes.
const ICON_BYTES: &[u8] = include_bytes!("../../icons/128x128.png");

/// Path to the spilled toast icon, set once by `register`.
static ICON_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();

/// The on-disk toast icon, if it was spilled successfully.
pub fn icon_path() -> Option<&'static Path> {
    ICON_PATH.get().and_then(|o| o.as_deref())
}

/// Register our toast identity for `aumid`. Idempotent; call once at startup.
pub fn register<R: Runtime>(app: &AppHandle<R>, aumid: &str) {
    let icon = spill_icon(app);
    let _ = ICON_PATH.set(icon.clone());

    if let Err(e) = register_aumid(aumid, icon.as_deref()) {
        crate::logging::log(&format!("toast identity: registry write failed: {e}"));
    }

    // The toast's launch URI uses the claudedock:// scheme; register it so a
    // click ShellExecutes back into this exe (single-instance routes the focus).
    // The scheme has one handler per user. A debug build leaves it alone, so
    // clicks on the release build's toasts keep opening the release exe. Clicks
    // on a debug build's toasts go to whichever exe last registered the scheme.
    if crate::devbuild::IS_DEBUG {
        crate::logging::log("toast identity: debug build, claudedock:// registration skipped");
    } else if let Err(e) = register_protocol() {
        crate::logging::log(&format!("toast identity: protocol registration failed: {e}"));
    }

    // Stamp the AUMID onto this process (taskbar grouping + attribution).
    let h = HSTRING::from(aumid);
    match unsafe { SetCurrentProcessExplicitAppUserModelID(PCWSTR(h.as_ptr())) } {
        Ok(()) => crate::logging::log(&format!(
            "toast identity: AUMID={aumid} display={} icon={}",
            crate::devbuild::DISPLAY_NAME,
            icon_path().map(|p| p.display().to_string()).unwrap_or_else(|| "<none>".into())
        )),
        Err(e) => {
            crate::logging::log(&format!("toast identity: SetCurrentProcessExplicitAppUserModelID failed: {e}"))
        }
    }
}

/// Write the embedded icon into the app data dir; return its path on success.
fn spill_icon<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    let dir = app.path().app_data_dir().ok()?;
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("toast-icon.png");
    // Rewrite only when missing or a different size, so we don't thrash the disk.
    let stale = std::fs::metadata(&path)
        .map(|m| m.len() as usize != ICON_BYTES.len())
        .unwrap_or(true);
    if stale {
        if let Err(e) = std::fs::write(&path, ICON_BYTES) {
            crate::logging::log(&format!("toast identity: icon spill failed: {e}"));
            return None;
        }
    }
    Some(path)
}

/// Create HKCU\Software\Classes\AppUserModelId\<aumid> with DisplayName (+IconUri).
fn register_aumid(aumid: &str, icon: Option<&Path>) -> Result<(), String> {
    with_key(&format!("Software\\Classes\\AppUserModelId\\{aumid}"), |k| {
        set_sz(k, w!("DisplayName"), crate::devbuild::DISPLAY_NAME)?;
        if let Some(p) = icon {
            set_sz(k, w!("IconUri"), &p.to_string_lossy())?;
        }
        Ok(())
    })
}

/// Register the `claudedock://` URL scheme under HKCU so toast clicks (which
/// ShellExecute the launch URI) reopen this exe with the URI as its argument.
/// Re-registers each launch so the command path tracks the current exe.
fn register_protocol() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let command = format!("\"{}\" \"%1\"", exe.display());

    // HKCU\Software\Classes\claudedock : (Default)="URL:ClaudeDock", "URL Protocol"=""
    with_key("Software\\Classes\\claudedock", |k| {
        set_sz(k, w!(""), "URL:ClaudeDock Protocol")?;
        set_sz(k, w!("URL Protocol"), "")
    })?;
    // ...\claudedock\shell\open\command : (Default)="<exe> "%1""
    with_key("Software\\Classes\\claudedock\\shell\\open\\command", |k| {
        set_sz(k, w!(""), &command)
    })
}

/// Create (or open) an HKCU subkey, run `f` against it, and always close it.
fn with_key(subkey: &str, f: impl FnOnce(HKEY) -> Result<(), String>) -> Result<(), String> {
    let sub = HSTRING::from(subkey);
    let mut hkey = HKEY::default();
    let rc = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
    };
    if !rc.is_ok() {
        return Err(format!("RegCreateKeyEx({subkey}) -> {rc:?}"));
    }
    let result = f(hkey);
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    result
}

/// Set a REG_SZ value. The data must be the UTF-16 string with its NUL.
fn set_sz(hkey: HKEY, name: PCWSTR, value: &str) -> Result<(), String> {
    let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    let rc = unsafe { RegSetValueExW(hkey, name, None, REG_SZ, Some(bytes)) };
    if rc.is_ok() {
        Ok(())
    } else {
        Err(format!("RegSetValueEx -> {rc:?}"))
    }
}
