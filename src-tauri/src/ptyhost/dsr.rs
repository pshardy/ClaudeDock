// Cursor-position queries (`ESC[6n`, Device Status Report) on a ConPTY with no
// terminal emulator attached.
//
// portable-pty 0.9 creates every ConPTY with PSEUDOCONSOLE_INHERIT_CURSOR, so
// conhost's first act is to emit `ESC[6n` and block every console client until
// the hosting terminal replies `ESC[<row>;<col>R`. There is no timeout. When
// xterm.js is attached it answers the query itself. When nothing is attached
// (the hidden usage-refresh session, a dock terminal nobody has selected yet,
// or any dock terminal while the UI process restarts), the PTY's reader must
// answer, or the shell never boots.
//
// This file is compiled into both the UI and the PTY host (see
// `ptyhost/proto.rs` for why), so it uses only std.

/// The query conhost (and some TUIs) send to ask where the cursor is.
pub const DSR_QUERY: &[u8] = b"\x1b[6n";

/// The reply sent for every query when no terminal emulator is attached. The
/// position is a white lie: nothing lays out against it.
pub const DSR_ANSWER: &[u8] = b"\x1b[1;1R";

/// Finds `ESC[6n` in a byte stream, robust to the sequence landing split across
/// reads: the last few bytes of each chunk are carried into the next scan. Kept
/// pure for tests.
#[derive(Default)]
pub struct DsrScanner {
    carry: Vec<u8>,
}

impl DsrScanner {
    /// How many complete queries this chunk (plus any carried prefix) contains.
    pub fn scan(&mut self, chunk: &[u8]) -> usize {
        self.carry.extend_from_slice(chunk);
        let count = self
            .carry
            .windows(DSR_QUERY.len())
            .filter(|w| *w == DSR_QUERY)
            .count();
        // Keep only what could be an incomplete query (a strict prefix); a kept
        // suffix of a *completed* match can't re-match — it has no ESC.
        let keep = self.carry.len().min(DSR_QUERY.len() - 1);
        self.carry.drain(..self.carry.len() - keep);
        count
    }

    /// Forget any carried partial query. Called when a terminal emulator takes
    /// over answering, so a prefix seen before it attached is not completed and
    /// answered a second time later.
    pub fn reset(&mut self) {
        self.carry.clear();
    }
}

/// `chunk` with every complete `ESC[6n` removed. A dock terminal stores its
/// output in a replay ring that xterm.js reads on first attach; a query the
/// reader already answered must not be in that replay, or xterm.js answers it
/// again and the reply arrives in the shell as typed input. A query split
/// across two reads is not removed, which is rare and only costs one stray
/// reply.
pub fn strip_queries(chunk: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(chunk.len());
    let mut i = 0;
    while i < chunk.len() {
        if chunk[i..].starts_with(DSR_QUERY) {
            i += DSR_QUERY.len();
        } else {
            out.push(chunk[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsr_scanner_finds_queries_even_split_across_reads() {
        let mut s = DsrScanner::default();
        // Whole query in one chunk, embedded in other output.
        assert_eq!(s.scan(b"boot noise \x1b[6n more"), 1);
        // Split at every possible boundary — conhost's query is tiny and reads
        // are arbitrary, so this WILL happen.
        assert_eq!(s.scan(b"\x1b"), 0);
        assert_eq!(s.scan(b"[6"), 0);
        assert_eq!(s.scan(b"n"), 1);
        // Two queries in one chunk.
        assert_eq!(s.scan(b"\x1b[6n\x1b[6n"), 2);
        // A counted query is never re-counted from the carried suffix.
        assert_eq!(s.scan(b"tail with no query"), 0);
        // The bare tokens without ESC never match.
        assert_eq!(s.scan(b"[6n [6n 6n"), 0);
    }

    #[test]
    fn reset_drops_a_carried_partial_query() {
        let mut s = DsrScanner::default();
        assert_eq!(s.scan(b"\x1b[6"), 0);
        s.reset();
        assert_eq!(s.scan(b"n"), 0);
    }

    #[test]
    fn strip_queries_removes_only_complete_queries() {
        assert_eq!(strip_queries(b"a\x1b[6nb\x1b[6n"), b"ab");
        assert_eq!(strip_queries(b"\x1b[6"), b"\x1b[6");
        assert_eq!(strip_queries(b"\x1b[1;1R plain"), b"\x1b[1;1R plain");
        assert_eq!(strip_queries(b""), b"");
    }
}
