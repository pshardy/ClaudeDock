// Read-only verification of installed hooks. Runs on every launch and never
// mutates settings.json — it only reports so the log shows, at a glance,
// whether the hooks are present and still point at the current exe (they go
// stale if the app is moved/reinstalled to a new path).

use super::{
    command_for, matcher_for, statusline_command, timeout_for, HOOK_EVENTS, MARKER,
    STATUSLINE_EVENT,
};
use serde_json::Value;
use std::fs;
use std::path::Path;

pub struct HookStatus {
    /// Entries (hook events + "statusLine") present AND pointing at the current
    /// helper path.
    pub present: Vec<String>,
    /// Entries present but pointing at a different path (drifted).
    pub stale: Vec<String>,
    /// Entries with nothing of ours installed.
    pub missing: Vec<String>,
    /// Entries occupied by another tool (today only "statusLine" can be). We
    /// respect those: not ours to fix, so they don't count against `all_good`
    /// and must never trigger the consent prompt.
    pub foreign: Vec<String>,
}

impl HookStatus {
    pub fn all_good(&self) -> bool {
        self.stale.is_empty() && self.missing.is_empty()
    }

    pub fn summary(&self) -> String {
        if self.all_good() {
            if self.foreign.is_empty() {
                format!(
                    "all {} hooks + status line installed and current",
                    HOOK_EVENTS.len()
                )
            } else {
                format!(
                    "all {} hooks current; {:?} owned by another tool (left untouched)",
                    HOOK_EVENTS.len(),
                    self.foreign
                )
            }
        } else {
            format!(
                "present={:?} stale={:?} missing={:?} foreign={:?} (use the tray's \"Install / update Claude hooks\")",
                self.present, self.stale, self.missing, self.foreign
            )
        }
    }
}

pub fn verify(settings_path: &Path, helper: &Path) -> Result<HookStatus, String> {
    let root: Value = if settings_path.exists() {
        let txt = fs::read_to_string(settings_path)
            .map_err(|e| format!("cannot read {}: {e}", settings_path.display()))?;
        if txt.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&txt)
                .map_err(|e| format!("{} is not valid JSON ({e})", settings_path.display()))?
        }
    } else {
        Value::Null
    };

    let hooks = root.get("hooks");

    let mut present = Vec::new();
    let mut stale = Vec::new();
    let mut missing = Vec::new();
    let mut foreign = Vec::new();

    for event in HOOK_EVENTS {
        let desired = command_for(event, helper);
        // An entry installed by an older build has the right command but no
        // matcher and no timeout. That is stale, not present: without the
        // matcher the helper runs on every permission prompt, and without the
        // timeout a plan the user reads slowly gets cut off.
        let ours = hooks
            .and_then(|h| h.get(event))
            .and_then(|groups| groups.as_array())
            .and_then(|groups| {
                groups.iter().find_map(|group| {
                    let matcher = group.get("matcher").and_then(|m| m.as_str());
                    group
                        .get("hooks")
                        .and_then(|h| h.as_array())
                        .and_then(|list| {
                            list.iter().find_map(|hook| {
                                hook.get("command")
                                    .and_then(|c| c.as_str())
                                    .filter(|c| c.contains(MARKER))
                                    .map(|c| {
                                        (
                                            c.to_string(),
                                            hook.get("timeout").and_then(|t| t.as_u64()),
                                            matcher.map(|m| m.to_string()),
                                        )
                                    })
                            })
                        })
                })
            });

        match ours {
            Some((cmd, timeout, matcher))
                if cmd == desired
                    && timeout == timeout_for(event)
                    && matcher.as_deref() == matcher_for(event) =>
            {
                present.push(event.to_string())
            }
            Some(_) => stale.push(event.to_string()),
            None => missing.push(event.to_string()),
        }
    }

    // The statusLine entry (the account-usage feed) — a root-level object, with
    // one extra state the hooks can't have: occupied by another tool.
    let desired = statusline_command(helper);
    match root.get("statusLine") {
        None => missing.push(STATUSLINE_EVENT.to_string()),
        Some(v) => match v.get("command").and_then(|c| c.as_str()) {
            Some(cmd) if cmd == desired => present.push(STATUSLINE_EVENT.to_string()),
            Some(cmd) if cmd.contains(MARKER) => stale.push(STATUSLINE_EVENT.to_string()),
            _ => foreign.push(STATUSLINE_EVENT.to_string()),
        },
    }

    Ok(HookStatus {
        present,
        stale,
        missing,
        foreign,
    })
}
