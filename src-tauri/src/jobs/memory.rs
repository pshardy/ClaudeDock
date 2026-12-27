// What this dock remembers about failed jobs across restarts: the ones that the
// user cleared, and the ones that a notification told about. It is a file of the
// dock's own, `jobs-state.json` in the app's data folder. It holds the ids of
// PCs and jobs and no names.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// How long an entry is kept. A failure is shown for one day, so it can't come
/// back after its entry is gone.
const KEPT_MS: i64 = 72 * 3_600_000;

/// The most entries of each kind for one PC. A dock lists at most 500 jobs, so
/// only a faulty one gets here. Then the oldest entries go first.
const MAX_PER_PC: usize = 1000;

/// Each entry has the time when it was made, in epoch ms.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Entries {
    cleared: BTreeMap<String, i64>,
    told: BTreeMap<String, i64>,
}

#[derive(Default)]
pub struct Memory {
    /// None if there is no folder for it. Then nothing outlasts a restart.
    path: Option<PathBuf>,
    entries: Entries,
    unsaved: bool,
}

/// `pc` is empty for this PC.
fn key(pc: &str, job: &str) -> String {
    format!("{pc}/{job}")
}

/// Adds an entry, and drops the PC's oldest one if there are too many.
fn add(map: &mut BTreeMap<String, i64>, pc: &str, job: &str, now: i64) {
    map.insert(key(pc, job), now);
    let of_pc = || map.iter().filter(|(k, _)| k.split_once('/').is_some_and(|(p, _)| p == pc));
    if of_pc().count() > MAX_PER_PC {
        if let Some(oldest) = of_pc().min_by_key(|(_, at)| **at).map(|(k, _)| k.clone()) {
            map.remove(&oldest);
        }
    }
}

impl Memory {
    pub fn load(path: Option<PathBuf>) -> Memory {
        let entries = path
            .as_ref()
            .and_then(|p| serde_json::from_slice(&std::fs::read(p).ok()?).ok())
            .unwrap_or_default();
        Memory { path, entries, unsaved: false }
    }

    pub fn is_cleared(&self, pc: &str, job: &str) -> bool {
        self.entries.cleared.contains_key(&key(pc, job))
    }

    pub fn clear(&mut self, pc: &str, job: &str, now: i64) {
        add(&mut self.entries.cleared, pc, job, now);
        self.unsaved = true;
    }

    pub fn is_told(&self, pc: &str, job: &str) -> bool {
        self.entries.told.contains_key(&key(pc, job))
    }

    pub fn set_told(&mut self, pc: &str, job: &str, now: i64) {
        add(&mut self.entries.told, pc, job, now);
        self.unsaved = true;
    }

    /// The job waits or runs, so a failure from now on is a new one. A tool can
    /// resume a job that was interrupted.
    pub fn forget(&mut self, pc: &str, job: &str) {
        let key = key(pc, job);
        for map in [&mut self.entries.cleared, &mut self.entries.told] {
            self.unsaved |= map.remove(&key).is_some();
        }
    }

    /// Drops old entries, and returns the file and its new contents if something
    /// changed. The caller writes it with `write` after it gave up the lock on
    /// this, and calls `write_failed` if that didn't work.
    pub fn take_unsaved(&mut self, now: i64) -> Option<(PathBuf, Vec<u8>)> {
        for map in [&mut self.entries.cleared, &mut self.entries.told] {
            let before = map.len();
            map.retain(|_, at| now - *at <= KEPT_MS);
            self.unsaved |= before != map.len();
        }
        let path = self.path.as_ref().filter(|_| self.unsaved)?;
        let bytes = serde_json::to_vec(&self.entries).ok()?;
        self.unsaved = false;
        Some((path.clone(), bytes))
    }

    pub fn write_failed(&mut self) {
        self.unsaved = true;
    }
}

/// Writes the file through a second one, so that a crash can't leave half a file.
pub fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cleared_failure_stays_cleared_after_a_restart() {
        let path = std::env::temp_dir().join(format!("claude-dock-jobs-state-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut m = Memory::load(Some(path.clone()));
        m.clear("desk", "q/1", 1_000);
        m.set_told("desk", "q/2", 1_000);
        let (file, bytes) = m.take_unsaved(1_000).unwrap();
        write(&file, &bytes).unwrap();
        assert!(m.take_unsaved(1_000).is_none());
        let mut m = Memory::load(Some(path.clone()));
        assert!(m.is_cleared("desk", "q/1") && !m.is_cleared("", "q/1") && !m.is_cleared("desk", "q/2"));
        assert!(m.is_told("desk", "q/2"));
        assert!(m.take_unsaved(1_001 + KEPT_MS).is_some());
        assert!(!m.is_cleared("desk", "q/1"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_faulty_dock_cannot_fill_the_memory() {
        let mut m = Memory::default();
        m.set_told("other", "q/1", 0);
        for n in 0..MAX_PER_PC as i64 + 50 {
            m.set_told("desk", &format!("q/{n}"), n);
        }
        assert_eq!(m.entries.told.len(), MAX_PER_PC + 1);
        assert!(m.is_told("other", "q/1") && !m.is_told("desk", "q/49") && m.is_told("desk", "q/50"));
    }
}
