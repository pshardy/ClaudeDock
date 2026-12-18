// Idempotent merge of our hook entries into settings.json, and their removal,
// both with a safe write.
//
// Safety contract (the plan's highest-impact "don't corrupt the user's config"
// risk): never overwrite on parse failure (a non-JSON settings.json aborts the
// install or removal untouched); back up the original to settings.json.bak before the
// first mutation; write to settings.json.new + fsync + atomic rename so a crash
// mid-write can't truncate the live file.

use super::{
    command_for, matcher_for, statusline_command, timeout_for, HOOK_EVENTS, MARKER,
    STATUSLINE_EVENT,
};
use serde_json::{json, Value};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::Path;

/// What the install changed, for the log line.
pub struct InstallReport {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub unchanged: Vec<String>,
    /// settings.json already has a `statusLine` that isn't ours (the user's own
    /// statusline tool). We never replace it — the usage display just won't get
    /// data until the user points the statusline at our helper themselves.
    pub statusline_foreign: bool,
    pub backed_up: bool,
}

impl fmt::Display for InstallReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "added={:?} updated={:?} unchanged={:?} statusline_foreign={} backup_written={}",
            self.added, self.updated, self.unchanged, self.statusline_foreign, self.backed_up
        )
    }
}

pub fn install(settings_path: &Path, helper: &Path) -> Result<InstallReport, String> {
    let mut root = read_settings(settings_path)?;
    let obj = root
        .as_object_mut()
        .ok_or("settings.json root is not a JSON object; refusing to modify")?;

    let hooks_val = obj.entry("hooks").or_insert_with(|| json!({}));
    let hooks = hooks_val
        .as_object_mut()
        .ok_or("settings.json `hooks` is not an object; refusing to modify")?;

    let mut added = Vec::new();
    let mut updated = Vec::new();
    let mut unchanged = Vec::new();

    for event in HOOK_EVENTS {
        let desired = command_for(event, helper);
        let desired_timeout = timeout_for(event);
        let desired_matcher = matcher_for(event);
        let groups_val = hooks.entry(*event).or_insert_with(|| json!([]));
        let groups = groups_val
            .as_array_mut()
            .ok_or_else(|| format!("hooks.{event} is not an array; refusing to modify"))?;

        // Find an existing entry of ours (by marker) anywhere under this event.
        // The group carries the matcher; the hook object carries the command and
        // timeout, so a drift in any of the three has to rewrite both levels.
        let mut found = false;
        for group in groups.iter_mut() {
            let group_matcher = group
                .get("matcher")
                .and_then(|m| m.as_str())
                .map(|s| s.to_string());
            let Some(hook_list) = group.get_mut("hooks").and_then(|h| h.as_array_mut()) else {
                continue;
            };
            let mut rewrite_group_matcher = false;
            for hook in hook_list.iter_mut() {
                if !is_ours(hook) {
                    continue;
                }
                found = true;
                let current = hook
                    .get("command")
                    .and_then(|c| c.as_str())
                    .unwrap_or_default();
                let current_timeout = hook.get("timeout").and_then(|t| t.as_u64());
                let matcher_ok = group_matcher.as_deref() == desired_matcher;
                if current == desired && current_timeout == desired_timeout && matcher_ok {
                    unchanged.push(event.to_string());
                } else if let Some(o) = hook.as_object_mut() {
                    // The helper moved (dev → installed), or this entry predates
                    // the matcher/timeout. Rewrite it in place either way.
                    o.insert("type".to_string(), json!("command"));
                    o.insert("command".to_string(), json!(desired));
                    match desired_timeout {
                        Some(t) => {
                            o.insert("timeout".to_string(), json!(t));
                        }
                        None => {
                            o.remove("timeout");
                        }
                    }
                    rewrite_group_matcher = !matcher_ok;
                    updated.push(event.to_string());
                }
            }
            if rewrite_group_matcher {
                if let Some(g) = group.as_object_mut() {
                    match desired_matcher {
                        Some(m) => {
                            g.insert("matcher".to_string(), json!(m));
                        }
                        None => {
                            g.remove("matcher");
                        }
                    }
                }
            }
        }

        if !found {
            let mut hook = json!({ "type": "command", "command": desired });
            if let (Some(o), Some(t)) = (hook.as_object_mut(), desired_timeout) {
                o.insert("timeout".to_string(), json!(t));
            }
            let mut group = json!({ "hooks": [hook] });
            if let (Some(g), Some(m)) = (group.as_object_mut(), desired_matcher) {
                g.insert("matcher".to_string(), json!(m));
            }
            groups.push(group);
            added.push(event.to_string());
        }
    }

    // The status line (the account-usage feed). Same idempotence rules as the
    // hooks, but it's a single object at the settings root — and a *foreign*
    // statusLine (the user's own tool) is reported and left strictly untouched.
    let desired = statusline_command(helper);
    let mut statusline_foreign = false;
    match obj.get_mut("statusLine") {
        None => {
            obj.insert(
                "statusLine".to_string(),
                json!({ "type": "command", "command": desired }),
            );
            added.push(STATUSLINE_EVENT.to_string());
        }
        Some(v) => {
            let current = v.get("command").and_then(|c| c.as_str()).unwrap_or_default();
            if !current.contains(MARKER) {
                statusline_foreign = true;
            } else if current == desired {
                unchanged.push(STATUSLINE_EVENT.to_string());
            } else if let Some(o) = v.as_object_mut() {
                // Ours, but the helper moved (e.g. dev → installed). Rewrite.
                o.insert("type".to_string(), json!("command"));
                o.insert("command".to_string(), json!(desired));
                updated.push(STATUSLINE_EVENT.to_string());
            }
        }
    }

    let changed = !added.is_empty() || !updated.is_empty();
    let backed_up = if changed {
        atomic_write(settings_path, &root)?
    } else {
        false
    };

    Ok(InstallReport {
        added,
        updated,
        unchanged,
        statusline_foreign,
        backed_up,
    })
}

