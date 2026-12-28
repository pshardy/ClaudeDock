// Reads the files that describe jobs. docs/job-files.md is the format. A field
// that this dock doesn't know is ignored, and a job that can't be read is left
// out without losing the others.

use super::{Job, FAILURE_SHOWN_MS};
use crate::remote::proto::{clean, is_id};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::time::SystemTime;

/// The version of the format that this dock reads.
const SCHEMA: i64 = 1;
const MAX_FILES: usize = 20;
const MAX_BYTES: u64 = 1024 * 1024;
const MAX_JOBS: usize = 200;
const MAX_TEXT: usize = 200;

/// After this many looks at a file that can't be used, its jobs are dropped. A
/// file that is being replaced is fine again at the next look.
const MAX_BAD_LOOKS: u32 = 4;

/// The tool's program that runs the jobs.
#[derive(Debug, Clone, PartialEq)]
enum Runner {
    /// The file doesn't say, so its running jobs count as running.
    NotSaid,
    Gone,
    Process { pid: u32, started: i64 },
}

#[derive(Debug, Clone, PartialEq)]
struct Contents {
    written: Option<i64>,
    runner: Runner,
    jobs: Vec<Job>,
}

/// Remembers each file, so that one that didn't change isn't parsed again.
#[derive(Default)]
pub struct Reader {
    known: HashMap<String, (SystemTime, u64, Contents)>,
    /// How many looks in a row found each file unusable.
    bad: HashMap<String, u32>,
}

impl Reader {
    /// The jobs in all files of `dir` that are worth showing.
    pub fn read(&mut self, dir: &Path, now: i64) -> Vec<Job> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".json")?.to_string()))
            .filter(|n| is_id(n))
            .collect();
        names.sort();
        names.truncate(MAX_FILES);
        self.known.retain(|n, _| names.contains(n));
        self.bad.retain(|n, _| names.contains(n));
        for name in &names {
            let path = dir.join(format!("{name}.json"));
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            let Ok(changed) = meta.modified() else { continue };
            if self.known.get(name).is_some_and(|(at, len, _)| *at == changed && *len == meta.len()) {
                continue;
            }
            let bytes = if meta.len() <= MAX_BYTES { std::fs::read(&path).ok() } else { None };
            let contents = match bytes.and_then(|b| parse(name, &b)) {
                Some(c) => c,
                None => {
                    let looks = self.bad.entry(name.clone()).or_default();
                    *looks += 1;
                    if *looks < MAX_BAD_LOOKS {
                        continue;
                    }
                    crate::logging::log(&format!("jobs: {} can't be used, see docs/job-files.md", path.display()));
                    Contents { written: None, runner: Runner::NotSaid, jobs: Vec::new() }
                }
            };
            self.bad.remove(name);
            self.known.insert(name.clone(), (changed, meta.len(), contents));
        }
        let mut jobs: Vec<Job> = names
            .iter()
            .filter_map(|n| self.known.get(n))
            .flat_map(|(_, _, c)| shown(c, now, &is_running))
            .collect();
        // Failed ones first, so that a long queue can't push them out.
        jobs.sort_by_key(|j| !j.is_failed());
        jobs.truncate(MAX_JOBS);
        jobs
    }

    /// Whether the last `read` found a file of a tool, also one without jobs or
    /// one that couldn't be used for a while.
    pub fn has_files(&self) -> bool {
        !self.known.is_empty()
    }
}

fn parse(file: &str, bytes: &[u8]) -> Option<Contents> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    if v.get("schema")?.as_i64()? != SCHEMA {
        return None;
    }
    let runner = match v.get("runner") {
        None => Runner::NotSaid,
        Some(r) => match (r.get("pid").and_then(Value::as_u64), time(r.get("started"))) {
            (Some(pid), Some(started)) => Runner::Process { pid: u32::try_from(pid).ok()?, started },
            _ => Runner::Gone,
        },
    };
    let jobs = v.get("jobs")?.as_array()?.iter().filter_map(|j| job(file, j)).collect();
    Some(Contents { written: time(v.get("written")), runner, jobs })
}

