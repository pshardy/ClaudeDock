// Find the top-level window of a process that hosts a given session.
//
// A single process can own several top-level windows. Two cases matter:
//   1. Helper/hidden windows alongside the real frame (tooltips, message-only
//      windows) — filtered out by requiring visibility + a non-empty title.
//   2. Genuinely separate frames for different projects. JetBrains IDEs (Rider,
//      IntelliJ, …) run *every open project as its own window inside one
//      process*, so "the process's window" is ambiguous — picking by longest
//      title would collapse every session on that IDE onto one window.
//
// So we collect all candidate windows of the process and, when we know the
// session's working directory, prefer the window whose title contains that path
// (IDE titles embed the project/solution path). Only if nothing matches — e.g.
// an IDE whose titles don't include the path — do we fall back to the longest
// title, which preserves the original single-window behavior.

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
};

struct Search {
    target_pid: u32,
    candidates: Vec<(isize, String)>,
}

/// Return `(hwnd_as_isize, title)` of the window hosting the session whose
/// working directory is `cwd`, among the windows owned by `pid`. `cwd` may be
/// empty (e.g. a session with no cwd), in which case we just take the longest
/// titled window. `None` if the process owns no visible titled top-level window.
pub fn main_window(pid: u32, cwd: &str) -> Option<(isize, String)> {
    let mut search = Search {
        target_pid: pid,
        candidates: Vec::new(),
    };
    unsafe {
        // EnumWindows runs `enum_proc` synchronously for every top-level window,
        // so the &mut borrow handed over as LPARAM is valid for the whole call.
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut search as *mut Search as isize));
    }
    select_window(search.candidates, cwd)
}

/// Choose the best window for `cwd` from the process's titled windows.
///
/// Four tiers, because IDE titles are only partly reliable. Two IDE families
/// collapse several frames onto one process: Rider runs every project as its own
/// window, and VS Code/Cursor share one main process across all open windows — so
/// "the process's window" is ambiguous and we lean on the title to disambiguate.
///   1. A title that contains this session's full cwd path is definitively its
///      frame (Rider embeds the project path; VS Code does too if the user sets a
///      `${folderPath}` window title).
///   2. VS Code's *default* title carries only the opened folder's *name*, never
///      the full path, so tier 1 can't match it. Among the path-free windows,
///      match the cwd's folder name as a token, walking cwd segments leaf→root
///      (the opened workspace folder is an ancestor-or-self of the session cwd).
///      Commit only on a *unique* match — if two windows name the same folder we
///      don't guess, we fall through. This is what stops a click landing on the
///      wrong VS Code window when several are open in one instance.
///   3. Otherwise drop any window whose title advertises a *different* project's
///      absolute path — it isn't ours. With one path-bearing and one path-less
///      sibling window (Rider's same-name-worktrees case), this leaves the right
///      (path-less) one by elimination: the longest path-free title.
///   4. Nothing distinguishing (single-window IDEs, no path in any title): the
///      longest title — the main frame rather than a helper window.
fn select_window(mut candidates: Vec<(isize, String)>, cwd: &str) -> Option<(isize, String)> {
    if candidates.is_empty() {
        return None;
    }

    let needle = normalize_path(cwd);
    if !needle.is_empty() {
        // Tier 1: title embeds this session's full cwd path.
        let mut matched: Vec<(isize, String)> = candidates
            .iter()
            .filter(|(_, title)| normalize_path(title).contains(&needle))
            .cloned()
            .collect();
        if !matched.is_empty() {
            matched.sort_by_key(|(_, title)| title.len());
            return matched.pop();
        }

        // The path-free windows: a title that advertises some *other* absolute
        // path belongs to a different project, so it isn't ours. VS Code titles
        // never carry a path, so all of one instance's windows land here.
        let mut neutral: Vec<(isize, String)> = candidates
            .iter()
            .filter(|(_, title)| !title_has_abs_path(title))
            .cloned()
            .collect();

        // Tier 2: match the cwd's folder name (leaf-first) against the path-free
        // titles. The first segment that hits a *single* window is its frame.
        for seg in needle.split('/').rev().filter(|s| !s.is_empty()) {
            let mut hits: Vec<(isize, String)> = neutral
                .iter()
                .filter(|(_, title)| title_contains_token(&normalize_path(title), seg))
                .cloned()
                .collect();
            match hits.len() {
                1 => return hits.pop(),
                // Ambiguous at this (deepest matching) level; shallower segments
                // only get broader, so stop walking and fall through.
                n if n > 1 => break,
                _ => {}
            }
        }

        // Tier 3: no folder-name signal — the longest path-free title (Rider's
        // by-elimination case lands here).
        if !neutral.is_empty() {
            neutral.sort_by_key(|(_, title)| title.len());
            return neutral.pop();
        }
    }

    // Tier 4: the longest title — the main frame, not a helper window.
    candidates.sort_by_key(|(_, title)| title.len());
    candidates.pop()
}

