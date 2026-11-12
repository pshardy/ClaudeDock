// Linked dragging of the dock panel and the terminal viewport.
//
// While the selected terminal is linked, dragging either window moves the
// other one with it and keeps the gap between their facing edges. If the
// follower would leave the work area of the dragged window's monitor, it moves
// to the dragged window's other side (`placement::follow`).
//
// Both windows are undecorated and dragged through `data-tauri-drag-region`,
// which enters the OS modal move loop. That loop sends WM_ENTERSIZEMOVE, then
// WM_MOVING on every mouse move with the proposed rect, then WM_EXITSIZEMOVE.
// Both HWNDs are subclassed to see those messages. The follower is moved with
// a synchronous SetWindowPos from inside WM_MOVING, so it tracks the cursor
// with no lag. Tauri's `Moved` event is not used: tao moves windows with
// SWP_ASYNCWINDOWPOS, so the follower's own move events would arrive late and
// pull the dragged window back. The follower never receives WM_MOVING, so
// moving it cannot start a feedback loop.
//
// A resize also runs the modal loop but sends WM_SIZING instead of WM_MOVING,
// so resizing a window never moves the other one.
//
// All geometry is in physical pixels on visible rects (DWM extended frame
// bounds), like `term::placement`. The frame insets measured at drag start
// convert between those and the outer rects Win32 reports and takes.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::OnceLock;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsIconic, IsWindowVisible, IsZoomed, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_MOVING,
};

use super::monitor;
use crate::logging;
use crate::term::placement::{self, Rect, Relation};

/// Identifies our subclass procedure on each HWND. Any value unique to this
/// procedure works.
const SUBCLASS_ID: usize = 0x4C4E4B; // "LNK"

static PANEL: AtomicIsize = AtomicIsize::new(0);
static VIEWPORT: AtomicIsize = AtomicIsize::new(0);
/// Whether a drag should move the partner window. True only while the
/// selected terminal is linked and the viewport is shown. `TermManager` sets
/// it whenever either of those changes.
static ENABLED: AtomicBool = AtomicBool::new(false);
/// Called on the UI thread when a move or resize of either window ends, so the
/// selected terminal can remember the new geometry.
static ON_DRAG_END: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// State of the drag in progress. Lives on the UI thread, which runs every
/// subclass procedure, so a thread-local needs no lock.
struct Drag {
    /// The window that is not being dragged.
    partner: HWND,
    /// Where the partner sits relative to the dragged window. `follow` may
    /// flip its side during the drag.
    rel: Relation,
    /// Visible rect position minus outer rect position of the dragged window.
    inset: (i32, i32),
    /// Outer size minus visible size of the dragged window. The visible size
    /// is derived from each proposed outer rect with it, so a DPI change in
    /// the middle of the drag, which resizes the window, is picked up.
    border: (i32, i32),
    /// Whether a WM_MOVING arrived. Tells a move from a resize at
    /// WM_EXITSIZEMOVE.
    moved: bool,
}

thread_local! {
    static DRAG: RefCell<Option<Drag>> = const { RefCell::new(None) };
}

/// Subclasses the panel and the viewport. Must run on the thread that created
/// both windows (Tauri's main thread, which runs `setup`), because
/// SetWindowSubclass fails across threads. `on_drag_end` runs after every move
/// or resize of either window ends, whether or not linking is enabled.
pub fn init(panel: isize, viewport: isize, on_drag_end: Box<dyn Fn() + Send + Sync>) {
    PANEL.store(panel, Ordering::Relaxed);
    VIEWPORT.store(viewport, Ordering::Relaxed);
    let _ = ON_DRAG_END.set(on_drag_end);
    for (name, h) in [("panel", panel), ("viewport", viewport)] {
        let ok = unsafe { SetWindowSubclass(hwnd(h), Some(subclass_proc), SUBCLASS_ID, 0) };
        if !ok.as_bool() {
            logging::log(&format!("link: SetWindowSubclass failed on the {name}; linked drag disabled"));
        }
    }
}

/// Turns linked dragging on or off. Callable from any thread. A drag that is
/// already in progress keeps the state it started with.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// Whether `h` is minimized or maximized. Its rect then says nothing about
/// where the user put the window, so linked dragging skips it.
fn is_min_or_max(h: isize) -> bool {
    let h = hwnd(h);
    unsafe { IsIconic(h).as_bool() || IsZoomed(h).as_bool() }
}

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut core::ffi::c_void)
}