fn time(v: Option<&Value>) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(v?.as_str()?).ok().map(|t| t.timestamp_millis())
}

fn text(v: Option<&Value>) -> Option<String> {
    Some(clean(v?.as_str()?.trim(), MAX_TEXT)).filter(|t| !t.is_empty())
}

fn job(file: &str, v: &Value) -> Option<Job> {
    let id = v.get("id")?.as_str().filter(|id| is_id(id))?;
    Some(Job {
        id: format!("{file}/{id}"),
        name: text(v.get("name")).or_else(|| text(v.get("kind"))).unwrap_or_else(|| id.to_string()),
        state: text(v.get("state"))?,
        added: time(v.get("added")),
        started: time(v.get("started")),
        ended: time(v.get("ended")),
        by: text(v.get("for")),
        session_id: v.get("session_id").and_then(Value::as_str).filter(|s| is_id(s)).map(str::to_string),
        card: text(v.get("card").and_then(|c| c.get("name"))),
        timing: v.get("timing").and_then(Value::as_bool).unwrap_or(false),
        reason: text(v.get("reason")),
    })
}

/// The jobs that are worth showing. A running job is interrupted when the tool's
/// program is gone, because nobody is left to say so in the file.
fn shown(c: &Contents, now: i64, is_running: &dyn Fn(u32, i64) -> bool) -> Vec<Job> {
    let gone = c.jobs.iter().any(|j| j.state == "running")
        && match c.runner {
            Runner::NotSaid => false,
            Runner::Gone => true,
            Runner::Process { pid, started } => !is_running(pid, started),
        };
    let mut jobs = c.jobs.clone();
    for job in jobs.iter_mut().filter(|j| gone && j.state == "running") {
        job.state = "interrupted".to_string();
        job.ended = c.written.max(job.started);
    }
    jobs.retain(|j| {
        let old = j.ended.or(j.started).or(j.added).is_none_or(|t| now - t > FAILURE_SHOWN_MS);
        !(matches!(j.state.as_str(), "done" | "canceled") || (j.is_failed() && old))
    });
    jobs
}

/// Whether the process `pid` runs and was created at `started` (epoch ms).
/// Windows gives a process id to a new process some time after the old one ended.
/// A tool may write the time in whole seconds.
#[cfg(windows)]
fn is_running(pid: u32, started: i64) -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, FILETIME};
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    /// From 1601, where a FILETIME starts, to 1970, in ms.
    const EPOCH_MS: i64 = 11_644_473_600_000;
    // SAFETY: the handle is checked and closed, and the pointers refer to live
    // local values.
    unsafe {
        let process = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(p) => p,
            // A process exists, but its creation time can't be read. It isn't
            // the one from the file if Windows has started since then.
            Err(e) => {
                let boot = chrono::Utc::now().timestamp_millis() - GetTickCount64() as i64;
                return e.code() == ERROR_ACCESS_DENIED.to_hresult() && started > boot - 60_000;
            }
        };
        let (mut created, mut exited) = (FILETIME::default(), FILETIME::default());
        let (mut kernel, mut user) = (FILETIME::default(), FILETIME::default());
        let read = GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user);
        let _ = CloseHandle(process);
        let ms = |t: FILETIME| ((i64::from(t.dwHighDateTime) << 32) | i64::from(t.dwLowDateTime)) / 10_000 - EPOCH_MS;
        // A process that ended still exists while another program holds it.
        read.is_ok() && exited == FILETIME::default() && (ms(created) - started).abs() <= 1000
    }
}

