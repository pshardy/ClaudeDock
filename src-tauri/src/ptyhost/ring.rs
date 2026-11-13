// The replay ring: the most recent output of one terminal, kept by the PTY host.
//
// A viewer that attaches late gets this ring first, then live output. That
// covers a viewport reload, a terminal first selected long after it started,
// and a UI process that restarted for an upgrade. This file is compiled into
// both the UI and the PTY host (see `proto.rs` for why), so it uses only std.

use std::collections::VecDeque;

/// Replay ring capacity per terminal. This is all the history a terminal has
/// when a viewer first attaches, because the viewport builds its xterm.js only
/// when the terminal is first selected. Real terminal output carries colour
/// escapes, so 256 KB was only a few hundred lines, far short of the pane's own
/// scrollback.
pub const RING_CAP: usize = 4 * 1024 * 1024;

/// How far into the ring to look for a `\n` after an overflow trim, so a replay
/// rarely starts in the middle of a line or an escape sequence.
const TRIM_SCAN: usize = 4 * 1024;

/// A bounded byte ring of terminal output, oldest bytes dropped first.
pub struct RingBuf {
    buf: VecDeque<u8>,
}

impl RingBuf {
    pub fn new() -> Self {
        RingBuf { buf: VecDeque::new() }
    }

    pub fn append(&mut self, chunk: &[u8]) {
        if chunk.len() >= RING_CAP {
            self.buf.clear();
            self.buf.extend(&chunk[chunk.len() - RING_CAP..]);
            self.trim_to_line();
            return;
        }
        self.buf.extend(chunk);
        if self.buf.len() > RING_CAP {
            let excess = self.buf.len() - RING_CAP;
            self.buf.drain(..excess);
            self.trim_to_line();
        }
    }

    /// Drops the partial first line, so a replay starts at a line boundary.
    /// The scan is bounded: if no newline appears within `TRIM_SCAN`, the ring
    /// is kept as it is, because a start in mid-sequence corrects itself once
    /// the program redraws.
    fn trim_to_line(&mut self) {
        if let Some(pos) = self.buf.iter().take(TRIM_SCAN).position(|&b| b == b'\n') {
            self.buf.drain(..=pos);
        }
    }

    pub fn snapshot(&self) -> Vec<u8> {
        self.buf.iter().copied().collect()
    }
}

impl Default for RingBuf {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_keeps_everything_under_cap() {
        let mut r = RingBuf::new();
        r.append(b"hello\nworld\n");
        assert_eq!(r.snapshot(), b"hello\nworld\n");
    }

    #[test]
    fn ring_overflow_trims_the_front_to_a_line_boundary() {
        let mut r = RingBuf::new();
        // After the overflow drain, line1's newline sits within TRIM_SCAN of
        // the new front, so the rest of line1 is dropped too and the replay
        // starts cleanly at line2.
        let line1 = [b"a".repeat(2000), b"\n".to_vec()].concat();
        let line2 = [b"b".repeat(RING_CAP - 1000), b"\n".to_vec()].concat();
        r.append(&line1);
        r.append(&line2);
        let snap = r.snapshot();
        assert!(snap.len() <= RING_CAP);
        assert_eq!(snap.first(), Some(&b'b'), "must start at the line2 boundary");
        assert!(snap.ends_with(b"\n"));
    }

    #[test]
    fn ring_giant_single_chunk_keeps_only_the_tail() {
        let mut r = RingBuf::new();
        let mut giant = b"x".repeat(RING_CAP * 2);
        giant.extend_from_slice(b"\nfinal\n");
        r.append(&giant);
        let snap = r.snapshot();
        assert!(snap.len() <= RING_CAP);
        assert!(snap.ends_with(b"final\n"));
    }

    #[test]
    fn ring_without_a_nearby_newline_keeps_the_mid_line_cut() {
        // No newline within TRIM_SCAN: the trim gives up rather than scanning
        // the whole ring.
        let mut r = RingBuf::new();
        r.append(&b"y".repeat(RING_CAP + 100));
        assert_eq!(r.snapshot().len(), RING_CAP);
    }
}
