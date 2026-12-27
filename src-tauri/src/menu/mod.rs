// The context menus for a session row and for a repo group heading, both built
// as real Windows popup menus.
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
// Menu ids carry what they act on, as `sess:<action>:<session_id>` or
// `grp:<action>:<generation>:<group_key>`. Both menus are rebuilt on every
// right-click, so nothing here is cached and the checkmarks always describe the
// state right now.
//
// A pick does NOT arrive while the popup is up. muda opens the menu with
// `TPM_RETURNCMD`, so the modal loop ends and hands back the chosen id, and
// Tauri forwards that through the event-loop proxy — the handler runs a turn
// later, after `popup` has returned. Anything an action needs must therefore
// live in the id itself, or outlive the call (see `OPEN_GROUP`).
//
// The GROUP menu changes every session under one heading at once. That raises
// the question every bulk property editor has to answer: what does a control
// show when the things it edits disagree? The answer here is the same as those
// editors give — say "mixed" and check nothing. A plan-review submenu whose
// sessions disagree is titled "Plans: mixed" and has no radio selected, so
// picking one reads as "make them all this", never as "this is what they are".
// Mute is a toggle rather than a choice, so a mixed group simply gets BOTH
// "Mute all" and "Unmute all"; a uniform group gets only the one that changes
// anything. Either way the menu never claims a shared value that isn't there.
//
// The frontend hands over the session ids rather than the group's key, and the
// menu acts on exactly those. The rule for which sessions belong to a group
// lives in the panel (`@/lib/grouping`), and so does the setting that hides SDK
// sessions — so this is the only way the menu is guaranteed to act on the rows
// the user can actually see.

use crate::logging;
use crate::plan;
use crate::remote::client::RemoteManager;
use crate::remote::proto::Action;
use crate::settings::SettingsStore;
use crate::state::SessionRegistry;
use crate::term::TermManager;
use crate::watcher::{WatcherMsg, WatcherTx};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::{
    menu::{CheckMenuItem, ContextMenu, IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu},
    AppHandle, Emitter, Manager, Runtime, Window,
};

/// Marks the session-menu ids this module owns. The app-wide menu-event listener
/// also sees tray items, so it hands over only ids starting with this or
/// `GROUP_PREFIX`.
pub const ID_PREFIX: &str = "sess:";

/// Marks the group-menu ids. Deliberately not a prefix of `ID_PREFIX`, so the
/// two never collide when `handle_event` picks them apart.
pub const GROUP_PREFIX: &str = "grp:";

/// Marks the menu ids of a session on another PC: `rem:<action>:<key>`, with the
/// key of `remote::client::SessionView`. These menus have only what the other
/// PC's dock can do, so plan review is missing: with the terminal open here,
/// plans are answered in it.
pub const REMOTE_PREFIX: &str = "rem:";

/// The event the panel listens for to open its inline rename box. Renaming is
/// the one action that isn't a backend mutation — it puts an input on the row —
/// so the menu asks the frontend to do it.
const RENAME_EVENT: &str = "session-rename";

/// The same, for a group heading. The payload is the group's key, since the
/// group's name is panel state and the backend never stores it.
const GROUP_RENAME_EVENT: &str = "group-rename";

fn item_id(action: &str, session_id: &str) -> String {
    format!("{ID_PREFIX}{action}:{session_id}")
}

