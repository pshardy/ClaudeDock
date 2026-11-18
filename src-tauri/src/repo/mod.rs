// Which repo a session's folder belongs to — the key the panel groups sessions
// under.
//
// Walk up from the session's cwd, and the first directory holding a `.git`
// entry is the working tree the session runs in. What happens next depends on
// what that `.git` entry is:
//
//   - A directory: an ordinary checkout. The working tree is the repo root.
//   - A file pointing at a git dir that has a `commondir` file: a linked
//     worktree, made by `git worktree add`. The repo root is the MAIN checkout
//     the worktree belongs to, so the panel lists the worktree's sessions under
//     the same heading as the main checkout's. The worktree's own root and its
//     branch ride along in `Worktree`, so a row can still say which worktree it
//     runs in.
//   - A file pointing at a git dir with no `commondir`: a submodule, or a
//     checkout whose git dir was moved with `--separate-git-dir`. These are
//     their own repos, so the working tree is the repo root, as for a directory.
//
// The main checkout comes from the git metadata, not from the folder layout.
// Worktrees can live anywhere: Claude Code puts them in
// `<repo>\.claude\worktrees\<name>`, but a hand-made one may sit beside the
// repo or in a different folder tree altogether.
//
// A folder with no `.git` above it has no repo. `root_of` returns `None` there,
// and the panel falls back to grouping those sessions by the folder itself.
//
// The walk is cached per cwd. A folder does not move in or out of a repo while
// the app runs, so one walk per distinct cwd is enough. That matters, because
// the poll loop asks about every live session every 2.5 seconds. The branch is
// the exception: a worktree can switch branches, so `root_of` reads the
// worktree's `HEAD` again on every call. That is one small file read per
// worktree session per poll.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

/// Where a folder sits in git, as the panel groups it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoInfo {
    /// The group key. For a linked worktree this is the main checkout, and for
    /// anything else it is the working tree that holds the folder.
    /// Backslash-normalized, the same shape a cwd carries.
    pub root: String,
    /// Set when the folder is inside a linked worktree.
    pub worktree: Option<Worktree>,
}

/// A linked worktree that a session or terminal runs in. Sent to the panel as
/// `{ root, branch }`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Worktree {
    /// The worktree's own top folder, backslash-normalized.
    pub root: String,
    /// The branch the worktree has checked out, such as `feature-x`. `None`
    /// when its HEAD is detached or cannot be read.
    pub branch: Option<String>,
}

/// What one walk found, kept in the cache. The branch is not part of it,
/// because the branch can change while the folder stays where it is.
#[derive(Debug, Clone)]
struct Found {
    /// The group key, as in `RepoInfo::root`.
    root: String,
    /// For a linked worktree: its top folder, and its private git dir, which
    /// holds the `HEAD` that names its branch.
    worktree: Option<(String, PathBuf)>,
}

impl Found {
    fn info(&self) -> RepoInfo {
        RepoInfo {
            root: self.root.clone(),
            worktree: self.worktree.as_ref().map(|(root, git_dir)| Worktree {
                root: root.clone(),
                branch: read_branch(git_dir),
            }),
        }
    }
}

/// Cached cwd → repo lookups. Lives in the poll thread, which is the only
/// caller, so it needs no locking.
#[derive(Default)]
pub struct RepoResolver {
    /// Keyed by the tidied cwd. `None` means "walked it, found no repo". That
    /// is a real answer, cached so a non-repo folder is not walked every cycle.
    cache: HashMap<String, Option<Found>>,
}

impl RepoResolver {
    pub fn new() -> Self {
        Self::default()
    }

    /// The repo containing `cwd`, or `None` when there is no repo above it.
    pub fn root_of(&mut self, cwd: &str) -> Option<RepoInfo> {
        let key = tidy(cwd);
        if let Some(hit) = self.cache.get(&key) {
            return hit.as_ref().map(Found::info);
        }
        let found = find_root(&key);
        let info = found.as_ref().map(Found::info);
        self.cache.insert(key, found);
        info
    }

    /// Drop cache entries for folders no session uses any more. `live` holds
    /// raw cwds; they are tidied here so callers don't have to.
    pub fn retain_live(&mut self, live: &HashSet<String>) {
        let keep: HashSet<String> = live.iter().map(|c| tidy(c)).collect();
        self.cache.retain(|k, _| keep.contains(k));
    }
}

/// The repo containing `cwd`, without the cache. For callers that ask once
/// per folder, such as a dock terminal at creation: its cwd never changes, so a
/// cache would hold one entry that is never read again.
pub fn root_of_path(cwd: &str) -> Option<RepoInfo> {
    find_root(&tidy(cwd)).as_ref().map(Found::info)
}

