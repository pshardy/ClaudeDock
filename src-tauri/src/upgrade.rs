// Replacing a running dock with a newer build, without closing its terminals.
//
// The terminals' shells run in the PTY host (`crate::ptyhost`), so the UI
// process can be replaced on its own. scripts/upgrade-release.ps1 installs a
// new build and starts it with `--takeover`. The
// single-instance plugin hands that argument to the running dock, which calls
// `hand_over`: it saves its window state, starts the new exe with
// `--after-pid <its own pid>`, and exits without closing any terminal. The new
// process waits in `wait_for_previous` until the old one has exited, so the
// single-instance lock is free, and then starts normally. Its
// `TermManager::reattach` picks up every terminal.
//
// The dock is installed at one fixed path, `<install root>\app\claudedock.exe`,
// because Windows keys a tray icon's settings, such as whether it shows on the
// taskbar and where, by the exe's path. A running exe cannot be overwritten, so
// the script renames the running one aside and copies the new build to the
// same path. The old dock then names the same path as the new one, and
// `hand_over` tells them apart by file identity, which a rename keeps.
//
// The old dock starts the new one, rather than the script, so the new dock
// inherits the old dock's place in the process tree and its job object, which
// for a dock started from Explorer is none. A dock started by a script inside
// a terminal would otherwise inherit that terminal's job.

use crate::logging;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Runtime};

/// The argument that asks a running dock to hand over to the exe carrying it.
pub const TAKEOVER_ARG: &str = "--takeover";

/// The argument a new dock gets from the old one: the old dock's pid, which
/// the new dock waits on before it starts.
pub const AFTER_PID_ARG: &str = "--after-pid";
/// Tells the new dock to show its panel despite `start_hidden`.
pub const SHOW_ARG: &str = "--show";

/// How long a new dock waits for the old one to exit. Saving state and exiting
/// takes well under a second, so this only bounds an old dock that hangs.
const WAIT_FOR_PREVIOUS: Duration = Duration::from_secs(10);

/// The file name every dock exe has. A takeover only starts an exe with this
/// name, so the argument cannot be used to start an unrelated program.
const DOCK_EXE: &str = "claudedock.exe";

/// The identity of the file this process was started from, read by
/// `remember_own_exe`. `None` inside when it could not be read.
static OWN_EXE: OnceLock<Option<FileId>> = OnceLock::new();

/// A file's identity: its volume serial number and its file index. It stays
/// the same when the file is renamed or moved within the volume, so it tells
/// the renamed running exe apart from the new build copied to the old path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileId {
    volume: u32,
    index: u64,
}

/// Records the identity of this process's own exe file. Call it first thing at
/// startup, before an upgrade can rename the file: `std::env::current_exe`
/// keeps reporting the original path after a rename, so the identity cannot be
/// read correctly later.
pub fn remember_own_exe() {
    OWN_EXE.get_or_init(|| std::env::current_exe().ok().and_then(|p| file_id(&p)));
}

/// If this process was started by a takeover, waits until the dock it
/// replaces has exited. Called first thing in `run`, before the single-instance
/// plugin, which would otherwise find the old dock and exit this one.
pub fn wait_for_previous() {
    let args: Vec<String> = std::env::args().collect();
    let Some(pid) = after_pid(&args) else {
        return;
    };
    let deadline = Instant::now() + WAIT_FOR_PREVIOUS;
    while crate::watcher::pid_liveness::is_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The pid after `AFTER_PID_ARG` in `args`, if any.
fn after_pid(args: &[String]) -> Option<u32> {
    let i = args.iter().position(|a| a == AFTER_PID_ARG)?;
    args.get(i + 1)?.parse().ok()
}

/// The exe a takeover request names: the second launch's own exe, from its
/// `argv[0]` and working folder. `None` unless `argv` carries `TAKEOVER_ARG`
/// and names an existing `claudedock.exe`.
pub fn takeover_target(argv: &[String], cwd: &str) -> Option<PathBuf> {
    if !argv.iter().skip(1).any(|a| a == TAKEOVER_ARG) {
        return None;
    }
    let exe = Path::new(argv.first()?);
    let exe = if exe.is_absolute() { exe.to_path_buf() } else { Path::new(cwd).join(exe) };
    let name_ok = exe
        .file_name()
        .map(|n| n.to_string_lossy().eq_ignore_ascii_case(DOCK_EXE))
        .unwrap_or(false);
    (name_ok && exe.is_file()).then_some(exe)
}

/// Starts `exe` as this dock's replacement and exits this process, leaving
/// every terminal running in its PTY host. `save_state` runs first, so the new
/// dock opens its panel where this one was, and only if this one shows it or
/// the setting `start_hidden` is off.
pub fn hand_over<R: Runtime>(app: &AppHandle<R>, exe: &Path, save_state: impl FnOnce()) {
    if is_own_exe(exe) {
        // The same exe again is an ordinary second launch with a stray
        // argument, not an upgrade.
        logging::log("takeover: the request names this exe; ignoring it");
        return;
    }
    save_state();
    // The new dock restores titles, order and viewport places from what the
    // hosts hold, so they must be up to date before this process goes.
    if let Some(mgr) = tauri::Manager::try_state::<crate::term::TermManager>(app) {
        mgr.flush_before_exit(app);
    }
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(AFTER_PID_ARG).arg(std::process::id().to_string());
    if tauri::Manager::get_webview_window(app, "main").is_some_and(|w| w.is_visible().unwrap_or(false)) {
        cmd.arg(SHOW_ARG);
    }
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    match cmd.spawn() {
        Ok(child) => {
            logging::log(&format!(
                "takeover: started {} (pid {}); exiting and leaving the terminals running",
                exe.display(),
                child.id()
            ));
            app.exit(0);
        }
        Err(e) => logging::log(&format!("takeover: could not start {}: {e}; staying", exe.display())),
    }
}

/// Whether `exe` is the file this process runs from. An upgrade copies the new
/// build to this process's own path after renaming the running exe aside, so
/// the path alone cannot tell: the file identity decides. Without an identity
/// it compares paths, which refuses an upgrade to the same path rather than
/// restarting the same build.
fn is_own_exe(exe: &Path) -> bool {
    let own = *OWN_EXE.get_or_init(|| None);
    match (own, file_id(exe)) {
        (Some(own), Some(target)) => own == target,
        _ => std::env::current_exe().map(|c| same_path(&c, exe)).unwrap_or(false),
    }
}

/// The identity of the file at `path`, or `None` if it cannot be opened.
#[cfg(windows)]
fn file_id(path: &Path) -> Option<FileId> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let file = std::fs::File::open(path).ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }.ok()?;
    Some(FileId {
        volume: info.dwVolumeSerialNumber,
        index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    })
}

