// The wire protocol between Claude Dock's UI process and its PTY host.
//
// The PTY host (`claude-dock-pty-host.exe`) owns the dock's ConPTY shells, so
// they keep running while the UI process restarts for an upgrade. The UI talks
// to it over the named pipe that `pipe_name` returns. This file is compiled into
// both programs: the UI includes it as `ptyhost::proto`, and the host includes
// it with `#[path]`, because the host is not linked against the Tauri lib.
// It may use only std, serde and serde_json for that reason.
//
// Compatibility rule. A host keeps running across many UI upgrades, so a newer
// UI must always be able to drive an older host. Changes to this protocol are
// therefore additive only: a new op, a new reply, or a new optional field. Both
// sides ignore unknown fields, and a host answers an unknown op with `Error`.
// A change that an older peer would misread needs a new `PROTOCOL` number, and
// the UI must keep the client code for every number a running host may still
// speak.
//
// Framing. Every message is one frame: a 4-byte little-endian body length, a
// 1-byte kind, then the body. Kind `KIND_JSON` carries one JSON object (`ToHost`
// or `FromHost`). Kinds `KIND_OUTPUT` and `KIND_INPUT` carry terminal bytes: a
// 2-byte little-endian id length, the terminal id in UTF-8, then the raw bytes.
// Terminal output is binary and large, so it does not go through JSON.

use std::io::{self, Read, Write};

/// The protocol version this build speaks. See the compatibility rule above.
pub const PROTOCOL: u32 = 1;

/// Frame kind of a JSON control message.
pub const KIND_JSON: u8 = 0;
/// Frame kind of terminal output, from the host to the UI.
pub const KIND_OUTPUT: u8 = 1;
/// Frame kind of terminal input, from the UI to the host.
pub const KIND_INPUT: u8 = 2;

/// The largest frame body either side accepts. A terminal's whole replay ring
/// is 4 MB and is sent as one frame, so this leaves ample room. A larger length
/// means the stream is corrupt, and the connection is dropped.
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

/// The start of every PTY host pipe name, without the build id. A debug build
/// uses its own prefix, so a debug UI never attaches to the release build's
/// hosts. The UI finds running hosts by listing `\\.\pipe\` for this prefix.
pub const PIPE_PREFIX: &str = if cfg!(debug_assertions) {
    "claude-dock-dev-pty-"
} else {
    "claude-dock-pty-"
};

/// The full pipe name of the host with build id `build`.
pub fn pipe_name(build: &str) -> String {
    format!(r"\\.\pipe\{PIPE_PREFIX}{build}")
}

/// The build id of the host compiled into this build. `build.rs` computes it
/// from the host's source files and Cargo.lock, so any change to the host gives
/// a new id, a new pipe name and a separate host process. An unchanged host
/// keeps its id across UI upgrades, and a new UI reuses the running host.
pub const BUILD_ID: &str = env!("CLAUDEDOCK_PTY_HOST_BUILD_ID");

/// One message from the UI to the host. `req` is chosen by the UI and echoed in
/// the reply, so replies can be paired with requests on one connection.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ToHost {
    /// The first message on every connection. Answered by `HelloOk`.
    Hello { req: u64, protocol: u32 },
    /// Start a program in a new pseudo-terminal. The host uses `env` as the
    /// program's whole environment and adds nothing, so all environment policy
    /// stays in the UI. Answered by `Spawned` or `Error`.
    Spawn {
        req: u64,
        /// The terminal id, chosen by the UI. It must not already exist.
        id: String,
        program: String,
        #[serde(default)]
        args: Vec<String>,
        cwd: String,
        env: Vec<(String, String)>,
        rows: u16,
        cols: u16,
        /// Stored with the terminal and returned by `List`. The host never
        /// reads it.
        #[serde(default)]
        meta: serde_json::Value,
    },
    /// List every terminal the host holds, exited ones included. Answered by
    /// `Listed`.
    List { req: u64 },
    /// Stream a terminal's output to this connection: first the replay ring as
    /// one output frame, then `Subscribed`, then live output. Subscribing again
    /// sends the ring again. While a terminal has no subscriber, the host
    /// answers its cursor-position queries itself.
    Subscribe { req: u64, id: String },
    /// Stop streaming a terminal's output to this connection.
    Unsubscribe { id: String },
    Resize { id: String, rows: u16, cols: u16 },
    /// Replace the terminal's stored `meta`.
    SetMeta { id: String, meta: serde_json::Value },
    /// End the terminal's program and forget the terminal. Answered by `Closed`
    /// or `Error`.
    Close { req: u64, id: String },
    /// Close every terminal and exit the host.
    Shutdown,
}

