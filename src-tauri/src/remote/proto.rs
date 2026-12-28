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

use crate::jobs::Job;
use crate::media::MediaItem;
use crate::ptyhost::proto::{self, Frame};
use crate::term::size::Grid;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt};

pub const PROTOCOL: u32 = 1;

/// The dock carries out `Action::Control`.
pub const FEATURE_CONTROL: &str = "control";

/// The dock carries out `Action::Load`.
pub const FEATURE_LOAD: &str = "load";

/// The dock carries out `Action::Image`.
pub const FEATURE_IMAGE: &str = "image";

/// The dock sends `Report::Media` and carries out `Action::Media`.
pub const FEATURE_MEDIA: &str = "media";

/// What this dock lists in its `Hello`.
pub fn features() -> Vec<String> {
    [FEATURE_CONTROL, FEATURE_LOAD, FEATURE_IMAGE, FEATURE_MEDIA].map(str::to_string).to_vec()
}

/// The first bytes of the connection. src/bin/claude-dock-remote.rs repeats it.
pub const MAGIC: &[u8] = b"\nCLAUDE-DOCK-REMOTE\n";

/// How much may come before `MAGIC` until the dock gives up.
pub const MAX_PREAMBLE: usize = 64 * 1024;

/// The largest piece of input sent as one frame. A longer paste is split, so
/// that it never meets `MAX_REQUEST` or counts as silence on a slow connection.
pub const MAX_INPUT: usize = 32 * 1024;

/// The largest frame the serving dock accepts.
pub const MAX_REQUEST: usize = 1024 * 1024;

/// The largest JSON message that the viewing dock accepts. Terminal output has
/// the larger limit of `ptyhost::proto`.
pub const MAX_REPORT: usize = 4 * 1024 * 1024;

/// What the viewing dock takes from a list at most. A faulty or hostile dock
/// must not fill the memory here.
pub const MAX_TERMINALS: usize = 300;
pub const MAX_SESSIONS: usize = 1000;
pub const MAX_FOLDERS: usize = 500;
pub const MAX_JOBS: usize = 500;
const MAX_CARDS: usize = 16;

/// The largest size, as rows and columns, at which a terminal is shown for
/// another viewer. The window reserves memory for every cell.
const MAX_GRID: Grid = (500, 1000);

const MAX_NAME: usize = 40;
const MAX_TEXT: usize = 4000;

/// Whether `id` can name a session or a terminal of another PC. It becomes part
/// of view keys, notification links and log lines.
pub fn is_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// `text` from another PC with at most `max` characters, without control
/// characters. Line breaks and tabs become spaces.
pub fn clean(text: &str, max: usize) -> String {
    text.chars()
        .map(|c| if matches!(c, '\n' | '\t') { ' ' } else { c })
        .filter(|c| !c.is_control())
        .take(max)
        .collect()
}

/// `clean` for the name that a PC reports.
pub fn clean_name(name: &str) -> String {
    clean(name, MAX_NAME)
}

fn clean_all<'a>(texts: impl IntoIterator<Item = &'a mut String>) {
    for text in texts {
        *text = clean(text, MAX_TEXT);
    }
}

/// `clean` for every text in a JSON value, and for the names of its fields.
pub fn clean_json(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::String(text) => *text = clean(text, MAX_TEXT),
        Value::Array(items) => items.iter_mut().for_each(clean_json),
        Value::Object(fields) => {
            *fields = std::mem::take(fields)
                .into_iter()
                .map(|(name, mut field)| {
                    clean_json(&mut field);
                    (clean(&name, MAX_NAME), field)
                })
                .collect();
        }
        _ => {}
    }
}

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
    /// What the user sees in the viewer, sent when it changes. A session in the
    /// terminal `looked_at` raises no notification, as if the user sat at this
    /// PC. The plans of the one in `shown` are asked in the terminal. That one is
    /// on screen, and another window may be in front of it.
    Looking { looked_at: Option<String>, shown: Option<String> },
    /// The viewer took care of an `Attention`. Without this, the PC notifies
    /// itself when the connection ends.
    Noticed { session: String },
    /// Something the user asks for. Answered by `Report::Did` with the same `n`.
    Do { n: u64, action: Action },
}

