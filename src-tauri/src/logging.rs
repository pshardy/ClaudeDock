// Tiny dual-sink logger for the headless detection layer.
//
// Writes to stderr (visible in `pnpm tauri dev`) AND appends to a debug.log
// under the app data dir, so the Phase 1 verification gate is just
// `Get-Content -Wait debug.log`. Intentionally dependency-light; the real
// app does not need structured logging yet.

use std::fs::{create_dir_all, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

static LOG_FILE: OnceLock<Mutex<File>> = OnceLock::new();

/// Open (creating if needed) the log file and announce where it lives.
pub fn init(log_path: PathBuf) {
    if let Some(parent) = log_path.parent() {
        let _ = create_dir_all(parent);
    }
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
