// Shares one dock terminal's output between several viewers.
//
// The PTY host streams a terminal's output once to each connected UI. Inside
// the UI, the output can have more than one viewer: the dock's own terminal
// window, and docks on other PCs that show the same terminal. `Fanout` holds
// the viewers of one terminal and decides which bytes each of them gets. It
// sends nothing to the host itself. `HostConn` does that, from the values the
// methods return, so this file can be tested without a host.
//
// Replay. A viewer that arrives needs the host's replay ring first. The host
// sends the ring only in answer to a `Subscribe`, on the same stream as the
// live output that the other viewers already receive, and nothing in the frame
// marks it as the ring. The host does send the ring and then `Subscribed` with
// nothing between them, so the last output frame before `Subscribed` is the
// ring. While an answer is outstanding, `Fanout` therefore holds back the
// newest frame. When another frame follows, the held one was live output. When
// `Subscribed` follows, it was the ring.
//
// Cursor queries. A program can ask the terminal where the cursor is, and it
// must get exactly one answer. The dock's own window answers when it receives
// the output. Viewers on other PCs never answer, because an answer over a slow
// or broken connection comes late or not at all. While only such viewers are
// connected, `output` reports how many queries the UI must answer itself. The
// host answers while nobody is subscribed.

use super::dsr::{self, DsrScanner};
use std::collections::VecDeque;

/// Who is looking at a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewerId {
    /// The dock's own terminal window.
    Local,
    /// A dock on another PC. The number is unique for each connection.
    Remote(u64),
}

/// Receives a terminal's output. Both methods run under a lock that the host
/// connection's reader needs, so they must not block. They return false when
/// the viewer is gone and should be forgotten.
pub trait Viewer: Send {
    /// The terminal's output so far. It replaces everything sent before.
    fn replay(&self, ring: Vec<u8>) -> bool;
    /// Live output that follows what was sent before.
    fn output(&self, data: &[u8]) -> bool;
}

struct Entry {
    id: ViewerId,
    viewer: Box<dyn Viewer>,
    /// The `Subscribe` request whose replay ring this viewer waits for. It gets
    /// no output before that ring, because the ring contains it.
    awaiting: Option<u64>,
}

/// The viewers of one terminal.
#[derive(Default)]
pub struct Fanout {
    viewers: Vec<Entry>,
    /// `Subscribe` requests that the host has not answered yet, oldest first.
    /// Kept apart from the viewers, because a viewer can leave before the
    /// answer arrives, and its ring must still not be taken for live output.
    outstanding: VecDeque<u64>,
    held: Option<Vec<u8>>,
    dsr: DsrScanner,
    /// Whether the UI has answered a cursor query of this terminal itself. The
    /// host's ring then holds a query that was already answered, and the dock's
    /// own window would answer it again as typed input. It lasts as long as
    /// this UI process, so after a restart one stray answer is still possible.
    answered: bool,
}

impl Fanout {
    /// Adds a viewer, which waits for the ring that the host sends in answer to
    /// request `req`. A viewer with the same id is replaced.
    pub fn attach(&mut self, id: ViewerId, viewer: Box<dyn Viewer>, req: u64) {
        self.viewers.retain(|e| e.id != id);
        self.viewers.push(Entry { id, viewer, awaiting: Some(req) });
        self.outstanding.push_back(req);
    }

    /// Removes a viewer. Returns true if it was there and nobody is left, so
    /// the caller must end the subscription.
    pub fn detach(&mut self, id: ViewerId) -> bool {
        let before = self.viewers.len();
        self.viewers.retain(|e| e.id != id);
        self.after_removal(before)
    }

    fn after_removal(&mut self, before: usize) -> bool {
        let emptied = before > 0 && self.viewers.is_empty();
        if emptied {
            // The host answers queries from here on and starts a scan of its
            // own, so half a query seen here must not be completed later.
            self.dsr.reset();
        }
        emptied
    }

    /// Takes one output frame from the host.
    pub fn output(&mut self, data: Vec<u8>) -> Delivered {
        if self.outstanding.is_empty() {
            return self.live(&data);
        }
        match self.held.replace(data) {
            Some(previous) => self.live(&previous),
            None => Delivered::default(),
        }
    }

    /// The host answered request `req`, so the held frame is the ring.
    pub fn subscribed(&mut self, req: u64) -> Delivered {
        let Some(pos) = self.outstanding.iter().position(|r| *r == req) else {
            return Delivered::default();
        };
        self.outstanding.remove(pos);
        let ring = self.held.take().unwrap_or_default();
        let before = self.viewers.len();
        let answered = self.answered;
        self.viewers.retain_mut(|e| {
            if e.awaiting != Some(req) {
                return true;
            }
            e.awaiting = None;
            let ring = match e.id {
                ViewerId::Local if answered => dsr::strip_queries(&ring),
                _ => ring.clone(),
            };
            e.viewer.replay(ring)
        });
        Delivered { queries: 0, unsubscribe: self.after_removal(before) }
    }

