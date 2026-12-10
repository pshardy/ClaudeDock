// The default position and size of the dock: "Set Default Position and Size"
// and "Reset to Default Position and Size" in Settings, and "Reset to Default
// Position" in the tray menu.
//
// The default is the visible rects of the panel and the terminal viewport,
// stored in `Settings::default_layout`. Resetting moves the panel back to its
// rect and gives every terminal the default as its remembered geometry, linked
// to the panel. The viewport is one window shared by all terminals, so moving
// the window alone would be undone at the next terminal switch.

use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_window_state::AppHandleExt;

use crate::settings::{self, Settings};
use crate::term::{self, placement::Rect};

/// Saves the panel's and the viewport's current rects as the default.
/// Fails when no terminal viewport is open, because then there is no viewport
/// rect to save, and when either window is minimized or maximized, because
/// then its rect is not one the user placed. Returns the updated settings.
///
/// With `apply_to_all`, every open terminal also takes the new default as its
/// remembered geometry and is linked to the panel again, as `reset` does.
/// Neither window moves: both are already at the rects just saved, so the
/// viewport is not placed again (see `TermManager::adopt_layout`). Without
/// it, only terminals that have no remembered geometry yet use the new
/// default.
pub fn save_default<R: Runtime>(app: &AppHandle<R>, apply_to_all: bool) -> Result<Settings, String> {
    let layout = term::current_layout(app).ok_or_else(|| {
        let viewport_open = app
            .get_webview_window("terminal")
            .and_then(|w| w.is_visible().ok())
            .unwrap_or(false);
        if viewport_open {
            "Restore the dock and the terminal from minimized or maximized first.".to_string()
        } else {
            "Open a terminal first, so its position can be saved with the dock's.".to_string()
        }
    })?;
    crate::logging::log(&format!("layout: default saved {layout:?} apply_to_all={apply_to_all}"));
    let saved = settings::set_default_layout(app, Some(layout));
    if apply_to_all {
        if let Some(mgr) = app.try_state::<term::TermManager>() {
            mgr.adopt_layout(app, &layout);
        }
    }
    Ok(saved)
}

/// Moves the panel and the viewport to the saved default and applies it to
/// every terminal. Shows the panel if it was hidden. Fails when no default is
/// saved.
pub fn reset<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let layout = settings::read(app)
        .default_layout
        .ok_or_else(|| "No default position is saved yet.".to_string())?;
    let panel = app
        .get_webview_window("main")
        .ok_or_else(|| "The dock panel is not available.".to_string())?;
    // Not shown through `show_panel`, whose viewport sync would place the
    // viewport against the panel's old position first.
    let panel_at = move_panel(&panel, layout.panel);
    let _ = panel.set_focus();
    if let Some(mgr) = app.try_state::<term::TermManager>() {
        mgr.apply_layout(app, &layout, panel_at);
    }
    // Save now instead of at exit, so a crash does not bring back the old spot.
    let _ = app.save_window_state(crate::PANEL_STATE_FLAGS);
    Ok(())
}

/// Shows the panel, moves it so its visible rect is `target`, and returns the
/// visible rect it ended up at. Returns `None` if a window or monitor query
/// failed, and the caller should then read the panel's position itself.
///
/// A `target` that sticks out of its monitor, because a monitor was unplugged
/// or rearranged since it was saved, is first fitted into that monitor's work
/// area (`placement::fit_onto`).
///
/// The panel is moved twice: once before it is shown, so it does not appear
/// at its old position first, and once after. The second move corrects two
/// errors. A hidden window's frame bounds may not match its shown ones, and
/// moving onto a monitor with a different DPI changes the invisible resize
/// border. All callers run on the main thread, where Tauri applies window
/// changes immediately, so the rects read back are the new ones.
#[cfg(windows)]
fn move_panel<R: Runtime>(panel: &tauri::WebviewWindow<R>, target: Rect) -> Option<Rect> {
    use term::placement;
    let fitted = crate::win::monitor::monitor_of_rect(target.x, target.y, target.w, target.h).map(
        |((mx, my, mw, mh), (wx, wy, ww, wh))| {
            placement::fit_onto(
                target,
                Rect { x: mx, y: my, w: mw, h: mh },
                Rect { x: wx, y: wy, w: ww, h: wh },
            )
        },
    );
    if let Some(t) = fitted {
        set_visible_rect(panel, t);
    }
    let _ = panel.show();
    let t = fitted?;
    set_visible_rect(panel, t)?;
    term::window_rects(panel).map(|(_, visible)| visible)
}

/// Sets the panel's position and size so its visible rect becomes `target`,
/// using the frame insets it has now. `None` if a query failed.
#[cfg(windows)]
fn set_visible_rect<R: Runtime>(panel: &tauri::WebviewWindow<R>, target: Rect) -> Option<()> {
    let (outer, visible) = term::window_rects(panel)?;
    let inner = panel.inner_size().ok()?;
    let (x, y, w, h) = term::placement::to_window_coords(
        target,
        visible,
        outer,
        (inner.width as i32, inner.height as i32),
    );
    let _ = panel.set_position(tauri::PhysicalPosition::new(x, y));
    let _ = panel.set_size(tauri::PhysicalSize::new(w.max(1) as u32, h.max(1) as u32));
    Some(())
}

#[cfg(not(windows))]
fn move_panel<R: Runtime>(panel: &tauri::WebviewWindow<R>, _target: Rect) -> Option<Rect> {
    let _ = panel.show();
    None
}
