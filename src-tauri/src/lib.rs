// ClaudeDock — Tauri backend entry point.
//
// Phase 0: system tray + a single always-on-top panel window that toggles
// from the tray. The window starts hidden; closing it hides (the app keeps
// running in the tray). Quit is explicit via the tray menu.

mod commands;
mod hooks;
mod ipc;
mod logging;
mod notify;
mod state;
mod tray;
mod watcher;
mod win;

use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, Runtime, WindowEvent,
};
use tauri_plugin_autostart::{ManagerExt, MacosLauncher};
use tauri_plugin_window_state::{AppHandleExt, StateFlags};

/// Geometry we persist for the panel. Not visibility — the tray owns show/hide.
const PANEL_STATE_FLAGS: StateFlags = StateFlags::POSITION.union(StateFlags::SIZE);

/// Flip launch-on-login and reconcile the tray checkbox with the real OS state.
fn toggle_autostart<R: Runtime>(app: &AppHandle<R>, item: &CheckMenuItem<R>) {
    let mgr = app.autolaunch();
    let enabled_now = mgr.is_enabled().unwrap_or(false);
    let res = if enabled_now { mgr.disable() } else { mgr.enable() };
    match res {
        Ok(()) => {
            let state = mgr.is_enabled().unwrap_or(!enabled_now);
            let _ = item.set_checked(state);
            logging::log(&format!("autostart {}", if state { "enabled" } else { "disabled" }));
        }
        Err(e) => {
            // Reconcile the checkbox back to the unchanged real state.
            let _ = item.set_checked(enabled_now);
            logging::log(&format!("autostart toggle failed: {e}"));
        }
    }
}

