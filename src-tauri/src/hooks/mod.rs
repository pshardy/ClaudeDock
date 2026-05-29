// Phase 1c: install / verify the Claude Code hooks that feed our IPC server.
//
// We register four hooks in ~/.claude/settings.json — Notification, Stop,
// SessionStart, SessionEnd — each invoking the bundled claude-dock-hook.exe
// with the hook name as an argument. Install is idempotent: entries are keyed
// by the `claude-dock-hook` marker substring, so re-running updates the path in
// place rather than duplicating. The verifier (read-only) runs every launch and
// logs whether the hooks are present and point at the current exe.
//
// Install is user-driven: the first-run consent dialog and the tray's
// "Install / update Claude hooks" item both route through the `install_hooks`
// command (commands::hooks). We never mutate settings.json on startup — the
// startup pass is the read-only verifier below.

pub mod installer;
pub mod verifier;

use crate::logging;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager, Runtime};

/// Hooks we register. All four are matcher-less session-lifecycle hooks.
pub const HOOK_EVENTS: &[&str] = &["Notification", "Stop", "SessionStart", "SessionEnd"];

/// Bundled helper filename, expected next to the running tray exe.
pub const HELPER_EXE: &str = "claude-dock-hook.exe";

/// Substring identifying a hook command as ours (for idempotent install/verify).
pub const MARKER: &str = "claude-dock-hook";

/// `~/.claude/settings.json`.
pub fn settings_path<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    app.path()
        .home_dir()
        .ok()
        .map(|home| home.join(".claude").join("settings.json"))
}

/// The helper exe sits beside the tray exe — `target/debug/` in dev, the install
/// directory once bundled — so a single `current_exe()` lookup resolves both.
pub fn helper_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join(HELPER_EXE))
}

/// The exact hook command string we install for `event`.
pub fn command_for(event: &str, helper: &Path) -> String {
    format!("\"{}\" {}", helper.display(), event)
}

/// Read-only startup check. Logs status; mutates nothing.
pub fn verify_on_startup<R: Runtime>(app: &AppHandle<R>) {
    let (Some(settings), Some(helper)) = (settings_path(app), helper_path()) else {
        logging::log("hook verify skipped: cannot resolve settings.json or helper path");
        return;
    };
    match verifier::verify(&settings, &helper) {
        Ok(status) => logging::log(&format!("hook status: {}", status.summary())),
        Err(e) => logging::log(&format!("hook verify error: {e}")),
    }
}