/// Walk `dir` and its parents for a `.git` entry, and work out what it means.
/// Nothing here touches the network. It is one `exists` check per level, plus
/// two small file reads when the `.git` entry is a file.
fn find_root(dir: &str) -> Option<Found> {
    for ancestor in Path::new(dir).ancestors() {
        // An empty component appears for a relative path that ran out of
        // parents; there is nothing above it to check.
        if ancestor.as_os_str().is_empty() {
            break;
        }
        let dot_git = ancestor.join(".git");
        if !dot_git.exists() {
            continue;
        }
        let tree = tidy(&ancestor.to_string_lossy());
        // A `.git` directory is an ordinary checkout. A `.git` file that is not
        // a linked worktree, or that cannot be read, groups under the working
        // tree too, which is what the panel did before worktrees were grouped.
        return Some(match dot_git.is_file().then(|| linked_worktree(ancestor)).flatten() {
            Some((main, git_dir)) => Found { root: main, worktree: Some((tree, git_dir)) },
            None => Found { root: tree, worktree: None },
        });
    }
    None
}

/// For a working tree whose `.git` is a file: the main checkout and the
/// worktree's private git dir, or `None` when this is not a linked worktree.
///
/// A linked worktree's `.git` file says `gitdir: <main>\.git\worktrees\<name>`.
/// That git dir holds a `commondir` file, usually `../..`, which leads back to
/// the main `.git`. A submodule's `.git` file has the same `gitdir:` form, but
/// its git dir has no `commondir`, and that is how the two are told apart.
fn linked_worktree(tree: &Path) -> Option<(String, PathBuf)> {
    let text = std::fs::read_to_string(tree.join(".git")).ok()?;
    let git_dir = text.lines().find_map(|l| l.trim().strip_prefix("gitdir:"))?.trim();
    // A relative `gitdir:` is relative to the working tree, not to the cwd.
    let git_dir = lexical_normalize(&tree.join(git_dir));
    let common = std::fs::read_to_string(git_dir.join("commondir")).ok()?;
    let common = lexical_normalize(&git_dir.join(common.trim()));
    // The main checkout is the folder that holds the common `.git`. A bare
    // repo has no main checkout, so its worktrees group under the bare repo.
    let main = match common.file_name() {
        Some(name) if name.eq_ignore_ascii_case(".git") => common.parent()?.to_path_buf(),
        _ => common,
    };
    Some((tidy(&main.to_string_lossy()), git_dir))
}

/// The branch a git dir's `HEAD` names, without the `refs/heads/` prefix.
/// `None` for a detached HEAD, which holds a commit hash instead of a ref.
fn read_branch(git_dir: &Path) -> Option<String> {
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let target = head.trim().strip_prefix("ref:")?.trim();
    let branch = target.strip_prefix("refs/heads/").unwrap_or(target);
    (!branch.is_empty()).then(|| branch.to_string())
}

