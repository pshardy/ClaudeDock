// Frontend-facing hook commands backing the first-run consent flow (Phase 4)
// and the Settings window's "Remove" button.
//
// On launch the panel calls `hook_consent_state`. If it reports "needs_consent"
// the panel shows ConsentDialog with the exact commands we'd write, and the user
// either installs (`install_hooks`) or skips (`skip_hook_consent`). Skipping
// drops a marker in the app data dir so we don't nag every launch; once the
// hooks are actually present-and-current the state reads "ok" regardless of the
// marker, so a later manual/menu install silently satisfies the prompt too.
// `remove_hooks` drops the same marker, so the next launch does not offer to
// install the hooks the user just removed.
//
// The heavy lifting (idempotent merge, atomic write, read-only verify) stays in
// `crate::hooks`; these are thin wrappers that also own the consent marker, which
// lives in app data dir (Phase 5 will fold it into tauri-plugin-store).

use crate::hooks::{self, installer, verifier, HOOK_EVENTS, STATUSLINE_EVENT};
use crate::logging;
use serde::Serialize;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

/// One installable hook: the lifecycle event and the exact command we'd register.
#[derive(Serialize)]
pub struct HookEntry {
    pub event: String,
    pub command: String,
    /// This hook can *answer* a permission prompt, not just watch one. Only
    /// `PermissionRequest` can, and the dialog calls it out separately —
    /// agreeing to be observed is a smaller thing than agreeing to be answered
    /// for, and the user should see the difference before installing.
    pub decides_permissions: bool,
}

/// What the panel needs to decide whether (and what) to prompt.
#[derive(Serialize)]
pub struct ConsentState {
    /// "ok" (installed + current), "needs_consent", "skipped", or "error".
    pub status: String,
    /// Whether the bundled helper exe is present (install fails without it).
    pub helper_present: bool,
    /// Absolute path of the settings.json we'd modify (shown in the dialog).
    pub settings_path: String,
    /// The exact entries we'd install, for display.
    pub entries: Vec<HookEntry>,
    /// Human-readable detail (verify summary, or an error explanation).
    pub detail: String,
}

/// Marker file recording an explicit user skip or removal. Presence = "don't prompt".
fn skip_marker(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|d| d.join("hook-consent-skipped"))
}

/// Why a debug build does not install hooks. settings.json is shared with the
/// release build, and installing would point its hooks at the debug helper.
const DEBUG_INSTALL_REFUSED: &str = "Debug build: hooks are not installed, because that \
     would repoint the release build's hooks in settings.json at the debug helper.";

/// Why a debug build does not remove hooks. The hooks in settings.json belong
/// to the release build.
const DEBUG_REMOVE_REFUSED: &str = "Debug build: hooks are not removed, because the \
     ones in settings.json belong to the release build.";

/// Report whether the consent dialog should show, and the data to show in it.
#[tauri::command]
pub fn hook_consent_state(app: AppHandle) -> ConsentState {
    let (Some(settings), Some(helper)) = (hooks::settings_path(&app), hooks::helper_path()) else {
        return ConsentState {
            status: "error".into(),
            helper_present: false,
            settings_path: String::new(),
            entries: Vec::new(),
            detail: "Could not resolve settings.json or the helper path.".into(),
        };
    };

    let helper_present = helper.exists();
    let settings_path = settings.display().to_string();
    let mut entries: Vec<HookEntry> = HOOK_EVENTS
        .iter()
        .map(|event| HookEntry {
            event: (*event).to_string(),
            command: hooks::command_for(event, &helper),
            decides_permissions: hooks::decides_permissions(event),
        })
        .collect();

    let verify_result = verifier::verify(&settings, &helper);

    // Show the statusLine entry (the usage display's data feed) unless another
    // tool owns that slot — install would skip it then, so the dialog must not
    // present it as something we'd write.
    let statusline_foreign = verify_result
        .as_ref()
        .map(|st| st.foreign.iter().any(|f| f == STATUSLINE_EVENT))
        .unwrap_or(false);
    if !statusline_foreign {
        entries.push(HookEntry {
            event: STATUSLINE_EVENT.to_string(),
            command: hooks::statusline_command(&helper),
            decides_permissions: false,
        });
    }

    let (status, detail) = match verify_result {
        Ok(st) if st.all_good() => ("ok", st.summary()),
        Ok(st) => {
            // A debug build's helper lives in target/debug, so its hooks never
            // match the release build's. Prompting would offer to repoint every
            // session's hooks at the debug build, so report "skipped" instead.
            if crate::devbuild::IS_DEBUG {
                ("skipped", DEBUG_INSTALL_REFUSED.to_string())
            } else if skip_marker(&app).map(|p| p.exists()).unwrap_or(false) {
                (
                    "skipped",
                    "Hooks were skipped or removed; install them from the tray menu.".to_string(),
                )
            } else {
                ("needs_consent", st.summary())
            }
        }
        // A malformed settings.json can't be safely auto-written — surface it but
        // don't prompt (the panel only shows the dialog for "needs_consent").
        Err(e) => ("error", e),
    };

    ConsentState {
        status: status.to_string(),
        helper_present,
        settings_path,
        entries,
        detail,
    }
}

