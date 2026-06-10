// Resolve "the folder the user dropped on" for the panel's drag-from-[+]
// gesture.
//
// Why not real OLE drag-and-drop: Windows never tells a drag *source* which
// folder received the drop — Explorer only reports the effect (copy/move), so
// a genuine drag could put a file somewhere but couldn't tell us where. This
// is instead a pseudo-drag: the frontend detects the press-and-move, this
// module blocks until the mouse button is released, then works out what sits
// under the cursor:
//   1. An open Explorer window → its current folder, via the shell's
//      IShellWindows registry (match the active tab's window, then
//      IShellBrowser → IShellView → IFolderView → IPersistFolder2 → PIDL). On
//      Win11 tabbed Explorer the active tab is the topmost ShellTabWindowClass
//      child of the frame (see `explorer_window_folder`).
//   2. The desktop (Progman/WorkerW) → the Desktop known folder.
//   3. Either way, if the cursor is over a folder *item* (a list-view icon in
//      the window or on the desktop), refine to that subfolder via a UI
//      Automation hit-test — names of folder items are their directory names,
//      so base\name existing as a directory confirms the refinement.
// Virtual locations (This PC, Control Panel) have no filesystem path and
// resolve to NotAFolder.

use std::path::Path;
use std::time::Duration;

use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IDispatch, IServiceProvider,
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, UIA_ListItemControlTypeId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, IFolderView, IPersistFolder2, IShellBrowser, IShellView, IShellWindows,
    SHGetKnownFolderPath, SHGetPathFromIDListW, ShellWindows, KNOWN_FOLDER_FLAG,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetAncestor, GetClassNameW, GetCursorPos, WindowFromPoint, GA_ROOT,
};

use crate::logging;

/// `SID_STopLevelBrowser` — the service id that yields an Explorer window's
/// IShellBrowser. Defined here because the windows crate doesn't export it.
const SID_S_TOP_LEVEL_BROWSER: windows::core::GUID =
    windows::core::GUID::from_u128(0x4C96BE40_915C_11CF_99D3_00AA004AE837);

/// Outcome of a drag-release, for the command to map to create / ignore / error.
pub enum DropResult {
    /// Released over a real directory — open the terminal here.
    Folder(String),
    /// Released over one of our own windows — a cancelled gesture, not an error.
    OurWindow,
    /// The user aborted mid-drag (right-click or Esc) — no terminal, no error.
    Cancelled,
    /// Released somewhere that names no directory (another app, a virtual
    /// shell location, the taskbar…).
    NotAFolder,
}

/// Block until the left mouse button is released, then resolve the folder
/// under the cursor — or until the user cancels with a right-click or Esc.
/// `excluded_roots` are our own top-level HWNDs (releasing there means "never
/// mind"). `on_tick` fires with the cursor position every poll step — the caller
/// floats the drag badge there. Call from a worker thread — this sleeps.
pub fn wait_for_drop_folder(
    excluded_roots: &[isize],
    mut on_tick: impl FnMut(i32, i32),
) -> DropResult {
    unsafe {
        // The shell registry and UIA both want an apartment; S_FALSE (already
        // initialized) still requires the balancing CoUninitialize below.
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = track_until_release(excluded_roots, &mut on_tick);
        if com.is_ok() {
            CoUninitialize();
        }
        result
    }
}

/// Held pressed? `GetAsyncKeyState`'s high bit (0x8000) is set while down.
unsafe fn key_down(vk: i32) -> bool {
    (GetAsyncKeyState(vk) as u16) & 0x8000 != 0
}