/// What the user can do on another PC. Each one names its session or terminal
/// by the id there, and an id that is gone never means another target. For a
/// terminal it gives an error. For a session it does nothing, because the
/// watcher, which owns the sessions, doesn't answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Action {
    /// Open a terminal in a folder of that PC. With `resume`, it continues that
    /// Claude session. Otherwise it starts what a new terminal starts there.
    Open { cwd: String, resume: Option<String> },
    Close { terminal: String },
    /// Name a session and the terminal it runs in, which share one name. An
    /// empty name goes back to the automatic one.
    Rename { session: Option<String>, terminal: Option<String>, name: String },
    Mute { sessions: Vec<String>, muted: bool },
    /// Remove a session from "Recently ended".
    Dismiss { session: String },
    /// List the folders that Claude Code was used in.
    Folders,
    /// A request of the control API (`ipc::control`), from a program on the
    /// viewer's PC. Needs `FEATURE_CONTROL`.
    Control { request: serde_json::Value },
    /// Read how busy the PC is. Needs `FEATURE_LOAD`.
    Load,
    /// One part of a PNG in base64, for the clipboard's image (see `image`).
    /// After the last one, the answer has the path of the saved file. Needs
    /// `FEATURE_IMAGE`.
    Image { first: bool, part: String, last: bool },
    /// Read a part of a file that `Report::Media` listed, from byte `offset`.
    /// Needs `FEATURE_MEDIA`.
    Media { terminal: String, item: String, offset: u64 },
}

impl Action {
    /// What the other dock must list in its `Hello` for this action. An older
    /// dock would ignore the action, and the answer would never come.
    pub fn needs(&self) -> Option<&'static str> {
        match self {
            Action::Control { .. } => Some(FEATURE_CONTROL),
            Action::Load => Some(FEATURE_LOAD),
            Action::Image { .. } => Some(FEATURE_IMAGE),
            Action::Media { .. } => Some(FEATURE_MEDIA),
            _ => None,
        }
    }
}

/// The answer to an `Action`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    /// Why it failed, in words for the user.
    #[serde(default)]
    pub error: Option<String>,
    /// The new terminal, for `Open`.
    #[serde(default)]
    pub terminal: Option<String>,
    /// For `Folders`.
    #[serde(default)]
    pub folders: Vec<crate::projects::RecentProject>,
    /// For `Control`: the reply of the control API, which can be an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<serde_json::Value>,
    /// For `Load`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load: Option<crate::load::Load>,
    /// For the last `Image`: the file's path on that PC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// For `Media`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<super::media::Part>,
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
    /// All sessions, sent at the start and after each change. `now` is this
    /// PC's clock (epoch ms), because the clocks of two PCs can differ.
    Sessions { now: i64, sessions: Vec<RemoteSession> },
    /// This PC's jobs, sent at the start and after each change. `now` is the
    /// same as in `Sessions`. `has_tool` is `jobs::Own::has_tool`, or `None` from
    /// an older dock.
    Jobs {
        now: i64,
        jobs: Vec<Job>,
        #[serde(default)]
        has_tool: Option<bool>,
    },
    /// New images and videos of the session in a terminal that the viewer has
    /// open. With `reset`, they replace the ones before, because the terminal has
    /// just been attached, or has another session now. The paths are empty, and
    /// the ids are `media::public_id`.
    Media { terminal: String, session_id: String, items: Vec<MediaItem>, reset: bool },
    Did { n: u64, outcome: Outcome },
    /// A session needs the user, or finished while nobody was looking. It goes
    /// to one dock, which notifies in place of this PC. Answered by `Noticed`.
    Attention { session: String, needs_you: bool },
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
    /// Whether it was opened to run Claude. A dock from before 2026-12-28
    /// doesn't say, and nearly all of its terminals are.
    #[serde(default = "yes")]
    pub for_claude: bool,
}

fn yes() -> bool {
    true
}