#[cfg(not(windows))]
fn is_running(_pid: u32, _started: i64) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "2026-01-01T10:00:00Z";

    fn t() -> i64 {
        time(Some(&Value::from(T))).unwrap()
    }

    fn contents(runner: Value) -> Contents {
        let v = serde_json::json!({
            "schema": 1, "written": "2026-01-01T10:05:00Z", "runner": runner, "later": 1,
            "jobs": [
                {"id": "a", "name": "Old", "state": "done", "ended": T},
                {"id": "b", "name": "Broken\nbuild", "state": "failed", "ended": T, "reason": "x\u{1b}[31m"},
                {"id": "c", "kind": "test", "state": "running", "started": T, "for": "Agent", "session_id": "s-1",
                 "card": {"name": "Card"}, "timing": true},
                {"id": "d", "state": "waiting", "added": T},
                {"id": "e", "state": "resting"},
                {"id": "../f", "state": "waiting"},
                {"name": "no id", "state": "waiting"}
            ]
        });
        parse("queue", v.to_string().as_bytes()).unwrap()
    }

    #[test]
    fn only_unfinished_and_failed_jobs_are_shown() {
        let c = contents(serde_json::json!({"pid": 7, "started": T}));
        let jobs = shown(&c, t() + 1000, &|pid, at| pid == 7 && at == t());
        let line = |j: &Job| format!("{} {} {}", j.id, j.name, j.state);
        assert_eq!(
            jobs.iter().map(line).collect::<Vec<_>>(),
            ["queue/b Broken build failed", "queue/c test running", "queue/d d waiting", "queue/e e resting"]
        );
        assert_eq!(jobs[0].reason.as_deref(), Some("x[31m"));
        assert_eq!((jobs[1].card.as_deref(), jobs[1].timing, jobs[1].session_id.as_deref()), (Some("Card"), true, Some("s-1")));
        // A failure is shown for a day.
        assert_eq!(shown(&c, t() + FAILURE_SHOWN_MS + 1, &|_, _| true).len(), 3);
    }

    #[test]
    fn a_running_job_is_interrupted_when_its_runner_is_gone() {
        let state = |runner: Value| {
            let c = contents(runner);
            shown(&c, t(), &|_, _| false).into_iter().find(|j| j.id == "queue/c").unwrap()
        };
        let job = state(serde_json::json!({"pid": 7, "started": T}));
        assert_eq!((job.state.as_str(), job.ended), ("interrupted", Some(t() + 300_000)));
        assert_eq!(state(Value::Null).state, "interrupted");
        let mut c = contents(Value::Null);
        c.runner = Runner::NotSaid;
        assert_eq!(shown(&c, t(), &|_, _| false)[1].state, "running");
    }

    #[test]
    fn a_file_of_another_kind_is_no_file() {
        for bad in ["", "[]", r#"{"schema":2,"jobs":[]}"#, r#"{"schema":1}"#] {
            assert_eq!(parse("q", bad.as_bytes()), None, "{bad}");
        }
    }

    #[test]
    fn a_file_that_cannot_be_read_keeps_what_was_known() {
        let dir = std::env::temp_dir().join(format!("claude-dock-jobs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("q.json");
        std::fs::write(&path, r#"{"schema":1,"jobs":[{"id":"a","state":"waiting"}]}"#).unwrap();
        let mut r = Reader::default();
        assert_eq!(r.read(&dir, 0).len(), 1);
        std::fs::write(&path, r#"{"schema":1,"jo"#).unwrap();
        assert_eq!(r.read(&dir, 0).len(), 1);
        // A file that stays unusable drops its jobs.
        for _ in 0..MAX_BAD_LOOKS {
            r.read(&dir, 0);
        }
        assert_eq!(r.read(&dir, 0).len(), 0);
        assert!(r.has_files());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(r.read(&dir, 0).len(), 0);
        assert!(!r.has_files());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn this_process_runs_and_not_since_another_time() {
        assert!(!is_running(std::process::id(), 0));
        assert!(!is_running(0, 0));
        // The process with this id is Windows itself, and denies access.
        assert!(!is_running(4, 0));
    }
}