/// The identity of the file at `path`, or `None` if it cannot be read.
#[cfg(unix)]
fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some(FileId { volume: meta.dev() as u32, index: meta.ino() })
}

/// The path of helper program `name` (`claude-dock-hook.exe` or
/// `claude-dock-ctl.exe`) that this dock hands to other programs.
///
/// An installed dock runs from `<install root>\app\`. It names the copy of the
/// helper in `<install root>\bin\`, which the upgrade script replaces in place,
/// because Claude Code's settings.json and every dock shell's
/// `CLAUDE_DOCK_CTL` keep the helper path. Docks installed before 2026-12-17
/// ran from `app\<version>\` folders that later upgrades delete, and the `bin`
/// copy kept those paths valid too. A dock run from a build folder names the helper
/// beside its own exe, as before.
pub fn helper_exe(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let beside = exe.parent()?.join(name);
    let Some(root) = crate::ptyhost::client::install_root() else {
        return Some(beside);
    };
    if exe.starts_with(root.join("app")) {
        let stable = root.join("bin").join(name);
        if stable.is_file() {
            return Some(stable);
        }
    }
    Some(beside)
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    norm(a) == norm(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn after_pid_reads_the_value_after_the_flag() {
        assert_eq!(after_pid(&args(&["dock.exe", AFTER_PID_ARG, "4242"])), Some(4242));
        assert_eq!(after_pid(&args(&["dock.exe", AFTER_PID_ARG])), None);
        assert_eq!(after_pid(&args(&["dock.exe", AFTER_PID_ARG, "x"])), None);
        assert_eq!(after_pid(&args(&["dock.exe"])), None);
    }

    #[test]
    fn takeover_target_needs_the_flag_and_a_real_dock_exe() {
        let dir = std::env::temp_dir().join("claudedock-takeover-test");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("claudedock.exe");
        std::fs::write(&exe, b"").unwrap();
        let other = dir.join("other.exe");
        std::fs::write(&other, b"").unwrap();
        let exe_s = exe.to_string_lossy().into_owned();
        let cwd = dir.to_string_lossy().into_owned();

        assert_eq!(takeover_target(&args(&[&exe_s, TAKEOVER_ARG]), "C:\\"), Some(exe.clone()));
        // A relative argv[0] resolves against the second launch's folder.
        assert_eq!(takeover_target(&args(&["claudedock.exe", TAKEOVER_ARG]), &cwd), Some(exe.clone()));
        assert_eq!(takeover_target(&args(&[&exe_s]), "C:\\"), None);
        let other_s = other.to_string_lossy().into_owned();
        assert_eq!(takeover_target(&args(&[&other_s, TAKEOVER_ARG]), "C:\\"), None);
        assert_eq!(takeover_target(&args(&["missing\\claudedock.exe", TAKEOVER_ARG]), &cwd), None);

        let _ = std::fs::remove_file(&exe);
        let _ = std::fs::remove_file(&other);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn file_id_survives_a_rename_and_differs_for_a_copy() {
        let dir = std::env::temp_dir().join(format!("claudedock-fileid-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("claudedock.exe");
        std::fs::write(&exe, b"old build").unwrap();
        let before = file_id(&exe).expect("identity of the original");

        // The upgrade: rename the running exe aside, copy the new build in.
        let aside = dir.join("claudedock.exe.old-1");
        std::fs::rename(&exe, &aside).unwrap();
        std::fs::write(&exe, b"new build").unwrap();

        assert_eq!(file_id(&aside), Some(before));
        assert_ne!(file_id(&exe), Some(before));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
