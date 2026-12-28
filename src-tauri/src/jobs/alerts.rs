// Decides when jobs on another PC raise a notification: when one failed, and
// when a PC stopped answering while it has unfinished jobs. Jobs on this PC
// raise none.
//
// A notification names only the PC, because Windows keeps it in its notification
// center, and nothing about the work on another PC is saved here.
//
// `pass` runs every few seconds and has no clock of its own. Waiting times add up
// the time between two passes, with a limit, so the hours that this PC sleeps
// don't count.

use super::memory::Memory;
use super::Job;
use crate::remote::client::{PcView, Status};
use std::collections::{HashMap, HashSet};

/// Failures on one PC within this time become one notification.
const COLLECT_MS: i64 = 30_000;
/// How long a PC must be away. A short network drop ends sooner.
const OUTAGE_MS: i64 = 120_000;
/// The most that the time between two passes counts.
const MAX_STEP_MS: i64 = 5_000;

/// A click on it opens the details of `pc`.
#[derive(Debug, Clone, PartialEq)]
pub struct Alert {
    pub pc: String,
    pub title: String,
    pub body: String,
}

pub struct Gates<'a> {
    /// The global notification switch.
    pub enabled: bool,
    /// A notification would show up where the user streams this PC's screen.
    pub streaming: bool,
    /// Whether the user muted the session with this id.
    pub muted: &'a dyn Fn(&str) -> bool,
}

impl Gates<'_> {
    fn is_muted(&self, job: &Job) -> bool {
        job.session_id.as_deref().is_some_and(self.muted)
    }
}

#[derive(Default)]
pub struct Alerts {
    last_pass: Option<i64>,
    /// For each PC, how long its oldest new failure has waited.
    collecting: HashMap<String, i64>,
    /// For each PC, how long it has been away.
    away: HashMap<String, i64>,
    /// The PCs whose present outage was reported.
    reported: HashSet<String>,
}

impl Alerts {
    /// Whether the last pass left something that may become due.
    pub fn pending(&self) -> bool {
        !self.collecting.is_empty() || !self.away.is_empty()
    }

    /// Returns the notifications that are due now, and records them.
    pub fn pass(&mut self, pcs: &[PcView], memory: &mut Memory, gates: &Gates, now: i64) -> Vec<Alert> {
        let step = self.last_pass.map_or(0, |t| (now - t).clamp(0, MAX_STEP_MS));
        self.last_pass = Some(now);
        let listed = |id: &String| pcs.iter().any(|p| p.id == *id);
        self.collecting.retain(|id, _| listed(id));
        self.away.retain(|id, _| listed(id));
        self.reported.retain(listed);
        pcs.iter()
            .flat_map(|pc| [self.failures(pc, memory, gates, now, step), self.outage(pc, gates, step)])
            .flatten()
            .collect()
    }

    fn failures(&mut self, pc: &PcView, memory: &mut Memory, gates: &Gates, now: i64, step: i64) -> Option<Alert> {
        for job in pc.jobs.iter().filter(|j| !j.is_failed()) {
            memory.forget(&pc.id, &job.id);
        }
        let mut new = Vec::new();
        for job in pc.jobs.iter().filter(|j| j.is_failed() && !memory.is_told(&pc.id, &j.id)) {
            new.push((job.id.clone(), gates.enabled && !gates.is_muted(job)));
        }
        // Turning notifications on later must not bring up old failures.
        for (id, _) in new.iter().filter(|(_, tell)| !tell) {
            memory.set_told(&pc.id, id, now);
        }
        new.retain(|(_, tell)| *tell);
        if new.is_empty() {
            self.collecting.remove(&pc.id);
            return None;
        }
        let waited = self.collecting.entry(pc.id.clone()).and_modify(|w| *w += step).or_insert(0);
        // During a stream the failures wait, and are reported after it.
        if *waited < COLLECT_MS || gates.streaming {
            return None;
        }
        self.collecting.remove(&pc.id);
        for (id, _) in &new {
            memory.set_told(&pc.id, id, now);
        }
        Some(Alert {
            pc: pc.id.clone(),
            title: match new.len() {
                1 => format!("A job failed on {}", pc.name),
                n => format!("{n} jobs failed on {}", pc.name),
            },
            body: "Click to see the details.".to_string(),
        })
    }

