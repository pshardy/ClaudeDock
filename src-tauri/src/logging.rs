// Tiny dual-sink logger for the headless detection layer.
//
// Writes to stderr (visible in `pnpm tauri dev`) AND appends to a debug.log
// under the app data dir, so the Phase 1 verification gate is just
// `Get-Content -Wait debug.log`. Intentionally dependency-light; the real
// app does not need structured logging yet.

use std::fs::{create_dir_all, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

static LOG_FILE: OnceLock<Mutex<File>> = OnceLock::new();

/// Roll the log when it grows past this. The log only writes on state
/// transitions (slow), so one backup generation caps total disk at ~2x this.
const MAX_LOG_BYTES: u64 = 1024 * 1024; // 1 MiB

/// If `path` exists and exceeds the cap, move it aside to `<path>.1` (replacing
/// any prior backup) so a fresh log starts. Best-effort: any failure just means
/// we keep appending to the existing file.
fn rotate_if_large(path: &Path) {
    let too_big = std::fs::metadata(path)
        .map(|m| m.len() > MAX_LOG_BYTES)
        .unwrap_or(false);
    if !too_big {
        return;
    }
    let mut backup = path.as_os_str().to_owned();
    backup.push(".1");
    let backup = PathBuf::from(backup);
    let _ = std::fs::remove_file(&backup);
    let _ = std::fs::rename(path, &backup);
}

/// Open (creating if needed) the log file and announce where it lives.
pub fn init(log_path: PathBuf) {
    if let Some(parent) = log_path.parent() {
        let _ = create_dir_all(parent);
    }
    // Roll a too-large log before reopening for append, so disk stays bounded.
    rotate_if_large(&log_path);
    match OpenOptions::new().create(true).append(true).open(&log_path) {
        Ok(file) => {
            let _ = LOG_FILE.set(Mutex::new(file));
        }
        Err(e) => eprintln!("[claudedock] could not open log file {}: {e}", log_path.display()),
    }
    // Always print the path so the user knows what to tail.
    eprintln!("[claudedock] debug log: {}", log_path.display());
    log(&format!("=== ClaudeDock session watcher started (log: {}) ===", log_path.display()));
}

/// Append one timestamped line to stderr and the log file.
pub fn log(msg: &str) {
    let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let line = format!("[{ts}] {msg}");
    eprintln!("{line}");
    if let Some(mutex) = LOG_FILE.get() {
        // Recover from a poisoned mutex (a panic in another thread mid-log) so
        // logging keeps working rather than silently going dark afterward.
        let mut file = match mutex.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }
}
