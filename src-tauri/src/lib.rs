// ClaudeDock — Tauri backend entry point.
//
// Phase 0: system tray + a single always-on-top panel window that toggles
// from the tray. The panel opens on launch, unless the setting `start_hidden` is
// on (see the end of `setup` for why it is shown there and not in the config); closing it hides it, and the app keeps
// running in the tray. Quit is explicit via the tray menu.

mod commands;
mod devbuild;
mod hooks;
mod ipc;
mod jobs;
mod layout;
mod load;
mod logging;
mod media;
mod menu;
mod nav;
mod notify;
mod paths;
#[cfg(windows)]
mod pipe_owner;
mod plan;
mod projects;
// Public so the integration test in tests/pty_host.rs can speak the protocol.
pub mod ptyhost;
mod repo;
// Public so `examples/usage_probe.rs` can drive the production refresh path
// end-to-end (a costly-to-fake ConPTY + real-claude flow; see that file).
pub mod refresh;
mod remote;
mod settings;
mod state;
mod term;
mod tray;
mod upgrade;
mod watcher;
mod win;

use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, Runtime, WindowEvent,
};
use tauri_plugin_autostart::{ManagerExt, MacosLauncher};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use tauri_plugin_window_state::{AppHandleExt, StateFlags};

/// Geometry we persist for the panel. Not visibility — the tray owns show/hide.
const PANEL_STATE_FLAGS: StateFlags = StateFlags::POSITION.union(StateFlags::SIZE);

/// Labels of the quit dialog's buttons when dock terminals are running.
const QUIT_KEEP: &str = "Keep running";
const QUIT_CLOSE: &str = "Close terminals";

/// What the user chose in the quit dialog.
#[derive(Debug, PartialEq)]
enum QuitChoice {
    /// Quit, and leave the terminals running in the PTY host.
    Keep,
    /// Quit, and close every terminal first.
    Close,
}

/// The quit dialog's answer, or `None` for Cancel or a closed dialog. Windows
/// reports a custom button by its label. Another platform may report the
/// standard Yes or No for the first two buttons instead.
fn quit_choice(result: &tauri_plugin_dialog::MessageDialogResult) -> Option<QuitChoice> {
    use tauri_plugin_dialog::MessageDialogResult as R;
    match result {
        R::Custom(label) if label == QUIT_KEEP => Some(QuitChoice::Keep),
        R::Custom(label) if label == QUIT_CLOSE => Some(QuitChoice::Close),
        R::Yes => Some(QuitChoice::Keep),
        R::No => Some(QuitChoice::Close),
        _ => None,
    }
}

/// Show (and focus) the standalone Settings window, creating nothing — it's a
/// static window declared in tauri.conf.json that starts hidden.
fn show_settings<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window("settings") {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Show the panel if hidden, hide it if visible. Centralized so the tray
/// left-click and the "Show / Hide" menu item share one behavior. The terminal
/// viewport rides along: it hides with the panel and (if a terminal is
/// selected) reappears with it.
fn toggle_panel<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
        sync_viewport(app, false);
    } else {
        let _ = window.show();
        let _ = window.set_focus();
        sync_viewport(app, true);
    }
}

fn show_panel<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
        sync_viewport(app, true);
    }
}

/// Keep the terminal viewport's visibility in lockstep with the panel.
/// `try_state` because panel toggles can race app setup (tray events are live
/// before `manage` in pathological orderings) — then there's nothing to sync.
fn sync_viewport<R: Runtime>(app: &AppHandle<R>, panel_visible: bool) {
    if let Some(mgr) = app.try_state::<term::TermManager>() {
        mgr.sync_viewport_to_panel(app, panel_visible);
    }
}

/// Extract the session id from a `claudedock://focus/<session_id>` argument in an
/// argv list — how a clicked toast (protocol activation) hands us its target.
fn parse_focus_url(argv: &[String]) -> Option<String> {
    const PREFIX: &str = "claudedock://focus/";
    argv.iter().find_map(|a| {
        a.trim().strip_prefix(PREFIX).map(|rest| {
            // Drop any trailing slash/query/fragment the shell may append.
            rest.split(['/', '?', '#']).next().unwrap_or(rest).to_string()
        })
    })
}

