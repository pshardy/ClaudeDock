// Incremental reader for the images in one session transcript.
//
// A transcript is append-only JSONL. Claude Code stores every image the model
// sees as a content block, in one of these places:
//
// - An image the user pasted is a top-level `image` block on a `user` record.
//   The record lists the paste numbers the TUI shows as `[Image #N]` in
//   `imagePasteIds`, in block order.
// - If the user sent the message while Claude was working, it is an
//   `attachment` record of type `queued_command` instead. The content blocks
//   are in `attachment.prompt`, and the paste numbers are in
//   `attachment.imagePasteIds`.
// - An image a tool returned sits inside a `tool_result` block on a `user`
//   record. Its `tool_use_id` names the assistant `tool_use` block that asked
//   for it. For `Read`, that block's `input.file_path` is the path the TUI
//   prints as `Read(path)`.
//
// A transcript never holds video data, only text that names a video file. The
// reader therefore also scans the text of `user` and `assistant` records and of
// the user's queued messages for video file names, resolves them against the
// record's `cwd`, and reports each existing file once. A video item points at
// the original file instead of a cached copy. Records marked `isMeta` are not
// searched for file names.
//
// Image files that Claude names without reading them, for example in a list
// of files it sent to the user, are found the same way and reported as
// `MediaSource::File`. That scan reads only prompts, text blocks and the file
// list inputs of tools (see `collect_mention_strings`), so a directory listing
// or a shell command does not fill the strip. An image is shown once: a Read
// of a file already named in text adds nothing, and a name of a file Claude
// already read adds nothing either.
//
// Each item also carries `turn`, the number of messages the user had sent when
// it appeared. The strip uses it to start a new group of images at each message.
//
// The reader keeps a byte offset, so each `poll` parses only the records that
// were appended since the last one. Each image is decoded once into a cache
// file, and the frontend loads it from there.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where an image in the transcript came from. The frontend uses it to label
/// the thumbnail and to match it with text in the terminal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum MediaSource {
    /// Pasted by the user. `n` is the number the TUI shows as `[Image #N]`, or
    /// `None` when the record carries no paste number for this block.
    Paste { n: Option<u32> },
    /// Returned by the `Read` tool for `file_path`, as Claude passed it.
    Read { file_path: String },
    /// Returned by any other tool, such as an MCP screenshot tool.
    Tool { name: String },
    /// A video file named in the session's text. `file_path` is absolute.
    Video { file_path: String },
    /// An image file named in the session's text that Claude did not read
    /// first. `file_path` is absolute.
    File { file_path: String },
}

/// One image from a session transcript, already written to the cache.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaItem {
    /// `<record uuid>-<k>`, where k counts the images in that record. Stable
    /// across reads, so a re-read of the same transcript produces the same ids.
    pub id: String,
    pub session_id: String,
    /// Absolute path of the file to show: the cached image, or for a video or
    /// a named image file, the original file.
    pub path: String,
    /// The block's `media_type`, such as `image/png`.
    pub media_type: String,
    pub source: MediaSource,
    /// The record's ISO 8601 timestamp, or an empty string if it has none. For
    /// a message sent while Claude was working, this is when the user sent it.
    /// Claude Code writes the record when Claude receives the message, which
    /// can be minutes later.
    pub timestamp: String,
    /// How many messages the user had sent when the item appeared, counting
    /// the message that carries it. Two items with the same `turn` have no user
    /// message between them.
    pub turn: u32,
}

/// Reads one transcript from where the previous `poll` stopped.
pub struct MediaReader {
    path: PathBuf,
    session_id: String,
    /// Folder for this session's cached images, created on the first image.
    cache_dir: PathBuf,
    /// Bytes of the transcript already consumed, including `partial`.
    offset: u64,
    /// The start of a record whose closing newline has not been written yet.
    partial: Vec<u8>,
    /// `tool_use` id to the tool's name and, for `Read`, its `file_path`.
    tools: HashMap<String, (String, Option<String>)>,
    /// Lower-cased absolute paths that a text mention must not report again:
    /// the videos and named images already reported, and the images that a
    /// Read result showed.
    named: HashSet<String>,
    /// Lower-cased absolute paths of the images reported as
    /// `MediaSource::File`. A later Read result for one of them is skipped.
    mentioned: HashSet<String>,
    /// How many user messages have been read so far (see `is_user_message`).
    turn: u32,
}

