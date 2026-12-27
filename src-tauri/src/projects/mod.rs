// The "recent folders" list behind the panel's [+] menu: every folder Claude
// Code has been used in, newest first. Starting a session in a repo you work in
// daily is then two clicks, instead of a trip through the folder picker.
//
// The source is `~/.claude/projects`, which holds one directory per working
// directory Claude has run in. That directory's NAME cannot be turned back into
// a path: `jsonl_infer::encode_cwd` maps every non-alphanumeric character to
// '-', so "C:\Projects\My-App" and "C:\Projects\My App" encode identically. We
// read the real `cwd` back out of a transcript record instead, which is exact.
//
// The list is built on demand, when the user opens the menu. It costs one
// directory walk plus one small read per project, and nothing needs it while the
// menu is closed, so there is no background work here.
//
// Two kinds of folder sit in `projects` but are not places anyone works: temp
// directories (test cleanrooms, usage probes) and the hidden usage-refresh
// session's own folder under the app data dir. Both are dropped by path prefix.
// Folders that no longer exist on disk are dropped too.

use serde::Deserialize;
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager, Runtime};

use crate::watcher::jsonl_infer::mtime_ms;

/// How many folders the menu offers.
const LIMIT: usize = 10;

/// How much of a transcript to read looking for a `cwd` field. The field rides
/// most records and the opening records are small session metadata, so this
/// window reaches one many times over.
const HEAD_BYTES: u64 = 64 * 1024;

/// How many of a project's newest transcripts to try before giving up on it. One
/// is almost always enough. A transcript that opens with a single huge pasted
/// line has no complete record inside the window, and the next file covers that.
const CWD_PROBES: usize = 3;

/// One folder Claude Code has run in, as the [+] menu shows it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecentProject {
    /// The real working directory, backslash-normalized.
    pub path: String,
    /// Last path segment — the menu's label.
    pub name: String,
    /// Newest transcript mtime in this folder, epoch ms.
    pub last_used: i64,
}

/// The folders to offer, newest first. Never fails: a missing or unreadable
/// `~/.claude/projects` (Claude has never run here) reads as an empty list,
/// which the menu renders as "No recent folders".
pub fn recent<R: Runtime>(app: &AppHandle<R>) -> Vec<RecentProject> {
    let Some(claude_dir) = crate::paths::claude_dir(app) else {
        return Vec::new();
    };
    let mut exclude = vec![std::env::temp_dir()];
    if let Ok(data) = app.path().app_data_dir() {
        exclude.push(data);
    }
    // The release build's app data dir holds both builds' usage-refresh folders.
    // In a release build it is the same folder as above.
    if let Some(release) = crate::devbuild::release_data_dir(app) {
        if !exclude.contains(&release) {
            exclude.push(release);
        }
    }
    scan(&claude_dir.join("projects"), &exclude, LIMIT)
}

/// The testable core: walk `projects_dir`, resolve each project's real folder,
/// drop what the user can't use, and return the newest `limit` entries.
pub(crate) fn scan(
    projects_dir: &Path,
    exclude: &[PathBuf],
    limit: usize,
) -> Vec<RecentProject> {
    let Ok(entries) = std::fs::read_dir(projects_dir) else {
        return Vec::new();
    };
    let excluded: Vec<String> = exclude
        .iter()
        .map(|p| key(&p.to_string_lossy()))
        .collect();
    // Keyed case-insensitively: two project dirs can encode the same folder (a
    // drive-letter case difference is enough), and that is one row to the user.
    let mut best: HashMap<String, RecentProject> = HashMap::new();

    for entry in entries.flatten() {
        let dir = entry.path();
        let mut files = transcripts(&dir);
        if files.is_empty() {
            continue;
        }
        // Newest first. The newest mtime dates the project, and the newest
        // transcripts are the ones worth probing for the folder path.
        files.sort_by_key(|f| std::cmp::Reverse(f.0));
        let last_used = files[0].0;
        let Some(cwd) = files
            .iter()
            .take(CWD_PROBES)
            .find_map(|(_, p)| cwd_from_transcript(p))
        else {
            continue;
        };
        let path = tidy(&cwd);
        if !Path::new(&path).is_dir() {
            continue;
        }
        let k = key(&path);
        if excluded.iter().any(|root| under(&k, root)) {
            continue;
        }
        let row = RecentProject {
            name: leaf(&path),
            path,
            last_used,
        };
        best
            .entry(k)
            .and_modify(|cur| {
                // Newest wins. An exact tie falls back to the path, so which
                // casing the menu shows is the same on every open rather than
                // whatever order the directory happened to be read in. The
                // lower path also tends to be the one with the conventional
                // uppercase drive letter.
                if row.last_used > cur.last_used
                    || (row.last_used == cur.last_used && row.path < cur.path)
                {
                    *cur = row.clone();
                }
            })
            .or_insert(row);
    }

    let mut out: Vec<RecentProject> = best.into_values().collect();
    // Path breaks mtime ties so the order can't jitter between two opens.
    out.sort_by(|a, b| b.last_used.cmp(&a.last_used).then_with(|| a.path.cmp(&b.path)));
    out.truncate(limit);
    out
}

