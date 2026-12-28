// What waits to be sent to one dock on another PC.
//
// Terminal output arrives from the PTY host faster than a slow connection can
// send it, and the code that delivers it must never wait. So output is queued
// here, with a limit for each terminal. A terminal that passes the limit loses
// its queued output, and once the connection has caught up, `next` asks for a
// new replay of that terminal. The viewer then shows the present state, and
// memory stays bounded.
//
// The lists of terminals, sessions and jobs each replace an older one that still
// waits, because only the newest one matters.
// They and other messages go before output, and terminals take turns, so one
// that prints a lot does not delay the others. Parts of images and videos take
// one turn together, as if they were another terminal.

use super::proto::{encode, Report};
use crate::ptyhost::proto::{self, Frame};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use tokio::sync::Notify;

/// The most output that waits for one terminal. It leaves room for a whole
/// replay ring (`ring::RING_CAP`) and as much live output after it.
const LIMIT: usize = 8 * 1024 * 1024;

/// The most parts of images and videos that wait. A dock asks for the next one
/// only after an answer, so more than this is not a dock's normal use.
const MAX_PARTS: usize = 8;

/// Stands for the parts in `Inner::turns`. No terminal has an empty id.
const PARTS_TURN: &str = "";

/// The largest piece of output sent as one frame.
const CHUNK: usize = 64 * 1024;

#[derive(Default)]
struct Pending {
    data: VecDeque<u8>,
    /// `Replay` must go out before `data`.
    clear: bool,
    /// Output was lost, so nothing is queued until the next replay.
    lost: bool,
}

#[derive(Default)]
struct Inner {
    messages: VecDeque<Vec<u8>>,
    terminals: Option<Vec<u8>>,
    sessions: Option<Vec<u8>>,
    jobs: Option<Vec<u8>>,
    parts: VecDeque<Vec<u8>>,
    output: HashMap<String, Pending>,
    /// Terminals with something to send, in the order of their turns.
    turns: VecDeque<String>,
    closed: bool,
}

impl Inner {
    fn give_turn(&mut self, id: &str) {
        if !self.turns.iter().any(|t| t == id) {
            self.turns.push_back(id.to_string());
        }
    }
}

/// What to do next for the connection.
#[derive(Debug, PartialEq)]
pub enum Next {
    /// Send these bytes.
    Send(Vec<u8>),
    /// Attach this terminal again, because some of its output was dropped.
    Resync(String),
}

#[derive(Default)]
pub struct OutQueue {
    inner: Mutex<Inner>,
    wake: Notify,
}

impl OutQueue {
    /// Changes the queue and wakes the sender. Returns false once closed.
    fn change(&self, f: impl FnOnce(&mut Inner)) -> bool {
        {
            let mut q = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if q.closed {
                return false;
            }
            f(&mut q);
        }
        self.wake.notify_one();
        true
    }

    pub fn message(&self, msg: &Report) {
        let bytes = encode(msg);
        self.change(|q| q.messages.push_back(bytes));
    }

    /// Queues the list of terminals, in place of one that still waits.
    pub fn terminals(&self, msg: &Report) {
        let bytes = encode(msg);
        self.change(|q| q.terminals = Some(bytes));
    }

    /// Queues the list of sessions, in place of one that still waits.
    pub fn sessions(&self, msg: &Report) {
        let bytes = encode(msg);
        self.change(|q| q.sessions = Some(bytes));
    }

    /// Queues the list of jobs, in place of one that still waits.
    pub fn jobs(&self, msg: &Report) {
        let bytes = encode(msg);
        self.change(|q| q.jobs = Some(bytes));
    }

    /// Queues an answer with a part of an image or a video. Returns false if too
    /// many wait already.
    pub fn part(&self, msg: &Report) -> bool {
        let bytes = encode(msg);
        let mut taken = false;
        self.change(|q| {
            taken = q.parts.len() < MAX_PARTS;
            if taken {
                q.parts.push_back(bytes);
                q.give_turn(PARTS_TURN);
            }
        });
        taken
    }

    /// Starts a terminal's output anew.
    pub fn replay(&self, id: &str, ring: Vec<u8>) -> bool {
        self.change(|q| {
            q.output.insert(id.to_string(), Pending { data: ring.into(), clear: true, lost: false });
            q.give_turn(id);
        })
    }

    /// Queues live output. Output of a terminal without a replay is ignored.
    pub fn output(&self, id: &str, data: &[u8]) -> bool {
        self.change(|q| {
            let Some(p) = q.output.get_mut(id).filter(|p| !p.lost) else {
                return;
            };
            if p.data.len() + data.len() > LIMIT {
                *p = Pending { lost: true, ..Default::default() };
            } else {
                p.data.extend(data);
            }
            q.give_turn(id);
        })
    }

    /// Drops what waits for a terminal that the viewer no longer shows.
    pub fn forget(&self, id: &str) {
        self.change(|q| {
            q.output.remove(id);
            q.turns.retain(|t| t != id);
        });
    }

    /// Ends the queue. `next` then returns `None`.
    pub fn close(&self) {
        self.change(|q| *q = Inner { closed: true, ..Default::default() });
    }

    /// The next step, or `None` once the queue is closed. Waits while there is
    /// nothing to do. Only one task may call this.
    pub async fn next(&self) -> Option<Next> {
        loop {
            {
                let mut q = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                if q.closed {
                    return None;
                }
                if let Some(step) = take(&mut q) {
                    return Some(step);
                }
            }
            self.wake.notified().await;
        }
    }
}

