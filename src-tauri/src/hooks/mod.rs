// Phase 1c: install / verify the Claude Code hooks that feed our IPC server.
//
// We register eight hooks in ~/.claude/settings.json, each invoking the bundled
// claude-dock-hook.exe with the hook name as an argument:
//   - lifecycle: Notification, Stop, SessionStart, SessionEnd
//   - activity:  UserPromptSubmit, PreToolUse, PostToolUse
//   - approval:  PermissionRequest (matcher ExitPlanMode)
// The last one is different in kind from the other seven: it can *answer* a
// permission prompt rather than just observe one. It is installed with a tool
// matcher so it only runs on plan approvals, and the consent dialog says
// plainly what it does before the user agrees to it.
// The activity set gives IDE-hosted sessions (VS Code writes no `status` and the
// extension suppresses the Notification hook) crisp push-based Busy/Waiting
// instead of leaning on the 2.5s transcript poll. Install is idempotent: entries
// are keyed by the `claude-dock-hook` marker substring, so re-running updates the
// path in place rather than duplicating. The verifier (read-only) runs every
// launch and logs whether the hooks are present and point at the current exe.
//
// Install is user-driven: the first-run consent dialog and the tray's
// "Install / update Claude hooks" item both route through the `install_hooks`
// command (commands::hooks). Removal is user-driven too: the Settings window's
// "Remove" button calls the `remove_hooks` command. We never mutate
// settings.json on startup — the startup pass is the read-only verifier below.

pub mod installer;
pub mod verifier;

use crate::logging;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Runtime};

/// Hooks we register. All are installed matcher-less: for the tool events
/// (`PreToolUse`/`PostToolUse`) an omitted matcher means "all tools" per the
/// hooks reference, and the non-tool events ignore matchers entirely.
pub const HOOK_EVENTS: &[&str] = &[
    "Notification",
    "Stop",
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
];

/// The one hook we install with a matcher. `PermissionRequest` fires for every
/// permission prompt, and we only care about plan approvals — the matcher keeps
/// the helper from running on all the rest.
pub fn matcher_for(event: &str) -> Option<&'static str> {
    match event {
        "PermissionRequest" => Some("ExitPlanMode"),
        _ => None,
    }
}

/// Per-hook timeout in seconds, when the default does not suit. Every other hook
/// returns in milliseconds and takes the default.
///
/// The plan hook blocks until the user answers the plan, so its timeout is 7
/// days. That is longer than anyone leaves a plan open, and it still bounds a
/// tray that is running but never answers. Pressing Esc in the terminal cancels
/// the hook sooner. Claude Code converts the value to a JavaScript timer in
/// milliseconds, and such a timer fires at once above 2,147,483,647 ms (about
/// 24.8 days). So the value must stay below 2,147,483 seconds.
pub fn timeout_for(event: &str) -> Option<u64> {
    match event {
        "PermissionRequest" => Some(7 * 24 * 60 * 60),
        _ => None,
    }
}

/// Does this hook get to answer a permission prompt on the user's behalf? Only
/// `PermissionRequest` does, and the consent dialog must say so out loud before
/// installing it.
pub fn decides_permissions(event: &str) -> bool {
    event == "PermissionRequest"
}

/// Bundled helper filename, expected next to the running tray exe.
pub const HELPER_EXE: &str = "claude-dock-hook.exe";

/// Substring identifying a hook command as ours (for idempotent install/verify).
pub const MARKER: &str = "claude-dock-hook";

/// Pseudo-event name for the settings.json `statusLine` entry in reports and the
/// consent UI. Not a hook: it's a single root-level object, but it's installed,
/// verified, and consented through the same machinery. The status line is how
/// the account-usage display gets its data — Claude Code pipes the statusline
/// JSON (which carries the official rate-limit percentages) to our helper.
pub const STATUSLINE_EVENT: &str = "statusLine";

/// The status-line command: the same helper in `Status` mode.
pub fn statusline_command(helper: &Path) -> String {
    command_for("Status", helper)
}

/// `settings.json` inside Claude Code's config dir — `~/.claude/settings.json`
/// unless `CLAUDE_CONFIG_DIR` moves it.
pub fn settings_path<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    crate::paths::claude_dir(app).map(|dir| dir.join("settings.json"))
}

/// The hook helper the installed hooks run. In a build folder it sits beside
/// the dock's exe. An installed dock uses the copy in the install root's `bin`
/// folder, whose path stays the same across upgrades (see
/// `upgrade::helper_exe`).
pub fn helper_path() -> Option<PathBuf> {
    crate::upgrade::helper_exe(HELPER_EXE)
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

