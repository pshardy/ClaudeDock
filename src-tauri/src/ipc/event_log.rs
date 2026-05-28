// Append-only event-log fallback + startup replay.
//
// The helper writes to the named pipe when the tray is running; if the pipe is
// unavailable (tray not up, or busy), it appends the same JSON line to
// `~/.claude/claude-dock-events.jsonl` instead. On startup we replay whatever
// accumulated there while we were down.
//
// Replay is offset-based, not timestamp-based: we persist the byte length of
// the log we've already consumed (in the app data dir) and re-read only the
// tail past it. This sidesteps duplicate-timestamp ambiguity and means live
// pipe events — which are NOT appended to this log — are never double-counted.
// If the log is shorter than our saved offset (truncated/rotated), we reset to
// the start.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Read every complete line appended to `events_path` since we last looked, and
/// advance the persisted offset to the current end of file. Returns the new
/// (non-empty) lines in order. Best-effort: any IO error yields an empty result
/// rather than crashing the watcher.
pub fn take_new_lines(events_path: &Path, offset_path: &Path) -> Vec<String> {
    let len = match std::fs::metadata(events_path) {
        Ok(meta) => meta.len(),
        // No fallback log yet → nothing was ever buffered.
        Err(_) => return Vec::new(),
    };

    let mut offset = read_offset(offset_path);
    if offset > len {
        // File shrank (truncated or replaced) — start over from the top.
        offset = 0;
    }
    if offset == len {
        return Vec::new();
    }

    let mut file = match File::open(events_path) {
        Ok(f) => f,
        Err(_) => return Vec::new(),
    };
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return Vec::new();
    }

    let mut buf = String::new();
    if file.read_to_string(&mut buf).is_err() {
        return Vec::new();
    }

    // Advance by the bytes we actually consumed (offset + buf length), NOT the
    // pre-read metadata length: a helper may append a complete line between our
    // metadata() snapshot and this read, and persisting the stale length would
    // re-read (duplicate) that line on the next launch. A line still mid-write
    // at the tail is lost rather than re-read forever — acceptable on this
    // fallback-only path.
    write_offset(offset_path, offset + buf.len() as u64);

    buf.lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

fn read_offset(offset_path: &Path) -> u64 {
    std::fs::read_to_string(offset_path)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

fn write_offset(offset_path: &Path, offset: u64) {
    if let Some(parent) = offset_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::write(offset_path, offset.to_string()) {
        // If we can't persist the offset, buffered events will replay next launch.
        // Harmless while we only log/emit; the state-fusion step must be idempotent.
        crate::logging::log(&format!(
            "WARN could not persist hook replay offset to {} ({e}); events may replay next launch",
            offset_path.display()
        ));
    }
}