/// Removes every entry of ours from settings.json and returns their names: the
/// hook events, and "statusLine" for the status line. Entries that belong to
/// the user or to another tool stay as they are. When there is nothing of ours
/// to remove, the file is not written and the list is empty.
pub fn uninstall(settings_path: &Path) -> Result<Vec<String>, String> {
    let mut root = read_settings(settings_path)?;
    let removed = strip_entries(&mut root);
    if !removed.is_empty() {
        atomic_write(settings_path, &root)?;
    }
    Ok(removed)
}

/// Whether settings.json holds any entry that `uninstall` would remove. This
/// reads the file and never changes it.
pub fn is_installed(settings_path: &Path) -> Result<bool, String> {
    let mut root = read_settings(settings_path)?;
    Ok(!strip_entries(&mut root).is_empty())
}

/// Whether a hook object, or the `statusLine` object, runs our helper.
fn is_ours(entry: &Value) -> bool {
    entry
        .get("command")
        .and_then(|c| c.as_str())
        .is_some_and(|c| c.contains(MARKER))
}

/// Removes our entries from parsed settings and returns their names, as
/// `uninstall` describes. It looks under every event instead of only
/// `HOOK_EVENTS`, so it also finds a hook that an older version installed. A
/// group, an event or the `hooks` object is removed only if taking our entries
/// out left it empty.
fn strip_entries(root: &mut Value) -> Vec<String> {
    let mut removed = Vec::new();
    let Some(obj) = root.as_object_mut() else {
        return removed;
    };

    if let Some(hooks) = obj.get_mut("hooks").and_then(|h| h.as_object_mut()) {
        hooks.retain(|event, groups| {
            let Some(groups) = groups.as_array_mut() else {
                return true;
            };
            let mut found = false;
            groups.retain_mut(|group| {
                let Some(list) = group.get_mut("hooks").and_then(|h| h.as_array_mut()) else {
                    return true;
                };
                let before = list.len();
                list.retain(|hook| !is_ours(hook));
                if list.len() == before {
                    return true;
                }
                found = true;
                !list.is_empty()
            });
            if found {
                removed.push(event.to_string());
            }
            !found || !groups.is_empty()
        });
        if !removed.is_empty() && hooks.is_empty() {
            obj.remove("hooks");
        }
    }

    if obj.get("statusLine").is_some_and(is_ours) {
        obj.remove("statusLine");
        removed.push(STATUSLINE_EVENT.to_string());
    }
    removed
}

/// Read + parse settings.json. Missing or empty file → empty object (a fresh
/// install). A non-empty file that fails to parse is an error: we must not
/// clobber a config we don't understand.
fn read_settings(path: &Path) -> Result<Value, String> {
    if !path.exists() {
        return Ok(json!({}));
    }
    let txt = fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if txt.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(&txt)
        .map_err(|e| format!("{} is not valid JSON ({e}); refusing to modify", path.display()))
}

