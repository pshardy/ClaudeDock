// The session row's context menu, built as a real Windows popup menu.
//
// It used to be an HTML menu inside the panel's webview. A webview can only
// paint inside its own window, and the panel is 380 logical pixels wide, so a
// menu near an edge lost items and every submenu was clipped by the frame. A
// native menu is its own OS window, so it hangs outside the panel and Windows
// flips it at the screen edge on its own.
//
// What the move costs: the items are built here rather than in React, and they
// are drawn by Windows, so they carry no icons and follow the window theme
// instead of the app's palette. What it keeps: the same labels, the same
// conditions on which items appear, and the same actions. The plan-review
// labels now read `plan::decide_review` directly, so that rule has one home
// again instead of a Rust copy and a TypeScript copy.
//
// Menu ids carry the session they belong to, as `sess:<action>:<session_id>`.
// The menu is rebuilt on every right-click, so nothing here is cached and the
// checkmarks always describe the session as it is right now.

use crate::logging;
use crate::plan;
use crate::settings::SettingsStore;
use crate::state::SessionRegistry;
use crate::term::TermManager;
use crate::watcher::{WatcherMsg, WatcherTx};
use tauri::{
    menu::{CheckMenuItem, ContextMenu, IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu},
    AppHandle, Emitter, Manager, Runtime, Window,
};

/// Marks the ids this module owns. The app-wide menu-event listener also sees
/// tray items, so it hands over only ids starting with this.
pub const ID_PREFIX: &str = "sess:";

/// The event the panel listens for to open its inline rename box. Renaming is
/// the one action that isn't a backend mutation — it puts an input on the row —
/// so the menu asks the frontend to do it.
const RENAME_EVENT: &str = "session-rename";

fn item_id(action: &str, session_id: &str) -> String {
    format!("{ID_PREFIX}{action}:{session_id}")
}

/// The fields of a session that decide what its menu says. Read once, under the
/// registry lock, so the menu can't be built from two different snapshots.
struct Row {
    ended: bool,
    has_custom_name: bool,
    muted: bool,
    plan_review: Option<bool>,
    dock_terminal: bool,
}

fn read_row<R: Runtime>(app: &AppHandle<R>, session_id: &str) -> Option<Row> {
    let registry = app.try_state::<SessionRegistry>()?;
    let list = registry.lock().ok()?;
    let s = list.iter().find(|s| s.session_id == session_id)?;
    Some(Row {
        ended: s.ended_at.is_some(),
        has_custom_name: s
            .custom_name
            .as_deref()
            .is_some_and(|n| !n.trim().is_empty()),
        muted: s.muted,
        plan_review: s.plan_review,
        dock_terminal: s.dock_terminal_id.is_some(),
    })
}

/// Build this session's menu and show it at the cursor.
///
/// This blocks until the user picks an item or dismisses the menu, because
/// Windows runs a popup menu in its own modal message loop. Call it from an
/// async command so the block lands on a worker thread, not the event loop.
pub fn popup_session_menu<R: Runtime>(
    app: &AppHandle<R>,
    window: Window<R>,
    session_id: &str,
) -> Result<(), String> {
    let row = read_row(app, session_id)
        .ok_or_else(|| "That session is no longer in the list.".to_string())?;
    let menu = if row.ended {
        tombstone_menu(app, session_id)
    } else {
        live_menu(app, session_id, &row)
    }
    .map_err(|e| format!("couldn't build the menu: {e}"))?;

    menu.popup(window)
        .map_err(|e| format!("couldn't show the menu: {e}"))
}

/// A recently-ended row can't be muted or renamed; it can only be dropped.
fn tombstone_menu<R: Runtime>(app: &AppHandle<R>, session_id: &str) -> tauri::Result<Menu<R>> {
    let dismiss = MenuItem::with_id(
        app,
        item_id("dismiss", session_id),
        "Remove from recently ended",
        true,
        None::<&str>,
    )?;
    Menu::with_items(app, &[&dismiss])
}

fn live_menu<R: Runtime>(app: &AppHandle<R>, session_id: &str, row: &Row) -> tauri::Result<Menu<R>> {
    let rename = MenuItem::with_id(
        app,
        item_id("rename", session_id),
        "Rename",
        true,
        None::<&str>,
    )?;
    // Only when there's a manual name to clear — otherwise it's already auto.
    let reset = row
        .has_custom_name
        .then(|| {
            MenuItem::with_id(
                app,
                item_id("reset-name", session_id),
                "Reset to auto title",
                true,
                None::<&str>,
            )
        })
        .transpose()?;
    let mute = MenuItem::with_id(
        app,
        item_id(if row.muted { "unmute" } else { "mute" }, session_id),
        if row.muted {
            "Unmute notifications"
        } else {
            "Mute notifications"
        },
        true,
        None::<&str>,
    )?;
    let separator = PredefinedMenuItem::separator(app)?;
    let plans = plan_submenu(app, session_id, row)?;

    let mut items: Vec<&dyn IsMenuItem<R>> = vec![&rename];
    if let Some(reset) = reset.as_ref() {
        items.push(reset);
    }
    items.push(&mute);
    items.push(&separator);
    items.push(&plans);
    Menu::with_items(app, &items)
}