/// True if `needle` occurs in `title` bounded by non-alphanumeric characters on
/// both sides (or string ends) — a whole-token match, not a substring. Keeps a
/// folder named `src` from matching inside `transcript`, while still matching a
/// folder name surrounded by the ` — ` / ` - ` separators VS Code uses. Both
/// arguments must already be `normalize_path`-ed (lowercased). Adjacency is
/// tested on raw bytes: a multibyte char (e.g. an em dash) is never ASCII
/// alphanumeric, so it correctly reads as a boundary.
fn title_contains_token(title: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let hb = title.as_bytes();
    let nlen = needle.len();
    let mut from = 0;
    while let Some(rel) = title[from..].find(needle) {
        let i = from + rel;
        let before_ok = i == 0 || !hb[i - 1].is_ascii_alphanumeric();
        let after = i + nlen;
        let after_ok = after >= hb.len() || !hb[after].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        from = i + 1;
    }
    false
}

/// Lowercase + forward-slash a path or title so a Windows cwd (`D:\a\b`) matches
/// a title that may use either slash style (Rider shows both `D:/a/b` in the
/// header and `D:\a\b` in the open-file path).
fn normalize_path(s: &str) -> String {
    s.replace('\\', "/").to_ascii_lowercase()
}

/// True if the title contains a Windows drive-letter path (`X:\` or `X:/`) — a
/// signal it names a specific project/file location (and thus a specific project
/// window), as opposed to a bare `Name – file.ext` title that names no path.
fn title_has_abs_path(title: &str) -> bool {
    let b = title.as_bytes();
    let mut i = 0;
    while i + 2 < b.len() {
        if b[i].is_ascii_alphabetic() && b[i + 1] == b':' && (b[i + 2] == b'\\' || b[i + 2] == b'/')
        {
            return true;
        }
        i += 1;
    }
    false
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let search = &mut *(lparam.0 as *mut Search);

    let mut wpid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut wpid));
    if wpid != search.target_pid {
        return BOOL(1); // not ours — keep going
    }
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return BOOL(1);
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let got = GetWindowTextW(hwnd, &mut buf);
    if got <= 0 {
        return BOOL(1);
    }
    let title = String::from_utf16_lossy(&buf[..got as usize]);
    search.candidates.push((hwnd.0 as isize, title));
    BOOL(1) // continue enumerating
}

#[cfg(test)]
mod tests {
    use super::select_window;

    fn win(hwnd: isize, title: &str) -> (isize, String) {
        (hwnd, title.to_string())
    }

    #[test]
    fn picks_the_window_matching_the_session_cwd() {
        // Two Rider project windows in one process; titles embed the project path
        // in both slash styles, as Rider actually formats them.
        let candidates = vec![
            win(
                0xAAA,
                "SampleAppExample [D:/Dev/SampleApp/worktrees/feature-a-5.8/project] – D:\\Dev\\SampleApp\\worktrees\\feature-a-5.8\\project\\x.cpp",
            ),
            win(
                0xBBB,
                "OtherApp [D:/Dev/SampleApp/worktrees/feature-b-5.7/project] – D:\\Dev\\SampleApp\\worktrees\\feature-b-5.7\\project\\y.cpp",
            ),
        ];

        let pick = select_window(
            candidates.clone(),
            "D:\\Dev\\SampleApp\\worktrees\\feature-b-5.7\\project",
        )
        .unwrap();
        assert_eq!(pick.0, 0xBBB, "should focus the feature-b window");

        let pick = select_window(
            candidates,
            "D:\\Dev\\SampleApp\\worktrees\\feature-a-5.8\\project",
        )
        .unwrap();
        assert_eq!(pick.0, 0xAAA, "should focus the feature-a window");
    }

