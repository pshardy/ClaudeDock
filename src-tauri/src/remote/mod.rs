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
// Nothing that a session on another PC shows is saved here: no output, title,
// folder or image reaches the log or a file. `jobs` saves the ids of failed
// jobs, and an image that the user pastes from another PC is a file for a day
// (see `image`).

pub mod client;
pub mod image;
pub mod media;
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
    /// The color that marks the PC, one of the names in `src/lib/pcColor.ts`.
    /// `None` means the color that belongs to its name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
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

/// Starts the program on the other PC that connects to its dock. The dock's
/// installer puts it there. SSH may start `cmd` or PowerShell over there, so
/// `cmd` is asked to fill in the folder. PowerShell drops quotes around a text
/// without spaces, so the path itself can't be quoted, and it may have a space.
/// `cd` takes such a path as it is. `/d` skips the commands that `cmd` can be
/// set to run at every start.
///
/// The user's own programs can change this folder. If the SSH sign-in has
/// administrator rights, such a program could get them that way. The README says
/// how to avoid that: the key on the other PC names the program to run, in a
/// folder that only administrators can change, and this command is ignored.
const BRIDGE: &str = r#"cmd /d /c "cd /d %LOCALAPPDATA%\ClaudeDock\bin && .\claude-dock-remote.exe""#;

/// The command that reaches the dock on `host` over SSH. `host` is what the
/// user gives `ssh`: a name from their SSH settings, an address, or
/// `user@address`. `BatchMode` makes SSH fail instead of asking for a password
/// that nobody could type.
pub fn ssh_command(host: &str) -> Result<Vec<String>, String> {
    let host = host.trim();
    let allowed = |c: char| c.is_alphanumeric() || "-_.@:[]\\%".contains(c);
    // A leading dash would be read as an option.
    if host.is_empty() || host.starts_with('-') || !host.chars().all(allowed) {
        return Err("Enter the PC's name or address as you'd give it to ssh, such as user@pc.".to_string());
    }
    let args = [
        // No forwarding, even if the user's SSH settings turn it on for all hosts.
        "ssh", "-T", "-a", "-x", "-o", "ClearAllForwardings=yes", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=5", host, BRIDGE,
    ];
    Ok(args.map(str::to_string).to_vec())
}

/// Applies changed settings to the running connections.
pub fn settings_changed<R: tauri::Runtime>(app: &tauri::AppHandle<R>, settings: &crate::settings::Settings) {
    use tauri::Manager;
    server::allow(app, settings.remote_access);
    app.state::<client::RemoteManager>().apply(app, settings.remote_pcs.clone());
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
        RemotePc { id: id.into(), name: String::new(), color: None, command: command.iter().map(|s| s.to_string()).collect() }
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
    fn a_host_never_becomes_an_ssh_option() {
        for host in ["desk", "me@desk.local", "me@10.0.0.2", r"DOMAIN\me@desk", " desk "] {
            let command = ssh_command(host).unwrap();
            assert_eq!(command[command.len() - 2], host.trim());
        }
        for host in ["", "  ", "-oProxyCommand=calc", "desk calc", "desk;calc", "a\"b"] {
            assert!(ssh_command(host).is_err(), "{host:?}");
        }
    }

    #[test]
    fn a_view_key_is_never_a_local_id() {
        assert!(is_view_key(&view_key("a", "t1-0")));
        assert!(!is_view_key("t1761400000000-0"));
    }
}