/// One message from the host to the UI.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FromHost {
    HelloOk { req: u64, protocol: u32, build: String, pid: u32 },
    Spawned { req: u64, id: String, shell_pid: u32 },
    Listed { req: u64, terminals: Vec<TermEntry> },
    Subscribed { req: u64, id: String },
    Closed { req: u64, id: String },
    /// A request failed. `req` is 0 when the request could not be parsed.
    Error { req: u64, message: String },
    /// A terminal's program exited. Sent to every connection. The terminal
    /// stays listed, with `alive` false, until it is closed.
    Exited { id: String, code: u32 },
}

/// One terminal, as `List` reports it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TermEntry {
    pub id: String,
    pub shell_pid: u32,
    pub alive: bool,
    #[serde(default)]
    pub exit_code: Option<u32>,
    #[serde(default)]
    pub meta: serde_json::Value,
}

/// One decoded frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    /// A JSON control message, not yet parsed into `ToHost` or `FromHost`.
    Json(Vec<u8>),
    Output { id: String, data: Vec<u8> },
    Input { id: String, data: Vec<u8> },
}

/// Encodes a frame, header included, ready to write to the pipe.
pub fn encode(frame: &Frame) -> Vec<u8> {
    match frame {
        Frame::Json(body) => with_header(KIND_JSON, body.len(), |out| out.extend_from_slice(body)),
        Frame::Output { id, data } => encode_bytes(KIND_OUTPUT, id, data),
        Frame::Input { id, data } => encode_bytes(KIND_INPUT, id, data),
    }
}

/// Encodes a JSON control message as a frame.
pub fn encode_json<T: serde::Serialize>(msg: &T) -> Vec<u8> {
    let body = serde_json::to_vec(msg).unwrap_or_default();
    encode(&Frame::Json(body))
}

fn encode_bytes(kind: u8, id: &str, data: &[u8]) -> Vec<u8> {
    let id = id.as_bytes();
    let id_len = id.len().min(u16::MAX as usize);
    with_header(kind, 2 + id_len + data.len(), |out| {
        out.extend_from_slice(&(id_len as u16).to_le_bytes());
        out.extend_from_slice(&id[..id_len]);
        out.extend_from_slice(data);
    })
}

fn with_header(kind: u8, body_len: usize, fill: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + body_len);
    out.extend_from_slice(&(body_len as u32).to_le_bytes());
    out.push(kind);
    fill(&mut out);
    out
}

/// Splits a frame's 5-byte header into the body length and the kind. Fails
/// when the length is over `MAX_FRAME`.
pub fn parse_header(header: [u8; 5]) -> io::Result<(usize, u8)> {
    let len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame of {len} bytes is over the {MAX_FRAME}-byte limit"),
        ));
    }
    Ok((len, header[4]))
}