/// Show the panel if hidden, hide it if visible. Centralized so the tray
/// left-click and the "Show / Hide" menu item share one behavior.
fn toggle_panel<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
    } else {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn show_panel<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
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

/// Focus the IDE window for a session named by a clicked toast. The session may
/// not be in the registry yet on a cold start (the watcher discovers it
/// asynchronously), so retry briefly. Runs on its own thread so it never blocks
/// the single-instance callback or app setup.
fn handle_focus_request<R: Runtime>(app: &AppHandle<R>, session_id: String) {
    let app = app.clone();
    std::thread::spawn(move || {
        let registry = app.state::<state::SessionRegistry>();
        for _ in 0..25 {
            match commands::focus_window::focus_session(&session_id, registry.inner()) {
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
    tauri::Builder::default()
        // Only one ClaudeDock should run. A normal second launch reveals the
        // panel; a launch carrying our claudedock://focus/<id> URI (a clicked
        // toast) focuses that session's window instead.
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            match parse_focus_url(&argv) {
                Some(session_id) => handle_focus_request(app, session_id),
                None => show_panel(app),
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        // Phase 5: remember the panel's position + size across launches (not its
        // visibility — the tray controls that). Restores onto the hidden window
        // at startup; it appears at the saved spot when first shown.
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(PANEL_STATE_FLAGS)
                .build(),
        )
        // Phase 5: launch-on-login support. Off by default; toggled from the
        // tray. On Windows this is a per-user registry Run entry for this exe.
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, None))
        // Frontend → backend intents: focus a session's IDE window by id, and
        // pull the current session list to seed the panel on open.
        .invoke_handler(tauri::generate_handler![
            commands::dev::dev_heartbeat,
            commands::focus_window::focus_window,
            commands::get_sessions::get_sessions,
            commands::get_usage::get_usage,
            commands::hooks::hook_consent_state,
            commands::hooks::install_hooks,
            commands::hooks::skip_hook_consent,
            commands::set_muted::set_session_muted,
            commands::set_pin_mode::set_pin_mode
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
                    "ClaudeDock",
                    "Test notification — this should be attributed to ClaudeDock.",
                );
            }
            // Capture the dock window's handle and start the smart-pin z-order
            // watcher (Windows-only). The frontend sends the desired pin state via
            // the `set_pin_mode` command once it mounts; the watcher then keeps the
            // dock above all windows except the one you're actively using.
            #[cfg(windows)]
            if let Some(dock) = app.get_webview_window("main") {
                match dock.hwnd() {
                    Ok(h) => win::topmost::init(h.0 as isize),
                    Err(e) => logging::log(&format!("pin: could not resolve dock HWND: {e}")),
                }
            }

            // Shared read-only mirrors of the canonical state: the session list
            // and the latest account-usage report. The actor refreshes both on
            // emit; commands (`get_sessions`/`get_usage`/`focus_window`) read them.
            let registry = state::new_registry();
            app.manage(registry.clone());
            let usage_registry = state::new_usage_registry();
            app.manage(usage_registry.clone());
            // The watcher returns the sender the hook layer pushes events into,
            // so both feed one actor that fuses poll + hook state per session.
            let watcher_tx = watcher::start(app.handle().clone(), registry, usage_registry);
            // The mute command (Phase 4) also reaches the actor through this
            // sender, so expose a clone as managed state for it to resolve.
            app.manage(watcher_tx.clone());
            // Phase 1b: ingest hook events (replay buffered + listen on the pipe).
            ipc::start(app.handle().clone(), watcher_tx);
            // Phase 1c: read-only check that the hooks are installed + current.
            hooks::verify_on_startup(app.handle());

            // Cold start from a clicked toast: if launched with our focus URI
            // (no prior instance to route it), honor it once the watcher resolves
            // the session. (Warm starts are handled by the single-instance hook.)
            let argv: Vec<String> = std::env::args().collect();
            if let Some(session_id) = parse_focus_url(&argv) {
                handle_focus_request(app.handle(), session_id);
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
            let install_item = MenuItem::with_id(
                app,
                "install_hooks",
                "Install / update Claude hooks",
                true,
                None::<&str>,
            )?;
            // Reflect the real OS autostart state in the checkbox.
            let autostart_on = app.autolaunch().is_enabled().unwrap_or(false);
            let autostart_item = CheckMenuItem::with_id(
                app,
                "autostart",
                "Start at login",
                true,
                autostart_on,
                None::<&str>,
            )?;
            let quit_item =
                MenuItem::with_id(app, "quit", "Quit ClaudeDock", true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[&show_item, &install_item, &autostart_item, &quit_item],
            )?;

            // The menu-event closure needs its own handle to the checkbox so it
            // can reconcile the checkmark after toggling autostart.
            let autostart_cb = autostart_item.clone();
            let mut tray_builder = TrayIconBuilder::with_id(tray::TRAY_ID)
                .tooltip("ClaudeDock")
                .menu(&menu)
                // Left-click should toggle the panel, not open the menu.
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, event| match event.id.as_ref() {
                    "show" => toggle_panel(app),
                    "install_hooks" => {
                        // Surface the panel and let the frontend show the consent
                        // dialog (the exact entries + Install/Skip), rather than
                        // writing settings.json silently with no prompt.
                        show_panel(app);
                        let _ = app.emit("open-hook-consent", ());
                    }
                    "autostart" => toggle_autostart(app, &autostart_cb),
                    "quit" => {
                        // Persist geometry before tearing down (CloseRequested is
                        // intercepted to hide, so this is the real save point).
                        let _ = app.save_window_state(PANEL_STATE_FLAGS);
                        app.exit(0);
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

            // Use the embedded window icon if present; never panic if it is
            // absent (e.g. a config change drops the bundled icon).
            if let Some(icon) = app.default_window_icon().cloned() {
                tray_builder = tray_builder.icon(icon);
            } else {
                logging::log("WARN no default window icon embedded; tray icon will be blank");
            }

            let _tray = tray_builder.build(app)?;

            Ok(())
        })
        // Closing the panel hides it instead of quitting — ClaudeDock lives in the tray.
        .on_window_event(|window, event| {
            // Only the tray panel hides-instead-of-closes. Gating on the label
            // keeps a future secondary window (Phase 3+) from being trapped open.
            if window.label() == "main" {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    let _ = window.hide();
                    api.prevent_close();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