    #[test]
    fn sibling_window_without_a_path_in_its_title_resolves_by_elimination() {
        // The real failing case: two same-named Rider worktrees in one process.
        // Rider put the disambiguating [path] on only ONE window's title.
        let candidates = vec![
            win(
                0xED1634,
                "SampleAppExample [D:/Dev/SampleApp/worktrees/feature-a-5.8/project] – D:\\Dev\\SampleApp\\worktrees\\feature-a-5.8\\project\\Plugins\\x\\toolset.cpp",
            ),
            win(0xCA0B48, "SampleAppExample – main_window.cpp"),
        ];

        // feature-a session: tier 1 matches the path-bearing window.
        let pick = select_window(
            candidates.clone(),
            "D:\\Dev\\SampleApp\\worktrees\\feature-a-5.8\\project",
        )
        .unwrap();
        assert_eq!(pick.0, 0xED1634);

        // feature-b session: no title contains its path (tier 1), and the
        // path-free title has none of its folder names (tier 2). Tier 3 drops the
        // window that advertises the feature-a path, which leaves the right one.
        let pick = select_window(
            candidates,
            "D:\\Dev\\SampleApp\\worktrees\\feature-b-5.7\\project",
        )
        .unwrap();
        assert_eq!(pick.0, 0xCA0B48, "must not collapse onto the feature-a window");
    }

    #[test]
    fn falls_back_to_longest_title_when_cwd_absent_from_titles() {
        // VS Code: title carries the folder name, not the full path. No full-path
        // match, but the folder-name tier still uniquely identifies the frame.
        let candidates = vec![
            win(0x111, "WebApp - Visual Studio Code"),
            win(0x222, ""), // shouldn't happen post-filter, but be safe
        ];
        let pick = select_window(candidates, "D:\\My Projects\\WebApp").unwrap();
        assert_eq!(pick.0, 0x111);
    }

    #[test]
    fn picks_the_right_vscode_window_among_several_in_one_instance() {
        // The reported bug: multiple VS Code windows share one process, and their
        // default titles carry only the folder name (no path). The folder-name
        // tier must route each session's click to *its* window, not the longest.
        let candidates = vec![
            win(0x111, "actor.rs — ClaudeDock — Visual Studio Code"),
            win(0x222, "main.py — some-much-longer-project-name — Visual Studio Code"),
            win(0x333, "index.ts — webapp — Visual Studio Code"),
        ];

        let pick = select_window(candidates.clone(), "C:\\Projects\\ClaudeDock").unwrap();
        assert_eq!(pick.0, 0x111, "ClaudeDock session must focus its own window");

        let pick = select_window(candidates, "C:\\code\\webapp").unwrap();
        assert_eq!(pick.0, 0x333, "webapp session must focus its own window");
    }

    #[test]
    fn matches_opened_folder_when_session_runs_in_a_subdirectory() {
        // Claude launched from a subfolder of the opened workspace: the cwd leaf
        // ("src-tauri") isn't in any title, but walking up to the opened folder
        // ("ClaudeDock") finds the window.
        let candidates = vec![
            win(0x111, "lib.rs — ClaudeDock — Visual Studio Code"),
            win(0x222, "App.tsx — other-project — Visual Studio Code"),
        ];
        let pick = select_window(candidates, "C:\\Projects\\ClaudeDock\\src-tauri").unwrap();
        assert_eq!(pick.0, 0x111);
    }

    #[test]
    fn folder_name_match_requires_a_whole_token_not_a_substring() {
        // A folder named "src" must not match the "src" inside "transcript.rs".
        let candidates = vec![
            win(0x111, "transcript.rs — notes — Visual Studio Code"),
            win(0x222, "main.rs — src — Visual Studio Code"),
        ];
        let pick = select_window(candidates, "D:\\Dev\\src").unwrap();
        assert_eq!(pick.0, 0x222);
    }

    #[test]
    fn ambiguous_same_named_vscode_folders_fall_through_without_guessing() {
        // Two windows whose titles both name "site" (same folder name, different
        // paths) is genuinely ambiguous from titles alone — the folder-name tier
        // must not commit; it falls through to the longest-title fallback.
        let candidates = vec![
            win(0x111, "a.ts — site — Visual Studio Code"),
            win(0x222, "b.ts — site — Visual Studio Code (longer)"),
        ];
        let pick = select_window(candidates, "D:\\Dev\\site").unwrap();
        assert_eq!(pick.0, 0x222, "ambiguous → longest title, not a wrong guess");
    }

    #[test]
    fn empty_cwd_uses_longest_title() {
        let candidates = vec![win(0x1, "short"), win(0x2, "a much longer window title")];
        let pick = select_window(candidates, "").unwrap();
        assert_eq!(pick.0, 0x2);
    }

    #[test]
    fn none_when_no_candidates() {
        assert!(select_window(Vec::new(), "D:\\whatever").is_none());
    }
}
