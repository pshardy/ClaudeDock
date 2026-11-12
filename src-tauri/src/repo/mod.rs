// Which repo a session's folder belongs to — the key the panel groups sessions
// under.
//
// The rule is the whole module: walk up from the session's cwd, and the first
// directory holding a `.git` entry is the repo root. A `.git` FILE counts as
// well as a directory, so a linked worktree resolves to itself instead of to
// the main checkout. That is what you want in the panel: a worktree is a
// separate place you work in, and its sessions belong under their own heading.
//
// A folder with no `.git` above it has no repo. `root_of` returns `None` there,
// and the panel falls back to grouping those sessions by the folder itself.
//
// The walk is cached per cwd. A folder does not move in or out of a repo while
// the app runs, so one lookup per distinct cwd is enough — which matters,
// because the poll loop asks about every live session every 2.5 seconds.

use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Cached cwd → repo-root lookups. Lives in the poll thread, which is the only
/// caller, so it needs no locking.
#[derive(Default)]
pub struct RepoResolver {
    /// Keyed by the tidied cwd. `None` means "walked it, found no repo" — a
    /// real answer, cached so we don't re-walk a non-repo folder every cycle.
    cache: HashMap<String, Option<String>>,
}

impl RepoResolver {
    pub fn new() -> Self {
        Self::default()
    }

    /// The repo root containing `cwd`, or `None` when there is no repo above it.
    /// The result is backslash-normalized, the same shape `cwd` itself carries.
    pub fn root_of(&mut self, cwd: &str) -> Option<String> {
        let key = tidy(cwd);
        if let Some(hit) = self.cache.get(&key) {
            return hit.clone();
        }
        let found = find_root(&key);
        self.cache.insert(key, found.clone());
        found
    }

    /// Drop cache entries for folders no session uses any more. `live` holds
    /// raw cwds; they are tidied here so callers don't have to.
    pub fn retain_live(&mut self, live: &HashSet<String>) {
        let keep: HashSet<String> = live.iter().map(|c| tidy(c)).collect();
        self.cache.retain(|k, _| keep.contains(k));
    }
}

/// The repo root containing `cwd`, without the cache. For callers that ask
/// once per folder, such as a dock terminal at creation: its cwd never changes,
/// so a cache would hold one entry that is never read again.
pub fn root_of_path(cwd: &str) -> Option<String> {
    find_root(&tidy(cwd))
}

/// Walk `dir` and its parents for a `.git` entry, returning the directory that
/// has one. Nothing here touches the network or reads a file — it is one
/// `exists` check per level, and paths are shallow in practice.
fn find_root(dir: &str) -> Option<String> {
    for ancestor in Path::new(dir).ancestors() {
        // An empty component appears for a relative path that ran out of
        // parents; there is nothing above it to check.
        if ancestor.as_os_str().is_empty() {
            break;
        }
        if ancestor.join(".git").exists() {
            return Some(tidy(&ancestor.to_string_lossy()));
        }
    }
    None
}

/// Backslashes, no trailing separator — the same shape `term::normalize_cwd`
/// and `projects::tidy` produce, so a repo root compares equal to a cwd that
/// happens to be the repo root.
fn tidy(path: &str) -> String {
    let mut s = path.trim().replace('/', "\\");
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("dock-repo-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn finds_the_root_from_a_subdirectory() {
        let root = tempdir("sub");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let deep = root.join("src").join("watcher");
        std::fs::create_dir_all(&deep).unwrap();

        let mut r = RepoResolver::new();
        let got = r.root_of(&deep.to_string_lossy()).unwrap();
        assert_eq!(got, tidy(&root.to_string_lossy()));
    }

    #[test]
    fn a_git_file_counts_so_a_worktree_is_its_own_root() {
        // `git worktree add` writes a `.git` FILE, not a directory. The worktree
        // must group under itself, not under the checkout it points at.
        let root = tempdir("worktree");
        std::fs::write(root.join(".git"), "gitdir: C:\\main\\.git\\worktrees\\wt").unwrap();
        let inner = root.join("src");
        std::fs::create_dir_all(&inner).unwrap();

        let mut r = RepoResolver::new();
        assert_eq!(
            r.root_of(&inner.to_string_lossy()).unwrap(),
            tidy(&root.to_string_lossy())
        );
    }

    #[test]
    fn a_folder_with_no_repo_above_it_has_no_root() {
        let dir = tempdir("bare");
        let mut r = RepoResolver::new();
        assert_eq!(r.root_of(&dir.to_string_lossy()), None);
    }

    #[test]
    fn forward_slashes_and_trailing_separators_reach_the_same_entry() {
        let root = tempdir("shape");
        std::fs::create_dir_all(root.join(".git")).unwrap();

        let mut r = RepoResolver::new();
        let a = r.root_of(&root.to_string_lossy()).unwrap();
        let b = r
            .root_of(&(root.to_string_lossy().replace('\\', "/") + "//"))
            .unwrap();
        assert_eq!(a, b);
        assert_eq!(r.cache.len(), 1, "both spellings share one cache entry");
    }

    #[test]
    fn retain_live_drops_folders_no_session_uses() {
        let root = tempdir("retain");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let mut r = RepoResolver::new();
        r.root_of(&root.to_string_lossy());
        r.root_of("C:\\nowhere\\at\\all");
        assert_eq!(r.cache.len(), 2);

        let live: HashSet<String> = [root.to_string_lossy().into_owned()].into_iter().collect();
        r.retain_live(&live);
        assert_eq!(r.cache.len(), 1);
    }
}