/// Builds a frame from its kind and body. Fails on an unknown kind or a body
/// too short for its terminal id.
pub fn decode_body(kind: u8, body: Vec<u8>) -> io::Result<Frame> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_string());
    match kind {
        KIND_JSON => Ok(Frame::Json(body)),
        KIND_OUTPUT | KIND_INPUT => {
            if body.len() < 2 {
                return Err(bad("byte frame shorter than its id length"));
            }
            let id_len = u16::from_le_bytes([body[0], body[1]]) as usize;
            if body.len() < 2 + id_len {
                return Err(bad("byte frame shorter than its id"));
            }
            let id = String::from_utf8(body[2..2 + id_len].to_vec())
                .map_err(|_| bad("terminal id is not UTF-8"))?;
            let data = body[2 + id_len..].to_vec();
            Ok(if kind == KIND_OUTPUT {
                Frame::Output { id, data }
            } else {
                Frame::Input { id, data }
            })
        }
        other => Err(bad(&format!("unknown frame kind {other}"))),
    }
}

/// Reads one frame from a blocking reader. Used by tests. The host and the UI
/// read with tokio and call `parse_header` and `decode_body` directly.
pub fn read_frame(r: &mut impl Read) -> io::Result<Frame> {
    let mut header = [0u8; 5];
    r.read_exact(&mut header)?;
    let (len, kind) = parse_header(header)?;
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    decode_body(kind, body)
}

/// Writes one frame to a blocking writer. Used by tests.
pub fn write_frame(w: &mut impl Write, frame: &Frame) -> io::Result<()> {
    w.write_all(&encode(frame))?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(frame: Frame) -> Frame {
        let bytes = encode(&frame);
        read_frame(&mut bytes.as_slice()).unwrap()
    }

    #[test]
    fn byte_frames_round_trip_with_their_id() {
        let out = Frame::Output { id: "t1-0".into(), data: b"\x1b[31mred\r\n".to_vec() };
        assert_eq!(round_trip(out.clone()), out);
        let inp = Frame::Input { id: "t2-1".into(), data: vec![] };
        assert_eq!(round_trip(inp.clone()), inp);
    }

    #[test]
    fn json_frames_round_trip_both_message_types() {
        let msg = ToHost::Spawn {
            req: 7,
            id: "t1-0".into(),
            program: "pwsh.exe".into(),
            args: vec![],
            cwd: r"D:\Dev".into(),
            env: vec![("A".into(), "1".into())],
            rows: 30,
            cols: 120,
            meta: serde_json::json!({"title": "Dev"}),
        };
        let Frame::Json(body) = round_trip(Frame::Json(serde_json::to_vec(&msg).unwrap())) else {
            panic!("not a JSON frame");
        };
        assert_eq!(serde_json::from_slice::<ToHost>(&body).unwrap(), msg);

        let reply = FromHost::Exited { id: "t1-0".into(), code: 3 };
        let back: FromHost = serde_json::from_slice(&serde_json::to_vec(&reply).unwrap()).unwrap();
        assert_eq!(back, reply);
    }

    #[test]
    fn unknown_fields_are_ignored_so_newer_peers_still_parse() {
        let line = br#"{"op":"resize","id":"t1","rows":40,"cols":100,"added_later":true}"#;
        let msg: ToHost = serde_json::from_slice(line).unwrap();
        assert_eq!(msg, ToHost::Resize { id: "t1".into(), rows: 40, cols: 100 });
        let entry = br#"{"id":"t1","shell_pid":5,"alive":true}"#;
        let e: TermEntry = serde_json::from_slice(entry).unwrap();
        assert_eq!(e.exit_code, None);
        assert!(e.meta.is_null());
    }

    #[test]
    fn oversized_and_malformed_frames_are_rejected() {
        let mut header = [0u8; 5];
        header[..4].copy_from_slice(&((MAX_FRAME as u32) + 1).to_le_bytes());
        assert!(parse_header(header).is_err());
        assert!(decode_body(9, vec![]).is_err());
        assert!(decode_body(KIND_OUTPUT, vec![5, 0, b'a']).is_err());
    }

    #[test]
    fn pipe_name_uses_the_build_prefix() {
        let name = pipe_name("abc");
        assert!(name.starts_with(r"\\.\pipe\claude-dock-"));
        assert!(name.ends_with("-pty-abc"));
    }
}
