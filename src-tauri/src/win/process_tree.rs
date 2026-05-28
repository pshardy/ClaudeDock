// Walk parent PIDs from a session process up to the IDE that hosts it.
//
// One `CreateToolhelp32Snapshot` gives every process's parent PID + exe name in
// a single syscall (a few ms), which we walk in memory. This is deliberately
// chosen over per-hop WMI `Win32_Process` queries (50-200ms each, plus a COM
// dependency): the process tree is stable for a session's lifetime, so the
// caller resolves once and caches.

use std::collections::{HashMap, HashSet};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};

struct Proc {
    parent: u32,
    name: String,
}

/// Snapshot all processes into `pid -> {parent, exe name}`. Empty on failure.
fn snapshot() -> HashMap<u32, Proc> {
    let mut map = HashMap::new();
    unsafe {
        let snap = match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            Ok(h) => h,
            Err(_) => return map,
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                map.insert(
                    entry.th32ProcessID,
                    Proc {
                        parent: entry.th32ParentProcessID,
                        name: wide_to_string(&entry.szExeFile),
                    },
                );
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    map
}

fn wide_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Walk from `session_pid` up the parent chain and return
/// `(ide_pid, host_label)` for the IDE that hosts it, or `None` if no known IDE
/// is an ancestor. For multi-process IDEs (Electron: VS Code/Cursor nest helper
/// `Code.exe` processes under the main one), this climbs to the *topmost*
/// contiguous same-exe ancestor — the process that actually owns the window.
pub fn find_ide_host(session_pid: u32) -> Option<(u32, String)> {
    let map = snapshot();
    let mut seen = HashSet::new();

    // 1. Climb to the first ancestor whose exe is a known IDE.
    let mut cur = session_pid;
    let (mut ide_pid, label, ide_exe) = loop {
        if !seen.insert(cur) {
            return None; // cycle guard
        }
        let p = map.get(&cur)?;
        if let Some(label) = ide_label(&p.name) {
            break (cur, label, p.name.clone());
        }
        if p.parent == 0 || p.parent == cur {
            return None; // reached the root with no IDE in the chain
        }
        cur = p.parent;
    };

    // 2. Keep climbing while the parent is the same IDE exe; the last one is the
    //    window-owning (main) process.
    loop {
        let Some(p) = map.get(&ide_pid) else { break };
        match map.get(&p.parent) {
            Some(parent) if parent.name.eq_ignore_ascii_case(&ide_exe) => ide_pid = p.parent,
            _ => break,
        }
    }

    Some((ide_pid, label.to_string()))
}

/// Map an executable name to a friendly IDE host label, or `None` if it is not a
/// recognized IDE. Case-insensitive; names are the Windows process exe names.
fn ide_label(exe: &str) -> Option<&'static str> {
    match exe.to_ascii_lowercase().as_str() {
        "code.exe" => Some("VS Code"),
        "code - insiders.exe" => Some("VS Code Insiders"),
        "cursor.exe" => Some("Cursor"),
        "windsurf.exe" => Some("Windsurf"),
        "rider64.exe" => Some("Rider"),
        "idea64.exe" => Some("IntelliJ IDEA"),
        "webstorm64.exe" => Some("WebStorm"),
        "pycharm64.exe" => Some("PyCharm"),
        "clion64.exe" => Some("CLion"),
        "goland64.exe" => Some("GoLand"),
        "phpstorm64.exe" => Some("PhpStorm"),
        "rubymine64.exe" => Some("RubyMine"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ide_label_is_case_insensitive_and_selective() {
        assert_eq!(ide_label("Code.exe"), Some("VS Code"));
        assert_eq!(ide_label("CODE.EXE"), Some("VS Code"));
        assert_eq!(ide_label("rider64.exe"), Some("Rider"));
        assert_eq!(ide_label("explorer.exe"), None);
        assert_eq!(ide_label("claude.exe"), None);
        assert_eq!(ide_label("node.exe"), None);
    }
}