/// `(mtime_ms, path)` for every `.jsonl` directly inside `dir`. An unreadable
/// directory (or a plain file where a project dir was expected) is empty.
fn transcripts(dir: &Path) -> Vec<(i64, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("jsonl"))
        })
        .filter_map(|p| mtime_ms(&p).map(|t| (t, p)))
        .collect()
}

/// The working directory a transcript was recorded in, from the first record in
/// its head that carries one. A line the window cut in half simply fails to
/// parse and is skipped, so a truncated tail costs nothing.
fn cwd_from_transcript(path: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct CwdOnly {
        cwd: Option<String>,
    }
    let mut buf = Vec::new();
    File::open(path)
        .ok()?
        .take(HEAD_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    buf.split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<CwdOnly>(line).ok())
        .find_map(|r| r.cwd)
        .filter(|c| !c.trim().is_empty())
}

/// Backslashes, no trailing separator. Same shape `term::normalize_cwd`
/// produces, so a folder picked from this menu and one picked from the file
/// dialog read identically in the terminal list.
fn tidy(cwd: &str) -> String {
    let mut s = cwd.trim().replace('/', "\\");
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s
}

/// Case-insensitive comparison key. Windows paths vary in case freely, and
/// `~/.claude/projects` does hold the same folder under two casings.
fn key(path: &str) -> String {
    tidy(path).to_lowercase()
}

/// Is `path` the excluded folder `root`, or inside it? Compares whole segments,
/// so `C:\Temp2` is not treated as living under `C:\Temp`.
fn under(path: &str, root: &str) -> bool {
    let root = root.strip_suffix('\\').unwrap_or(root);
    path == root || path.strip_prefix(root).is_some_and(|rest| rest.starts_with('\\'))
}