/// A group item's id: `grp:<action>:<generation>:<key>`. The key is a path and
/// holds a drive colon, which is fine — neither the action nor the generation
/// contains one, so two `split_once(':')` cuts land in the right places and the
/// whole remainder is the key. See `OPEN_GROUP` for what the generation is for.
fn group_item_id(action: &str, generation: u64, group_key: &str) -> String {
    format!("{GROUP_PREFIX}{action}:{generation}:{group_key}")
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
    let list = crate::state::read_registry(&registry);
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

/// Build the menu of a session on another PC and show it at the cursor. Blocks
/// like `popup_session_menu`.
pub fn popup_remote_menu<R: Runtime>(app: &AppHandle<R>, window: Window<R>, key: &str) -> Result<(), String> {
    let session = app
        .state::<RemoteManager>()
        .session(key)
        .ok_or_else(|| "That session is no longer in the list.".to_string())?;
    let mut entries: Vec<(&str, &str)> = Vec::new();
    if session.ended {
        entries.push(("dismiss", "Remove from recently ended"));
    } else {
        entries.push(("rename", "Rename"));
        if session.has_custom_name {
            entries.push(("reset-name", "Reset to auto title"));
        }
        entries.push(if session.muted {
            ("unmute", "Unmute notifications")
        } else {
            ("mute", "Mute notifications")
        });
    }
    let build = || -> tauri::Result<Menu<R>> {
        let menu = Menu::new(app)?;
        for (action, label) in entries {
            menu.append(&MenuItem::with_id(app, format!("{REMOTE_PREFIX}{action}:{key}"), label, true, None::<&str>)?)?;
        }
        Ok(menu)
    };
    build()
        .map_err(|e| format!("couldn't build the menu: {e}"))?
        .popup(window)
        .map_err(|e| format!("couldn't show the menu: {e}"))
}

/// Act on a pick from the menu of a session on another PC.
fn handle_remote_event<R: Runtime>(app: &AppHandle<R>, rest: &str) {
    let Some((action, key)) = rest.split_once(':') else {
        return;
    };
    logging::log(&format!("MENU {action} session={key}"));
    if action == "rename" {
        let _ = app.emit_to("main", RENAME_EVENT, key);
        return;
    }
    let Some(s) = app.state::<RemoteManager>().session(key) else {
        return;
    };
    let request = match action {
        "reset-name" => Action::Rename {
            session: Some(s.id),
            terminal: s.terminal.as_deref().and_then(|t| t.rsplit('/').next()).map(str::to_string),
            name: String::new(),
        },
        "mute" | "unmute" => Action::Mute { sessions: vec![s.id], muted: action == "mute" },
        "dismiss" => Action::Dismiss { session: s.id },
        _ => return,
    };
    ask_remote(app, s.pc, request);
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
    // What the global Plan window setting alone would say for this session —
    // the same rule the hook path runs, with the override left out.
    let scope = plan_scope(app);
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

// ---------------------------------------------------------------------------
// The repo group's menu
// ---------------------------------------------------------------------------

/// The rows the last group menu acts on, tagged with that menu's generation.
///
/// Menu ids can only carry the group's key, but the actions need the session
/// ids, and the frontend is the one that knows which sessions a heading covers.
/// So the ids are parked here while the menu is up.
///
/// The entry is deliberately NOT cleared when the menu closes, because the pick
/// does not arrive while `popup` is blocked. muda opens the menu with
/// `TPM_RETURNCMD`, so the modal loop ends and returns the chosen id, and Tauri
/// then forwards that through the event-loop proxy — `handle_event` runs a turn
/// later, after `popup` has already returned. The rows have to outlive the call.
///
/// That is what the generation is for. It is stamped into every item id, so a
/// pick can only spend the rows of the menu it came from. A second group menu
/// opened before the first pick is delivered replaces the slot, and the stale
/// pick then finds no rows and does nothing — rather than acting on the wrong
/// group's sessions.
static OPEN_GROUP: Mutex<Option<(u64, GroupMembers)>> = Mutex::new(None);

/// The sessions that a group menu acts on.
#[derive(Clone, Default)]
struct GroupMembers {
    local: Vec<String>,
    /// Sessions on other PCs, by `remote::client::SessionView::key`. They can be
    /// muted. Plan review doesn't apply to them (see `REMOTE_PREFIX`).
    remote: Vec<String>,
}

/// Hands out one generation per group menu opened. Wrapping would take
/// 2^64 right-clicks.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(0);

/// One reading across a group: `Some(v)` when every session agrees on `v`,
/// `None` when they disagree. The empty case cannot arise — a heading only
/// exists because it has rows — and reads as "disagree", which shows as mixed.
fn shared<T: PartialEq>(values: impl IntoIterator<Item = T>) -> Option<T> {
    let mut it = values.into_iter();
    let first = it.next()?;
    it.all(|v| v == first).then_some(first)
}

/// The global Plan window setting, or the built-in default when settings are
/// unreadable. Shared by both menus so they can't disagree about it.
fn plan_scope<R: Runtime>(app: &AppHandle<R>) -> String {
    app.try_state::<SettingsStore>()
        .and_then(|s| s.read().ok().map(|g| g.plan_review_scope.clone()))
        .unwrap_or_else(|| crate::settings::PLAN_REVIEW_DOCK.to_string())
}

/// What the group's menu needs to know about the sessions under one heading.
/// Read once, under the registry lock, so every item describes one moment.
struct GroupRows {
    /// What the menu's actions act on — the sessions the panel named that are
    /// still live. Parking the raw list instead would aim a bulk action at
    /// tombstones as well; they no-op today, and this keeps it that way.
    members: GroupMembers,
    count: usize,
    all_muted: bool,
    any_muted: bool,
    /// `Some(x)` when every session carries the override `x`; `None` when they
    /// disagree, which the plan submenu shows as "mixed".
    plan_review: Option<Option<bool>>,
    /// What "follow the setting" works out to, when it works out the same for
    /// every session. `None` when it doesn't — a group holding both a dock
    /// terminal and a VS Code session resolves the "dock" scope two ways, and
    /// naming either one on the item would be a lie.
    inherited: Option<bool>,
}

fn read_group<R: Runtime>(app: &AppHandle<R>, session_ids: &[String], remote_keys: &[String]) -> Option<GroupRows> {
    let scope = plan_scope(app);
    // Before the registry is locked, so the two locks are never held together.
    let manager = app.state::<RemoteManager>();
    let remote: Vec<_> = remote_keys.iter().filter_map(|k| manager.session(k)).filter(|s| !s.ended).collect();
    let registry = app.try_state::<SessionRegistry>()?;
    let list = crate::state::read_registry(&registry);
    let rows: Vec<&crate::watcher::SessionSnapshot> = session_ids
        .iter()
        .filter_map(|id| list.iter().find(|s| &s.session_id == id))
        .filter(|s| s.ended_at.is_none())
        .collect();
    if rows.is_empty() && remote.is_empty() {
        return None;
    }
    Some(GroupRows {
        members: GroupMembers {
            local: rows.iter().map(|s| s.session_id.clone()).collect(),
            remote: remote.iter().map(|s| s.key.clone()).collect(),
        },
        count: rows.len() + remote.len(),
        all_muted: rows.iter().all(|s| s.muted) && remote.iter().all(|s| s.muted),
        any_muted: rows.iter().any(|s| s.muted) || remote.iter().any(|s| s.muted),
        plan_review: shared(rows.iter().map(|s| s.plan_review)),
        inherited: shared(rows.iter().map(|s| {
            plan::decide_review(&scope, Some((None, s.dock_terminal_id.is_some()))).is_yes()
        })),
    })
}

/// Build a repo group's menu and show it at the cursor. Blocks until the menu
/// closes, for the same reason `popup_session_menu` does.
///
/// `label` is what the heading shows right now and `renamed` says whether that
/// is the user's own name — both come from the panel, which owns group names.
pub fn popup_group_menu<R: Runtime>(
    app: &AppHandle<R>,
    window: Window<R>,
    group_key: &str,
    label: &str,
    renamed: bool,
    session_ids: Vec<String>,
    remote_keys: Vec<String>,
) -> Result<(), String> {
    let rows = read_group(app, &session_ids, &remote_keys)
        .ok_or_else(|| "Those sessions are no longer in the list.".to_string())?;
    // Park the rows under this menu's generation. The pick arrives after this
    // call returns, so they have to stay behind — see `OPEN_GROUP`.
    let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
    *OPEN_GROUP.lock().unwrap_or_else(|p| p.into_inner()) = Some((generation, rows.members.clone()));

    let menu = group_menu(app, group_key, label, renamed, generation, &rows)
        .map_err(|e| format!("couldn't build the menu: {e}"))?;
    menu.popup(window)
        .map_err(|e| format!("couldn't show the menu: {e}"))
}

fn group_menu<R: Runtime>(
    app: &AppHandle<R>,
    group_key: &str,
    label: &str,
    renamed: bool,
    generation: u64,
    rows: &GroupRows,
) -> tauri::Result<Menu<R>> {
    // A disabled first line naming what the menu acts on. Every item below
    // changes several sessions at once, so the menu says which heading it came
    // from and how many rows that is.
    //
    // This is the only label built from text the user or the filesystem chose,
    // and Windows reads `&` in a menu label as "underline the next letter". A
    // repo folder called `R&D` would show up as `RD`, so the `&` is doubled.
    let header = MenuItem::with_id(
        app,
        group_item_id("label", generation, group_key),
        format!(
            "{} — {} session{}",
            label.replace('&', "&&"),
            rows.count,
            if rows.count == 1 { "" } else { "s" }
        ),
        false,
        None::<&str>,
    )?;
    let rename = MenuItem::with_id(
        app,
        group_item_id("rename", generation, group_key),
        "Rename group",
        true,
        None::<&str>,
    )?;
    // Only when there is a group name to clear — otherwise the heading already
    // shows the folder's own name.
    let reset = renamed
        .then(|| {
            MenuItem::with_id(
                app,
                group_item_id("reset-name", generation, group_key),
                "Reset to folder name",
                true,
                None::<&str>,
            )
        })
        .transpose()?;
    // A uniform group gets only the item that changes something. A group whose
    // sessions disagree gets both, and that pair IS how the menu says "mixed" —
    // there is no third state a Windows menu item can show.
    let mute = (!rows.all_muted)
        .then(|| {
            MenuItem::with_id(
                app,
                group_item_id("mute", generation, group_key),
                "Mute all notifications",
                true,
                None::<&str>,
            )
        })
        .transpose()?;
    let unmute = rows
        .any_muted
        .then(|| {
            MenuItem::with_id(
                app,
                group_item_id("unmute", generation, group_key),
                "Unmute all notifications",
                true,
                None::<&str>,
            )
        })
        .transpose()?;
    let sep_a = PredefinedMenuItem::separator(app)?;
    let sep_b = PredefinedMenuItem::separator(app)?;
    let sep_c = PredefinedMenuItem::separator(app)?;
    let plans = group_plan_submenu(app, group_key, generation, rows)?;

    let mut items: Vec<&dyn IsMenuItem<R>> = vec![&header, &sep_a, &rename];
    if let Some(reset) = reset.as_ref() {
        items.push(reset);
    }
    items.push(&sep_b);
    if let Some(mute) = mute.as_ref() {
        items.push(mute);
    }
    if let Some(unmute) = unmute.as_ref() {
        items.push(unmute);
    }
    if !rows.members.local.is_empty() {
        items.push(&sep_c);
        items.push(&plans);
    }
    Menu::with_items(app, &items)
}

/// The group's plan-review choice. Same three options as one session's, but the
/// title states the shared answer or says "mixed", and a mixed group has nothing
/// checked — so picking an option reads as "make them all this".
fn group_plan_submenu<R: Runtime>(
    app: &AppHandle<R>,
    group_key: &str,
    generation: u64,
    rows: &GroupRows,
) -> tauri::Result<Submenu<R>> {
    let title = match rows.plan_review {
        Some(Some(true)) => "Plans: a window",
        Some(Some(false)) => "Plans: its terminal",
        Some(None) => "Plans: follow setting",
        None => "Plans: mixed",
    };
    let follow_label = match rows.inherited {
        Some(true) => "Follow setting (a window)",
        Some(false) => "Follow setting (its terminal)",
        None => "Follow setting",
    };
    let follow = CheckMenuItem::with_id(
        app,
        group_item_id("plan-inherit", generation, group_key),
        follow_label,
        true,
        rows.plan_review == Some(None),
        None::<&str>,
    )?;
    let in_window = CheckMenuItem::with_id(
        app,
        group_item_id("plan-window", generation, group_key),
        "A window",
        true,
        rows.plan_review == Some(Some(true)),
        None::<&str>,
    )?;
    let in_terminal = CheckMenuItem::with_id(
        app,
        group_item_id("plan-terminal", generation, group_key),
        "Its terminal",
        true,
        rows.plan_review == Some(Some(false)),
        None::<&str>,
    )?;
    Submenu::with_items(app, title, true, &[&follow, &in_window, &in_terminal])
}

/// What the panel is asked to do to a group's name. Renaming and clearing both
/// land in the panel because group names are panel state — the backend keeps
/// none.
#[derive(Clone, serde::Serialize)]
struct GroupRenameRequest {
    key: String,
    /// True clears the name back to the folder's; false opens the rename box.
    reset: bool,
}

/// The sessions parked for menu `generation`, or none when a newer group menu has
/// already replaced them.
fn open_group_rows(generation: u64) -> GroupMembers {
    OPEN_GROUP
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .filter(|(gen, _)| *gen == generation)
        .map(|(_, members)| members.clone())
        .unwrap_or_default()
}

fn handle_group_event<R: Runtime>(app: &AppHandle<R>, rest: &str) {
    let Some((action, rest)) = rest.split_once(':') else {
        return;
    };
    let Some((generation, group_key)) = rest.split_once(':') else {
        return;
    };
    let Ok(generation) = generation.parse::<u64>() else {
        return;
    };
    let GroupMembers { local: session_ids, remote } = open_group_rows(generation);
    // One line per actual choice, with the row count, so the log shows how wide
    // a bulk action reached. A count of 0 on a mute or plan action means the
    // pick came from a menu whose rows have already been replaced.
    logging::log(&format!(
        "MENU group {action} rows={} key={group_key}",
        session_ids.len() + remote.len()
    ));
    if matches!(action, "mute" | "unmute") {
        mute_remote(app, &remote, action == "mute");
    }
    match action {
        "rename" | "reset-name" => {
            let _ = app.emit_to(
                "main",
                GROUP_RENAME_EVENT,
                GroupRenameRequest {
                    key: group_key.to_string(),
                    reset: action == "reset-name",
                },
            );
        }
        "mute" => send(
            app,
            WatcherMsg::SetMuted {
                session_ids,
                muted: true,
            },
        ),
        "unmute" => send(
            app,
            WatcherMsg::SetMuted {
                session_ids,
                muted: false,
            },
        ),
        "plan-inherit" => send(
            app,
            WatcherMsg::SetPlanReview {
                session_ids,
                plan_review: None,
            },
        ),
        "plan-window" => send(
            app,
            WatcherMsg::SetPlanReview {
                session_ids,
                plan_review: Some(true),
            },
        ),
        "plan-terminal" => send(
            app,
            WatcherMsg::SetPlanReview {
                session_ids,
                plan_review: Some(false),
            },
        ),
        // "label" is the disabled heading, which cannot be picked anyway.
        _ => {}
    }
}

/// Act on a menu id this module owns. Ids from anywhere else (the tray) are
/// ignored, as are ids we no longer recognise.
pub fn handle_event<R: Runtime>(app: &AppHandle<R>, id: &str) {
    if let Some(rest) = id.strip_prefix(GROUP_PREFIX) {
        handle_group_event(app, rest);
        return;
    }
    if let Some(rest) = id.strip_prefix(REMOTE_PREFIX) {
        handle_remote_event(app, rest);
        return;
    }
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
                session_ids: vec![session_id],
                muted: true,
            },
        ),
        "unmute" => send(
            app,
            WatcherMsg::SetMuted {
                session_ids: vec![session_id],
                muted: false,
            },
        ),
        "plan-inherit" => send(
            app,
            WatcherMsg::SetPlanReview {
                session_ids: vec![session_id],
                plan_review: None,
            },
        ),
        "plan-window" => send(
            app,
            WatcherMsg::SetPlanReview {
                session_ids: vec![session_id],
                plan_review: Some(true),
            },
        ),
        "plan-terminal" => send(
            app,
            WatcherMsg::SetPlanReview {
                session_ids: vec![session_id],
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

/// Mutes or unmutes sessions on other PCs, with one request for each PC.
fn mute_remote<R: Runtime>(app: &AppHandle<R>, keys: &[String], muted: bool) {
    let mut by_pc: std::collections::HashMap<String, Vec<String>> = Default::default();
    for s in keys.iter().filter_map(|k| app.state::<RemoteManager>().session(k)) {
        by_pc.entry(s.pc).or_default().push(s.id);
    }
    for (pc, sessions) in by_pc {
        ask_remote(app, pc, Action::Mute { sessions, muted });
    }
}

/// Sends a menu's action to another PC on its own thread, because menu events
/// arrive on the main thread and the answer can take seconds. The panel shows a
/// failure like that of any other action.
fn ask_remote<R: Runtime>(app: &AppHandle<R>, pc: String, action: Action) {
    let app = app.clone();
    std::thread::spawn(move || {
        if let Err(e) = app.state::<RemoteManager>().ask(&pc, action).map_err(|e| e.to_string()) {
            let _ = app.emit_to("main", "nav-error", Some(e));
        }
    });
}

/// Clear the manual name on both sides. A dock terminal and the session running
/// inside it share one name, so resetting one without the other splits them.
fn reset_name<R: Runtime>(app: &AppHandle<R>, session_id: &str) {
    let term_id = app.try_state::<SessionRegistry>().and_then(|reg| {
        let list = crate::state::read_registry(&reg);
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

    /// A group key is a Windows path, so it carries a drive colon. The action and
    /// the generation are each cut off the front, and everything left is the key.
    #[test]
    fn group_ids_round_trip_a_path_with_a_drive_colon() {
        let id = group_item_id("plan-window", 7, "c:\\projects\\claudedock");
        let rest = id.strip_prefix(GROUP_PREFIX).expect("prefix");
        let (action, rest) = rest.split_once(':').expect("action");
        let (generation, key) = rest.split_once(':').expect("generation");
        assert_eq!(action, "plan-window");
        assert_eq!(generation.parse::<u64>().unwrap(), 7);
        assert_eq!(key, "c:\\projects\\claudedock");
    }

    /// The two prefixes have to be told apart before either is parsed, or a
    /// group id would be read as a session id (or the other way round).
    #[test]
    fn the_two_prefixes_do_not_overlap() {
        let sess = item_id("mute", "abc");
        let grp = group_item_id("mute", 0, "d:\\x");
        assert!(sess.strip_prefix(GROUP_PREFIX).is_none());
        assert!(grp.strip_prefix(ID_PREFIX).is_none());
    }

    /// The whole mixed-state rule in one function: agreement gives a value,
    /// disagreement gives none, which is what the menu shows as "mixed".
    #[test]
    fn shared_reports_agreement_and_nothing_else() {
        assert_eq!(shared([Some(true), Some(true)]), Some(Some(true)));
        assert_eq!(shared([None, Some(true)]), None);
        assert_eq!(shared([true, true, false]), None);
        assert_eq!(shared([7]), Some(7));
        // An empty group can't happen, and reading it as "mixed" is the safe
        // answer if it ever did — nothing gets checked.
        assert_eq!(shared(Vec::<bool>::new()), None);
    }

    /// The slot is left behind on purpose — a pick arrives after `popup`
    /// returns — so the generation is the only thing stopping a stale pick from
    /// spending the rows of the menu that replaced it.
    #[test]
    fn open_group_rows_only_answer_for_their_own_generation() {
        *OPEN_GROUP.lock().unwrap() = Some((4, GroupMembers { local: vec!["s1".to_string()], ..Default::default() }));
        assert_eq!(open_group_rows(4).local, ["s1"]);
        assert!(
            open_group_rows(3).local.is_empty(),
            "an older menu's pick must find nothing"
        );
        assert!(open_group_rows(5).local.is_empty());
    }

    /// Windows eats `&` in a menu label as a mnemonic marker, and a group's
    /// heading is the one label built from a folder name the user chose.
    #[test]
    fn ampersands_in_a_group_name_survive_the_header() {
        assert_eq!("R&D".replace('&', "&&"), "R&&D");
        assert_eq!("plain".replace('&', "&&"), "plain");
    }
}