/// One Claude session of another PC. The fields mean the same as in
/// `watcher::SessionSnapshot`. Window handles and process ids are left out,
/// because they mean nothing on another PC. Folders are only for display.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteSession {
    pub id: String,
    /// The terminal it runs in. Without one, it can be seen but not used.
    #[serde(default)]
    pub terminal: Option<String>,
    pub cwd: String,
    #[serde(default)]
    pub repo_root: Option<String>,
    #[serde(default)]
    pub worktree: Option<crate::repo::Worktree>,
    /// The repository's name, by which its sessions on several PCs are grouped.
    #[serde(default)]
    pub project: Option<String>,
    pub host: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub ai_title: Option<String>,
    #[serde(default)]
    pub custom_name: Option<String>,
    /// `watcher::Activity` in lowercase. Text, so that a value from a newer
    /// dock doesn't make the whole list unreadable.
    pub activity: String,
    #[serde(default)]
    pub activity_since: Option<i64>,
    #[serde(default)]
    pub updated_at: Option<i64>,
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub current_task: Option<String>,
    #[serde(default)]
    pub waiting_message: Option<String>,
    #[serde(default)]
    pub last_reply: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub context_pct: Option<f64>,
    #[serde(default)]
    pub status_ts: Option<i64>,
    #[serde(default)]
    pub agents: u32,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub ended_at: Option<i64>,
    #[serde(default)]
    pub end_reason: Option<String>,
}

impl RemoteTerm {
    /// Makes a terminal from another PC safe to show and store in memory.
    /// Returns false if it can't be used.
    pub fn accept(&mut self) -> bool {
        clean_all([&mut self.title, &mut self.cwd]);
        self.imposed_size =
            self.imposed_size.filter(|(r, c)| (1..=MAX_GRID.0).contains(r) && (1..=MAX_GRID.1).contains(c));
        is_id(&self.id)
    }
}

impl RemoteSession {
    /// The same as `RemoteTerm::accept`.
    pub fn accept(&mut self) -> bool {
        clean_all([&mut self.cwd, &mut self.host, &mut self.activity]);
        clean_all(
            [
                &mut self.repo_root,
                &mut self.project,
                &mut self.name,
                &mut self.ai_title,
                &mut self.custom_name,
                &mut self.current_task,
                &mut self.waiting_message,
                &mut self.last_reply,
                &mut self.model,
                &mut self.end_reason,
            ]
            .into_iter()
            .flatten(),
        );
        if let Some(w) = &mut self.worktree {
            clean_all([&mut w.root]);
            clean_all([&mut w.branch, &mut w.parent].into_iter().flatten());
        }
        // A dock from before 2026-12-28 still sends these.
        self.current_task = self.current_task.take().filter(|t| !crate::ipc::is_machine_text(t));
        self.terminal = self.terminal.take().filter(|t| is_id(t));
        is_id(&self.id)
    }

    /// Moves every time by `offset` ms, from the other PC's clock to this one's.
    pub fn shift_times(&mut self, offset: i64) {
        for t in [
            &mut self.activity_since,
            &mut self.updated_at,
            &mut self.started_at,
            &mut self.status_ts,
            &mut self.ended_at,
        ]
        .into_iter()
        .flatten()
        {
            *t = t.saturating_add(offset);
        }
    }
}

impl Job {
    /// The same as `RemoteTerm::accept`.
    pub fn accept(&mut self) -> bool {
        clean_all([&mut self.name]);
        self.state = clean(&self.state, 40);
        clean_all([&mut self.by, &mut self.card, &mut self.reason].into_iter().flatten());
        self.session_id = self.session_id.take().filter(|s| is_id(s));
        self.id.split_once('/').is_some_and(|(file, id)| is_id(file) && is_id(id))
    }
}

impl Outcome {
    /// Makes an answer from another PC safe to show.
    pub fn accept(&mut self) {
        clean_all(&mut self.error);
        clean_all(&mut self.path);
        self.terminal = self.terminal.take().filter(|t| is_id(t));
        self.folders.truncate(MAX_FOLDERS);
        for f in &mut self.folders {
            clean_all([&mut f.path, &mut f.name]);
        }
        if let Some(reply) = &mut self.reply {
            clean_json(reply);
        }
        if let Some(load) = &mut self.load {
            let percent = |v: &mut Option<f64>| *v = v.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 100.0));
            percent(&mut load.cpu);
            load.cards.truncate(MAX_CARDS);
            for card in &mut load.cards {
                card.name = clean(&card.name, 100);
                percent(&mut card.load);
            }
        }
    }
}

