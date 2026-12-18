// Where Claude Code keeps its home directory.
//
// Claude Code stores settings, session transcripts, plugins and its `sessions`
// PID files in `~/.claude`. Setting `CLAUDE_CONFIG_DIR` replaces that directory
// wholesale, including the top-level `.claude.json` that otherwise sits beside
// it in the profile root. The dock reads the same files, so it has to resolve
// the location the same way Claude Code does. If it does not, it watches an
// empty directory and the panel shows no sessions.

use std::path::PathBuf;
use tauri::{AppHandle, Manager, Runtime};

/// The directory Claude Code reads and writes, honouring `CLAUDE_CONFIG_DIR`.
/// Falls back to `~/.claude` when the variable is unset. Returns `None` only
/// when the variable is unset and the home directory cannot be resolved, which
/// is the same failure every caller already handles.
pub fn claude_dir<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    if let Some(dir) = from_env() {
        return Some(dir);
    }
    app.path().home_dir().ok().map(|home| home.join(".claude"))
}

/// `CLAUDE_CONFIG_DIR` as a path, or `None` when it is unset, empty or only
/// whitespace. An empty value is treated as unset on purpose: `PathBuf::from("")`
/// resolves against the process working directory, so accepting it would point
/// the dock at whatever folder it happened to start in.
pub fn from_env() -> Option<PathBuf> {
    let raw = std::env::var("CLAUDE_CONFIG_DIR").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

#[cfg(test)]
mod tests {
    use super::from_env;

    // `from_env` reads process-global state, so these cases share one test to
    // keep the set and unset sequences from interleaving across test threads.
    #[test]
    fn env_var_is_read_trimmed_and_empty_means_unset() {
        std::env::set_var("CLAUDE_CONFIG_DIR", r"D:\ClaudeConfig");
        assert_eq!(from_env(), Some(std::path::PathBuf::from(r"D:\ClaudeConfig")));

        std::env::set_var("CLAUDE_CONFIG_DIR", "   ");
        assert_eq!(from_env(), None, "whitespace-only must read as unset");

        std::env::set_var("CLAUDE_CONFIG_DIR", "");
        assert_eq!(from_env(), None, "empty must read as unset");

        std::env::remove_var("CLAUDE_CONFIG_DIR");
        assert_eq!(from_env(), None);
    }
}
