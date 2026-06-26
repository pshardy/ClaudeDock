// "Smart pin" z-order management.
//
// Windows has no native "stay above everything EXCEPT the window I'm using"
// mode — WS_EX_TOPMOST is all-or-nothing — so when the dock is pinned we emulate
// it. A single system-wide WinEvent hook (EVENT_SYSTEM_FOREGROUND, OUTOFCONTEXT
// so no DLL is injected into other processes) fires only when the foreground
// window changes; on each change we re-stack the dock:
//   - foreground is the dock itself, the desktop, or nothing -> raise it topmost.
//   - foreground is any other app window -> drop the dock's topmost flag and
//     place it directly *below* that window, so the active window overlaps the
//     dock while the dock still floats above everything else.
// Net effect: the dock sits one notch under whatever you're actively using and
// pops back above a window the instant that window loses focus.
//
// Efficiency: the hook is event-driven — zero idle cost, work only on real
// foreground changes. Each event does a couple of microsecond-scale Win32 calls
// and, in the steady state, a single SetWindowPos.
//
// Maximized vs. full-screen are classified distinctly (for future per-state
// tuning) even though today both simply yield the dock below the active window —
// which, since such a window covers the dock's area, hides the dock as intended.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU8, Ordering};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetClassNameW, GetForegroundWindow, GetMessageW, GetWindowRect, IsZoomed,
    SetWindowPos, EVENT_SYSTEM_FOREGROUND, HWND_NOTOPMOST, HWND_TOPMOST, MSG, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, WINEVENT_OUTOFCONTEXT,
};

use crate::logging;

/// Raw handle of the dock window, stored once at startup. 0 = not yet known.
static DOCK_HWND: AtomicIsize = AtomicIsize::new(0);
/// Raw handle of the terminal-viewport window. The viewport shares the dock's
/// pin mode and rides directly *below* it in the z-order chain (active window →
/// dock → viewport → everything else), and focusing the viewport counts as
/// "ours" so typing in an embedded terminal never makes the dock yield.
static VIEWPORT_HWND: AtomicIsize = AtomicIsize::new(0);
/// Raw handle of the Settings window. Unlike the viewport, this one must sit
/// *above* the dock when it's in front — it's the app's own config surface and
/// has to be usable even when the dock is pinned `Always`. So while it's the
/// foreground window the dock yields below it in every mode; the pin is restored
/// the moment focus moves elsewhere. 0 = not yet known / no settings window.
static SETTINGS_HWND: AtomicIsize = AtomicIsize::new(0);
/// Our view of the viewport's topmost flag (see `DOCK_TOPMOST`).
static VIEWPORT_TOPMOST: AtomicBool = AtomicBool::new(true);
/// Current pin mode, as a `PinMode` u8. Default `Always` matches the window's
/// `alwaysOnTop: true` config until the persisted choice is applied. `Smart`
/// makes the foreground hook re-stack the dock on every change; `Always` is
/// set-once except that it still yields below the Settings window while that's
/// in front; `Off` leaves the dock a normal window and the callback no-ops.
static MODE: AtomicU8 = AtomicU8::new(2); // 2 == PinMode::Always
/// Our view of the dock's current topmost flag — matches the `alwaysOnTop: true`
/// window config at startup. Lets `place_below` skip the topmost-clearing call in
/// the steady "already yielded" state, so the common focus change is one
/// SetWindowPos with no intermediate z-order flash.
static DOCK_TOPMOST: AtomicBool = AtomicBool::new(true);
/// Last logged foreground classification (see `Fg::code`); -1 = none yet. Used to
/// log only on transitions, not on every focus change.
static LAST_STATE: AtomicI32 = AtomicI32::new(-1);

/// The three pin behaviors the title-bar control offers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PinMode {
    /// Normal window — other windows cover it freely.
    Off,
    /// Always-on-top, but yields directly below whichever window is active.
    Smart,
    /// Always-on-top, unconditionally (the classic pin).
    Always,
}

impl PinMode {
    fn from_u8(v: u8) -> PinMode {
        match v {
            0 => PinMode::Off,
            1 => PinMode::Smart,
            _ => PinMode::Always,
        }
    }
    fn as_u8(self) -> u8 {
        match self {
            PinMode::Off => 0,
            PinMode::Smart => 1,
            PinMode::Always => 2,
        }
    }
    /// Parse the wire string from the frontend; unknown values fall back to the
    /// safe default (`Always`).
    fn parse(s: &str) -> PinMode {
        match s {
            "off" => PinMode::Off,
            "smart" => PinMode::Smart,
            _ => PinMode::Always,
        }
    }
    fn label(self) -> &'static str {
        match self {
            PinMode::Off => "off (normal window)",
            PinMode::Smart => "smart (yields to active window)",
            PinMode::Always => "always on top",
        }
    }
}