fn take(q: &mut Inner) -> Option<Next> {
    let lists = [&mut q.terminals, &mut q.sessions, &mut q.jobs];
    if let Some(bytes) = q.messages.pop_front().or_else(|| lists.into_iter().find_map(Option::take)) {
        return Some(Next::Send(bytes));
    }
    let id = q.turns.pop_front()?;
    if id == PARTS_TURN {
        let bytes = q.parts.pop_front()?;
        if !q.parts.is_empty() {
            q.turns.push_back(id);
        }
        return Some(Next::Send(bytes));
    }
    let p = q.output.get_mut(&id)?;
    if p.lost {
        return Some(Next::Resync(id));
    }
    let mut bytes = Vec::new();
    if std::mem::take(&mut p.clear) {
        bytes = encode(&Report::Replay { id: id.clone() });
    }
    let n = p.data.len().min(CHUNK);
    if n > 0 {
        let data: Vec<u8> = p.data.drain(..n).collect();
        bytes.extend(proto::encode(&Frame::Output { id: id.clone(), data }));
    }
    if p.data.is_empty() {
        // A large replay leaves a large buffer behind.
        p.data.shrink_to(CHUNK);
    } else {
        q.turns.push_back(id);
    }
    Some(Next::Send(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything the queue would send, as readable steps.
    fn drain(q: &OutQueue) -> Vec<String> {
        let mut out = Vec::new();
        let mut inner = q.inner.lock().unwrap();
        while let Some(step) = take(&mut inner) {
            match step {
                Next::Resync(id) => out.push(format!("resync {id}")),
                Next::Send(bytes) => {
                    let mut r = bytes.as_slice();
                    while !r.is_empty() {
                        out.push(match proto::read_frame(&mut r).unwrap() {
                            Frame::Output { id, data } if data.len() < 20 => {
                                format!("{id}:{}", String::from_utf8(data).unwrap())
                            }
                            Frame::Output { id, data } => format!("{id}:{} bytes", data.len()),
                            Frame::Json(b) => match serde_json::from_slice(&b).unwrap() {
                                Report::Replay { id } => format!("replay {id}"),
                                Report::Terminals { terminals } => format!("list {}", terminals.len()),
                                Report::Ping => "ping".into(),
                                other => format!("{other:?}"),
                            },
                            Frame::Input { .. } => unreachable!(),
                        });
                    }
                }
            }
        }
        out
    }

    #[test]
    fn live_output_follows_the_replay() {
        let q = OutQueue::default();
        assert!(q.output("a", b"early"), "ignored, not an error");
        q.replay("a", b"ring".to_vec());
        q.output("a", b"+1");
        assert_eq!(drain(&q), ["replay a", "a:ring+1"]);
        q.output("a", b"+2");
        assert_eq!(drain(&q), ["a:+2"]);
        q.replay("a", Vec::new());
        assert_eq!(drain(&q), ["replay a"], "an empty replay still clears the viewer");
    }

    #[test]
    fn messages_go_first_and_only_the_newest_list_is_sent() {
        let q = OutQueue::default();
        q.replay("a", b"x".to_vec());
        let term = super::super::proto::RemoteTerm {
            id: "a".into(),
            title: String::new(),
            cwd: String::new(),
            alive: true,
            exit_code: None,
            created_at: 0,
            imposed_size: None,
            for_claude: true,
        };
        q.terminals(&Report::Terminals { terminals: vec![] });
        q.terminals(&Report::Terminals { terminals: vec![term] });
        q.message(&Report::Ping);
        assert_eq!(drain(&q), ["ping", "list 1", "replay a", "a:x"]);
    }

    #[test]
    fn terminals_take_turns() {
        let q = OutQueue::default();
        q.replay("a", vec![b'.'; CHUNK + 30]);
        q.replay("b", b"hi".to_vec());
        assert_eq!(
            drain(&q),
            ["replay a", &format!("a:{CHUNK} bytes"), "replay b", "b:hi", "a:30 bytes"]
        );
    }

    #[test]
    fn parts_of_images_let_output_through() {
        let q = OutQueue::default();
        for _ in 0..MAX_PARTS {
            assert!(q.part(&Report::Ping));
        }
        assert!(!q.part(&Report::Ping));
        q.replay("a", vec![b'.'; CHUNK + 30]);
        let sent = drain(&q);
        assert_eq!(sent[..5], ["ping", "replay a", &format!("a:{CHUNK} bytes"), "ping", "a:30 bytes"]);
        assert_eq!(sent.len(), MAX_PARTS + 3);
    }

    #[test]
    fn too_much_output_is_dropped_and_asks_for_a_replay() {
        let q = OutQueue::default();
        q.replay("a", vec![b'.'; LIMIT]);
        q.output("a", b"x");
        q.output("a", b"y");
        assert_eq!(drain(&q), ["resync a"]);
        q.output("a", b"z");
        q.replay("a", b"now".to_vec());
        q.output("a", b"!");
        assert_eq!(drain(&q), ["replay a", "a:now!"]);
    }

    #[test]
    fn a_forgotten_terminal_and_a_closed_queue_send_nothing() {
        let q = OutQueue::default();
        q.replay("a", b"x".to_vec());
        q.forget("a");
        q.output("a", b"y");
        assert!(drain(&q).is_empty());
        q.close();
        assert!(!q.output("a", b"x"));
        assert_eq!(tauri::async_runtime::block_on(q.next()), None);
    }
}