/// Extract the key of a session on another PC from a
/// `claudedock://remote/<key>` argument. The key itself holds slashes.
fn parse_remote_url(argv: &[String]) -> Option<String> {
    argv.iter().find_map(|a| {
        let key = a.trim().strip_prefix("claudedock://remote/")?;
        Some(key.split(['?', '#']).next().unwrap_or(key).trim_end_matches('/').to_string())
    })
}

/// The PC whose details a clicked toast asks for, from a `claudedock://pc/<id>`
/// argument.
fn parse_pc_url(argv: &[String]) -> Option<String> {
    argv.iter().find_map(|a| {
        let id = a.trim().strip_prefix("claudedock://pc/")?;
        Some(id.split(['?', '#', '/']).next().unwrap_or(id).to_string())
    })
}

/// Shows the terminal of a session on another PC, after a click on its toast.
/// The click may have started the dock, so this waits up to 10 seconds for the
/// connection. A session outside a terminal only brings up the panel.
fn handle_remote_request<R: Runtime>(app: &AppHandle<R>, key: String) {
    show_panel(app);
    let app = app.clone();
    std::thread::spawn(move || {
        for _ in 0..50 {
            let found = app.state::<remote::client::RemoteManager>().session(&key);
            if let Some(session) = found {
                if let Some(view) = session.terminal {
                    let shown = app.state::<term::TermManager>().select(&app, Some(view));
                    logging::log(&format!("toast-focus session={key} shown={}", shown.is_ok()));
                }
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        logging::log(&format!("toast-focus session={key} -> not listed after wait"));
    });
}

/// Focus the IDE window for a session named by a clicked toast. The session may
/// not be in the registry yet on a cold start (the watcher discovers it
/// asynchronously), so retry briefly. Runs on its own thread so it never blocks
/// the single-instance callback or app setup.
fn handle_focus_request<R: Runtime>(app: &AppHandle<R>, session_id: String) {
    let app = app.clone();
    std::thread::spawn(move || {
        let registry = app.state::<state::SessionRegistry>();
        for _ in 0..25 {
            match commands::focus_window::focus_session(&app, &session_id, registry.inner()) {
                // Not resolved yet (likely a cold start) — wait for the watcher.
                win::FocusOutcome::NoWindow => {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                other => {
                    logging::log(&format!("toast-focus session={session_id} -> {}", other.label()));
                    return;
                }
            }
        }
        logging::log(&format!("toast-focus session={session_id} -> no window after wait"));
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Read before an upgrade can rename this exe aside (see upgrade.rs).
    upgrade::remember_own_exe();
    // A dock started by a takeover waits here for the dock it replaces to
    // exit, before the single-instance plugin below looks for a running dock.
    upgrade::wait_for_previous();
    tauri::Builder::default()
        // Every menu event in the app lands here, the tray's included. Session
        // context-menu ids carry a `sess:` prefix and repo-group ones a `grp:`
        // prefix; `menu::handle_event` ignores anything without either — the
        // tray keeps its own handler.
        .on_menu_event(|app, event| menu::handle_event(app, event.id.as_ref()))
        // Only one ClaudeDock should run. A normal second launch reveals the
        // panel; a launch carrying our claudedock://focus/<id> URI (a clicked
        // toast) focuses that session's window instead. A launch carrying
        // `--takeover` is a newer build asking this dock to hand over to it
        // (see `upgrade`).
        .plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            if let Some(exe) = upgrade::takeover_target(&argv, &cwd) {
                logging::log(&format!("takeover: requested by {}", exe.display()));
                upgrade::hand_over(app, &exe, || {
                    let _ = app.save_window_state(PANEL_STATE_FLAGS);
                });
                return;
            }
            if let Some(key) = parse_remote_url(&argv) {
                handle_remote_request(app, key);
                return;
            }
            if let Some(pc) = parse_pc_url(&argv) {
                show_panel(app);
                jobs::open_details(app, pc);
                return;
            }
            match parse_focus_url(&argv) {
                Some(session_id) => handle_focus_request(app, session_id),
                None => show_panel(app),
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        // Folder picker for "new terminal here" (and the quit-guard confirm).
        .plugin(tauri_plugin_dialog::init())
        // Copy/paste for the embedded terminal viewport (Ctrl+V, Ctrl+C-on-
        // selection, right-click). Read needs the plugin — WebView2 denies
        // navigator.clipboard.readText() without a prompt.
        .plugin(tauri_plugin_clipboard_manager::init())
        // Phase 5: remember the panel's position + size across launches (not its
        // visibility — the tray controls that). The restore runs when the window
        // is created, which is before `setup`, so the panel is already at its
        // saved spot by the time `setup` shows it.
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(PANEL_STATE_FLAGS)
                // The drag badge is parked off-screen by design; persisting or
                // restoring its position would either save the parking spot or
                // drag it back on-screen at launch.
                .with_denylist(&["dragbadge"])
                .build(),
        )
        // Phase 5: launch-on-login support. Off by default; toggled from the
        // tray. On Windows this is a per-user registry Run entry for this exe.
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, None))
        // Images of sessions on other PCs, for the media strip.
        .register_asynchronous_uri_scheme_protocol(remote::media::SCHEME, |ctx, request, responder| {
            remote::media::serve(ctx.app_handle(), ctx.webview_label(), request, responder);
        })
        // Frontend → backend intents: focus a session's IDE window by id, and
        // pull the current session list to seed the panel on open.
        .invoke_handler(tauri::generate_handler![
            commands::clipboard::clipboard_has_image,
            commands::dev::dev_heartbeat,
            commands::settings::panel_unseen,
            commands::dismiss_ended::dismiss_ended,
            commands::file_link::file_link_open,
            commands::file_link::file_links_exist,
            commands::file_link::media_preview_src,
            commands::file_link::media_open,
            commands::focus_window::focus_window,
            commands::get_sessions::get_sessions,
            commands::get_usage::get_usage,
            commands::recent_projects::recent_projects,
            commands::refresh::refresh_usage,
            commands::hooks::hook_consent_state,
            commands::hooks::install_hooks,
            commands::hooks::skip_hook_consent,
            commands::hooks::hooks_installed,
            commands::hooks::remove_hooks,
            commands::nav::nav_go,
            commands::nav::nav_state,
            commands::nav::nav_visit_terminal,
            commands::plan::plan_get,
            commands::plan::plan_accept,
            commands::plan::plan_reject,
            commands::plan::plan_answer_in_terminal,
            commands::plan::plan_dismiss,
            commands::group_menu::open_group_menu,
            commands::session_menu::open_session_menu,
            commands::set_muted::set_session_muted,
            commands::set_plan_review::set_session_plan_review,
            commands::set_session_name::set_session_name,
            commands::settings::get_settings,
            commands::settings::set_settings,
            commands::settings::save_default_layout,
            commands::settings::reset_layout,
            commands::settings::toggle_settings,
            commands::remote::remote_list,
            commands::remote::remote_attach,
            commands::remote::remote_detach,
            commands::remote::remote_write,
            commands::remote::remote_resize,
            commands::remote::remote_take_size,
            commands::remote::remote_reconnect,
            commands::remote::remote_this_pc,
            commands::remote::remote_ssh_command,
            commands::remote::remote_folders,
            commands::remote::pc_load,
            commands::remote::remote_send_image,
            jobs::job_clear,
            jobs::job_list,
            jobs::pc_to_open,
            commands::remote::remote_open,
            commands::remote::remote_close,
            commands::remote::remote_rename,
            commands::remote::remote_mute,
            commands::remote::remote_dismiss,
            commands::remote::remote_session_menu,
            commands::term::term_create,
            commands::term::term_drag_create,
            commands::term::term_close,
            commands::term::term_write,
            commands::term::term_resize,
            commands::term::term_take_size,
            commands::term::term_attach,
            commands::term::term_select,
            commands::term::term_rename,
            commands::term::term_set_order,
            commands::term::term_promote,
            commands::term::term_set_linked,
            commands::term::term_list,
            commands::term::term_media_list
        ])
        .setup(|app| {
            // Phase 1a detection layer: dual-sink logging + headless session watcher.
            let log_path = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."))
                .join("debug.log");
            logging::init(log_path);
            // Register our toast identity so notifications read as "ClaudeDock"
            // (not the PowerShell fallback). Best-effort; never fails startup.
            notify::init_identity(app.handle());
            // Diagnostic: `CLAUDEDOCK_TEST_TOAST=1` fires one toast at launch so
            // the attribution name/icon can be eyeballed without waiting for a
            // real "waiting" transition. No-op in normal runs.
            if std::env::var_os("CLAUDEDOCK_TEST_TOAST").is_some() {
                let _ = notify::toast(
                    app.handle(),
                    "test-session",
                    "Claude Dock",
                    "Test notification — this should be attributed to Claude Dock.",
                );
            }
            // Capture the dock window's handle and start the smart-pin z-order
            // watcher (Windows-only). The persisted pin mode is applied just below
            // (from `loaded_settings`); the watcher then keeps the dock above all
            // windows except the one you're actively using.
            #[cfg(windows)]
            if let Some(dock) = app.get_webview_window("main") {
                match dock.hwnd() {
                    Ok(h) => win::topmost::init(h.0 as isize),
                    Err(e) => logging::log(&format!("pin: could not resolve dock HWND: {e}")),
                }
            }
            // The terminal viewport shares the dock's pin behavior (it stacks
            // directly below the dock and never makes it yield).
            #[cfg(windows)]
            if let Some(vp) = app.get_webview_window("terminal") {
                match vp.hwnd() {
                    Ok(h) => win::topmost::init_viewport(h.0 as isize),
                    Err(e) => logging::log(&format!("pin: could not resolve viewport HWND: {e}")),
                }
            }
            // Linked dragging: while the selected terminal is linked, dragging
            // the panel or the viewport moves the other one too. The callback
            // records where the viewport ended up after every move or resize.
            #[cfg(windows)]
            if let (Some(dock), Some(vp)) =
                (app.get_webview_window("main"), app.get_webview_window("terminal"))
            {
                if let (Ok(d), Ok(v)) = (dock.hwnd(), vp.hwnd()) {
                    let handle = app.handle().clone();
                    win::link_drag::init(
                        d.0 as isize,
                        v.0 as isize,
                        Box::new(move || {
                            if let Some(mgr) = handle.try_state::<term::TermManager>() {
                                mgr.remember_geometry(&handle);
                            }
                        }),
                    );
                }
            }
            // The Settings window must float above the dock when in front, even
            // when pinned Always — register it so the z-order watcher yields the
            // dock below it while it's focused.
            #[cfg(windows)]
            if let Some(s) = app.get_webview_window("settings") {
                match s.hwnd() {
                    Ok(h) => win::topmost::init_settings(h.0 as isize),
                    Err(e) => logging::log(&format!("pin: could not resolve settings HWND: {e}")),
                }
            }
            // The plan window is an ordinary document window, but the dock is
            // always-on-top and would otherwise cover it. Same treatment as
            // Settings: the dock yields below it while it has focus.
            #[cfg(windows)]
            if let Some(pw) = app.get_webview_window(plan::WINDOW_LABEL) {
                match pw.hwnd() {
                    Ok(h) => win::topmost::init_settings(h.0 as isize),
                    Err(e) => logging::log(&format!("pin: could not resolve plan HWND: {e}")),
                }
            }
            // The drag badge must be transparent to hit-testing: WindowFromPoint
            // at drag-release has to see the Explorer window underneath it, and
            // a click-through window can never steal focus mid-drag. It starts
            // parked off-screen per its config; re-park defensively in case the
            // OS clamped the creation position.
            if let Some(badge) = app.get_webview_window("dragbadge") {
                let _ = badge.set_ignore_cursor_events(true);
                let _ = badge.set_position(tauri::PhysicalPosition::new(
                    commands::term::BADGE_PARK,
                    commands::term::BADGE_PARK,
                ));
            }

            // User settings: load from disk (defaults if absent), apply the
            // persisted pin mode to the dock's z-order before the frontend
            // mounts, and expose the store so commands + backend gates read it.
            let loaded_settings = settings::load(app.handle());
            #[cfg(windows)]
            win::topmost::set_mode(&loaded_settings.pin_mode);
            win::unseen::start(app.handle());
            app.manage(settings::SettingsStore::new(loaded_settings));

            // Back/forward history. Managed before the terminals, because
            // `reattach` records the terminal it finds selected.
            app.manage(nav::NavHistory::default());

            // Embedded terminals: the terminal manager and the shell-pid map
            // the watcher reads at session discovery to tag dock-hosted
            // sessions. The shells run in the PTY host, which outlives this
            // process, so terminals from before a restart or an upgrade are
            // picked up here. That must finish before the watcher starts:
            // the watcher links a session to its terminal only when it first
            // sees the session, and it needs the shell pids for that.
            let shell_pids = term::new_shell_pids();
            app.manage(term::TermManager::new(app.handle(), &shell_pids));
            app.manage(shell_pids.clone());
            app.state::<term::TermManager>().reattach(app.handle(), &shell_pids);
            // Docks on other PCs. The connections start further down, once
            // everything that they report on is there.
            app.manage(remote::client::RemoteManager::default());
            app.manage(remote::server::RemoteServer::default());

            // Hidden usage-refresh session: the manager the `refresh_usage`
            // command drives, plus the registry of its session ids the watcher
            // actor filters out of the UI (both share one registry Arc).
            let refresh_registry = refresh::new_refresh_registry();
            app.manage(refresh::RefreshManager::new(refresh_registry.clone()));

            // Shared read-only mirrors of the canonical state: the session list
            // and the latest account-usage report. The actor refreshes both on
            // emit; commands (`get_sessions`/`get_usage`/`focus_window`) read them.
            let registry = state::new_registry();
            app.manage(registry.clone());
            let usage_registry = state::new_usage_registry();
            app.manage(usage_registry.clone());
            // The watcher returns the sender the hook layer pushes events into,
            // so both feed one actor that fuses poll + hook state per session.
            // Media strip: reads the images in each dock terminal's session
            // transcript. It must be managed before `ipc::start`, because the
            // hook layer nudges it on prompts and tool calls.
            media::start(app.handle().clone(), registry.clone());
            let watcher_tx = watcher::start(
                app.handle().clone(),
                registry,
                usage_registry,
                refresh_registry,
                shell_pids,
            );
            // The mute command (Phase 4) also reaches the actor through this
            // sender, so expose a clone as managed state for it to resolve.
            app.manage(watcher_tx.clone());
            // Plan review. Registered before the pipe server starts: a
            // `PermissionRequest` that arrives with no manager to hold it would
            // be passed through, and the user would lose the window for that plan.
            app.manage(plan::PlanManager::new());
            // Phase 1b: ingest hook events (replay buffered + listen on the pipe).
            ipc::start(app.handle().clone(), watcher_tx);
            // Before the connections, which ask it what the user cleared.
            jobs::start(app.handle());
            remote::image::start_pruning();
            // Nothing starts here until the user sets up another PC.
            remote::settings_changed(app.handle(), &settings::read(app.handle()));
            // Phase 1c: read-only check that the hooks are installed + current.
            hooks::verify_on_startup(app.handle());

            // Cold start from a clicked toast: if launched with our focus URI
            // (no prior instance to route it), honor it once the watcher resolves
            // the session. (Warm starts are handled by the single-instance hook.)
            let argv: Vec<String> = std::env::args().collect();
            if let Some(session_id) = parse_focus_url(&argv) {
                handle_focus_request(app.handle(), session_id);
            }
            if let Some(key) = parse_remote_url(&argv) {
                handle_remote_request(app.handle(), key);
            }
            if let Some(pc) = parse_pc_url(&argv) {
                jobs::open_details(app.handle(), pc);
            }

            // Dev-only webview self-heal. Debug builds load the panel from the
            // Vite dev server; if it's momentarily unreachable the webview gets
            // stuck on a "can't reach this page" error and never retries. The
            // frontend pings `dev_heartbeat`; if those pings stop for a few
            // seconds the page is stuck, so reload it — it recovers as soon as
            // the dev server is back, no full restart needed. No-op in release
            // (embedded frontend; the watchdog and the frontend ping are both
            // compiled out / skipped).
            #[cfg(debug_assertions)]
            {
                let handle = app.handle().clone();
                std::thread::spawn(move || loop {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    if commands::dev::since_last_heartbeat() > std::time::Duration::from_secs(6) {
                        if let Some(win) = handle.get_webview_window("main") {
                            let _ = handle.run_on_main_thread(move || {
                                let _ = win.reload();
                            });
                            logging::log("dev: webview unresponsive >6s; reloading to recover dev-server connection");
                            commands::dev::touch_heartbeat();
                        }
                    }
                });
            }

            let show_item =
                MenuItem::with_id(app, "show", "Show / Hide", true, None::<&str>)?;
            let settings_item =
                MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?;
            let install_item = MenuItem::with_id(
                app,
                "install_hooks",
                "Install / update Claude hooks",
                true,
                None::<&str>,
            )?;
            // Reflect the real OS autostart state in the checkbox.
            let autostart_on = app.autolaunch().is_enabled().unwrap_or(false);
            // The login entry names an exe path. Enabling it again points the
            // entry at this exe, for a dock run from a build folder and for the
            // first run after the move from per-version install folders to one
            // fixed path.
            if autostart_on {
                if let Err(e) = app.autolaunch().enable() {
                    logging::log(&format!("autostart: could not refresh the login entry: {e}"));
                }
            }
            let autostart_item = CheckMenuItem::with_id(
                app,
                "autostart",
                "Start at login",
                true,
                autostart_on,
                None::<&str>,
            )?;
            // Also reachable from Settings. It is in the tray too because the
            // dock may be off screen, such as after a monitor is unplugged.
            let reset_layout_item = MenuItem::with_id(
                app,
                "reset_layout",
                "Restore Default Layout",
                true,
                None::<&str>,
            )?;
            let quit_item =
                MenuItem::with_id(app, "quit", "Quit Claude Dock", true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[
                    &show_item,
                    &reset_layout_item,
                    &settings_item,
                    &install_item,
                    &autostart_item,
                    &quit_item,
                ],
            )?;

            // Park the autostart checkbox in managed state so the Settings window
            // (via `settings::update`) and this tray menu keep its checkmark in
            // sync — both go through the one settings mutation path.
            app.manage(settings::AutostartItem(std::sync::Mutex::new(
                autostart_item.clone(),
            )));
            let mut tray_builder = TrayIconBuilder::with_id(tray::TRAY_ID)
                .tooltip(devbuild::DISPLAY_NAME)
                .menu(&menu)
                // Left-click should toggle the panel, not open the menu.
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, event| match event.id.as_ref() {
                    "show" => toggle_panel(app),
                    "settings" => show_settings(app),
                    "reset_layout" => {
                        // With no default saved, just bring the panel up where
                        // it is, and log why nothing moved.
                        if let Err(e) = layout::reset(app) {
                            logging::log(&format!("layout: tray reset: {e}"));
                            show_panel(app);
                        }
                    }
                    "install_hooks" => {
                        // Surface the panel and let the frontend show the consent
                        // dialog (the exact entries + Install/Skip), rather than
                        // writing settings.json silently with no prompt.
                        show_panel(app);
                        let _ = app.emit("open-hook-consent", ());
                    }
                    "autostart" => {
                        // Flip just this field, routed through the one settings
                        // mutation path (toggles the OS entry, reconciles this
                        // checkbox, persists, broadcasts to the Settings window).
                        let enabled = settings::read(app).autostart;
                        settings::update(
                            app,
                            settings::SettingsPatch {
                                autostart: Some(!enabled),
                                ..Default::default()
                            },
                        );
                    }
                    "quit" => {
                        // The shells run in the PTY host, so they can outlive
                        // this process. When any are alive, ask whether to
                        // close them or leave them running for the next launch
                        // to pick up (callback form — a blocking dialog on the
                        // main thread would deadlock the event loop).
                        let live = app
                            .try_state::<term::TermManager>()
                            .map(|m| m.live_count())
                            .unwrap_or(0);
                        if live > 0 {
                            let app2 = app.clone();
                            app.dialog()
                                .message(format!(
                                    "{live} dock terminal{} still running.\n\n\
                                     Keep them running, and Claude Dock shows them again \
                                     the next time it starts. Or close them, which ends \
                                     any Claude session inside; those can be resumed later \
                                     with `claude --resume`.",
                                    if live == 1 { " is" } else { "s are" },
                                ))
                                .title("Quit Claude Dock?")
                                .buttons(MessageDialogButtons::YesNoCancelCustom(
                                    QUIT_KEEP.into(),
                                    QUIT_CLOSE.into(),
                                    "Cancel".into(),
                                ))
                                .show_with_result(move |choice| {
                                    match quit_choice(&choice) {
                                        Some(QuitChoice::Keep) => {
                                            logging::log("quit: keeping terminals running");
                                            if let Some(mgr) = app2.try_state::<term::TermManager>() {
                                                mgr.flush_before_exit(&app2);
                                            }
                                        }
                                        Some(QuitChoice::Close) => {
                                            logging::log("quit: closing terminals");
                                            if let Some(mgr) = app2.try_state::<term::TermManager>() {
                                                mgr.shutdown_hosts();
                                            }
                                        }
                                        None => return,
                                    }
                                    let _ = app2.save_window_state(PANEL_STATE_FLAGS);
                                    app2.exit(0);
                                });
                        } else {
                            // Persist geometry before tearing down (CloseRequested
                            // is intercepted to hide, so this is the real save point).
                            let _ = app.save_window_state(PANEL_STATE_FLAGS);
                            // No shell is running, but exited rows keep their
                            // host alive, holding their scrollback. End the
                            // hosts too, so nothing outlives the dock for them.
                            // That waits on each host, so it runs off the main
                            // thread, which then exits the app.
                            let app = app.clone();
                            std::thread::spawn(move || {
                                if let Some(mgr) = app.try_state::<term::TermManager>() {
                                    mgr.shutdown_hosts();
                                }
                                app.exit(0);
                            });
                        }
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        toggle_panel(tray.app_handle());
                    }
                });

            // The tray shows a status lens, not the app icon (see tray.rs). It
            // starts slate, and the actor recolours it once sessions report.
            tray_builder = tray_builder.icon(tray::initial_icon());

            let _tray = tray_builder.build(app)?;

            // Open the panel on launch. It is declared `visible: false` and
            // shown here rather than in tauri.conf.json, because Tauri builds
            // the config windows before this closure runs — so the window-state
            // plugin has already put the panel back at its saved position, and
            // it appears there instead of flashing at the default spot first.
            //
            // The tray still owns show/hide from here on. Note this also applies
            // when Windows starts the app at login: the panel appears then too,
            // because a login launch is indistinguishable from a manual one (the
            // autostart entry carries no argument to tell them apart).
            //
            // With `start_hidden`, the dock starts as a tray icon only, unless a
            // click on a notification started it, or it replaces a dock whose panel
            // was open.
            let asked = argv.iter().any(|a| a.trim().starts_with("claudedock://") || a == upgrade::SHOW_ARG);
            if asked || !settings::read(app.handle()).start_hidden {
                show_panel(app.handle());
            }

            Ok(())
        })
        // Closing a window never quits — ClaudeDock lives in the tray.
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                match window.label() {
                    // The tray panel hides (the viewport rides along).
                    "main" => {
                        let _ = window.hide();
                        sync_viewport(window.app_handle(), false);
                        api.prevent_close();
                    }
                    // The Settings window hides (the app lives in the tray); its
                    // state is already persisted on every change.
                    "settings" => {
                        let _ = window.hide();
                        api.prevent_close();
                    }
                    // Closing the plan window answers nothing for the user, but
                    // it must not leave a session blocked either: everything
                    // still pending is handed back to the terminal prompt.
                    "plan" => {
                        let app = window.app_handle();
                        if let Some(plans) = app.try_state::<plan::PlanManager>() {
                            plans.passthrough_all(app);
                        }
                        let _ = window.hide();
                        api.prevent_close();
                    }
                    // Alt+F4 on the viewport behaves like its hide control:
                    // deselect (which hides it) and keep the shells running.
                    "terminal" => {
                        let app = window.app_handle();
                        if let Some(mgr) = app.try_state::<term::TermManager>() {
                            let _ = mgr.select(app, None);
                        } else {
                            let _ = window.hide();
                        }
                        api.prevent_close();
                    }
                    _ => {}
                }
            }
        })
        .run(app_context())
        .expect("error while running tauri application");
}

/// The Tauri context from `tauri.conf.json`. A debug build replaces the bundle
/// identifier and the product name, so it can run beside a running release
/// build. The identifier keys the single-instance lock, the app data and config
/// directories, the window-state file, and the WebView2 data directory under
/// %LOCALAPPDATA%. The product name keys the autostart Run entry. Without the override, a dev launch would hand its argv to the
/// running release instance and exit, or share its files.
fn app_context() -> tauri::Context<tauri::Wry> {
    #[allow(unused_mut)]
    let mut context = tauri::generate_context!();
    #[cfg(debug_assertions)]
    {
        context.config_mut().identifier = format!("{}{}", devbuild::IDENTIFIER, devbuild::instance());
        context.package_info_mut().name = devbuild::PRODUCT_NAME.to_string();
    }
    context
}