    /// The host refused request `req`, because the terminal is gone.
    pub fn refused(&mut self, req: u64) -> Delivered {
        self.outstanding.retain(|r| *r != req);
        let before = self.viewers.len();
        self.viewers.retain(|e| e.awaiting != Some(req));
        let unsubscribe = self.after_removal(before);
        let held = if self.outstanding.is_empty() { self.held.take() } else { None };
        let mut done = held.map(|h| self.live(&h)).unwrap_or_default();
        done.unsubscribe |= unsubscribe;
        done
    }

    /// Whether request `req` is waiting for the host's answer.
    pub fn awaits(&self, req: u64) -> bool {
        self.outstanding.contains(&req)
    }

    fn live(&mut self, data: &[u8]) -> Delivered {
        let ready = |e: &Entry| e.awaiting.is_none();
        let local_answers = self.viewers.iter().any(|e| e.id == ViewerId::Local && ready(e));
        let has_remote = self.viewers.iter().any(|e| e.id != ViewerId::Local);
        // With no remote viewer, a local viewer that still waits for its ring
        // answers the query when it reads it there.
        let queries = if !local_answers && has_remote {
            self.dsr.scan(data)
        } else {
            self.dsr.reset();
            0
        };
        self.answered |= queries > 0;
        let before = self.viewers.len();
        self.viewers.retain(|e| !ready(e) || e.viewer.output(data));
        Delivered { queries, unsubscribe: self.after_removal(before) }
    }
}