fn current_mode() -> PinMode {
    PinMode::from_u8(MODE.load(Ordering::SeqCst))
}

/// How the current foreground window relates to the dock. Tracked distinctly so
/// behavior can diverge per state later; today Normal/Maximized/Fullscreen all
/// yield the dock below the active window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fg {
    /// The dock itself, the desktop/shell, or no window — keep the dock on top.
    DockOrNone,
    /// A normal app window — the dock drops just below it.
    Normal,
    /// A maximized app window (fills the work area; taskbar still visible).
    Maximized,
    /// A full-screen app window (covers the entire monitor).
    Fullscreen,
}

impl Fg {
    fn code(self) -> i32 {
        match self {
            Fg::DockOrNone => 0,
            Fg::Normal => 1,
            Fg::Maximized => 2,
            Fg::Fullscreen => 3,
        }
    }
}

/// Store the dock handle and spawn the foreground-watcher thread. Call once at
/// startup, before any `set_mode`. The thread lives for the process lifetime.
pub fn init(dock_hwnd: isize) {
    DOCK_HWND.store(dock_hwnd, Ordering::SeqCst);
    std::thread::spawn(|| unsafe { run_hook_thread() });
}

/// Register the terminal-viewport window so it shares the dock's pin behavior.
/// Call once at startup, after `init`. Safe if never called (no viewport).
pub fn init_viewport(viewport_hwnd: isize) {
    VIEWPORT_HWND.store(viewport_hwnd, Ordering::SeqCst);
}

/// Register the Settings window so the dock yields below it while it's in front.
/// Call once at startup, after `init`. Safe if never called.
pub fn init_settings(settings_hwnd: isize) {
    SETTINGS_HWND.store(settings_hwnd, Ordering::SeqCst);
}

fn is_settings_window(hwnd: HWND) -> bool {
    let s = SETTINGS_HWND.load(Ordering::SeqCst);
    s != 0 && hwnd.0 as isize == s
}

/// Set the pin mode (applies to the dock and, when registered, the viewport).
/// `Always`/`Off` set the topmost flags once; `Smart` evaluates the current
/// foreground immediately (so the windows yield at once if another window is
/// already active) and lets the hook take over from there.
pub fn set_mode(mode_str: &str) {
    let mode = PinMode::parse(mode_str);
    MODE.store(mode.as_u8(), Ordering::SeqCst);
    logging::log(&format!("pin: mode={}", mode.label()));

    let Some(dock) = dock_hwnd() else { return };
    match mode {
        PinMode::Off => {
            set_topmost(dock, &DOCK_TOPMOST, false);
            if let Some(vp) = viewport_hwnd() {
                set_topmost(vp, &VIEWPORT_TOPMOST, false);
            }
        }
        PinMode::Always => {
            set_topmost(dock, &DOCK_TOPMOST, true);
            if let Some(vp) = viewport_hwnd() {
                set_topmost(vp, &VIEWPORT_TOPMOST, true);
            }
        }
        PinMode::Smart => {
            LAST_STATE.store(-1, Ordering::SeqCst); // force a fresh log line
            let fg = unsafe { GetForegroundWindow() };
            apply(dock, fg);
        }
    }
}

fn dock_hwnd() -> Option<HWND> {
    match DOCK_HWND.load(Ordering::SeqCst) {
        0 => None,
        v => Some(HWND(v as *mut core::ffi::c_void)),
    }
}

fn viewport_hwnd() -> Option<HWND> {
    match VIEWPORT_HWND.load(Ordering::SeqCst) {
        0 => None,
        v => Some(HWND(v as *mut core::ffi::c_void)),
    }
}

/// The WinEvent callback — runs on the hook thread for every foreground change.
unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _id_thread: u32,
    _dwms: u32,
) {
    // EVENT_SYSTEM_FOREGROUND is always OBJID_WINDOW (0); ignore stray object ids.
    if id_object != 0 {
        return;
    }
    let Some(dock) = dock_hwnd() else { return };
    match current_mode() {
        // Smart re-stacks on every change; this already keeps the Settings window
        // above the dock (it classifies as a normal foreground window → yield).
        PinMode::Smart => apply(dock, hwnd),
        // Always is otherwise set-once, but the Settings window must still be
        // usable over the pin: yield below it while it's in front, then restore
        // the pin the instant focus leaves it (skip the re-top when already up,
        // so app-to-app switches don't churn the z-order).
        PinMode::Always => {
            if is_settings_window(hwnd) {
                place_below(dock, hwnd, &DOCK_TOPMOST);
                if let Some(vp) = viewport_hwnd() {
                    place_below(vp, dock, &VIEWPORT_TOPMOST);
                }
            } else if !DOCK_TOPMOST.load(Ordering::SeqCst) {
                set_topmost(dock, &DOCK_TOPMOST, true);
                if let Some(vp) = viewport_hwnd() {
                    set_topmost(vp, &VIEWPORT_TOPMOST, true);
                }
            }
        }
        // Off: the dock is a normal window; nothing to enforce.
        PinMode::Off => {}
    }
}