/// Poll until the left button is released (then resolve the folder underneath),
/// or the user cancels by pressing the right button or Esc.
unsafe fn track_until_release(
    excluded_roots: &[isize],
    on_tick: &mut impl FnMut(i32, i32),
) -> DropResult {
    let mut pt = POINT::default();
    while key_down(VK_LBUTTON.0 as i32) {
        // A right-click or Esc mid-drag aborts — no terminal, no error.
        if key_down(VK_RBUTTON.0 as i32) || key_down(VK_ESCAPE.0 as i32) {
            return DropResult::Cancelled;
        }
        if GetCursorPos(&mut pt).is_ok() {
            on_tick(pt.x, pt.y);
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    if GetCursorPos(&mut pt).is_ok() {
        folder_at_point(pt, excluded_roots)
    } else {
        DropResult::NotAFolder
    }
}

unsafe fn folder_at_point(pt: POINT, excluded_roots: &[isize]) -> DropResult {
    let hwnd = WindowFromPoint(pt);
    if hwnd.0.is_null() {
        return DropResult::NotAFolder;
    }
    let root = GetAncestor(hwnd, GA_ROOT);
    if excluded_roots.contains(&(root.0 as isize)) {
        return DropResult::OurWindow;
    }

    let class = class_name(root);
    let base = if class == "Progman" || class == "WorkerW" {
        desktop_path()
    } else {
        explorer_window_folder(root)
    };
    let Some(base) = base else {
        return DropResult::NotAFolder;
    };

    // Over a folder icon? Then the drop means *that* folder, not the window's.
    if let Some(item) = item_name_under_cursor(pt) {
        let candidate = Path::new(&base).join(&item);
        if candidate.is_dir() {
            return DropResult::Folder(candidate.to_string_lossy().into_owned());
        }
    }
    DropResult::Folder(base)
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

unsafe fn desktop_path() -> Option<String> {
    let pw = SHGetKnownFolderPath(&FOLDERID_Desktop, KNOWN_FOLDER_FLAG(0), None).ok()?;
    let s = pw.to_string().ok();
    CoTaskMemFree(Some(pw.as_ptr() as *const core::ffi::c_void));
    s
}

/// The current folder of the Explorer window under the cursor, whose top-level
/// HWND is `root`.
///
/// Windows 11's tabbed Explorer puts every tab behind one frame HWND as its own
/// `ShellTabWindowClass` child window, and each tab is a separate IShellWindows
/// entry whose `IShellBrowser::GetWindow` returns *that tab's* window (not the
/// frame). The active tab is the one whose tab window sits at the top of the
/// frame's child z-order — `FindWindowEx` returns children topmost-first, so the
/// first `ShellTabWindowClass` under the frame is the visible tab. We therefore
/// match the registry entry whose tab window equals that active tab. (Matching
/// on the frame HWND alone would pick whichever tab enumerates first — the bug
/// this replaces.) Pre-tab Explorer has no `ShellTabWindowClass` child and one
/// entry per frame, so `active_tab` is `None` and we take the sole entry.
unsafe fn explorer_window_folder(root: HWND) -> Option<String> {
    // Topmost (= active) tab child of the frame, if this is tabbed Explorer.
    let active_tab =
        FindWindowExW(Some(root), None, w!("ShellTabWindowClass"), PCWSTR::null()).ok();

    let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL).ok()?;
    let count = windows.Count().ok()?;
    let mut fallback: Option<String> = None;
    let mut matched = false;
    for i in 0..count {
        let Ok(disp): Result<IDispatch, _> = windows.Item(&VARIANT::from(i)) else {
            continue; // windows can vanish mid-enumeration
        };
        let Ok(sp) = disp.cast::<IServiceProvider>() else {
            continue;
        };
        let Ok(browser) = sp.QueryService::<IShellBrowser>(&SID_S_TOP_LEVEL_BROWSER) else {
            continue;
        };
        let Ok(win) = browser.GetWindow() else {
            continue;
        };
        if GetAncestor(win, GA_ROOT).0 != root.0 {
            continue; // a different Explorer window
        }
        matched = true;
        // Tabbed: this entry's tab window must be the active one. Non-tabbed:
        // `win` is the frame itself and there's only this entry — take it.
        let is_active = match active_tab {
            Some(tab) => win.0 == tab.0,
            None => true,
        };
        if is_active {
            let folder = browser
                .QueryActiveShellView()
                .ok()
                .and_then(|v| shell_view_folder(&v));
            if folder.is_none() {
                logging::log("TERM drag: active explorer tab names no filesystem folder");
            }
            return folder; // the active tab is the drop target
        }
        if fallback.is_none() {
            fallback = browser
                .QueryActiveShellView()
                .ok()
                .and_then(|v| shell_view_folder(&v));
        }
    }
    if matched && active_tab.is_some() && fallback.is_none() {
        logging::log("TERM drag: explorer tabs found but none matched the active tab");
    }
    fallback
}

/// The filesystem path backing a shell view, or `None` for a virtual location
/// (This PC, Control Panel, …) that has no path.
unsafe fn shell_view_folder(view: &IShellView) -> Option<String> {
    let folder_view = view.cast::<IFolderView>().ok()?;
    let pf2 = folder_view.GetFolder::<IPersistFolder2>().ok()?;
    let pidl = pf2.GetCurFolder().ok()?;
    if pidl.is_null() {
        return None;
    }
    let mut buf = [0u16; 260];
    let ok = SHGetPathFromIDListW(pidl, &mut buf).as_bool();
    CoTaskMemFree(Some(pidl as *const core::ffi::c_void));
    if !ok {
        return None; // virtual folder (This PC, …) — no filesystem path
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// Name of the shell item (list-view icon) under the cursor, if any — a UIA
/// hit-test, walking up a few hops because the point often lands on a label
/// or image child rather than the ListItem element itself.
unsafe fn item_name_under_cursor(pt: POINT) -> Option<String> {
    let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
    let mut elem = uia.ElementFromPoint(pt).ok()?;
    let walker = uia.ControlViewWalker().ok()?;
    for _ in 0..4 {
        if elem.CurrentControlType().ok()? == UIA_ListItemControlTypeId {
            let name = elem.CurrentName().ok()?.to_string();
            return if name.is_empty() { None } else { Some(name) };
        }
        elem = walker.GetParentElement(&elem).ok()?;
    }
    None
}