/// Visible rect of `h` and its inset from the outer rect.
fn geometry(h: HWND) -> Option<(Rect, (i32, i32))> {
    let mut outer = RECT::default();
    unsafe { GetWindowRect(h, &mut outer) }.ok()?;
    let (x, y, w, hgt) = monitor::visible_bounds_of(h.0 as isize).unwrap_or((
        outer.left,
        outer.top,
        outer.right - outer.left,
        outer.bottom - outer.top,
    ));
    Some((Rect { x, y, w, h: hgt }, (x - outer.left, y - outer.top)))
}

/// Captures the drag state when a move or resize of `driver` starts. Returns
/// `None` when linking is off or the partner is hidden.
fn start_drag(driver: HWND) -> Option<Drag> {
    if !ENABLED.load(Ordering::Relaxed) {
        return None;
    }
    let (panel, viewport) = (PANEL.load(Ordering::Relaxed), VIEWPORT.load(Ordering::Relaxed));
    let partner = if driver.0 as isize == panel {
        hwnd(viewport)
    } else {
        hwnd(panel)
    };
    if !unsafe { IsWindowVisible(partner) }.as_bool()
        || is_min_or_max(panel)
        || is_min_or_max(viewport)
    {
        return None;
    }
    let mut outer = RECT::default();
    unsafe { GetWindowRect(driver, &mut outer) }.ok()?;
    let (dvis, inset) = geometry(driver)?;
    let (pvis, _) = geometry(partner)?;
    Some(Drag {
        partner,
        rel: placement::relation_of(dvis, pvis),
        inset,
        border: ((outer.right - outer.left) - dvis.w, (outer.bottom - outer.top) - dvis.h),
        moved: false,
    })
}

/// Moves the partner beside the dragged window's outer rect `outer`: the
/// proposed rect from WM_MOVING, or the final rect at WM_EXITSIZEMOVE.
fn follow(drag: &mut Drag, outer: &RECT) {
    let anchor = Rect {
        x: outer.left + drag.inset.0,
        y: outer.top + drag.inset.1,
        w: (outer.right - outer.left) - drag.border.0,
        h: (outer.bottom - outer.top) - drag.border.1,
    };
    // The partner is measured on every move, because crossing onto a monitor
    // with a different DPI resizes it.
    let Some((pvis, partner_inset)) = geometry(drag.partner) else {
        return;
    };
    let Some((wx, wy, ww, wh)) = monitor::work_area_of_rect(anchor.x, anchor.y, anchor.w, anchor.h)
    else {
        return;
    };
    let work = Rect { x: wx, y: wy, w: ww, h: wh };
    let (target, rel) = placement::follow(anchor, drag.rel, (pvis.w, pvis.h), work);
    drag.rel = rel;
    let _ = unsafe {
        SetWindowPos(
            drag.partner,
            None,
            target.x - partner_inset.0,
            target.y - partner_inset.1,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}

unsafe extern "system" fn subclass_proc(
    h: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    match msg {
        // Every DRAG access uses `try_borrow_mut`. A panic cannot unwind out
        // of this `extern "system"` function, so a nested message must skip
        // its work instead of aborting the process.
        WM_ENTERSIZEMOVE => {
            let drag = start_drag(h);
            DRAG.with(|d| {
                if let Ok(mut slot) = d.try_borrow_mut() {
                    *slot = drag;
                }
            });
        }
        WM_MOVING => {
            // lParam points at the proposed outer rect. It is only read here,
            // so the move itself proceeds unchanged.
            let proposed = lparam.0 as *const RECT;
            if !proposed.is_null() {
                let proposed = unsafe { *proposed };
                DRAG.with(|d| {
                    if let Ok(mut slot) = d.try_borrow_mut() {
                        if let Some(drag) = slot.as_mut() {
                            drag.moved = true;
                            follow(drag, &proposed);
                        }
                    }
                });
            }
        }
        WM_EXITSIZEMOVE => {
            // One last follow from the window's final rect, in case the move
            // ended somewhere other than the last proposed rect, such as a
            // snap applied before this message. Skipped after a resize, which
            // must never move the partner.
            let drag = DRAG.with(|d| d.try_borrow_mut().ok().and_then(|mut slot| slot.take()));
            if let Some(mut drag) = drag.filter(|d| d.moved) {
                let mut outer = RECT::default();
                if unsafe { GetWindowRect(h, &mut outer) }.is_ok() {
                    follow(&mut drag, &outer);
                }
            }
            if let Some(cb) = ON_DRAG_END.get() {
                cb();
            }
        }
        _ => {}
    }
    unsafe { DefSubclassProc(h, msg, wparam, lparam) }
}