unsafe fn run_hook_thread() {
    let hook = SetWinEventHook(
        EVENT_SYSTEM_FOREGROUND,
        EVENT_SYSTEM_FOREGROUND,
        None,
        Some(win_event_proc),
        0,
        0,
        WINEVENT_OUTOFCONTEXT,
    );
    if hook.is_invalid() {
        logging::log("pin: SetWinEventHook failed; smart-pin disabled");
        return;
    }
    logging::log("pin: foreground watcher started");
    let mut msg = MSG::default();
    loop {
        let r = GetMessageW(&mut msg, None, 0, 0);
        if r.0 <= 0 {
            break; // 0 = WM_QUIT, -1 = error
        }
        let _ = DispatchMessageW(&msg);
    }
    let _ = UnhookWinEvent(hook);
}

/// Re-stack our windows relative to the foreground window `fg`. The viewport
/// counts as "ours": focusing it must not make the dock yield. When yielding,
/// the chain is active window → dock → viewport, so both stay above everything
/// except the app in use.
fn apply(dock: HWND, fg: HWND) {
    let viewport = viewport_hwnd();
    let ours = fg.0 == dock.0 || viewport.is_some_and(|vp| vp.0 == fg.0);
    let state = if fg.0.is_null() || ours {
        Fg::DockOrNone
    } else {
        classify(fg)
    };
    match state {
        Fg::DockOrNone => {
            set_topmost(dock, &DOCK_TOPMOST, true);
            if let Some(vp) = viewport {
                set_topmost(vp, &VIEWPORT_TOPMOST, true);
            }
        }
        Fg::Normal | Fg::Maximized | Fg::Fullscreen => {
            place_below(dock, fg, &DOCK_TOPMOST);
            if let Some(vp) = viewport {
                place_below(vp, dock, &VIEWPORT_TOPMOST);
            }
        }
    }
    log_state_change(state);
}

fn classify(fg: HWND) -> Fg {
    if is_shell_window(fg) {
        return Fg::DockOrNone;
    }
    // Full-screen first: a maximized window does NOT cover the taskbar, so the
    // monitor-rect test below distinguishes the two.
    if is_fullscreen(fg) {
        return Fg::Fullscreen;
    }
    if unsafe { IsZoomed(fg) }.as_bool() {
        return Fg::Maximized;
    }
    Fg::Normal
}

/// Raise a window to topmost (`on`) or clear topmost (`!on`). `topmost` is the
/// per-window flag mirror (`DOCK_TOPMOST` / `VIEWPORT_TOPMOST`).
fn set_topmost(hwnd: HWND, topmost: &AtomicBool, on: bool) {
    let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
    topmost.store(on, Ordering::SeqCst);
}

/// Place `hwnd` directly below `after` in the z-order (non-topmost). If the
/// window is currently topmost we clear that first; once it's already yielded,
/// the common case is a single reposition with no flash.
fn place_below(hwnd: HWND, after: HWND, topmost: &AtomicBool) {
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    unsafe {
        if topmost.load(Ordering::SeqCst) {
            let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
            topmost.store(false, Ordering::SeqCst);
        }
        let _ = SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, flags);
    }
}

fn log_state_change(state: Fg) {
    if LAST_STATE.swap(state.code(), Ordering::SeqCst) != state.code() {
        let placement = match state {
            Fg::DockOrNone => "on top",
            _ => "below active window",
        };
        logging::log(&format!("pin: foreground={state:?} -> dock {placement}"));
    }
}

/// Desktop / taskbar surfaces we should treat as "nothing to yield to".
fn is_shell_window(hwnd: HWND) -> bool {
    let mut buf = [0u16; 32];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        return false;
    }
    let class = String::from_utf16_lossy(&buf[..n as usize]);
    matches!(
        class.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    )
}

/// True when `hwnd` covers its entire monitor (taskbar area included) — the mark
/// of a full-screen window, as opposed to a merely maximized one.
fn is_fullscreen(hwnd: HWND) -> bool {
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return false;
    }
    let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        rcMonitor: RECT::default(),
        rcWork: RECT::default(),
        dwFlags: 0,
    };
    if !unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool() {
        return false;
    }
    let m = mi.rcMonitor;
    rect.left <= m.left && rect.top <= m.top && rect.right >= m.right && rect.bottom >= m.bottom
}
