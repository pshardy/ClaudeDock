// Names that keep a debug build apart from a running release build.
//
// A release build of the dock is often running while a debug build is tested.
// Both would otherwise claim the same machine-wide resources: the
// single-instance lock, the app data directory, the WebView2 data directory,
// the hook pipe, the hook fallback log, the toast identity, the `claudedock://`
// protocol handler, the autostart Run entry, the usage-refresh folder, and the
// hooks in Claude Code's settings.json. Every difference depends on
// `debug_assertions`, so a release build behaves exactly as before. One
// addition applies to both builds: each hides the other's usage-refresh
// session from its session list.
//
// Most debug-only names live here. The pipe name lives in
// `ipc::named_pipe::PIPE_NAME`, and the protocol handler is skipped in
// `notify::win_identity`. The helper binaries in src/bin are separate crates
// and cannot import this module, so `claude-dock-hook` and `claude-dock-ctl`
// repeat the pipe name, and `claude-dock-hook` repeats `EVENTS_FILE`.

/// Bundle identifier for debug builds. It replaces `com.claudedock.dev` from
/// tauri.conf.json, so the single-instance lock, the app data directory and
/// the toast AppUserModelID differ from the release build's.
#[cfg(debug_assertions)]
pub const IDENTIFIER: &str = "com.claudedock.devbuild";

/// Product name for debug builds. tauri-plugin-autostart names its Run entry
/// after it, so enabling autostart in a debug build adds a second entry
/// instead of repointing the release build's entry at the debug exe.
#[cfg(debug_assertions)]
pub const PRODUCT_NAME: &str = "ClaudeDock Dev";

/// Tells several debug docks on one PC apart. It is `-` and the value of
/// `CLAUDE_DOCK_DEV_INSTANCE`, or empty without that variable. It is part of the
/// bundle identifier and of the names of the PTY host's pipe and the pipe for
/// other docks. Two instances then share no terminals, settings or logs, and
/// one can connect to the other like a dock on another PC. The hook pipe has
/// one name, so only the instance started first gets hook events. Letters and
/// digits only; other characters are dropped.
#[cfg(debug_assertions)]
pub fn instance() -> &'static str {
    static SUFFIX: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SUFFIX.get_or_init(|| {
        let name = std::env::var("CLAUDE_DOCK_DEV_INSTANCE").unwrap_or_default();
        let name: String = name.chars().filter(char::is_ascii_alphanumeric).collect();
        if name.is_empty() { name } else { format!("-{name}") }
    })
}

/// Bundle identifier of the release build, from tauri.conf.json. A debug build
/// uses it to find the release build's app data directory.
#[cfg(debug_assertions)]
const RELEASE_IDENTIFIER: &str = "com.claudedock.dev";

/// Name of the folder, inside the release build's app data directory, where
/// the hidden usage-refresh session runs. The debug build uses its own folder
/// in the same parent. The release build already drops its whole app data
/// directory from the recent-folders menu, so it hides the debug folder too,
/// with no release change. See `refresh::refresh_dir`.
pub const REFRESH_DIR: &str = if cfg!(debug_assertions) {
    "refresh-devbuild"
} else {
    "refresh"
};

/// Both builds' refresh folder names, so either build can hide the other's
/// hidden session from its session list.
pub const REFRESH_DIRS: [&str; 2] = ["refresh", "refresh-devbuild"];

/// The release build's app data directory. In a release build this is the
/// app's own app data directory. A debug build derives it from its own, which
/// sits in the same parent folder under a different identifier.
pub fn release_data_dir<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Option<std::path::PathBuf> {
    use tauri::Manager;
    let own = app.path().app_data_dir().ok()?;
    #[cfg(debug_assertions)]
    {
        Some(own.parent()?.join(RELEASE_IDENTIFIER))
    }
    #[cfg(not(debug_assertions))]
    {
        Some(own)
    }
}

/// The name shown in the tray tooltip and as the sender of toasts. Both builds
/// can raise toasts for the same session, so a debug build marks its own.
pub const DISPLAY_NAME: &str = if cfg!(debug_assertions) {
    "Claude Dock (dev)"
} else {
    "Claude Dock"
};

/// Whether this is a debug build. Code that must not touch state shared with
/// the release build checks this, such as the hook installer.
pub const IS_DEBUG: bool = cfg!(debug_assertions);

/// File name, inside Claude Code's config directory, of the log the hook
/// helper appends to when the dock's pipe is unreachable. The dock replays it
/// at startup. A debug build uses its own file, so it does not replay the
/// release build's buffered events.
pub const EVENTS_FILE: &str = if cfg!(debug_assertions) {
    "claude-dock-dev-events.jsonl"
} else {
    "claude-dock-events.jsonl"
};
