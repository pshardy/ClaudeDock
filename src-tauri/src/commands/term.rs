// Embedded-terminal commands: thin wrappers over `term::TermManager`. Both
// webviews call these — the panel for create/close/select, the viewport for
// write/resize/attach. All real work (PTY lifecycle, placement, emits) lives
// in the term module; commands just express the intent.

use crate::ptyhost::fanout::ViewerId;
use crate::term::{ShellPids, Startup, TermInfo, TermManager, TerminalsPayload};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Manager, State};

/// Runs `f` on a blocking worker and returns its result. Creating, closing and
/// promoting a terminal wait for the PTY host's reply, and the first terminal
/// also starts the host, which can take a few seconds. A sync command would
/// run on the main thread and freeze every window while it waits.
async fn off_main<T: Send + 'static>(
    app: AppHandle,
    f: impl FnOnce(&AppHandle, &TermManager, &ShellPids) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mgr = app.state::<TermManager>();
        let pids = app.state::<ShellPids>();
        f(&app, mgr.inner(), pids.inner())
    })
    .await
    .map_err(|e| format!("Terminal request failed: {e}"))?
}

/// Spawn a new dock terminal in `cwd`. `run_claude` (default true) types
/// `claude` into the fresh shell — the user's launch, not an app AI call.
/// `resume_session_id`, when given, launches `claude --resume <id>` instead —
/// how a recently-ended dock session is reopened in its original folder.
#[tauri::command]
pub async fn term_create(
    app: AppHandle,
    cwd: String,
    run_claude: Option<bool>,
    resume_session_id: Option<String>,
) -> Result<TermInfo, String> {
    // The caller may force it (e.g. a resume always runs claude); otherwise the
    // user's "auto-run claude in new terminals" setting decides.
    let run_claude = run_claude.unwrap_or_else(|| crate::settings::read(&app).auto_run_claude);
    off_main(app, move |app, mgr, pids| {
        let startup = if run_claude {
            Startup::Claude { resume: resume_session_id.as_deref() }
        } else {
            Startup::Shell
        };
        mgr.create(app, pids, &cwd, startup, None, true)
    })
    .await
}

#[tauri::command]
pub async fn term_close(app: AppHandle, id: String) -> Result<(), String> {
    off_main(app, move |app, mgr, pids| mgr.close(app, pids, &id)).await
}

#[tauri::command]
pub fn term_write(mgr: State<'_, TermManager>, id: String, data: String) -> Result<(), String> {
    mgr.write(&id, &data)
}

#[tauri::command]
pub fn term_resize(
    app: AppHandle,
    mgr: State<'_, TermManager>,
    id: String,
    rows: u16,
    cols: u16,
) -> Result<(), String> {
    mgr.resize(&app, &id, ViewerId::Local, (rows, cols))
}

/// The user clicked or typed in the viewport while a dock on another PC decided
/// this terminal's size. The viewport decides it from here on.
#[tauri::command]
pub fn term_take_size(app: AppHandle, mgr: State<'_, TermManager>, id: String) -> Result<(), String> {
    mgr.mark_used(&app, &id, ViewerId::Local)
}

/// Bind the viewport's output channel for one terminal. The ring-buffer
/// backlog arrives as the first message, then live bytes.
#[tauri::command]
pub fn term_attach(
    mgr: State<'_, TermManager>,
    id: String,
    channel: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    mgr.attach(&id, channel)
}

/// Select a terminal (shows + positions the viewport) or pass null to hide it.
#[tauri::command]
pub fn term_select(
    app: AppHandle,
    mgr: State<'_, TermManager>,
    id: Option<String>,
) -> Result<(), String> {
    mgr.select(&app, id)
}

/// Rename a terminal, or reset it to the folder default when `title` is empty
/// (the "reset to auto title" path the panel uses).
#[tauri::command]
pub fn term_rename(
    app: AppHandle,
    mgr: State<'_, TermManager>,
    id: String,
    title: String,
) -> Result<(), String> {
    mgr.rename(&app, &id, &title)
}

/// Replace the panel's terminal order with `ids`. The panel sends the whole
/// order after a row drag, a group drag, or an Alt+Up/Down move, because a
/// group move shifts several terminals at once. Unknown ids are ignored, and
/// open terminals missing from `ids` keep a place at the end.
#[tauri::command]
pub fn term_set_order(app: AppHandle, mgr: State<'_, TermManager>, ids: Vec<String>) {
    mgr.set_order(&app, &ids);
}

/// Promote a terminal to a standalone OS terminal that outlives Claude Dock,
/// then drop it from the dock. A live ConPTY can't be migrated between
/// processes, so this is a resume hand-off: the standalone terminal re-attaches
/// to the conversation via `claude --resume <id>`. `resume_session_id` is the
/// live session the panel sees inside this terminal, if any (null/absent → a
/// plain terminal opens in the folder).
#[tauri::command]
pub async fn term_promote(
    app: AppHandle,
    id: String,
    resume_session_id: Option<String>,
) -> Result<(), String> {
    off_main(app, move |app, mgr, pids| mgr.promote(app, pids, &id, resume_session_id.as_deref())).await
}

/// Link or unlink the viewport and the dock panel for terminal `id`. Linked,
/// dragging either window moves both. Neither window moves when this is called.
#[tauri::command]
pub fn term_set_linked(
    app: AppHandle,
    mgr: State<'_, TermManager>,
    id: String,
    linked: bool,
) -> Result<(), String> {
    mgr.set_linked(&app, &id, linked)
}

