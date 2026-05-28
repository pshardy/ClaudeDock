// Win32 process-tree + window resolution (Phase 1d).
//
// Goal: given a Claude session's PID, find the IDE window that hosts it so the
// panel can focus it on click (Phase 3) and notifications can suppress when that
// window is already foreground (Phase 2).
//
// Two steps, split across submodules:
//   process_tree  — walk parent PIDs from the session up to the IDE process.
//   hwnd_resolver — find that process's main top-level window.
//
// VERIFIED live (2026-05-28): a `claude-vscode` session traces
//   claude.exe -> Code.exe(helper) -> Code.exe(main) -> explorer.exe
// cleanly, so the walk reliably reaches the window-owning IDE process. Rider's
// chain is unverified (no live Rider-hosted session was available); the resolver
// is IDE-agnostic and simply finds no host if the chain doesn't reach a known
// IDE — those sessions degrade to discovery-only, never a wrong window.

#[cfg(windows)]
mod foreground;
#[cfg(windows)]
mod hwnd_resolver;
#[cfg(windows)]
mod process_tree;

/// True iff the window with this raw handle is the foreground window. Used to
/// suppress notifications when the hosting IDE is already focused. Always false
/// off-Windows.
#[cfg(windows)]
pub fn is_foreground(hwnd: isize) -> bool {
    foreground::is_foreground(hwnd)
}

#[cfg(not(windows))]
pub fn is_foreground(_hwnd: isize) -> bool {
    false
}

/// A resolved IDE window for a session. `hwnd` is the raw handle as an `isize`
/// so it can ride along in the serialized snapshot and be handed back to the
/// focus command (Phase 3) without a Win32 type leaking into the frontend.
#[derive(Debug, Clone, serde::Serialize)]
pub struct IdeWindow {
    pub host: String,
    pub pid: u32,
    pub hwnd: isize,
    pub title: String,
}

/// Resolve the IDE window hosting a session by walking from its PID to the IDE
/// process, then finding that process's main window. Returns `None` for non-IDE
/// sessions (CLI / Desktop / SDK) or when no visible titled window is found.
#[cfg(windows)]
pub fn resolve_ide_window(session_pid: u32) -> Option<IdeWindow> {
    let (ide_pid, host) = process_tree::find_ide_host(session_pid)?;
    let (hwnd, title) = hwnd_resolver::main_window(ide_pid)?;
    Some(IdeWindow {
        host,
        pid: ide_pid,
        hwnd,
        title,
    })
}

#[cfg(not(windows))]
pub fn resolve_ide_window(_session_pid: u32) -> Option<IdeWindow> {
    None
}
