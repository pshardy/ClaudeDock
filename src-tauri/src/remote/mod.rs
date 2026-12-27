// Docks on other PCs, and what they show of each other.
//
// Each PC runs its own dock, which reports only about that PC. A dock can show
// the terminals of docks on other PCs. It starts one command for each of them,
// normally `ssh <host> claude-dock-remote`. That program, the bridge in
// src/bin/claude-dock-remote.rs, passes bytes between its standard input and
// output and a named pipe of the dock on its PC. No network port is opened,
// and SSH does the sign-in, so the dock stores no key or password.
//
// `server` answers other docks. It runs only when the setting `remoteAccess`
// is on. `client` connects to other docks, one connection for each entry of
// the setting `remotePcs`. With neither setting, nothing here runs.
//
// Remote terminals are kept apart from the dock's own. They are never entered
// in `TermManager`'s list, the PTY hosts or the session watcher, because those
// end a row when its local process or host is missing. A remote terminal is
// named by the PC's id from the settings here and the terminal's id there (see
// `view_key`), so another PC can never name a local terminal.
//
// Nothing that another PC sends is saved here: no output, title or folder
// reaches the log or a file.

pub mod client;
pub mod proto;
pub mod queue;
pub mod server;

use serde::{Deserialize, Serialize};

/// One other PC, from `settings.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemotePc {
    /// Names the PC inside this dock. Letters, digits, `-` and `_`.
    pub id: String,
    /// The name to show. Empty means the name that the other dock reports.
    #[serde(default)]
    pub name: String,
    /// The program that connects to the PC's dock, and its arguments.
    pub command: Vec<String>,
}

impl RemotePc {
    /// Whether the entry can be used. The id must be a plain word, because it
    /// becomes part of a view key.
    pub fn is_valid(&self) -> bool {
        !self.id.is_empty()
            && self.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            && self.command.first().is_some_and(|p| !p.trim().is_empty())
    }
}

/// Reads the setting `remotePcs`, and skips entries that don't have the right
/// form. `settings::load` falls back to the defaults for every setting when one
/// value doesn't parse, and a slip in this list must not cost the user the
/// rest.
pub fn lenient_pcs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<RemotePc>, D::Error> {
    let entries = match serde_json::Value::deserialize(d)? {
        serde_json::Value::Array(entries) => entries,
        _ => Vec::new(),
    };
    Ok(entries.into_iter().filter_map(|e| serde_json::from_value(e).ok()).collect())
}

/// The start of every view key. A local terminal id never contains `/`.
const VIEW_PREFIX: &str = "pc/";

/// The name under which the viewport selects a remote terminal, in the place
/// where a local terminal's id stands.
pub fn view_key(pc: &str, id: &str) -> String {
    format!("{VIEW_PREFIX}{pc}/{id}")
}

/// Whether `key` names a remote terminal.
pub fn is_view_key(key: &str) -> bool {
    key.starts_with(VIEW_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pc(id: &str, command: &[&str]) -> RemotePc {
        RemotePc { id: id.into(), name: String::new(), command: command.iter().map(|s| s.to_string()).collect() }
    }

    #[test]
    fn only_usable_entries_are_valid() {
        assert!(pc("build-pc", &["ssh", "build"]).is_valid());
        assert!(!pc("", &["ssh"]).is_valid());
        assert!(!pc("a/b", &["ssh"]).is_valid(), "it would break the view key");
        assert!(!pc("a", &[]).is_valid());
        assert!(!pc("a", &[" "]).is_valid());
    }

    #[test]
    fn a_slip_in_one_entry_costs_only_that_entry() {
        let read = |pcs: &str| {
            let json = format!(r#"{{"terminalFontSize":20,"remotePcs":{pcs}}}"#);
            let s: crate::settings::Settings = serde_json::from_str(&json).unwrap();
            assert_eq!(s.terminal_font_size, 20);
            s.remote_pcs.into_iter().map(|p| p.id).collect::<Vec<_>>()
        };
        assert_eq!(read(r#"[{"id":"a"},{"id":"b","command":["ssh"]},{"id":"c","command":"ssh"},7]"#), ["b"]);
        assert!(read(r#""ssh""#).is_empty());
    }

    #[test]
    fn a_view_key_is_never_a_local_id() {
        assert!(is_view_key(&view_key("a", "t1-0")));
        assert!(!is_view_key("t1761400000000-0"));
    }
}
