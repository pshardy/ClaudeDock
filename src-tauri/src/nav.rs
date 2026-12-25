// Back/forward navigation across the sessions the user visited, like a browser's.
//
// An entry is a place the user can be sent back to: a dock terminal, or the
// external window (Rider, VS Code) that hosts a session. Showing a dock terminal
// is a visit however it happens, and so is focusing an external window from the
// dock or a toast. Reaching an external window with Alt+Tab or the taskbar is
// not. Two sessions in one external window share one entry, because going from
// one to the other would change nothing on screen.
//
// Entries are removed when their target closes: `TermManager::close` removes a
// terminal, and the watcher removes a window once no live session runs in it.
// The history lives in memory only.
//
// The panel's buttons mirror the `nav-update` event, which carries the entry
// each direction leads to. `nav_state` returns the same payload as a seed.
//
// Lock discipline: the `NavHistory` lock is a leaf. No other lock is taken, and
// no event is sent, while it is held.

use crate::commands::focus_window::outcome_result;
use crate::logging;
use crate::term::TermManager;
use crate::win::{self, FocusOutcome};
use std::sync::{Mutex, MutexGuard};
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// How many entries the back list keeps. The oldest are dropped first.
const MAX_BACK: usize = 100;

/// One place in the history.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum NavEntry {
    /// A dock terminal, by `TermInfo::id`.
    Terminal { id: String },
    /// An external window. `pid` is the process that owned `hwnd` when it was
    /// visited, so a handle that Windows reused can be told apart.
    Window { hwnd: isize, pid: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Back,
    Forward,
}

/// The entry each direction leads to, or `None` when there is nothing there.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct NavPayload {
    pub back: Option<NavEntry>,
    pub forward: Option<NavEntry>,
    /// Counts the payloads sent. Several threads send them, so two can arrive
    /// in the wrong order, and the panel then ignores the older one.
    pub seq: u64,
}

/// The history itself. Both lists are stacks: the entry nearest to `current`
/// is the last one.
#[derive(Debug, Clone, Default, PartialEq)]
struct History {
    back: Vec<NavEntry>,
    /// `None` before the first visit, and after the current entry was removed.
    current: Option<NavEntry>,
    forward: Vec<NavEntry>,
}

impl History {
    /// Makes `entry` current and clears the forward list. Returns false, and
    /// changes nothing, if `entry` is already current.
    fn visit(&mut self, entry: NavEntry) -> bool {
        if self.current.as_ref() == Some(&entry) {
            return false;
        }
        self.back.extend(self.current.replace(entry));
        self.forward.clear();
        self.merge_repeats();
        if self.back.len() > MAX_BACK {
            self.back.drain(..self.back.len() - MAX_BACK);
        }
        true
    }

    /// Moves one entry in `dir` and returns the new current entry, or `None`
    /// if there is nothing in that direction.
    fn step(&mut self, dir: Direction) -> Option<NavEntry> {
        let (from, to) = match dir {
            Direction::Back => (&mut self.back, &mut self.forward),
            Direction::Forward => (&mut self.forward, &mut self.back),
        };
        let next = from.pop()?;
        to.extend(self.current.replace(next.clone()));
        Some(next)
    }

    /// Removes every entry that `keep` rejects, then merges the repeats this
    /// leaves side by side, so that every step goes somewhere new.
    fn retain(&mut self, keep: impl Fn(&NavEntry) -> bool) {
        self.back.retain(&keep);
        self.forward.retain(&keep);
        self.current = self.current.take().filter(&keep);
        self.merge_repeats();
    }

    fn merge_repeats(&mut self) {
        self.back.dedup();
        self.forward.dedup();
        match &self.current {
            Some(cur) => {
                self.back.pop_if(|e| e == cur);
                self.forward.pop_if(|e| e == cur);
            }
            // With no current entry, the two lists are neighbours.
            None => {
                if self.back.last() == self.forward.last() {
                    self.forward.pop();
                }
            }
        }
    }

    /// Takes back a step whose target could not be shown. `before` and `after`
    /// are the history around that step. If another thread changed the history
    /// since then, its change is kept and the step is not taken back.
    fn undo_step(&mut self, before: History, after: &History) {
        if self == after {
            *self = before;
        }
    }

    fn payload(&self, seq: u64) -> NavPayload {
        NavPayload { back: self.back.last().cloned(), forward: self.forward.last().cloned(), seq }
    }
}