/// Backup → temp file → fsync → atomic rename. Returns whether a backup was made.
fn atomic_write(path: &Path, root: &Value) -> Result<bool, String> {
    let pretty = serde_json::to_string_pretty(root).map_err(|e| format!("serialize: {e}"))?;
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("invalid settings.json path")?;

    let mut backed_up = false;
    if path.exists() {
        let bak = path.with_file_name(format!("{name}.bak"));
        fs::copy(path, &bak).map_err(|e| format!("backup to {}: {e}", bak.display()))?;
        backed_up = true;
    }

    let tmp = path.with_file_name(format!("{name}.new"));
    {
        let mut file = fs::File::create(&tmp).map_err(|e| format!("create {}: {e}", tmp.display()))?;
        file.write_all(pretty.as_bytes())
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        file.sync_all()
            .map_err(|e| format!("fsync {}: {e}", tmp.display()))?;
    }
    fs::rename(&tmp, path).map_err(|e| format!("rename {} -> {}: {e}", tmp.display(), path.display()))?;
    Ok(backed_up)
}

#[cfg(test)]
mod tests {
    use super::{install, is_installed, uninstall};
    use crate::hooks::{verifier, HELPER_EXE, HOOK_EVENTS};
    use std::path::{Path, PathBuf};

    /// Unique temp dir so parallel test threads don't collide.
    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("claudedock_test_{tag}_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn helper(dir: &Path) -> PathBuf {
        dir.join(HELPER_EXE)
    }

