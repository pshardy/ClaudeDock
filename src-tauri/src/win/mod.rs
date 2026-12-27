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

// Default playback device probe behind the "silence while streaming" gate.
#[cfg(windows)]
mod audio;
// Clipboard image probe behind the terminal's Ctrl+V.
#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
mod focus;
#[cfg(windows)]
mod foreground;
pub mod unseen;
#[cfg(windows)]
mod hwnd_resolver;
// Linked dragging of the panel and the terminal viewport. `pub` so lib.rs can
// install it and the term module can switch it on and off.
#[cfg(windows)]
pub mod link_drag;
// Work-area lookup for the terminal-viewport placement. `pub` so the term
// module can position the viewport beside the panel.
#[cfg(windows)]
pub mod monitor;
#[cfg(windows)]
mod process_tree;
// Drag-from-[+]: resolve the Explorer folder under the cursor at release.
#[cfg(windows)]
mod shell_drop;

#[cfg(windows)]
pub use clipboard::has_image as clipboard_has_image;
#[cfg(windows)]
pub use shell_drop::{wait_for_drop_folder, DropResult};

/// Off-Windows stand-in: nothing to paste, so nothing is ever an image.
#[cfg(not(windows))]
pub fn clipboard_has_image() -> bool {
    false
}

/// Off-Windows stand-ins so the command compiles everywhere.
#[cfg(not(windows))]
pub enum DropResult {
    Folder(String),
    OurWindow,
    Cancelled,
    NotAFolder,
}

#[cfg(not(windows))]
pub fn wait_for_drop_folder(
    _excluded_roots: &[isize],
    _on_tick: impl FnMut(i32, i32),
) -> DropResult {
    DropResult::NotAFolder
}
// Smart-pin z-order watcher. `pub` so the settings update path and startup
// wiring in lib.rs can reach it. Windows-only (no-op elsewhere; callers guard it).
#[cfg(windows)]
pub mod topmost;

/// Result of a focus attempt. Maps 1:1 to the user-facing outcome the
/// `focus_window` command reports. Platform-independent so the command can match
/// it on every target; only the Windows path constructs the real variants.
pub enum FocusOutcome {
    /// The window was brought to the foreground.
    Ok,
    /// The session has no resolvable window (hwnd == 0).
    NoWindow,
    /// The handle no longer refers to a live window.
    Gone,
    /// The session's dock terminal has been closed — nothing left to show.
    TerminalGone,
    /// The handle was recycled to a different process — refused on purpose.
    Recycled,
    /// Refused because the IDE is elevated and we are not (UIPI). Relaunching
    /// ClaudeDock as administrator would fix it.
    DeniedElevated,
    /// Refused by the OS for another reason (e.g. residual foreground lock).
    Denied,
    /// Focus is not supported on this platform. Only constructed off-Windows.
    #[cfg_attr(windows, allow(dead_code))]
    Unsupported,
}

impl FocusOutcome {
    /// Short tag for the debug log.
    pub fn label(&self) -> &'static str {
        match self {
            FocusOutcome::Ok => "ok",
            FocusOutcome::NoWindow => "no-window",
            FocusOutcome::Gone => "stale (window gone)",
            FocusOutcome::TerminalGone => "stale (dock terminal closed)",
            FocusOutcome::Recycled => "pid mismatch (handle recycled)",
            FocusOutcome::DeniedElevated => "denied (IDE elevated, tray not)",
            FocusOutcome::Denied => "denied (foreground lock)",
            FocusOutcome::Unsupported => "unsupported (non-Windows)",
        }
    }
}

/// Bring the IDE window `hwnd` to the foreground, verifying it still belongs to
/// `expected_pid`. See `focus.rs` for the foreground-lock handling. Always
/// `Unsupported` off-Windows.
#[cfg(windows)]
pub fn focus_ide_window(hwnd: isize, expected_pid: u32) -> FocusOutcome {
    focus::bring_to_foreground(hwnd, expected_pid)
}

#[cfg(not(windows))]
pub fn focus_ide_window(_hwnd: isize, _expected_pid: u32) -> FocusOutcome {
    FocusOutcome::Unsupported
}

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

/// True iff this PC is hosting a Steam Remote Play stream, detected from the
/// default playback device (see `audio.rs`). Used to suppress notifications
/// that would otherwise appear in the stream. Always false off-Windows.
#[cfg(windows)]
pub fn is_steam_streaming() -> bool {
    audio::is_steam_streaming()
}

#[cfg(not(windows))]
pub fn is_steam_streaming() -> bool {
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
/// process, then finding that process's window for this session. `cwd` (the
/// session's working directory) disambiguates IDEs that host several project
/// windows in one process (e.g. Rider). Returns `None` for non-IDE sessions
/// (CLI / Desktop / SDK) or when no visible titled window is found.
#[cfg(windows)]
pub fn resolve_ide_window(session_pid: u32, cwd: &str) -> Option<IdeWindow> {
    let (ide_pid, host) = process_tree::find_ide_host(session_pid)?;
    let (hwnd, title) = hwnd_resolver::main_window(ide_pid, cwd)?;
    Some(IdeWindow {
        host,
        pid: ide_pid,
        hwnd,
        title,
    })
}

#[cfg(not(windows))]
pub fn resolve_ide_window(_session_pid: u32, _cwd: &str) -> Option<IdeWindow> {
    None
}

/// First PID in `session_pid`'s parent chain (self included) that appears in
/// `candidates`, or `None`. The dock-terminal association walk: candidates are
/// the dock's live shell PIDs. Always `None` off-Windows.
#[cfg(windows)]
pub fn find_ancestor_in(
    session_pid: u32,
    candidates: &std::collections::HashSet<u32>,
) -> Option<u32> {
    process_tree::find_ancestor_in(session_pid, candidates)
}

#[cfg(not(windows))]
pub fn find_ancestor_in(
    _session_pid: u32,
    _candidates: &std::collections::HashSet<u32>,
) -> Option<u32> {
    None
}

/// Reposition `hwnd` to `(x, y)` *and* re-assert it as the top-most window in a
/// single Win32 call. Used to float the drag badge above everything (Explorer
/// included) on every tick of the drag loop: `set_position` alone preserves
/// z-order (SWP_NOZORDER), so once any window came forward the badge could stay
/// stuck behind it — re-topping each tick makes it self-heal. No-op off-Windows.
#[cfg(windows)]
pub fn place_window_topmost(hwnd: isize, x: i32, y: i32) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOSIZE,
    };
    unsafe {
        let _ = SetWindowPos(
            HWND(hwnd as *mut core::ffi::c_void),
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

#[cfg(not(windows))]
pub fn place_window_topmost(_hwnd: isize, _x: i32, _y: i32) {}
