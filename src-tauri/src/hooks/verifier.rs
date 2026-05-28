// Read-only verification of installed hooks. Runs on every launch and never
// mutates settings.json — it only reports so the log shows, at a glance,
// whether the hooks are present and still point at the current exe (they go
// stale if the app is moved/reinstalled to a new path).

use super::{command_for, HOOK_EVENTS, MARKER};
use serde_json::Value;
use std::fs;
use std::path::Path;

pub struct HookStatus {
    /// Events whose hook is present AND points at the current helper path.
    pub present: Vec<String>,
    /// Events whose hook is present but points at a different path (drifted).
    pub stale: Vec<String>,
    /// Events with no hook of ours.
    pub missing: Vec<String>,
}

impl HookStatus {
    pub fn all_good(&self) -> bool {
        self.stale.is_empty() && self.missing.is_empty()
    }

    pub fn summary(&self) -> String {
        if self.present.len() == HOOK_EVENTS.len() && self.all_good() {
            format!("all {} hooks installed and current", HOOK_EVENTS.len())
        } else {
            format!(
                "present={:?} stale={:?} missing={:?} (use the tray's \"Install / update Claude hooks\")",
                self.present, self.stale, self.missing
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

    for event in HOOK_EVENTS {
        let desired = command_for(event, helper);
        let our_command = hooks
            .and_then(|h| h.get(event))
            .and_then(|groups| groups.as_array())
            .and_then(|groups| {
                groups.iter().find_map(|group| {
                    group
                        .get("hooks")
                        .and_then(|h| h.as_array())
                        .and_then(|list| {
                            list.iter().find_map(|hook| {
                                hook.get("command")
                                    .and_then(|c| c.as_str())
                                    .filter(|c| c.contains(MARKER))
                                    .map(|c| c.to_string())
                            })
                        })
                })
            });

        match our_command {
            Some(cmd) if cmd == desired => present.push(event.to_string()),
            Some(_) => stale.push(event.to_string()),
            None => missing.push(event.to_string()),
        }
    }

    Ok(HookStatus {
        present,
        stale,
        missing,
    })
}