/// The plan-review choice, as a submenu whose own label states the answer today.
/// Three related settings on one line beat three top-level items.
fn plan_submenu<R: Runtime>(
    app: &AppHandle<R>,
    session_id: &str,
    row: &Row,
) -> tauri::Result<Submenu<R>> {
    // What the global Plan review setting alone would say for this session —
    // the same rule the hook path runs, with the override left out.
    let scope = app
        .try_state::<SettingsStore>()
        .and_then(|s| s.read().ok().map(|g| g.plan_review_scope.clone()))
        .unwrap_or_else(|| crate::settings::PLAN_REVIEW_DOCK.to_string());
    let inherited = plan::decide_review(&scope, Some((None, row.dock_terminal))).is_yes();

    let title = match row.plan_review {
        Some(true) => "Plans: a window",
        Some(false) => "Plans: its terminal",
        None => "Plans: follow setting",
    };
    let follow = CheckMenuItem::with_id(
        app,
        item_id("plan-inherit", session_id),
        if inherited {
            "Follow setting (a window)"
        } else {
            "Follow setting (its terminal)"
        },
        true,
        row.plan_review.is_none(),
        None::<&str>,
    )?;
    let in_window = CheckMenuItem::with_id(
        app,
        item_id("plan-window", session_id),
        "A window",
        true,
        row.plan_review == Some(true),
        None::<&str>,
    )?;
    let in_terminal = CheckMenuItem::with_id(
        app,
        item_id("plan-terminal", session_id),
        "Its terminal",
        true,
        row.plan_review == Some(false),
        None::<&str>,
    )?;
    Submenu::with_items(app, title, true, &[&follow, &in_window, &in_terminal])
}

/// Act on a menu id this module owns. Ids from anywhere else (the tray) are
/// ignored, as are ids we no longer recognise.
pub fn handle_event<R: Runtime>(app: &AppHandle<R>, id: &str) {
    let Some(rest) = id.strip_prefix(ID_PREFIX) else {
        return;
    };
    let Some((action, session_id)) = rest.split_once(':') else {
        return;
    };
    let session_id = session_id.to_string();
    // One line per actual choice, like PLANREV — opening a menu logs nothing.
    logging::log(&format!("MENU {action} session={session_id}"));
    match action {
        // The rename box lives on the row, so the panel opens it.
        "rename" => {
            let _ = app.emit_to("main", RENAME_EVENT, &session_id);
        }
        "reset-name" => reset_name(app, &session_id),
        "mute" => send(
            app,
            WatcherMsg::SetMuted {
                session_id,
                muted: true,
            },
        ),
        "unmute" => send(
            app,
            WatcherMsg::SetMuted {
                session_id,
                muted: false,
            },
        ),
        "plan-inherit" => send(
            app,
            WatcherMsg::SetPlanReview {
                session_id,
                plan_review: None,
            },
        ),
        "plan-window" => send(
            app,
            WatcherMsg::SetPlanReview {
                session_id,
                plan_review: Some(true),
            },
        ),
        "plan-terminal" => send(
            app,
            WatcherMsg::SetPlanReview {
                session_id,
                plan_review: Some(false),
            },
        ),
        "dismiss" => send(
            app,
            WatcherMsg::DismissEnded {
                session_id: Some(session_id),
            },
        ),
        _ => {}
    }
}

/// Clear the manual name on both sides. A dock terminal and the session running
/// inside it share one name, so resetting one without the other splits them.
fn reset_name<R: Runtime>(app: &AppHandle<R>, session_id: &str) {
    let term_id = app.try_state::<SessionRegistry>().and_then(|reg| {
        let list = reg.lock().ok()?;
        list.iter()
            .find(|s| s.session_id == session_id)
            .and_then(|s| s.dock_terminal_id.clone())
    });
    send(
        app,
        WatcherMsg::SetName {
            session_id: session_id.to_string(),
            custom_name: None,
        },
    );
    if let (Some(term_id), Some(mgr)) = (term_id, app.try_state::<TermManager>()) {
        // An empty title resets the terminal to its folder name.
        let _ = mgr.rename(app, &term_id, "");
    }
}

/// Send one message to the watcher actor, the single writer of the session map.
/// The only failure is the actor being gone (the app is exiting), where there is
/// nothing left to change.
fn send<R: Runtime>(app: &AppHandle<R>, msg: WatcherMsg) {
    if let Some(tx) = app.try_state::<WatcherTx>() {
        let _ = tx.send(msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The id has to survive a round trip, because the session id is a UUID that
    /// travels inside it and the action is parsed off the front.
    #[test]
    fn ids_round_trip_action_and_session() {
        let id = item_id("plan-window", "b9ce609c-1111-2222-3333-444455556666");
        let rest = id.strip_prefix(ID_PREFIX).expect("prefix");
        let (action, session) = rest.split_once(':').expect("split");
        assert_eq!(action, "plan-window");
        assert_eq!(session, "b9ce609c-1111-2222-3333-444455556666");
    }

    /// Tray ids share the menu-event channel with ours, so the handler has to
    /// leave them alone rather than parse them into a session action.
    #[test]
    fn foreign_ids_are_not_ours() {
        for id in ["quit", "autostart", "install_hooks", "show", "settings"] {
            assert!(id.strip_prefix(ID_PREFIX).is_none(), "{id} looked like ours");
        }
    }
}
