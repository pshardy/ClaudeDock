// The messages between two docks.
//
// Framing is the same as between the dock and its PTY host (`ptyhost::proto`):
// JSON messages, and binary frames for terminal output and input. The
// connection starts with `MAGIC`, which the bridge writes. Everything before
// it is skipped, because the other PC's shell may print something first.
//
// Compatibility. The docks on two PCs are not upgraded at the same moment.
// Changes only add messages and optional fields. Each side ignores fields it
// does not know, and lists in `features` what it supports. Before a dock uses
// something that was added later, it checks that the other side lists it. A
// change that an older dock would misread needs a new `PROTOCOL`.

use crate::ptyhost::proto::{self, Frame};
use crate::term::size::Grid;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt};

pub const PROTOCOL: u32 = 1;

/// The first bytes of the connection. src/bin/claude-dock-remote.rs repeats it.
pub const MAGIC: &[u8] = b"\nCLAUDE-DOCK-REMOTE\n";

/// How much may come before `MAGIC` until the dock gives up.
pub const MAX_PREAMBLE: usize = 64 * 1024;

/// The largest piece of input sent as one frame. A longer paste is split, so
/// that it never meets `MAX_REQUEST` or counts as silence on a slow connection.
pub const MAX_INPUT: usize = 32 * 1024;

/// The largest frame the serving dock accepts.
pub const MAX_REQUEST: usize = 1024 * 1024;

/// How often each side sends `Ping`, and how long it waits for the next
/// frame before it takes the connection for dead.
pub const PING_EVERY: std::time::Duration = std::time::Duration::from_secs(5);
pub const DEAD_AFTER: std::time::Duration = std::time::Duration::from_secs(20);

/// From the dock that shows a terminal to the dock that has it. Keystrokes go
/// as `Frame::Input`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// The first message. Answered by `Report::Hello`.
    Hello {
        protocol: u32,
        #[serde(default)]
        features: Vec<String>,
    },
    Ping,
    /// Stream a terminal's output: `Report::Replay`, then output frames. The
    /// size comes with it, so the terminal is resized before the replay. The
    /// other requests about a terminal, and input for it, count only between
    /// `Attach` and `Detach`.
    Attach { id: String, rows: u16, cols: u16, reason: Opened },
    Detach { id: String },
    /// The room that the viewer has for this terminal.
    Resize { id: String, rows: u16, cols: u16 },
    /// The user works with this terminal in the viewer now, so the viewer
    /// decides its size.
    Used { id: String },
}

/// Why a viewer attaches a terminal, which says whether it decides the size.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Opened {
    /// The user opened it, so the viewer decides.
    ByUser,
    /// The connection was down. The viewer decided before, and does again if
    /// nobody used the terminal in the meantime.
    AgainAsOwner,
    /// The connection was down, and another viewer decided.
    Again,
}

/// From the dock that has the terminals. Output goes as `Frame::Output`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Report {
    Hello {
        protocol: u32,
        /// The PC's name.
        name: String,
        #[serde(default)]
        features: Vec<String>,
    },
    Ping,
    /// All terminals, sent at the start and after each change.
    Terminals { terminals: Vec<RemoteTerm> },
    /// The next output frames of this terminal start from its replay ring, so
    /// the viewer clears what it has.
    Replay { id: String },
}

/// One terminal of another PC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteTerm {
    pub id: String,
    pub title: String,
    /// The folder on that PC. Only for display: a path from another PC is never
    /// opened here.
    pub cwd: String,
    pub alive: bool,
    #[serde(default)]
    pub exit_code: Option<u32>,
    pub created_at: i64,
    /// The rows and columns to show it at, while another viewer decides.
    #[serde(default)]
    pub imposed_size: Option<Grid>,
}

/// A message as a frame.
pub fn encode<T: Serialize>(msg: &T) -> Vec<u8> {
    proto::encode_json(msg)
}

/// Reads one frame whose body has at most `max` bytes.
pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R, max: usize) -> std::io::Result<Frame> {
    let mut header = [0u8; 5];
    r.read_exact(&mut header).await?;
    let (len, kind) = proto::parse_header(header)?;
    if len > max {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("frame of {len} bytes is over the {max}-byte limit"),
        ));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    proto::decode_body(kind, body)
}

/// Finds `MAGIC` in a stream that is read piece by piece.
#[derive(Default)]
pub struct Preamble {
    matched: usize,
    seen: usize,
}

impl Preamble {
    /// Takes one byte. Returns true once `MAGIC` is complete.
    pub fn push(&mut self, b: u8) -> bool {
        self.seen += 1;
        // `MAGIC` starts with a newline, which appears again only at its end,
        // so after a mismatch only this byte can start a new match.
        self.matched = if b == MAGIC[self.matched] {
            self.matched + 1
        } else {
            usize::from(b == MAGIC[0])
        };
        self.matched == MAGIC.len()
    }

    pub fn too_long(&self) -> bool {
        self.seen > MAX_PREAMBLE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found_at(bytes: &[u8]) -> Option<usize> {
        let mut p = Preamble::default();
        bytes.iter().position(|b| p.push(*b))
    }

    #[test]
    fn the_preamble_ends_at_the_magic_whatever_the_shell_printed() {
        let end = MAGIC.len() - 1;
        assert_eq!(found_at(MAGIC), Some(end));
        for noise in ["Welcome\r\n", "\n\n", "\nCLAUDE-DOCK", "\nCLAUDE-DOCK-REMOTE\r\n"] {
            let mut all = noise.as_bytes().to_vec();
            all.extend_from_slice(MAGIC);
            assert_eq!(found_at(&all), Some(noise.len() + end), "{noise:?}");
        }
        assert_eq!(found_at(b"nothing here\n"), None);
    }

    #[test]
    fn messages_from_a_newer_dock_still_parse() {
        let hello = br#"{"op":"hello","protocol":1,"name":"Desk","features":["x"],"later":1}"#;
        assert!(matches!(serde_json::from_slice::<Report>(hello), Ok(Report::Hello { protocol: 1, .. })));
        let term = br#"{"id":"t","title":"a","cwd":"c","alive":true,"created_at":1,"later":[]}"#;
        assert_eq!(serde_json::from_slice::<RemoteTerm>(term).unwrap().imposed_size, None);
    }
}