#[derive(Default)]
struct Inner {
    history: History,
    /// The payload last sent as `nav-update`, so only changes are sent.
    sent: NavPayload,
}

/// Managed state. `lib.rs` registers it before the terminal manager, which
/// records the selection it restores.
#[derive(Default)]
pub struct NavHistory(Mutex<Inner>);

impl NavHistory {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn payload(&self) -> NavPayload {
        let inner = self.lock();
        inner.history.payload(inner.sent.seq)
    }
}

/// Records that the user is now at `entry`.
pub fn visit<R: Runtime>(app: &AppHandle<R>, entry: NavEntry) {
    if let Some(nav) = app.try_state::<NavHistory>() {
        if nav.lock().history.visit(entry) {
            publish(app, &nav);
        }
    }
}

/// Records that the user is now at dock terminal `id`. Another thread may close
/// the terminal at the same moment, and its `retain` can run before this visit.
/// So the terminal is looked up afterwards, and removed again if it is gone.
pub fn visit_terminal<R: Runtime>(app: &AppHandle<R>, id: &str) {
    let entry = NavEntry::Terminal { id: id.to_string() };
    visit(app, entry.clone());
    if !app.try_state::<TermManager>().is_some_and(|mgr| mgr.contains(id)) {
        retain(app, |e| *e != entry);
    }
}

/// Removes every entry that `keep` rejects.
pub fn retain<R: Runtime>(app: &AppHandle<R>, keep: impl Fn(&NavEntry) -> bool) {
    if let Some(nav) = app.try_state::<NavHistory>() {
        nav.lock().history.retain(keep);
        publish(app, &nav);
    }
}

/// Shows the next entry in `dir`. An entry whose target has closed is removed,
/// and the one after it is tried. Does nothing at the end of the history. If
/// Windows refuses to bring a window forward, the history stays where it was.
///
/// The `nav-error` event then carries the message for the panel's banner, or
/// null after a success, which clears an older message. It is an event because
/// the step may come from the terminal window, which has no banner.
pub fn go<R: Runtime>(app: &AppHandle<R>, dir: Direction) {
    let nav = app.state::<NavHistory>();
    let result = loop {
        // The step comes before the target is shown, because showing a terminal
        // calls `visit`, which must find that terminal already current.
        let (before, after, target) = {
            let mut inner = nav.lock();
            let before = inner.history.clone();
            match inner.history.step(dir) {
                Some(target) => (before, inner.history.clone(), target),
                None => break Ok(()),
            }
        };
        let outcome = show(app, &target);
        logging::log(&format!("NAV {dir:?} {target:?} -> {}", outcome.label()));
        match outcome {
            FocusOutcome::Ok => break Ok(()),
            FocusOutcome::Gone
            | FocusOutcome::Recycled
            | FocusOutcome::NoWindow
            | FocusOutcome::TerminalGone => {
                let mut inner = nav.lock();
                inner.history.undo_step(before, &after);
                inner.history.retain(|e| *e != target);
            }
            refused => {
                nav.lock().history.undo_step(before, &after);
                break outcome_result(refused);
            }
        }
    };
    publish(app, &nav);
    let _ = app.emit("nav-error", result.err());
}

fn show<R: Runtime>(app: &AppHandle<R>, target: &NavEntry) -> FocusOutcome {
    match target {
        NavEntry::Terminal { id } => {
            match app.try_state::<TermManager>().map(|mgr| mgr.select(app, Some(id.clone()))) {
                Some(Ok(())) => FocusOutcome::Ok,
                _ => FocusOutcome::TerminalGone,
            }
        }
        NavEntry::Window { hwnd, pid } => {
            // The terminal selection does not change here, so an open media
            // viewer has to be told to close, as a click on a session row does.
            let _ = app.emit("media-viewer-close", ());
            win::focus_ide_window(*hwnd, *pid)
        }
    }
}

/// Sends `nav-update` if either target changed since the last send.
fn publish<R: Runtime>(app: &AppHandle<R>, nav: &NavHistory) {
    let payload = {
        let mut inner = nav.lock();
        if inner.history.payload(inner.sent.seq) == inner.sent {
            return;
        }
        let payload = inner.history.payload(inner.sent.seq + 1);
        inner.sent = payload.clone();
        payload
    };
    let _ = app.emit("nav-update", payload);
}

