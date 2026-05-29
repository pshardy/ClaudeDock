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
mod watcher;
mod win;

use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, Runtime, WindowEvent,
};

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

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Only one ClaudeDock should run; a second launch just reveals the panel.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            show_panel(app);
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        // Frontend → backend intents: focus a session's IDE window by id, and
        // pull the current session list to seed the panel on open.
        .invoke_handler(tauri::generate_handler![
            commands::focus_window::focus_window,
            commands::get_sessions::get_sessions,
            commands::hooks::hook_consent_state,
            commands::hooks::install_hooks,
            commands::hooks::skip_hook_consent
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
                    "ClaudeDock",
                    "Test notification — this should be attributed to ClaudeDock.",
                );
            }
            // Shared read-only mirror of the canonical session list. The actor
            // refreshes it on every emit; commands resolve sessions from it.
            let registry = state::new_registry();
            app.manage(registry.clone());
            // The watcher returns the sender the hook layer pushes events into,
            // so both feed one actor that fuses poll + hook state per session.
            let hook_tx = watcher::start(app.handle().clone(), registry);
            // Phase 1b: ingest hook events (replay buffered + listen on the pipe).
            ipc::start(app.handle().clone(), hook_tx);
            // Phase 1c: read-only check that the hooks are installed + current.
            hooks::verify_on_startup(app.handle());

            let show_item =
                MenuItem::with_id(app, "show", "Show / Hide", true, None::<&str>)?;
            let install_item = MenuItem::with_id(
                app,
                "install_hooks",
                "Install / update Claude hooks",
                true,
                None::<&str>,
            )?;
            let quit_item =
                MenuItem::with_id(app, "quit", "Quit ClaudeDock", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_item, &install_item, &quit_item])?;

            let mut tray_builder = TrayIconBuilder::with_id("claudedock-tray")
                .tooltip("ClaudeDock")
                .menu(&menu)
                // Left-click should toggle the panel, not open the menu.
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => toggle_panel(app),
                    "install_hooks" => hooks::install_from_menu(app),
                    "quit" => app.exit(0),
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