/// Last path segment, or the whole path when there is none (a drive root).
fn leaf(path: &str) -> String {
    path.rsplit('\\')
        .find(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway root for one test, named after the test so parallel runs
    /// never share a directory.
    fn root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cd-projects-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Write one transcript holding `cwd`, under a project dir named `project`.
    fn transcript(projects: &Path, project: &str, file: &str, cwd: &str) {
        let dir = projects.join(project);
        std::fs::create_dir_all(&dir).unwrap();
        let escaped = cwd.replace('\\', "\\\\");
        let body = format!(
            "{{\"type\":\"mode\",\"mode\":\"normal\"}}\n\
             {{\"type\":\"user\",\"cwd\":\"{escaped}\",\"sessionId\":\"x\"}}\n"
        );
        std::fs::write(dir.join(file), body).unwrap();
    }

    /// Force a file's mtime, so a test can order two files without sleeping.
    fn touch(path: &Path, at: std::time::SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    #[test]
    fn reads_the_real_cwd_out_of_the_transcript() {
        // The point of the whole module: the project dir name is lossy, the
        // record inside is not.
        let base = root("real-cwd");
        let projects = base.join("projects");
        let work = base.join("Dev").join("MyRepo");
        std::fs::create_dir_all(&work).unwrap();
        let cwd = work.to_string_lossy().into_owned();
        transcript(&projects, "some-lossy-encoded-name", "a.jsonl", &cwd);

        let got = scan(&projects, &[], 10);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].path, tidy(&cwd));
        assert_eq!(got[0].name, "MyRepo");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn drops_folders_that_are_gone_excluded_or_empty() {
        let base = root("filters");
        let projects = base.join("projects");
        let keep = base.join("Keep");
        let secret = base.join("excluded").join("refresh");
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::create_dir_all(&secret).unwrap();

        transcript(&projects, "keep", "a.jsonl", &keep.to_string_lossy());
        transcript(&projects, "secret", "a.jsonl", &secret.to_string_lossy());
        transcript(&projects, "gone", "a.jsonl", r"Q:\definitely\not\real");
        // A project dir with no transcript at all contributes nothing.
        std::fs::create_dir_all(projects.join("empty")).unwrap();

        let excluded = vec![base.join("excluded")];
        let got = scan(&projects, &excluded, 10);
        assert_eq!(got.len(), 1, "only the live, non-excluded folder survives");
        assert_eq!(got[0].name, "Keep");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn merges_two_encodings_of_one_folder_and_sorts_newest_first() {
        let base = root("dedupe");
        let projects = base.join("projects");
        let older = base.join("Older");
        let newer = base.join("Newer");
        std::fs::create_dir_all(&older).unwrap();
        std::fs::create_dir_all(&newer).unwrap();

        // The same folder under two casings — one row, dated by the newer file.
        transcript(&projects, "newer-A", "a.jsonl", &newer.to_string_lossy());
        transcript(
            &projects,
            "newer-b",
            "a.jsonl",
            &newer.to_string_lossy().to_lowercase(),
        );
        transcript(&projects, "older", "a.jsonl", &older.to_string_lossy());

        // Give the two casings the exact same mtime, so the tie-break (not the
        // order the files were written in) decides which one the menu shows.
        let now = std::time::SystemTime::now();
        touch(&projects.join("newer-A").join("a.jsonl"), now);
        touch(&projects.join("newer-b").join("a.jsonl"), now);
        // And make "older" unambiguously older than both.
        touch(
            &projects.join("older").join("a.jsonl"),
            now - std::time::Duration::from_secs(3600),
        );

        let got = scan(&projects, &[], 10);
        assert_eq!(got.len(), 2, "the two casings collapse into one row");
        assert_eq!(got[0].name, "Newer", "newest first, upper-cased path wins the tie");
        assert_eq!(got[1].name, "Older");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn limit_caps_the_list() {
        let base = root("limit");
        let projects = base.join("projects");
        for i in 0..5 {
            let work = base.join(format!("Repo{i}"));
            std::fs::create_dir_all(&work).unwrap();
            transcript(&projects, &format!("p{i}"), "a.jsonl", &work.to_string_lossy());
        }
        assert_eq!(scan(&projects, &[], 3).len(), 3);
        assert_eq!(scan(&projects, &[], 10).len(), 5);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn missing_projects_dir_is_an_empty_list() {
        assert!(scan(Path::new(r"Q:\no\such\projects"), &[], 10).is_empty());
    }

    #[test]
    fn under_compares_whole_segments() {
        assert!(under(r"c:\temp\x", r"c:\temp"));
        assert!(under(r"c:\temp", r"c:\temp"));
        assert!(!under(r"c:\temp2\x", r"c:\temp"));
        // A trailing separator on the root (what `temp_dir()` returns) is fine.
        assert!(under(r"c:\temp\x", "c:\\temp\\"));
    }

    #[test]
    fn leaf_and_tidy_handle_roots_and_separators() {
        assert_eq!(tidy("C:/Projects/ClaudeDock//"), r"C:\Projects\ClaudeDock");
        assert_eq!(tidy(r"C:\"), r"C:\");
        assert_eq!(leaf(r"C:\Projects\ClaudeDock"), "ClaudeDock");
        assert_eq!(leaf(r"C:\"), "C:");
    }
}