/// Install (or update) our hooks on user consent. Mirrors the tray-menu install
/// but also clears any prior skip marker so the state stays consistent.
#[tauri::command]
pub fn install_hooks(app: AppHandle) -> Result<String, String> {
    if crate::devbuild::IS_DEBUG {
        logging::log("hook install refused: debug build");
        return Err(DEBUG_INSTALL_REFUSED.into());
    }
    let (Some(settings), Some(helper)) = (hooks::settings_path(&app), hooks::helper_path()) else {
        return Err("Could not resolve settings.json or the helper path.".into());
    };
    if !helper.exists() {
        return Err(format!(
            "The hook helper is missing at {}. Rebuild claude-dock-hook, then try again.",
            helper.display()
        ));
    }
    match installer::install(&settings, &helper) {
        Ok(report) => {
            logging::log(&format!("hook install (consent) OK: {report}"));
            if let Some(marker) = skip_marker(&app) {
                let _ = std::fs::remove_file(marker);
            }
            Ok(if report.statusline_foreign {
                format!(
                    "Installed {} Claude hooks. Your existing status line was left \
                     untouched (it feeds the usage display, which will stay empty).",
                    HOOK_EVENTS.len()
                )
            } else {
                format!(
                    "Installed {} Claude hooks + the usage status line. New sessions \
                     will report their state and plan usage.",
                    HOOK_EVENTS.len()
                )
            })
        }
        Err(e) => {
            logging::log(&format!(
                "hook install (consent) FAILED (settings.json untouched): {e}"
            ));
            Err(e)
        }
    }
}

/// Whether Claude Code's settings.json holds any entry that `remove_hooks`
/// would remove. Fails when the file cannot be read or is not valid JSON.
#[tauri::command]
pub fn hooks_installed(app: AppHandle) -> Result<bool, String> {
    let settings = hooks::settings_path(&app).ok_or("Could not resolve settings.json.")?;
    installer::is_installed(&settings)
}

/// Remove our hooks and status line from Claude Code's settings.json, and
/// record a skip so the next launch does not offer to install them again. The
/// user can still install them from the tray menu.
#[tauri::command]
pub fn remove_hooks(app: AppHandle) -> Result<(), String> {
    if crate::devbuild::IS_DEBUG {
        logging::log("hook removal refused: debug build");
        return Err(DEBUG_REMOVE_REFUSED.into());
    }
    let settings = hooks::settings_path(&app).ok_or("Could not resolve settings.json.")?;
    match installer::uninstall(&settings) {
        Ok(removed) => logging::log(&format!("hook removal OK: removed={removed:?}")),
        Err(e) => {
            logging::log(&format!("hook removal FAILED (settings.json untouched): {e}"));
            return Err(e);
        }
    }
    write_skip_marker(&app).map_err(|e| {
        logging::log(&format!("hook removal: {e}"));
        format!("The hooks are removed, but the dock will offer to install them at its next start. {e}")
    })
}

/// Record that the user declined the first-run install so we stop prompting.
#[tauri::command]
pub fn skip_hook_consent(app: AppHandle) -> Result<(), String> {
    write_skip_marker(&app)?;
    logging::log("hook consent skipped by user");
    Ok(())
}

/// Create the marker file that `skip_marker` names.
fn write_skip_marker(app: &AppHandle) -> Result<(), String> {
    let Some(marker) = skip_marker(app) else {
        return Err("Could not resolve the app data directory.".into());
    };
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&marker, b"skipped\n").map_err(|e| format!("Could not record the skip: {e}"))
}