/// Seed both webviews on mount — same payload shape as `terminals-update`.
#[tauri::command]
pub fn term_list(mgr: State<'_, TermManager>) -> TerminalsPayload {
    mgr.payload()
}

/// Returns the images found so far in the transcript of the Claude session
/// running in terminal `id`. The terminal window calls this once per terminal
/// to seed its media strip, and the `term-media` event delivers later images.
/// A terminal that never ran a session returns no session id and no items.
#[tauri::command]
pub fn term_media_list(state: State<'_, crate::media::MediaState>, id: String) -> crate::media::TermMedia {
    state.get(&id)
}

/// Where the drag badge parks while idle: far off-screen (the classic spot
/// Windows itself uses for minimized windows). Moving it there instead of
/// hiding it avoids show()-activation stealing focus mid-drag.
pub const BADGE_PARK: i32 = -32000;

/// Offset of the badge from the cursor hotspot, physical px — beside the
/// pointer like a native drag image, never under it.
const BADGE_OFFSET: i32 = 14;

/// The drag-from-[+] gesture: the frontend calls this the moment the press
/// turns into a drag; we block (on a worker thread) until the mouse button is
/// released, resolve the folder under the cursor — an Explorer window, a
/// folder icon, or the desktop — and open a Claude terminal there. Releasing
/// over one of our own windows cancels silently. The click-through badge
/// window rides the cursor for the duration as the drag's visual. The terminal
/// viewport is hidden during the drag so it cannot cover the drop target. It
/// is shown again after a cancel, a release over our own window, a release
/// that names no folder, or a failed create.
#[tauri::command]
pub async fn term_drag_create(app: AppHandle, pids: State<'_, ShellPids>) -> Result<(), String> {
    // Our own top-level windows, so a release there reads as "never mind".
    #[cfg(windows)]
    let excluded: Vec<isize> = ["main", "terminal"]
        .iter()
        .filter_map(|label| app.get_webview_window(label))
        .filter_map(|w| w.hwnd().ok().map(|h| h.0 as isize))
        .collect();
    #[cfg(not(windows))]
    let excluded: Vec<isize> = Vec::new();

    let badge = app.get_webview_window("dragbadge");
    // Raw HWND so each tick can reposition AND re-assert topmost in one Win32
    // call. The badge is configured `alwaysOnTop`, but the startup
    // `set_ignore_cursor_events` rewrites GWL_EXSTYLE (where WS_EX_TOPMOST lives)
    // and can drop the flag; even with it set, `set_position` preserves z-order,
    // so any window that comes forward mid-drag could leave the badge stuck
    // behind it. Re-topping every tick keeps it above everything (Explorer
    // included) and self-heals if anything re-stacks.
    #[cfg(windows)]
    let badge_hwnd = badge
        .as_ref()
        .and_then(|b| b.hwnd().ok())
        .map(|h| h.0 as isize);
    #[cfg(not(windows))]
    let badge_hwnd: Option<isize> = None;

    // The viewport is hidden for the whole drag, because it often covers the
    // Explorer window the user wants to drop on. It comes back unless a new
    // terminal opens, because creating one selects and shows it anyway.
    let hidden = app.state::<TermManager>().hide_for_drag(&app);
    let restore = |app: &AppHandle| {
        if let Some(id) = &hidden {
            app.state::<TermManager>().restore_after_drag(app, id);
        }
    };

    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let result = crate::win::wait_for_drop_folder(&excluded, |x, y| {
            if let Some(h) = badge_hwnd {
                crate::win::place_window_topmost(h, x + BADGE_OFFSET, y + BADGE_OFFSET);
            }
        });
        if let Some(b) = &badge {
            let _ = b.set_position(tauri::PhysicalPosition::new(BADGE_PARK, BADGE_PARK));
        }
        result
    })
    .await;
    let outcome = match outcome {
        Ok(o) => o,
        Err(e) => {
            restore(&app);
            return Err(format!("Drag tracking failed: {e}"));
        }
    };

    let result = match outcome {
        crate::win::DropResult::Folder(path) => {
            crate::logging::log(&format!("TERM drag-create -> {path}"));
            let run_claude = crate::settings::read(&app).auto_run_claude;
            // `create` waits for the PTY host's reply, which must not happen on
            // one of the async runtime's own threads.
            let (app2, pids) = (app.clone(), pids.inner().clone());
            let created = tauri::async_runtime::spawn_blocking(move || {
                let startup = if run_claude {
                    Startup::Claude { resume: None }
                } else {
                    Startup::Shell
                };
                app2.state::<TermManager>()
                    .create(&app2, &pids, &path, startup, None, true)
                    .map(|_| ())
            })
            .await
            .map_err(|e| format!("Couldn't open the terminal: {e}"))
            .and_then(|r| r);
            // A successful create selected and showed the new terminal.
            if created.is_ok() {
                return Ok(());
            }
            created
        }
        crate::win::DropResult::OurWindow => Ok(()),
        crate::win::DropResult::Cancelled => {
            crate::logging::log("TERM drag-create cancelled");
            Ok(())
        }
        crate::win::DropResult::NotAFolder => Err(
            "Release over a folder — an Explorer window, a folder icon, or the desktop."
                .to_string(),
        ),
    };
    restore(&app);
    result
}