    fn read_json(path: &Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// Hooks + the statusLine entry: everything one install manages.
    const ALL_ENTRIES: usize = HOOK_EVENTS.len() + 1;

    #[test]
    fn fresh_install_adds_all_hooks_and_verifies() {
        let dir = temp_dir("fresh");
        let settings = dir.join("settings.json");
        let h = helper(&dir);

        let report = install(&settings, &h).unwrap();
        assert_eq!(report.added.len(), ALL_ENTRIES);
        assert!(report.updated.is_empty());
        assert!(report.unchanged.is_empty());
        assert!(!report.statusline_foreign);
        assert!(!report.backed_up, "no prior file → no backup");

        let status = verifier::verify(&settings, &h).unwrap();
        assert!(status.all_good());
        assert_eq!(status.present.len(), ALL_ENTRIES);
        assert!(status.foreign.is_empty());

        let v = read_json(&settings);
        assert!(v["hooks"]["Notification"].is_array());
        assert_eq!(v["statusLine"]["type"], "command");
        assert!(v["statusLine"]["command"]
            .as_str()
            .unwrap()
            .ends_with("\" Status"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn second_install_is_idempotent() {
        let dir = temp_dir("idempotent");
        let settings = dir.join("settings.json");
        let h = helper(&dir);

        install(&settings, &h).unwrap();
        let again = install(&settings, &h).unwrap();
        assert_eq!(again.unchanged.len(), ALL_ENTRIES);
        assert!(again.added.is_empty());
        assert!(again.updated.is_empty());
        assert!(!again.backed_up, "no change → no write → no backup");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn moved_helper_path_rewrites_in_place() {
        let dir = temp_dir("moved");
        let settings = dir.join("settings.json");
        let h1 = helper(&dir);
        let h2 = dir.join("relocated").join(HELPER_EXE);

        install(&settings, &h1).unwrap();
        let report = install(&settings, &h2).unwrap();
        assert_eq!(report.updated.len(), ALL_ENTRIES);
        assert!(report.added.is_empty());
        assert!(report.backed_up, "prior file existed → backup written");
        assert!(settings.with_file_name("settings.json.bak").exists());

        assert!(verifier::verify(&settings, &h2).unwrap().all_good());
        assert_eq!(verifier::verify(&settings, &h1).unwrap().stale.len(), ALL_ENTRIES);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn foreign_statusline_is_left_untouched_and_does_not_block() {
        let dir = temp_dir("foreign_sl");
        let settings = dir.join("settings.json");
        std::fs::write(
            &settings,
            r#"{"statusLine":{"type":"command","command":"my-fancy-statusline.exe"}}"#,
        )
        .unwrap();

        let report = install(&settings, &helper(&dir)).unwrap();
        assert!(report.statusline_foreign);
        assert_eq!(report.added.len(), HOOK_EVENTS.len(), "hooks only");

        let v = read_json(&settings);
        assert_eq!(
            v["statusLine"]["command"], "my-fancy-statusline.exe",
            "the user's statusline must survive verbatim"
        );

        // Verify: foreign, not missing — all_good so we never nag about it.
        let status = verifier::verify(&settings, &helper(&dir)).unwrap();
        assert!(status.all_good());
        assert_eq!(status.foreign, vec!["statusLine".to_string()]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_settings_is_refused_untouched() {
        let dir = temp_dir("malformed");
        let settings = dir.join("settings.json");
        std::fs::write(&settings, "{ not valid json ").unwrap();
        let before = std::fs::read_to_string(&settings).unwrap();

        assert!(install(&settings, &helper(&dir)).is_err());

        let after = std::fs::read_to_string(&settings).unwrap();
        assert_eq!(before, after, "malformed config must be left untouched");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preserves_unrelated_keys_and_existing_user_hooks() {
        let dir = temp_dir("preserve");
        let settings = dir.join("settings.json");
        std::fs::write(
            &settings,
            r#"{"model":"sonnet","hooks":{"Notification":[{"hooks":[{"type":"command","command":"echo hi"}]}]}}"#,
        )
        .unwrap();

        let report = install(&settings, &helper(&dir)).unwrap();
        // Notification had only a foreign hook, so ours is added as a new group.
        assert!(report.added.contains(&"Notification".to_string()));

        let v = read_json(&settings);
        assert_eq!(v["model"], "sonnet", "unrelated key preserved");

        let groups = v["hooks"]["Notification"].as_array().unwrap();
        assert_eq!(groups.len(), 2, "user's group kept, ours appended");
        let kept_echo = groups
            .iter()
            .any(|g| g["hooks"][0]["command"] == "echo hi");
        assert!(kept_echo, "user's own hook must survive");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn uninstall_restores_the_settings_from_before_the_install() {
        let dir = temp_dir("uninstall");
        let settings = dir.join("settings.json");
        let original = r#"{"model":"sonnet","hooks":{"Stop":[{"hooks":[{"type":"command","command":"echo hi"}]}]}}"#;
        std::fs::write(&settings, original).unwrap();
        let before = read_json(&settings);

        install(&settings, &helper(&dir)).unwrap();
        assert!(is_installed(&settings).unwrap());

        let removed = uninstall(&settings).unwrap();
        assert_eq!(removed.len(), ALL_ENTRIES);
        assert_eq!(read_json(&settings), before);
        assert!(!is_installed(&settings).unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn uninstall_after_a_fresh_install_leaves_an_empty_object() {
        let dir = temp_dir("uninstall_fresh");
        let settings = dir.join("settings.json");

        install(&settings, &helper(&dir)).unwrap();
        uninstall(&settings).unwrap();
        assert_eq!(read_json(&settings), serde_json::json!({}));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn uninstall_keeps_a_user_hook_in_the_same_group_and_finds_unknown_events() {
        let dir = temp_dir("uninstall_mixed");
        let settings = dir.join("settings.json");
        // The user added a hook to our group, an older version used an event
        // we no longer register, and the user left an event list empty.
        std::fs::write(
            &settings,
            r#"{"hooks":{
                "Stop":[{"hooks":[
                    {"type":"command","command":"\"C:\\x\\claude-dock-hook.exe\" Stop"},
                    {"type":"command","command":"echo hi"}]}],
                "OldEvent":[{"hooks":[
                    {"type":"command","command":"\"C:\\x\\claude-dock-hook.exe\" OldEvent"}]}],
                "PreCompact":[]},
                "statusLine":{"type":"command","command":"my-statusline.exe"}}"#,
        )
        .unwrap();

        let mut removed = uninstall(&settings).unwrap();
        removed.sort();
        assert_eq!(removed, ["OldEvent", "Stop"]);
        assert_eq!(
            read_json(&settings),
            serde_json::json!({
                "hooks": {
                    "Stop": [{"hooks": [{"type": "command", "command": "echo hi"}]}],
                    "PreCompact": []
                },
                "statusLine": {"type": "command", "command": "my-statusline.exe"}
            })
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn uninstall_writes_nothing_when_there_is_nothing_to_remove() {
        let dir = temp_dir("uninstall_noop");
        let settings = dir.join("settings.json");

        assert!(uninstall(&settings).unwrap().is_empty());
        assert!(!settings.exists(), "a missing file must not be created");

        let text = r#"{"hooks":{},"model":"sonnet"}"#;
        std::fs::write(&settings, text).unwrap();
        assert!(uninstall(&settings).unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), text);
        assert!(!settings.with_file_name("settings.json.bak").exists());

        std::fs::write(&settings, "{ not valid json ").unwrap();
        assert!(uninstall(&settings).is_err());
        assert_eq!(
            std::fs::read_to_string(&settings).unwrap(),
            "{ not valid json "
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