impl MediaReader {
    pub fn new(path: PathBuf, session_id: String, cache_dir: PathBuf) -> Self {
        MediaReader {
            path,
            session_id,
            cache_dir,
            offset: 0,
            partial: Vec::new(),
            tools: HashMap::new(),
            named: HashSet::new(),
            mentioned: HashSet::new(),
            turn: 0,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the images in records appended since the last call. The first
    /// call reads the whole transcript. It streams line by line, so memory
    /// stays bounded by the largest single record, not the file size.
    ///
    /// A record without its closing newline is kept and completed on a later
    /// call, so a record that Claude Code is still writing is never parsed
    /// half-written. If the file got shorter than the stored offset, it was
    /// replaced, and the reader starts again from the beginning. Item ids are
    /// stable, so the caller drops the repeats.
    pub fn poll(&mut self) -> std::io::Result<Vec<MediaItem>> {
        let mut file = File::open(&self.path)?;
        let len = file.metadata()?.len();
        if len < self.offset {
            self.offset = 0;
            self.partial.clear();
            self.tools.clear();
            self.named.clear();
            self.mentioned.clear();
            self.turn = 0;
        }
        if len == self.offset {
            return Ok(Vec::new());
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let mut out = Vec::new();
        let mut line = std::mem::take(&mut self.partial);
        loop {
            let n = reader.read_until(b'\n', &mut line)?;
            if n == 0 {
                break;
            }
            self.offset += n as u64;
            if line.last() == Some(&b'\n') {
                self.process_line(&line, &mut out);
                line.clear();
            }
        }
        self.partial = line;
        Ok(out)
    }

    fn process_line(&mut self, line: &[u8], out: &mut Vec<MediaItem>) {
        // Most records carry no tool call, image or user message. Checking the
        // raw bytes first skips parsing them, and image records can be megabytes.
        let has_tool_use = contains(line, b"\"tool_use\"");
        let has_image = contains(line, b"\"type\":\"image\"");
        let (has_video, has_image_name) = names_extensions(line);
        // A quote inside a JSON string is escaped, so these match only keys and
        // whole values, never text that a message quotes.
        let maybe_message = contains(line, b"\"queued_command\"")
            || (contains(line, b"\"type\":\"user\"") && !contains(line, b"\"tool_result\""));
        if !has_tool_use && !has_image && !has_video && !has_image_name && !maybe_message {
            return;
        }
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        // Subagent records. The main TUI never shows their images.
        if record.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return;
        }
        // Count the message before collecting its images, so a pasted image
        // belongs to the message that carries it.
        if maybe_message && is_user_message(&record) {
            self.turn += 1;
        }
        // Only `user` and `assistant` records and the user's queued messages are
        // read. An `api-request-blob` record also has a `message`, but it is a
        // copy of a request to the API. It repeats text that was skipped where
        // it first appeared, such as a queued message from another agent.
        let queued = queued_message(&record);
        let content = match record.get("type").and_then(Value::as_str) {
            Some("user" | "assistant") => record.get("message").and_then(|m| m.get("content")),
            _ => queued.and_then(|attachment| attachment.get("prompt")),
        };
        let Some(message_content) = content else {
            return;
        };
        if let Some(content) = message_content.as_array() {
            match record.get("type").and_then(Value::as_str) {
                Some("assistant") => self.remember_tool_uses(content),
                Some("user") if has_image => {
                    self.collect_images(&record, content, record.get("imagePasteIds"), out)
                }
                Some("attachment") if has_image => {
                    let paste_ids = queued.and_then(|a| a.get("imagePasteIds"));
                    self.collect_images(&record, content, paste_ids, out)
                }
                _ => {}
            }
        }
        // A meta record is text that was added to the conversation automatically:
        // a message from another agent, a loaded skill, a scheduled prompt, or a
        // note from Claude Code or a hook, such as the `[Image: source: ...]` note
        // after a paste. The files it names are not shown.
        if record.get("isMeta").and_then(Value::as_bool) == Some(true) {
            return;
        }
        if has_video {
            let mut texts = Vec::new();
            collect_strings(message_content, &mut texts);
            self.collect_named(&record, &texts, Named::Video, out);
        }
        if has_image_name {
            let mut texts = Vec::new();
            collect_mention_strings(message_content, &mut texts);
            self.collect_named(&record, &texts, Named::Image, out);
        }
    }

    /// Reports each existing file of `kind` named in `texts`, once per file
    /// per session. A relative name resolves against the record's `cwd`. Each
    /// place a name appears gives several candidates (see `file_candidates`),
    /// and the first one that exists is used.
    fn collect_named(&mut self, record: &Value, texts: &[&str], kind: Named, out: &mut Vec<MediaItem>) {
        let cwd = record.get("cwd").and_then(Value::as_str).unwrap_or_default();
        let timestamp = record
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let extensions: &[&str] = match kind {
            Named::Video => &VIDEO_EXTENSIONS,
            Named::Image => &IMAGE_EXTENSIONS,
        };
        for text in texts {
            for group in file_candidates(text, extensions) {
                let Some(path) = group
                    .iter()
                    .filter_map(|name| resolve_named(cwd, name))
                    .find(|p| p.is_file())
                else {
                    continue;
                };
                let shown = path.to_string_lossy().into_owned();
                let key = shown.to_lowercase();
                if !self.named.insert(key.clone()) {
                    continue;
                }
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let (id, media_type, source) = match kind {
                    Named::Video => (
                        format!("video:{key}"),
                        video_media_type(&ext),
                        MediaSource::Video { file_path: shown.clone() },
                    ),
                    Named::Image => {
                        self.mentioned.insert(key.clone());
                        (
                            format!("file:{key}"),
                            image_media_type(&ext),
                            MediaSource::File { file_path: shown.clone() },
                        )
                    }
                };
                out.push(MediaItem {
                    id,
                    session_id: self.session_id.clone(),
                    path: shown,
                    media_type: media_type.to_string(),
                    source,
                    timestamp: timestamp.to_string(),
                    turn: self.turn,
                });
            }
        }
    }

    fn remember_tool_uses(&mut self, content: &[Value]) {
        for block in content {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let (Some(id), Some(name)) = (
                block.get("id").and_then(Value::as_str),
                block.get("name").and_then(Value::as_str),
            ) else {
                continue;
            };
            let file_path = block
                .get("input")
                .and_then(|i| i.get("file_path"))
                .and_then(Value::as_str)
                .map(str::to_string);
            self.tools.insert(id.to_string(), (name.to_string(), file_path));
        }
    }

    /// Reports the images in `content`, the content blocks of the message in
    /// `record`. `paste_ids` is the message's `imagePasteIds` list, if it has one.
    fn collect_images(
        &mut self,
        record: &Value,
        content: &[Value],
        paste_ids: Option<&Value>,
        out: &mut Vec<MediaItem>,
    ) {
        let uuid = record.get("uuid").and_then(Value::as_str).unwrap_or("record");
        let cwd = record.get("cwd").and_then(Value::as_str).unwrap_or_default();
        let timestamp = record
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let paste_ids: Vec<Option<u32>> = paste_ids
            .and_then(Value::as_array)
            .map(|ids| ids.iter().map(|v| v.as_u64().map(|n| n as u32)).collect())
            .unwrap_or_default();

        let mut k = 0usize;
        let mut pasted = 0usize;
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("image") => {
                    let n = paste_ids.get(pasted).copied().flatten();
                    pasted += 1;
                    self.emit(uuid, &mut k, timestamp, block, MediaSource::Paste { n }, out);
                }
                Some("tool_result") => {
                    let Some(inner) = block.get("content").and_then(Value::as_array) else {
                        continue;
                    };
                    let source = self.tool_source(block.get("tool_use_id").and_then(Value::as_str));
                    let images = || inner.iter().filter(|i| i.get("type").and_then(Value::as_str) == Some("image"));
                    let read_key = match &source {
                        MediaSource::Read { file_path } => {
                            resolve_named(cwd, file_path).map(|p| p.to_string_lossy().to_lowercase())
                        }
                        _ => None,
                    };
                    if let Some(key) = &read_key {
                        // The strip already shows this file from where Claude
                        // named it. `k` still advances, so the ids of later
                        // images in the record do not depend on this skip.
                        if self.mentioned.contains(key) {
                            k += images().count();
                            continue;
                        }
                    }
                    let before = out.len();
                    for img in images() {
                        self.emit(uuid, &mut k, timestamp, img, source.clone(), out);
                    }
                    // A later mention of a file Claude read adds nothing. A
                    // Read that failed or returned no image does not count.
                    if let Some(key) = read_key {
                        if out.len() > before {
                            self.named.insert(key);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// The source for a tool result. A `tool_use` the reader never saw, for
    /// example one before a file replacement, is labelled as a generic tool.
    fn tool_source(&self, tool_use_id: Option<&str>) -> MediaSource {
        match tool_use_id.and_then(|id| self.tools.get(id)) {
            Some((name, Some(file_path))) if name == "Read" => MediaSource::Read {
                file_path: file_path.clone(),
            },
            Some((name, _)) => MediaSource::Tool { name: name.clone() },
            None => MediaSource::Tool { name: "tool".to_string() },
        }
    }

    /// Decodes one image block into the cache and appends its item. A block
    /// that is not inline base64, or that fails to decode or write, is skipped.
    /// `k` advances only for written images, so ids stay dense.
    fn emit(
        &self,
        uuid: &str,
        k: &mut usize,
        timestamp: &str,
        block: &Value,
        source: MediaSource,
        out: &mut Vec<MediaItem>,
    ) {
        let Some(src) = block.get("source") else { return };
        if src.get("type").and_then(Value::as_str) != Some("base64") {
            return;
        }
        let (Some(data), Some(media_type)) = (
            src.get("data").and_then(Value::as_str),
            src.get("media_type").and_then(Value::as_str),
        ) else {
            return;
        };
        let id = format!("{uuid}-{k}");
        let file = self.cache_dir.join(format!("{id}.{}", extension(media_type)));
        if !file.is_file() {
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else {
                return;
            };
            if std::fs::create_dir_all(&self.cache_dir).is_err() || std::fs::write(&file, bytes).is_err() {
                return;
            }
        }
        *k += 1;
        out.push(MediaItem {
            id,
            session_id: self.session_id.clone(),
            path: file.to_string_lossy().into_owned(),
            media_type: media_type.to_string(),
            source,
            timestamp: timestamp.to_string(),
            turn: self.turn,
        });
    }
}

/// How the text of a `user` record starts when Claude Code wrote the record
/// itself: the output of a command, a background task's notification, or the
/// note after the user interrupts a turn.
const HARNESS_TEXT_STARTS: [&str; 5] = [
    "<local-command-",
    "<bash-stdout>",
    "<bash-stderr>",
    "<task-notification>",
    "[Request interrupted",
];

/// The `attachment` object of `record` if it holds a message that the user sent
/// while Claude was working. Claude Code writes such a message as a
/// `queued_command` attachment, and uses the same type for messages from other
/// agents and background tasks, which give `None`.
fn queued_message(record: &Value) -> Option<&Value> {
    if record.get("type").and_then(Value::as_str) != Some("attachment") {
        return None;
    }
    let attachment = record.get("attachment")?;
    let queued = attachment.get("type").and_then(Value::as_str) == Some("queued_command");
    (queued && origin_kind(attachment) == Some("human")).then_some(attachment)
}

/// Who sent a message, from its `origin.kind`, such as `human` or `peer`.
fn origin_kind(value: &Value) -> Option<&str> {
    value.get("origin")?.get("kind")?.as_str()
}

/// Whether `record` is a message the user sent. That is either a `user` record
/// or a queued message (see `queued_message`).
///
/// `origin.kind` tells the user's messages apart from those of other agents and
/// background tasks. Some records have no `origin`, such as slash commands and
/// records from older Claude Code versions. Those are judged by how their text
/// starts (see `HARNESS_TEXT_STARTS`).
fn is_user_message(record: &Value) -> bool {
    let flag = |name: &str| record.get(name).and_then(Value::as_bool) == Some(true);
    match record.get("type").and_then(Value::as_str) {
        Some("attachment") => queued_message(record).is_some(),
        Some("user") => {
            if flag("isMeta") || flag("isCompactSummary") {
                return false;
            }
            let content = record.get("message").and_then(|m| m.get("content"));
            let text = match content {
                Some(Value::String(s)) => s.as_str(),
                Some(Value::Array(blocks)) => {
                    let is = |b: &Value, kind: &str| b.get("type").and_then(Value::as_str) == Some(kind);
                    if blocks.iter().any(|b| is(b, "tool_result")) {
                        return false;
                    }
                    blocks
                        .iter()
                        .find(|b| is(b, "text"))
                        .and_then(|b| b.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                }
                _ => return false,
            };
            match origin_kind(record) {
                Some(kind) => kind == "human",
                None => !HARNESS_TEXT_STARTS.iter().any(|start| text.starts_with(start)),
            }
        }
        _ => false,
    }
}

/// File extension for an image media type. Unknown types get `bin`, which
/// the webview will not render, but the file can still be opened externally.
fn extension(media_type: &str) -> &'static str {
    match media_type {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/svg+xml" => "svg",
        _ => "bin",
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Whether `line` contains `.ext`, in any case, for a video extension and for
/// an image extension. One pass that stops only at `.` characters, because
/// image records can be megabytes long.
fn names_extensions(line: &[u8]) -> (bool, bool) {
    let starts = |rest: &[u8], exts: &[&str]| {
        exts.iter()
            .any(|e| rest.len() >= e.len() && rest[..e.len()].eq_ignore_ascii_case(e.as_bytes()))
    };
    let (mut video, mut image) = (false, false);
    for (i, _) in line.iter().enumerate().filter(|(_, b)| **b == b'.') {
        let rest = &line[i + 1..];
        video = video || starts(rest, &VIDEO_EXTENSIONS);
        image = image || starts(rest, &IMAGE_EXTENSIONS);
        if video && image {
            break;
        }
    }
    (video, image)
}

/// Video extensions the webview plays without extra codecs.
const VIDEO_EXTENSIONS: [&str; 4] = ["mp4", "webm", "mov", "m4v"];

/// Image extensions the webview shows. The frontend's `IMAGE_EXT` in
/// MediaPreview.tsx lists the same ones, plus `ico`.
const IMAGE_EXTENSIONS: [&str; 8] = ["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "avif"];

/// Which kind of file `MediaReader::collect_named` looks for.
#[derive(Clone, Copy)]
enum Named {
    Video,
    Image,
}

fn image_media_type(ext: &str) -> &'static str {
    match ext {
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        _ => "image/png",
    }
}

fn video_media_type(ext: &str) -> &'static str {
    match ext {
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        _ => "video/mp4",
    }
}

/// Every string in `value`, except image data. The base64 `data` of an image
/// block can be megabytes and never names a file.
fn collect_strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(s) => out.push(s),
        Value::Array(items) => items.iter().for_each(|v| collect_strings(v, out)),
        Value::Object(map) => {
            for (key, v) in map {
                if key != "source" && key != "data" {
                    collect_strings(v, out);
                }
            }
        }
        _ => {}
    }
}

/// Tools whose input is not scanned for image names. A Read result shows the
/// image itself, and the editing tools name files they write, which often do
/// not exist yet when the record is read.
const MENTION_SKIP_TOOLS: [&str; 5] = ["Read", "Write", "Edit", "MultiEdit", "NotebookEdit"];

/// The tool input keys that hold file names, such as SendUserFile's `files`.
/// Other keys, such as a Bash `command` or a script, name many files that
/// Claude only produced or used, and a strip full of them hides the ones it
/// meant to show.
const MENTION_FILE_KEYS: [&str; 7] = ["files", "file", "paths", "path", "file_path", "filePath", "attachments"];

/// The text the harness adds after a pasted image. It names the paste's
/// temporary copy, which the strip already shows as the pasted image.
const PASTE_SOURCE_NOTE: &str = "[Image: source:";

/// The strings in a message's `content` that may name an image file Claude or
/// the user meant to show: a plain-string prompt, `text` blocks, and the
/// `MENTION_FILE_KEYS` values of tool inputs, except for `MENTION_SKIP_TOOLS`.
/// Tool results are not scanned, so a directory listing or a search result
/// adds nothing.
fn collect_mention_strings<'a>(content: &'a Value, out: &mut Vec<&'a str>) {
    let mut push = |s: &'a str| {
        if !s.trim_start().starts_with(PASTE_SOURCE_NOTE) {
            out.push(s);
        }
    };
    match content {
        Value::String(s) => push(s),
        Value::Array(blocks) => {
            for block in blocks {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            push(text);
                        }
                    }
                    Some("tool_use") => {
                        let name = block.get("name").and_then(Value::as_str).unwrap_or_default();
                        if MENTION_SKIP_TOOLS.contains(&name) {
                            continue;
                        }
                        let Some(input) = block.get("input").and_then(Value::as_object) else {
                            continue;
                        };
                        for (key, value) in input {
                            if MENTION_FILE_KEYS.contains(&key.as_str()) {
                                let mut strings = Vec::new();
                                collect_strings(value, &mut strings);
                                strings.into_iter().for_each(&mut push);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// Characters that end a file name when they stand next to it in prose or a
/// command line: quotes, backticks, brackets, `=`, `,`, `|` and `*`.
const NAME_BREAKS: &str = "\"'`()[]{}<>=,|*";

/// How many words before a file name a path with spaces may start.
const MAX_SPACED_WORDS: usize = 4;

fn ends_with_ext(name: &str, extensions: &[&str]) -> bool {
    let lower = name.to_ascii_lowercase();
    extensions
        .iter()
        .any(|ext| lower.len() > ext.len() + 1 && lower.ends_with(&format!(".{ext}")))
}

/// `name` without surrounding quotes and brackets, trailing sentence
/// punctuation, or a `file:` prefix.
fn clean_name(name: &str) -> &str {
    name.trim()
        .trim_start_matches(|c| NAME_BREAKS.contains(c))
        .trim_end_matches(|c| NAME_BREAKS.contains(c) || ".:;!?".contains(c))
        .trim_start_matches("file:///")
        .trim_start_matches("file://")
}

/// The part of `word` after its last `NAME_BREAKS` character, as in
/// `out=clip.mp4` or `(D:\My`.
fn after_break(word: &str) -> &str {
    word.rsplit(|c| NAME_BREAKS.contains(c)).next().unwrap_or(word)
}

/// `text` with each `%XX` escape decoded, as a markdown link encodes a space.
fn percent_decode(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The places in `text` that may name a file with one of `extensions`, such
/// as a video. Each place gives a group
/// of candidate names, longest first. The caller uses the first candidate in
/// a group that exists, so a wrong candidate costs one existence check.
///
/// - A span in double quotes, single quotes or backticks is one candidate, so
///   a quoted path may contain spaces.
/// - The target of a markdown link, `[text](target)`, is one candidate.
/// - An unquoted word that ends in one of the extensions gives the word itself,
///   and the word extended backwards across up to `MAX_SPACED_WORDS` words.
///   That finds `D:\My Videos\a.mp4` written without quotes.
///
/// A candidate that contains `%` is followed by its percent-decoded form.
fn file_candidates(text: &str, extensions: &[&str]) -> Vec<Vec<String>> {
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut push = |names: Vec<String>| {
        let mut group: Vec<String> = Vec::new();
        for name in names {
            if !ends_with_ext(&name, extensions) {
                continue;
            }
            let decoded = name.contains('%').then(|| percent_decode(&name));
            for n in std::iter::once(name).chain(decoded) {
                if !group.contains(&n) {
                    group.push(n);
                }
            }
        }
        if !group.is_empty() {
            groups.push(group);
        }
    };

    // Quoted spans. An apostrophe in prose can pair with the wrong quote, but
    // such a span rarely ends in a file extension, and if it does the
    // existence check rejects it.
    for quote in ['"', '\'', '`'] {
        for inner in text.split(quote).skip(1).step_by(2) {
            push(vec![clean_name(inner).to_string()]);
        }
    }

    // Markdown link targets.
    let mut rest = text;
    while let Some(i) = rest.find("](") {
        let after = &rest[i + 2..];
        if let Some(j) = after.find(')') {
            push(vec![clean_name(&after[..j]).to_string()]);
        }
        rest = after;
    }

    // Unquoted words.
    let words: Vec<&str> = text.split_whitespace().collect();
    for (i, word) in words.iter().enumerate() {
        let whole = clean_name(word);
        let last = after_break(whole);
        if !ends_with_ext(last, extensions) {
            continue;
        }
        let mut names = Vec::new();
        for k in (1..=MAX_SPACED_WORDS.min(i)).rev() {
            let first = after_break(words[i - k]);
            let mut parts = vec![first];
            parts.extend(&words[i - k + 1..i]);
            parts.push(whole);
            names.push(parts.join(" "));
        }
        names.push(whole.to_string());
        names.push(last.to_string());
        push(names);
    }
    groups
}

/// Whether a path names a network share or a device namespace.
fn is_unc(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && matches!(b[0], b'\\' | b'/') && matches!(b[1], b'\\' | b'/')
}

/// The absolute path for a file `name` found in a record whose working
/// folder was `cwd`. A UNC path is refused, because checking whether it
/// exists makes Windows contact that host.
fn resolve_named(cwd: &str, name: &str) -> Option<PathBuf> {
    if is_unc(name) || is_unc(cwd) {
        return None;
    }
    // One separator, so `clips/a.mp4` and `clips\a.mp4` name the same file
    // and are reported once.
    let name = name.replace(['/', '\\'], std::path::MAIN_SEPARATOR_STR);
    let name = name.as_str();
    let path = Path::new(name);
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    if cwd.is_empty() {
        return None;
    }
    let rel = name.trim_start_matches(&format!(".{}", std::path::MAIN_SEPARATOR));
    Some(Path::new(cwd).join(rel))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A 1x1 transparent PNG.
    const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

    struct Fixture {
        root: PathBuf,
        transcript: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("cd-media-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let transcript = root.join("session.jsonl");
            std::fs::write(&transcript, b"").unwrap();
            Fixture { root, transcript }
        }

        fn reader(&self) -> MediaReader {
            MediaReader::new(self.transcript.clone(), "sess".into(), self.root.join("cache"))
        }

        fn append(&self, text: &str) {
            let mut f = std::fs::OpenOptions::new().append(true).open(&self.transcript).unwrap();
            f.write_all(text.as_bytes()).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn image_block() -> String {
        format!(r#"{{"type":"image","source":{{"type":"base64","media_type":"image/png","data":"{PNG_B64}"}}}}"#)
    }

    fn pasted(uuid: &str, ids: &str) -> String {
        format!(
            r#"{{"type":"user","uuid":"{uuid}","timestamp":"2026-11-12T10:00:00Z","imagePasteIds":{ids},"message":{{"role":"user","content":[{{"type":"text","text":"see [Image #2]"}},{}]}}}}"#,
            image_block()
        ) + "\n"
    }

    fn tool_use(id: &str, name: &str, input: &str) -> String {
        format!(
            r#"{{"type":"assistant","uuid":"a-{id}","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"{id}","name":"{name}","input":{input}}}]}}}}"#
        ) + "\n"
    }

    fn tool_result(uuid: &str, id: &str, sidechain: bool) -> String {
        format!(
            r#"{{"type":"user","isSidechain":{sidechain},"uuid":"{uuid}","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"{id}","content":[{}]}}]}}}}"#,
            image_block()
        ) + "\n"
    }

    #[test]
    fn pasted_image_takes_its_number_from_image_paste_ids() {
        let fx = Fixture::new("paste");
        fx.append(&pasted("u1", "[2]"));
        let items = fx.reader().poll().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "u1-0");
        assert_eq!(items[0].source, MediaSource::Paste { n: Some(2) });
        assert_eq!(items[0].timestamp, "2026-11-12T10:00:00Z");
        assert!(items[0].path.ends_with("u1-0.png"));
        let bytes = std::fs::read(&items[0].path).unwrap();
        assert_eq!(&bytes[1..4], b"PNG");
    }

    #[test]
    fn read_result_is_matched_to_its_tool_use() {
        let fx = Fixture::new("read");
        fx.append(&tool_use("toolu_1", "Read", r#"{"file_path":"D:\\shots\\a.png"}"#));
        fx.append(&tool_result("u2", "toolu_1", false));
        let items = fx.reader().poll().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].source, MediaSource::Read { file_path: r"D:\shots\a.png".into() });
    }

    #[test]
    fn other_tool_images_carry_the_tool_name() {
        let fx = Fixture::new("mcp");
        fx.append(&tool_use("toolu_2", "mcp__blender__look", "{}"));
        fx.append(&tool_result("u3", "toolu_2", false));
        fx.append(&tool_result("u4", "toolu_unknown", false));
        let items = fx.reader().poll().unwrap();
        assert_eq!(items[0].source, MediaSource::Tool { name: "mcp__blender__look".into() });
        assert_eq!(items[1].source, MediaSource::Tool { name: "tool".into() });
    }

    #[test]
    fn sidechain_records_are_skipped() {
        let fx = Fixture::new("sidechain");
        fx.append(&tool_use("toolu_3", "Read", r#"{"file_path":"x.png"}"#));
        fx.append(&tool_result("u5", "toolu_3", true));
        assert!(fx.reader().poll().unwrap().is_empty());
    }

    #[test]
    fn a_partial_record_is_completed_by_a_later_poll() {
        let fx = Fixture::new("partial");
        let line = pasted("u6", "[1]");
        let (head, tail) = line.split_at(line.len() / 2);
        let mut reader = fx.reader();
        fx.append(head);
        assert!(reader.poll().unwrap().is_empty());
        fx.append(tail);
        let items = reader.poll().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "u6-0");
        // Nothing new was appended, so the next poll returns nothing.
        assert!(reader.poll().unwrap().is_empty());
    }

    #[test]
    fn a_new_reader_returns_the_whole_history_with_the_same_ids() {
        let fx = Fixture::new("resume");
        fx.append(&pasted("u7", "[1]"));
        fx.append(&tool_use("toolu_4", "Read", r#"{"file_path":"b.png"}"#));
        fx.append(&tool_result("u8", "toolu_4", false));
        let first: Vec<String> = fx.reader().poll().unwrap().into_iter().map(|i| i.id).collect();
        let second: Vec<String> = fx.reader().poll().unwrap().into_iter().map(|i| i.id).collect();
        assert_eq!(first, vec!["u7-0", "u8-0"]);
        assert_eq!(first, second);
    }

    #[test]
    fn a_replaced_shorter_file_is_read_from_the_start() {
        let fx = Fixture::new("truncate");
        let mut reader = fx.reader();
        fx.append(&pasted("u9", "[1]"));
        fx.append(&pasted("u10", "[2]"));
        assert_eq!(reader.poll().unwrap().len(), 2);
        std::fs::write(&fx.transcript, pasted("u11", "[1]")).unwrap();
        let items = reader.poll().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "u11-0");
    }

    fn assistant_text(uuid: &str, cwd: &str, text: &str) -> String {
        let record = serde_json::json!({
            "type": "assistant", "uuid": uuid, "cwd": cwd,
            "message": { "role": "assistant", "content": [{ "type": "text", "text": text }] }
        });
        record.to_string() + "\n"
    }

    #[test]
    fn an_existing_video_named_in_text_is_reported_once() {
        let fx = Fixture::new("video");
        let clips = fx.root.join("clips");
        std::fs::create_dir_all(&clips).unwrap();
        std::fs::write(clips.join("demo.mp4"), b"x").unwrap();
        let cwd = fx.root.to_string_lossy().into_owned();
        fx.append(&assistant_text("v1", &cwd, "Rendered `clips/demo.mp4`. Also missing.mp4."));
        // A second mention, here as an absolute path, is the same file.
        let abs = clips.join("demo.mp4").to_string_lossy().into_owned();
        fx.append(&assistant_text("v2", &cwd, &format!("See {abs}")));
        let items = fx.reader().poll().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].media_type, "video/mp4");
        assert_eq!(items[0].source, MediaSource::Video { file_path: items[0].path.clone() });
        assert!(Path::new(&items[0].path).is_absolute());
    }

    #[test]
    fn a_user_prompt_given_as_a_plain_string_is_scanned() {
        let fx = Fixture::new("video-prompt");
        std::fs::write(fx.root.join("Clip.WEBM"), b"x").unwrap();
        let record = serde_json::json!({
            "type": "user", "uuid": "p1", "cwd": fx.root.to_string_lossy(),
            "message": { "role": "user", "content": "play Clip.WEBM please" }
        });
        fx.append(&(record.to_string() + "\n"));
        let items = fx.reader().poll().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].media_type, "video/webm");
    }

    #[test]
    fn candidates_trim_punctuation_and_try_longer_names_first() {
        let groups = file_candidates("then b.MOV. (c.m4v) d.mp4x out=e.mp4:", &VIDEO_EXTENSIONS);
        let firsts: Vec<&str> = groups.iter().map(|g| g.last().unwrap().as_str()).collect();
        assert_eq!(firsts, vec!["b.MOV", "c.m4v", "e.mp4"]);
        // The longest extension across earlier words comes first.
        let spaced = file_candidates(r"saved to D:\My Videos\a.mp4", &VIDEO_EXTENSIONS);
        assert_eq!(spaced[0][0], r"saved to D:\My Videos\a.mp4");
        assert!(spaced[0].contains(&r"D:\My Videos\a.mp4".to_string()));
        assert!(file_candidates(".mp4 alone", &VIDEO_EXTENSIONS).is_empty());
        assert_eq!(percent_decode("a%20b%2"), "a b%2");
        assert_eq!(resolve_named(r"\\host\share", "a.mp4"), None);
        assert_eq!(resolve_named("", r"\\host\a.mp4"), None);
    }

    /// Each way of writing a path with spaces finds the one real file.
    #[test]
    fn video_paths_with_spaces_are_found() {
        let fx = Fixture::new("video-spaces");
        let folder = fx.root.join("My Videos");
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("a b.mp4");
        std::fs::write(&file, b"x").unwrap();
        let cwd = fx.root.to_string_lossy().into_owned();
        let abs = file.to_string_lossy().into_owned();
        let texts = [
            format!("Rendered to {abs} just now."),
            r#"Rendered to "My Videos/a b.mp4"."#.to_string(),
            "Rendered to `My Videos\\a b.mp4`".to_string(),
            "See [the clip](My%20Videos/a%20b.mp4).".to_string(),
        ];
        for text in texts {
            fx.append(&assistant_text("s", &cwd, &text));
            // A new reader each time, because a file is reported only once.
            let items = fx.reader().poll().unwrap();
            assert_eq!(items.len(), 1, "{text}");
            assert_eq!(items[0].path.to_lowercase(), abs.to_lowercase(), "{text}");
            std::fs::write(&fx.transcript, b"").unwrap();
        }
    }

    fn assistant_tool_use(uuid: &str, cwd: &str, id: &str, name: &str, input: Value) -> String {
        let record = serde_json::json!({
            "type": "assistant", "uuid": uuid, "cwd": cwd,
            "message": { "role": "assistant", "content": [
                { "type": "tool_use", "id": id, "name": name, "input": input }
            ] }
        });
        record.to_string() + "\n"
    }

    fn user_tool_result(uuid: &str, cwd: &str, id: &str, content: Value) -> String {
        let record = serde_json::json!({
            "type": "user", "uuid": uuid, "cwd": cwd,
            "message": { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": id, "content": content }
            ] }
        });
        record.to_string() + "\n"
    }

    /// The bug this covers: a session sent 11 review sheets but had read only
    /// 2 of them, and the strip showed only the 2 it read.
    #[test]
    fn images_named_in_a_tool_input_are_reported_once_each() {
        let fx = Fixture::new("named-images");
        let cwd = fx.root.to_string_lossy().into_owned();
        for name in ["01_helm.webp", "02_map.webp", "03_deck.png"] {
            std::fs::write(fx.root.join(name), b"x").unwrap();
        }
        let helm = fx.root.join("01_helm.webp").to_string_lossy().into_owned();
        fx.append(&assistant_tool_use("a1", &cwd, "toolu_r", "Read", serde_json::json!({ "file_path": helm })));
        fx.append(&tool_result("u1", "toolu_r", false));
        let files: Vec<String> = ["01_helm.webp", "02_map.webp", "03_deck.png"]
            .iter()
            .map(|n| fx.root.join(n).to_string_lossy().into_owned())
            .collect();
        fx.append(&assistant_tool_use("a2", &cwd, "toolu_s", "SendUserFile", serde_json::json!({ "files": files })));
        // The tool result lists the same files again, plus one that is only listed there.
        std::fs::write(fx.root.join("04_only_listed.png"), b"x").unwrap();
        fx.append(&user_tool_result(
            "u2",
            &cwd,
            "toolu_s",
            serde_json::json!(format!("{}\n04_only_listed.png", files.join("\n"))),
        ));
        fx.append(&assistant_text("a3", &cwd, "Sent `02_map.webp` and 03_deck.png."));
        let items = fx.reader().poll().unwrap();
        let labels: Vec<String> = items
            .iter()
            .map(|i| match &i.source {
                MediaSource::Read { file_path } | MediaSource::File { file_path } => {
                    Path::new(file_path).file_name().unwrap().to_string_lossy().into_owned()
                }
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(labels, vec!["01_helm.webp", "02_map.webp", "03_deck.png"]);
        assert!(matches!(items[0].source, MediaSource::Read { .. }));
        assert!(matches!(items[1].source, MediaSource::File { .. }));
        assert_eq!(items[1].media_type, "image/webp");
        assert_eq!(items[2].media_type, "image/png");
        assert!(items[1].path.to_lowercase().ends_with("02_map.webp"));
    }

    #[test]
    fn a_read_of_an_image_already_named_adds_nothing() {
        let fx = Fixture::new("named-then-read");
        let cwd = fx.root.to_string_lossy().into_owned();
        std::fs::write(fx.root.join("shot.png"), b"x").unwrap();
        fx.append(&assistant_text("a1", &cwd, "I'll look at shot.png next."));
        fx.append(&assistant_tool_use("a2", &cwd, "toolu_r", "Read", serde_json::json!({ "file_path": "shot.png" })));
        fx.append(&tool_result("u1", "toolu_r", false).replace(r#""uuid":"u1""#, &format!(r#""uuid":"u1","cwd":{}"#, serde_json::json!(cwd))));
        let items = fx.reader().poll().unwrap();
        assert_eq!(items.len(), 1);
        assert!(matches!(items[0].source, MediaSource::File { .. }));
    }

    #[test]
    fn image_names_in_written_code_are_ignored() {
        let fx = Fixture::new("named-in-code");
        let cwd = fx.root.to_string_lossy().into_owned();
        std::fs::write(fx.root.join("logo.png"), b"x").unwrap();
        let input = serde_json::json!({ "file_path": "app.html", "content": "<img src=\"logo.png\">" });
        fx.append(&assistant_tool_use("a1", &cwd, "toolu_w", "Write", input));
        let edit = serde_json::json!({ "file_path": "app.html", "old_string": "a.png", "new_string": "logo.png" });
        fx.append(&assistant_tool_use("a2", &cwd, "toolu_e", "Edit", edit));
        assert!(fx.reader().poll().unwrap().is_empty());
    }

    #[test]
    fn the_paste_source_note_and_shell_commands_add_nothing() {
        let fx = Fixture::new("named-noise");
        let cwd = fx.root.to_string_lossy().into_owned();
        let pasted_copy = fx.root.join("1.png").to_string_lossy().into_owned();
        std::fs::write(&pasted_copy, b"x").unwrap();
        let note = serde_json::json!({
            "type": "user", "uuid": "m1", "cwd": cwd,
            "message": { "role": "user", "content": [
                { "type": "text", "text": "look" },
                { "type": "text", "text": format!("[Image: source: {pasted_copy}]") }
            ] }
        });
        fx.append(&(note.to_string() + "\n"));
        let meta = serde_json::json!({
            "type": "user", "uuid": "m2", "cwd": cwd, "isMeta": true,
            "message": { "role": "user", "content": "hook says 1.png" }
        });
        fx.append(&(meta.to_string() + "\n"));
        let bash = serde_json::json!({ "command": "magick 1.png out.png", "description": "convert 1.png" });
        fx.append(&assistant_tool_use("a1", &cwd, "toolu_b", "Bash", bash));
        assert!(fx.reader().poll().unwrap().is_empty());
    }

    #[test]
    fn a_failed_read_does_not_hide_a_later_mention() {
        let fx = Fixture::new("named-failed-read");
        let cwd = fx.root.to_string_lossy().into_owned();
        std::fs::write(fx.root.join("big.png"), b"x").unwrap();
        fx.append(&assistant_tool_use("a1", &cwd, "toolu_r", "Read", serde_json::json!({ "file_path": "big.png" })));
        fx.append(&user_tool_result("u1", &cwd, "toolu_r", serde_json::json!("File too large")));
        fx.append(&assistant_text("a2", &cwd, "Sent big.png."));
        let items = fx.reader().poll().unwrap();
        assert_eq!(items.len(), 1);
        assert!(matches!(items[0].source, MediaSource::File { .. }));
    }

    #[test]
    fn a_skipped_read_keeps_the_ids_of_later_images_in_its_record() {
        let fx = Fixture::new("named-ids");
        let cwd = fx.root.to_string_lossy().into_owned();
        std::fs::write(fx.root.join("a.png"), b"x").unwrap();
        fx.append(&assistant_text("a1", &cwd, "Comparing a.png with b.png."));
        fx.append(&assistant_tool_use("a2", &cwd, "toolu_a", "Read", serde_json::json!({ "file_path": "a.png" })));
        fx.append(&assistant_tool_use("a3", &cwd, "toolu_b", "Read", serde_json::json!({ "file_path": "b.png" })));
        let block: Value = serde_json::from_str(&image_block()).unwrap();
        let record = serde_json::json!({
            "type": "user", "uuid": "u1", "cwd": cwd,
            "message": { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "toolu_a", "content": [block.clone()] },
                { "type": "tool_result", "tool_use_id": "toolu_b", "content": [block] }
            ] }
        });
        fx.append(&(record.to_string() + "\n"));
        let items = fx.reader().poll().unwrap();
        // a.png was named first, so its Read result is skipped. b.png did not
        // exist when named, so it comes from its Read result, as the second
        // image of the record.
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids.len(), 2);
        assert!(ids[0].starts_with("file:"));
        assert_eq!(ids[1], "u1-1");
    }

    /// The `turn` of a pasted image that follows `records`. The paste is itself
    /// a message, so the result is one more than the messages in `records`.
    fn turn_after(name: &str, records: &[Value]) -> u32 {
        let fx = Fixture::new(name);
        for r in records {
            fx.append(&(r.to_string() + "\n"));
        }
        fx.append(&pasted("last", "[1]"));
        let items = fx.reader().poll().unwrap();
        items.last().unwrap().turn
    }

    #[test]
    fn each_message_the_user_sends_starts_a_turn() {
        let user = |extra: Value, content: Value| {
            let mut r = serde_json::json!({ "type": "user", "message": { "role": "user", "content": content } });
            r.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            r
        };
        let none = serde_json::json!({});
        let queued = |kind: &str| {
            serde_json::json!({ "type": "attachment", "attachment": {
                "type": "queued_command", "prompt": "and this", "origin": { "kind": kind }
            } })
        };
        let messages = [
            user(serde_json::json!({ "origin": { "kind": "human" } }), serde_json::json!("typed")),
            user(none.clone(), serde_json::json!([{ "type": "text", "text": "older version" }])),
            user(none.clone(), serde_json::json!("<command-name>/model</command-name>")),
            // Text that quotes a transcript is still a message.
            user(none.clone(), serde_json::json!("what is \"tool_result\"?")),
            queued("human"),
        ];
        assert_eq!(turn_after("turn-messages", &messages), 6);

        let others = [
            user(serde_json::json!({ "isMeta": true }), serde_json::json!("hook text")),
            user(serde_json::json!({ "isCompactSummary": true }), serde_json::json!("summary")),
            user(serde_json::json!({ "isSidechain": true }), serde_json::json!("subagent prompt")),
            user(serde_json::json!({ "origin": { "kind": "peer" } }), serde_json::json!("another agent")),
            user(none.clone(), serde_json::json!("<task-notification>done</task-notification>")),
            user(none.clone(), serde_json::json!("<local-command-stdout>ok</local-command-stdout>")),
            user(none.clone(), serde_json::json!([{ "type": "text", "text": "[Request interrupted by user]" }])),
            user(none, serde_json::json!([{ "type": "tool_result", "tool_use_id": "t", "content": "x" }])),
            queued("task-notification"),
        ];
        assert_eq!(turn_after("turn-others", &others), 1);
    }

    #[test]
    fn items_between_two_messages_share_a_turn_and_a_replaced_file_restarts_it() {
        let fx = Fixture::new("turn-items");
        let mut reader = fx.reader();
        fx.append(&pasted("u1", "[1]"));
        fx.append(&tool_use("t1", "Read", r#"{"file_path":"a.png"}"#));
        fx.append(&tool_result("u2", "t1", false));
        fx.append(&pasted("u3", "[2]"));
        let turns: Vec<u32> = reader.poll().unwrap().iter().map(|i| i.turn).collect();
        assert_eq!(turns, vec![1, 1, 2]);
        std::fs::write(&fx.transcript, pasted("u4", "[1]")).unwrap();
        assert_eq!(reader.poll().unwrap()[0].turn, 1);
    }

    /// The bug this covers: images pasted into a message that was sent while
    /// Claude was working never reached the strip.
    #[test]
    fn a_message_sent_while_claude_works_shows_its_images() {
        let fx = Fixture::new("queued");
        std::fs::write(fx.root.join("clip.mp4"), b"x").unwrap();
        std::fs::write(fx.root.join("plan.png"), b"x").unwrap();
        std::fs::write(fx.root.join("other.png"), b"x").unwrap();
        std::fs::write(fx.root.join("other.mp4"), b"x").unwrap();
        let block: Value = serde_json::from_str(&image_block()).unwrap();
        let queued = |uuid: &str, kind: &str, prompt: Value, ids: Value| {
            let record = serde_json::json!({
                "type": "attachment", "uuid": uuid, "cwd": fx.root.to_string_lossy(),
                "timestamp": "2026-12-21T20:39:34.884Z",
                "attachment": {
                    "type": "queued_command", "prompt": prompt, "imagePasteIds": ids,
                    "origin": { "kind": kind }
                }
            });
            record.to_string() + "\n"
        };
        let text = serde_json::json!({ "type": "text", "text": "see [Image #4] and [Image #5]" });
        fx.append(&queued("q1", "human", serde_json::json!([block, text, block]), serde_json::json!([4, 5])));
        // Messages sent from the VS Code extension have no paste numbers.
        fx.append(&queued("q2", "human", serde_json::json!([block]), Value::Null));
        fx.append(&queued("q3", "human", serde_json::json!("compare clip.mp4 with plan.png"), Value::Null));
        // Messages from other agents and background tasks add nothing.
        fx.append(&queued("q4", "peer", serde_json::json!([block]), Value::Null));
        for kind in ["peer", "task-notification"] {
            fx.append(&queued("q5", kind, serde_json::json!("wrote other.png and other.mp4"), Value::Null));
        }
        let items = fx.reader().poll().unwrap();
        let ids: Vec<&str> = items.iter().take(3).map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["q1-0", "q1-1", "q2-0"]);
        assert_eq!(items[0].source, MediaSource::Paste { n: Some(4) });
        assert_eq!(items[1].source, MediaSource::Paste { n: Some(5) });
        assert_eq!(items[2].source, MediaSource::Paste { n: None });
        assert!(matches!(items[3].source, MediaSource::Video { .. }));
        assert!(matches!(items[4].source, MediaSource::File { .. }));
        assert_eq!(items.len(), 5);
        assert_eq!(items.iter().map(|i| i.turn).collect::<Vec<_>>(), vec![1, 1, 2, 3, 3]);
        assert_eq!(items[0].timestamp, "2026-12-21T20:39:34.884Z");
        assert!(Path::new(&items[0].path).is_file());
        // A new reader gives the same items with the same ids.
        assert_eq!(fx.reader().poll().unwrap(), items);
    }

    /// The bug this covers: an image that another agent named reached the strip
    /// through the copy of the API request that Claude Code saves.
    #[test]
    fn copies_of_api_requests_add_nothing() {
        let fx = Fixture::new("request-copy");
        let shot = fx.root.join("shot.png").to_string_lossy().into_owned();
        let clip = fx.root.join("clip.mp4").to_string_lossy().into_owned();
        std::fs::write(&shot, b"x").unwrap();
        std::fs::write(&clip, b"x").unwrap();
        let text = format!("see {shot} and {clip}");
        let peer = serde_json::json!({
            "type": "attachment", "uuid": "q1",
            "attachment": { "type": "queued_command", "prompt": text, "origin": { "kind": "peer" } }
        });
        fx.append(&(peer.to_string() + "\n"));
        let mut reader = fx.reader();
        let block: Value = serde_json::from_str(&image_block()).unwrap();
        for role in ["user", "system"] {
            let copy = serde_json::json!({
                "type": "api-request-blob", "sessionId": "sess", "hash": "h",
                "message": { "role": role, "content": [{ "type": "text", "text": text }, block] }
            });
            fx.append(&(copy.to_string() + "\n"));
        }
        assert!(reader.poll().unwrap().is_empty());
        // The same files still appear when Claude names them, in the same turn
        // count, because a copy is not a message from the user.
        fx.append(&assistant_text("a1", "", &text));
        let items = reader.poll().unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| i.turn == 0));
    }

    #[test]
    fn files_named_in_a_meta_record_add_nothing() {
        let fx = Fixture::new("meta-names");
        let cwd = fx.root.to_string_lossy().into_owned();
        std::fs::write(fx.root.join("clip.mp4"), b"x").unwrap();
        std::fs::write(fx.root.join("shot.png"), b"x").unwrap();
        let peer = serde_json::json!({
            "type": "user", "uuid": "m1", "cwd": cwd, "isMeta": true, "origin": { "kind": "peer" },
            "message": { "role": "user", "content": "made clip.mp4 and shot.png" }
        });
        fx.append(&(peer.to_string() + "\n"));
        let mut reader = fx.reader();
        assert!(reader.poll().unwrap().is_empty());
        // Both files still appear once Claude names them.
        fx.append(&assistant_text("a1", &cwd, "See clip.mp4 and shot.png."));
        assert_eq!(reader.poll().unwrap().len(), 2);
    }

    #[test]
    fn source_serializes_in_the_shape_the_frontend_reads() {
        let read = serde_json::to_value(MediaSource::Read { file_path: "a.png".into() }).unwrap();
        assert_eq!(read, serde_json::json!({ "kind": "read", "filePath": "a.png" }));
        let paste = serde_json::to_value(MediaSource::Paste { n: Some(3) }).unwrap();
        assert_eq!(paste, serde_json::json!({ "kind": "paste", "n": 3 }));
    }
}