/// What the caller must do after handing `Fanout` a frame.
#[derive(Debug, Default, PartialEq, Eq)]
#[must_use]
pub struct Delivered {
    /// How many cursor queries to answer with `dsr::DSR_ANSWER`.
    pub queries: usize,
    /// The last viewer is gone, so end the subscription.
    pub unsubscribe: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, PartialEq, Clone)]
    enum Got {
        Replay(String),
        Live(String),
    }

    #[derive(Clone, Default)]
    struct Probe {
        got: Arc<Mutex<Vec<Got>>>,
        gone: Arc<Mutex<bool>>,
    }

    impl Probe {
        fn push(&self, g: Got) -> bool {
            if *self.gone.lock().unwrap() {
                return false;
            }
            self.got.lock().unwrap().push(g);
            true
        }
        fn take(&self) -> Vec<Got> {
            std::mem::take(&mut *self.got.lock().unwrap())
        }
    }

    impl Viewer for Probe {
        fn replay(&self, ring: Vec<u8>) -> bool {
            self.push(Got::Replay(String::from_utf8(ring).unwrap()))
        }
        fn output(&self, data: &[u8]) -> bool {
            self.push(Got::Live(String::from_utf8(data.to_vec()).unwrap()))
        }
    }

    fn replay(s: &str) -> Got {
        Got::Replay(s.into())
    }
    fn live(s: &str) -> Got {
        Got::Live(s.into())
    }
    fn none() -> Delivered {
        Delivered::default()
    }
    fn answer(queries: usize) -> Delivered {
        Delivered { queries, unsubscribe: false }
    }

    const REMOTE: ViewerId = ViewerId::Remote(1);
    const Q: &str = "\x1b[6n";

    /// A fanout with one viewer that already has an empty ring.
    fn with(id: ViewerId) -> (Fanout, Probe) {
        let (mut f, p) = (Fanout::default(), Probe::default());
        f.attach(id, Box::new(p.clone()), 1);
        assert_eq!(f.output(Vec::new()), none());
        assert_eq!(f.subscribed(1), none());
        assert_eq!(p.take(), vec![replay("")]);
        (f, p)
    }

    #[test]
    fn a_reattached_window_gets_the_ring_once_and_no_stale_output() {
        let (mut f, old) = with(ViewerId::Local);
        let new = Probe::default();
        f.attach(ViewerId::Local, Box::new(new.clone()), 2);
        assert_eq!(f.output(b"stale".to_vec()), none());
        assert_eq!(f.output(b"ring".to_vec()), none());
        assert_eq!(f.subscribed(2), none());
        assert_eq!(f.output(b"next".to_vec()), none());
        assert_eq!(new.take(), vec![replay("ring"), live("next")]);
        assert_eq!(old.take(), vec![]);
    }

    #[test]
    fn a_second_viewer_does_not_disturb_the_first() {
        let (mut f, local) = with(ViewerId::Local);
        let _ = f.output(b"a".to_vec());
        let remote = Probe::default();
        f.attach(REMOTE, Box::new(remote.clone()), 2);
        let _ = f.output(b"b".to_vec());
        let _ = f.output(b"c".to_vec());
        let _ = f.output(b"abc".to_vec()); // the ring
        let _ = f.subscribed(2);
        let _ = f.output(b"d".to_vec());
        assert_eq!(local.take(), vec![live("a"), live("b"), live("c"), live("d")]);
        assert_eq!(remote.take(), vec![replay("abc"), live("d")]);
    }

    #[test]
    fn the_ring_of_a_viewer_that_left_reaches_nobody() {
        let (mut f, local) = with(ViewerId::Local);
        f.attach(REMOTE, Box::new(Probe::default()), 2);
        assert!(!f.detach(REMOTE), "the window still watches");
        let _ = f.output(b"ring".to_vec());
        let _ = f.subscribed(2);
        let _ = f.output(b"x".to_vec());
        assert_eq!(local.take(), vec![live("x")]);
    }

    #[test]
    fn two_viewers_that_arrive_together_each_get_their_own_ring() {
        let (a, b) = (Probe::default(), Probe::default());
        let mut f = Fanout::default();
        f.attach(ViewerId::Remote(1), Box::new(a.clone()), 1);
        f.attach(ViewerId::Remote(2), Box::new(b.clone()), 2);
        let _ = f.output(b"r1".to_vec());
        let _ = f.subscribed(1);
        let _ = f.output(b"x".to_vec());
        let _ = f.output(b"r1x".to_vec());
        let _ = f.subscribed(2);
        let _ = f.output(b"y".to_vec());
        assert_eq!(a.take(), vec![replay("r1"), live("x"), live("y")]);
        assert_eq!(b.take(), vec![replay("r1x"), live("y")]);
    }

    #[test]
    fn a_query_is_answered_exactly_once() {
        // The window answers while it is there.
        let (mut f, _local) = with(ViewerId::Local);
        assert_eq!(f.output(Q.into()), none());
        // With a remote viewer beside it, still only the window.
        f.attach(REMOTE, Box::new(Probe::default()), 2);
        let _ = f.output(b"ring".to_vec());
        let _ = f.subscribed(2);
        assert_eq!(f.output(Q.into()), none());
        // Only the remote viewer is left, so the dock answers, also when the
        // query is split over two frames.
        assert!(!f.detach(ViewerId::Local));
        assert_eq!(f.output(Q.into()), answer(1));
        assert_eq!(f.output(b"x\x1b[".to_vec()), none());
        assert_eq!(f.output(b"6n".to_vec()), answer(1));
    }

    #[test]
    fn a_query_the_dock_answered_is_not_replayed_to_the_window() {
        let (mut f, _remote) = with(REMOTE);
        assert_eq!(f.output(Q.into()), answer(1));
        let local = Probe::default();
        f.attach(ViewerId::Local, Box::new(local.clone()), 2);
        // Still before the ring, so the dock answers this one too.
        let _ = f.output(Q.into());
        assert_eq!(f.output(format!("a{Q}{Q}b").into_bytes()), answer(1));
        let _ = f.subscribed(2);
        assert_eq!(local.take(), vec![replay("ab")]);
        assert_eq!(f.output(Q.into()), none(), "the window answers now");
    }

    #[test]
    fn without_remote_viewers_a_replayed_query_stays() {
        let (mut f, _old) = with(ViewerId::Local);
        let new = Probe::default();
        f.attach(ViewerId::Local, Box::new(new.clone()), 2);
        let _ = f.output(Q.into());
        assert_eq!(f.output(format!("a{Q}").into_bytes()), none());
        let _ = f.subscribed(2);
        assert_eq!(new.take(), vec![replay(&format!("a{Q}"))]);
    }

    #[test]
    fn the_subscription_ends_with_the_last_viewer() {
        let (mut f, local) = with(ViewerId::Local);
        f.attach(REMOTE, Box::new(Probe::default()), 2);
        let _ = f.output(b"ring".to_vec());
        let _ = f.subscribed(2);
        *local.gone.lock().unwrap() = true;
        assert_eq!(f.output(b"x".to_vec()), none(), "the remote viewer still watches");
        assert!(f.detach(REMOTE));
        assert!(!f.detach(REMOTE), "only once");
    }

    #[test]
    fn a_refused_request_is_forgotten() {
        let (mut f, local) = with(ViewerId::Local);
        f.attach(REMOTE, Box::new(Probe::default()), 2);
        assert!(f.awaits(2));
        let _ = f.output(b"x".to_vec());
        assert_eq!(f.refused(2), none());
        assert!(!f.awaits(2));
        let _ = f.output(b"y".to_vec());
        assert_eq!(local.take(), vec![live("x"), live("y")]);
    }
}