/// Resolve `.` and `..` in `path` without touching the disk. `canonicalize`
/// would also resolve them, but on Windows it returns a `\\?\` path that never
/// compares equal to a cwd, and it fails outright for a folder that is gone.
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                // Never pop the drive or the root: `C:\..` is still `C:\`.
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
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

    fn s(p: &Path) -> String {
        tidy(&p.to_string_lossy())
    }

    /// A main checkout at `<base>\main` with one linked worktree whose working
    /// tree is `wt_tree` and whose git dir is `main\.git\worktrees\<name>`,
    /// laid out the way `git worktree add` lays it out.
    fn add_worktree(main: &Path, wt_tree: &Path, name: &str, head: &str) -> PathBuf {
        let git_dir = main.join(".git").join("worktrees").join(name);
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::write(git_dir.join("commondir"), "../..\n").unwrap();
        std::fs::write(git_dir.join("HEAD"), head).unwrap();
        std::fs::create_dir_all(wt_tree).unwrap();
        let gitdir_line = git_dir.to_string_lossy().replace('\\', "/");
        std::fs::write(wt_tree.join(".git"), format!("gitdir: {gitdir_line}\n")).unwrap();
        git_dir
    }

    #[test]
    fn finds_the_root_from_a_subdirectory() {
        let root = tempdir("sub");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let deep = root.join("src").join("watcher");
        std::fs::create_dir_all(&deep).unwrap();

        let mut r = RepoResolver::new();
        let got = r.root_of(&deep.to_string_lossy()).unwrap();
        assert_eq!(got, RepoInfo { root: s(&root), worktree: None });
    }

    #[test]
    fn a_worktree_inside_the_repo_groups_under_the_main_checkout() {
        // Claude Code's layout: `<repo>\.claude\worktrees\<name>`.
        let main = tempdir("wt-inside");
        let tree = main.join(".claude").join("worktrees").join("bob");
        add_worktree(&main, &tree, "bob", "ref: refs/heads/worktree-bob\n");
        let inner = tree.join("src");
        std::fs::create_dir_all(&inner).unwrap();

        let mut r = RepoResolver::new();
        let got = r.root_of(&inner.to_string_lossy()).unwrap();
        assert_eq!(got.root, s(&main));
        assert_eq!(
            got.worktree,
            Some(Worktree { root: s(&tree), branch: Some("worktree-bob".into()) })
        );
    }

    #[test]
    fn a_worktree_outside_the_repo_groups_under_the_main_checkout() {
        // A hand-made worktree in a different folder tree, with a relative
        // `commondir` that must resolve against the git dir, not the cwd.
        let base = tempdir("wt-outside");
        let main = base.join("App-5.7");
        std::fs::create_dir_all(&main).unwrap();
        let tree = base.join("worktrees").join("rewind").join("project");
        add_worktree(&main, &tree, "project1", "ref: refs/heads/rewind-project\n");

        let got = root_of_path(&tree.to_string_lossy()).unwrap();
        assert_eq!(got.root, s(&main));
        assert_eq!(got.worktree.unwrap().branch.as_deref(), Some("rewind-project"));
    }

    #[test]
    fn a_relative_gitdir_resolves_against_the_working_tree() {
        let base = tempdir("wt-relative");
        let main = base.join("main");
        let tree = base.join("wt");
        add_worktree(&main, &tree, "wt", "ref: refs/heads/topic\n");
        std::fs::write(tree.join(".git"), "gitdir: ../main/.git/worktrees/wt\n").unwrap();

        let got = root_of_path(&tree.to_string_lossy()).unwrap();
        assert_eq!(got.root, s(&main));
    }

    #[test]
    fn a_detached_worktree_has_no_branch() {
        let main = tempdir("wt-detached");
        let tree = main.join("wt");
        add_worktree(&main, &tree, "wt", "3f2a9c0d1e4b5a6978f0e1d2c3b4a5968778695a\n");

        let got = root_of_path(&tree.to_string_lossy()).unwrap();
        assert_eq!(got.root, s(&main));
        assert_eq!(got.worktree.unwrap().branch, None);
    }

    #[test]
    fn the_branch_is_read_again_on_every_call() {
        let main = tempdir("wt-switch");
        let tree = main.join("wt");
        let git_dir = add_worktree(&main, &tree, "wt", "ref: refs/heads/one\n");

        let mut r = RepoResolver::new();
        let cwd = tree.to_string_lossy().into_owned();
        assert_eq!(r.root_of(&cwd).unwrap().worktree.unwrap().branch.as_deref(), Some("one"));
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/two\n").unwrap();
        assert_eq!(r.root_of(&cwd).unwrap().worktree.unwrap().branch.as_deref(), Some("two"));
    }

    #[test]
    fn a_submodule_is_its_own_root() {
        // A submodule's `.git` file has the same `gitdir:` form as a worktree's,
        // but its git dir has no `commondir`.
        let main = tempdir("submodule");
        let module_git = main.join(".git").join("modules").join("lib");
        std::fs::create_dir_all(&module_git).unwrap();
        std::fs::write(module_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let sub = main.join("lib");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join(".git"), "gitdir: ../.git/modules/lib\n").unwrap();

        let got = root_of_path(&sub.to_string_lossy()).unwrap();
        assert_eq!(got, RepoInfo { root: s(&sub), worktree: None });
    }

    #[test]
    fn an_unreadable_git_file_falls_back_to_the_working_tree() {
        let root = tempdir("garbled");
        std::fs::write(root.join(".git"), "not a gitdir line").unwrap();

        let got = root_of_path(&root.to_string_lossy()).unwrap();
        assert_eq!(got, RepoInfo { root: s(&root), worktree: None });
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

    #[test]
    fn lexical_normalize_resolves_parent_steps() {
        let p = lexical_normalize(Path::new(r"D:\Dev\App\.git\worktrees\wt\..\.."));
        assert_eq!(s(&p), r"D:\Dev\App\.git");
        let top = lexical_normalize(Path::new(r"C:\..\x"));
        assert_eq!(s(&top), r"C:\x");
    }
}