impl From<&crate::watcher::SessionSnapshot> for RemoteSession {
    fn from(s: &crate::watcher::SessionSnapshot) -> Self {
        RemoteSession {
            id: s.session_id.clone(),
            terminal: s.dock_terminal_id.clone(),
            cwd: s.cwd.clone(),
            repo_root: s.repo_root.clone(),
            worktree: s.worktree.clone(),
            project: s.project.clone(),
            host: s.host.clone(),
            name: s.name.clone(),
            ai_title: s.ai_title.clone(),
            custom_name: s.custom_name.clone(),
            activity: s.activity.as_str().to_string(),
            activity_since: s.activity_since,
            updated_at: s.updated_at,
            started_at: s.started_at,
            current_task: s.current_task.clone(),
            waiting_message: s.waiting_message.clone(),
            last_reply: s.last_reply.clone(),
            model: s.model.clone(),
            context_pct: s.context_pct,
            status_ts: s.status_ts,
            agents: s.agents,
            muted: s.muted,
            ended_at: s.ended_at,
            end_reason: s.end_reason.clone(),
        }
    }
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
    fn an_older_dock_does_not_say_whether_it_has_a_job_file() {
        let has_tool = |json: &str| match serde_json::from_str(json).unwrap() {
            Report::Jobs { has_tool, .. } => has_tool,
            _ => panic!("not a list of jobs"),
        };
        assert_eq!(has_tool(r#"{"op":"jobs","now":1,"jobs":[]}"#), None);
        assert_eq!(has_tool(r#"{"op":"jobs","now":1,"jobs":[],"has_tool":false}"#), Some(false));
    }

    #[test]
    fn messages_from_a_newer_dock_still_parse() {
        let hello = br#"{"op":"hello","protocol":1,"name":"Desk","features":["x"],"later":1}"#;
        assert!(matches!(serde_json::from_slice::<Report>(hello), Ok(Report::Hello { protocol: 1, .. })));
        let term = br#"{"id":"t","title":"a","cwd":"c","alive":true,"created_at":1,"later":[]}"#;
        assert_eq!(serde_json::from_slice::<RemoteTerm>(term).unwrap().imposed_size, None);
        let session = br#"{"id":"s","cwd":"c","host":"Dock","activity":"dreaming","later":1}"#;
        assert_eq!(serde_json::from_slice::<RemoteSession>(session).unwrap().activity, "dreaming");
    }

    #[test]
    fn what_another_pc_sends_is_cut_and_cleaned() {
        let long = "x".repeat(MAX_TEXT * 2);
        let mut s: RemoteSession = serde_json::from_value(serde_json::json!({
            "id": "s-1", "terminal": "a/b", "cwd": "c\u{1b}]52;c;AA\u{7}", "host": "Dock", "activity": "busy",
            "last_reply": long, "name": "two\nlines"
        }))
        .unwrap();
        assert!(s.accept());
        assert_eq!((s.cwd.as_str(), s.terminal.as_deref(), s.name.as_deref()), ("c]52;c;AA", None, Some("two lines")));
        assert_eq!(s.last_reply.unwrap().len(), MAX_TEXT);
        s.id = "a\" --takeover".into();
        s.last_reply = None;
        assert!(!s.accept());

        let mut t: RemoteTerm = serde_json::from_value(serde_json::json!({
            "id": "t1-0", "title": "a", "cwd": "c", "alive": true, "created_at": 1, "imposed_size": [65535, 65535]
        }))
        .unwrap();
        assert!(t.accept() && t.imposed_size.is_none());
        t.imposed_size = Some((50, 200));
        assert!(t.accept() && t.imposed_size.is_some());

        let mut reply = serde_json::json!({"error": {"message": "a\u{9b}b", "code\u{1b}": [1, "\u{1b}c"]}});
        clean_json(&mut reply);
        assert_eq!(reply, serde_json::json!({"error": {"message": "ab", "code": [1, "c"]}}));
    }

    #[test]
    fn times_move_to_this_pcs_clock() {
        let json = br#"{"id":"s","cwd":"c","host":"Dock","activity":"busy","activity_since":1000,"ended_at":5}"#;
        let mut s: RemoteSession = serde_json::from_slice(json).unwrap();
        s.shift_times(-10);
        assert_eq!((s.activity_since, s.ended_at, s.updated_at), (Some(990), Some(-5), None));
    }
}