#[cfg(test)]
mod tests {
    use super::Direction::{Back, Forward};
    use super::*;

    fn t(id: &str) -> NavEntry {
        NavEntry::Terminal { id: id.into() }
    }

    fn visited(ids: &[&str]) -> History {
        let mut h = History::default();
        for id in ids {
            h.visit(t(id));
        }
        h
    }

    fn targets(h: &History) -> (Option<NavEntry>, Option<NavEntry>) {
        let p = h.payload(0);
        (p.back, p.forward)
    }

    fn drop_entry(h: &mut History, id: &str) {
        let gone = t(id);
        h.retain(|e| *e != gone);
    }

    #[test]
    fn steps_both_ways_and_stops_at_the_ends() {
        let mut h = visited(&["a", "b", "c"]);
        assert_eq!(h.step(Forward), None);
        assert_eq!(h.step(Back), Some(t("b")));
        assert_eq!(h.step(Back), Some(t("a")));
        assert_eq!(h.step(Back), None);
        assert_eq!(h.current, Some(t("a")));
        assert_eq!(h.step(Forward), Some(t("b")));
        assert_eq!(targets(&h), (Some(t("a")), Some(t("c"))));
    }

    #[test]
    fn a_new_visit_clears_forward_but_a_repeat_does_not() {
        let mut h = visited(&["a", "b"]);
        h.step(Back);
        assert!(!h.visit(t("a")));
        assert_eq!(targets(&h).1, Some(t("b")));
        assert!(h.visit(t("c")));
        assert_eq!(targets(&h), (Some(t("a")), None));
    }

    #[test]
    fn removing_a_middle_entry_merges_its_neighbours() {
        let mut h = visited(&["a", "b", "a"]);
        drop_entry(&mut h, "b");
        assert_eq!(targets(&h), (None, None));
        assert_eq!(h.current, Some(t("a")));

        let mut h = visited(&["a", "b", "a", "c"]);
        drop_entry(&mut h, "b");
        assert_eq!(h.back, vec![t("a")]);
    }

    #[test]
    fn removing_the_current_entry_keeps_both_directions() {
        let mut h = visited(&["a", "b", "c"]);
        h.step(Back);
        drop_entry(&mut h, "b");
        assert_eq!(h.current, None);
        assert_eq!(targets(&h), (Some(t("a")), Some(t("c"))));
        assert_eq!(h.step(Back), Some(t("a")));
        assert_eq!(targets(&h), (None, Some(t("c"))));
    }

    #[test]
    fn repeats_merge_across_a_removed_current_entry() {
        let mut h = visited(&["a", "b", "a"]);
        h.step(Back);
        drop_entry(&mut h, "b");
        assert_eq!(h.step(Back), Some(t("a")));
        assert_eq!(targets(&h), (None, None));
    }

    #[test]
    fn revisiting_the_previous_entry_after_a_removal_adds_no_repeat() {
        let mut h = visited(&["a", "b"]);
        drop_entry(&mut h, "b");
        h.visit(t("a"));
        assert_eq!(targets(&h), (None, None));
    }

    #[test]
    fn a_failed_step_is_undone_unless_the_history_changed_since() {
        let before = visited(&["a", "b"]);
        let mut h = before.clone();
        h.step(Back);
        let after = h.clone();
        h.undo_step(before.clone(), &after);
        assert_eq!(h, before);

        let mut h = after.clone();
        h.visit(t("c"));
        h.undo_step(before, &after);
        assert_eq!(h.current, Some(t("c")));
    }

    #[test]
    fn the_back_list_is_capped() {
        let mut h = History::default();
        for i in 0..MAX_BACK + 20 {
            h.visit(t(&i.to_string()));
        }
        assert_eq!(h.back.len(), MAX_BACK);
        assert_eq!(h.back[0], t("19"));
    }

    #[test]
    fn serializes_as_the_frontend_expects() {
        let p = NavPayload { back: Some(t("a")), forward: Some(NavEntry::Window { hwnd: 5, pid: 7 }), seq: 3 };
        assert_eq!(
            serde_json::to_value(p).unwrap(),
            serde_json::json!({
                "back": {"kind": "terminal", "id": "a"},
                "forward": {"kind": "window", "hwnd": 5, "pid": 7},
                "seq": 3,
            })
        );
    }
}