    fn outage(&mut self, pc: &PcView, gates: &Gates, step: i64) -> Option<Alert> {
        if pc.status == Status::Connected {
            self.away.remove(&pc.id);
            self.reported.remove(&pc.id);
            return None;
        }
        let unfinished = pc.jobs.iter().filter(|j| !j.is_failed() && !gates.is_muted(j)).count();
        if unfinished == 0 || self.reported.contains(&pc.id) {
            self.away.remove(&pc.id);
            return None;
        }
        let away = self.away.entry(pc.id.clone()).and_modify(|w| *w += step).or_insert(0);
        if *away < OUTAGE_MS || (gates.enabled && gates.streaming) {
            return None;
        }
        self.away.remove(&pc.id);
        self.reported.insert(pc.id.clone());
        gates.enabled.then(|| Alert {
            pc: pc.id.clone(),
            title: format!("{} stopped answering", pc.name),
            body: match unfinished {
                1 => "1 job there isn't finished.".to_string(),
                n => format!("{n} jobs there aren't finished."),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pc(status: Status, jobs: &[(&str, &str)]) -> PcView {
        PcView {
            has_job_tool: true,
            id: "desk".into(),
            name: "Desk".into(),
            color: None,
            status,
            error: None,
            last_contact: None,
            terminals: vec![],
            sessions: vec![],
            sessions_known: true,
            jobs: jobs
                .iter()
                .map(|(id, state)| Job { id: id.to_string(), state: state.to_string(), session_id: Some("s".into()), ..Default::default() })
                .collect(),
        }
    }

    /// Runs passes 2.5 s apart for `secs` seconds and returns the titles.
    fn run(a: &mut Alerts, m: &mut Memory, g: &Gates, pc: PcView, from: &mut i64, secs: i64) -> Vec<String> {
        let pcs = [pc];
        (0..secs * 2 / 5)
            .flat_map(|_| {
                *from += 2500;
                a.pass(&pcs, m, g, *from)
            })
            .map(|x| x.title)
            .collect()
    }

    const OPEN: Gates = Gates { enabled: true, streaming: false, muted: &|_| false };

    #[test]
    fn failures_close_together_are_told_once() {
        let (mut a, mut m, mut t) = (Alerts::default(), Memory::default(), 0);
        let one = || pc(Status::Connected, &[("q/1", "failed"), ("q/9", "running")]);
        assert!(run(&mut a, &mut m, &OPEN, one(), &mut t, 10).is_empty());
        let two = || pc(Status::Connected, &[("q/1", "failed"), ("q/2", "interrupted")]);
        assert_eq!(run(&mut a, &mut m, &OPEN, two(), &mut t, 60), ["2 jobs failed on Desk"]);
        // A restarted dock keeps `m`.
        assert!(run(&mut Alerts::default(), &mut m, &OPEN, two(), &mut t, 60).is_empty());
    }

    #[test]
    fn a_resumed_job_that_fails_again_is_told_again() {
        let (mut a, mut m, mut t) = (Alerts::default(), Memory::default(), 0);
        let job = |state| pc(Status::Connected, &[("q/1", state)]);
        assert_eq!(run(&mut a, &mut m, &OPEN, job("interrupted"), &mut t, 60).len(), 1);
        m.clear("desk", "q/1", t);
        run(&mut a, &mut m, &OPEN, job("running"), &mut t, 5);
        assert!(!m.is_cleared("desk", "q/1"));
        assert_eq!(run(&mut a, &mut m, &OPEN, job("failed"), &mut t, 60).len(), 1);
    }

    #[test]
    fn muted_and_switched_off_failures_are_never_told() {
        for gates in [Gates { muted: &|s| s == "s", ..OPEN }, Gates { enabled: false, ..OPEN }] {
            let (mut a, mut m, mut t) = (Alerts::default(), Memory::default(), 0);
            let failed = || pc(Status::Connected, &[("q/1", "failed")]);
            assert!(run(&mut a, &mut m, &gates, failed(), &mut t, 60).is_empty());
            assert!(run(&mut a, &mut m, &OPEN, failed(), &mut t, 60).is_empty());
        }
    }

    #[test]
    fn a_stream_only_delays() {
        let (mut a, mut m, mut t) = (Alerts::default(), Memory::default(), 0);
        let failed = || pc(Status::Connected, &[("q/1", "failed")]);
        assert!(run(&mut a, &mut m, &Gates { streaming: true, ..OPEN }, failed(), &mut t, 60).is_empty());
        assert_eq!(run(&mut a, &mut m, &OPEN, failed(), &mut t, 5), ["A job failed on Desk"]);
    }

    #[test]
    fn an_outage_is_told_once_and_only_with_unfinished_jobs() {
        let (mut a, mut m, mut t) = (Alerts::default(), Memory::default(), 0);
        let away = || pc(Status::Unreachable, &[("q/1", "running")]);
        assert!(run(&mut a, &mut m, &OPEN, away(), &mut t, 100).is_empty());
        assert_eq!(run(&mut a, &mut m, &OPEN, away(), &mut t, 600), ["Desk stopped answering"]);
        assert!(run(&mut a, &mut m, &OPEN, pc(Status::Connected, &[]), &mut t, 5).is_empty());
        assert!(run(&mut a, &mut m, &OPEN, pc(Status::Unreachable, &[]), &mut t, 600).is_empty());
        let muted = Gates { muted: &|_| true, ..OPEN };
        assert!(run(&mut Alerts::default(), &mut m, &muted, away(), &mut t, 600).is_empty());
        // Hours of sleep between two passes don't count.
        a.pass(&[away()], &mut m, &OPEN, t);
        assert!(a.pass(&[away()], &mut m, &OPEN, t + 9_000_000).is_empty());
    }
}
