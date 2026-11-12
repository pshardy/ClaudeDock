// Incremental reader for the images in one session transcript.
//
// A transcript is append-only JSONL. Claude Code stores every image the model
// sees as a content block on a `user` record:
//
// - An image the user pasted is a top-level `image` block. The record lists
//   the paste numbers the TUI shows as `[Image #N]` in `imagePasteIds`, in
//   block order.
// - An image a tool returned sits inside a `tool_result` block. Its
//   `tool_use_id` names the assistant `tool_use` block that asked for it. For
//   `Read`, that block's `input.file_path` is the path the TUI prints as
//   `Read(path)`.
//
// The reader keeps a byte offset, so each `poll` parses only the records that
// were appended since the last one. Each image is decoded once into a cache
// file, and the frontend loads it from there.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use base64::Engine;
use serde::Serialize;
use serde_json::Value;

/// Where an image in the transcript came from. The frontend uses it to label
/// the thumbnail and to match it with text in the terminal.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum MediaSource {
    /// Pasted by the user. `n` is the number the TUI shows as `[Image #N]`, or
    /// `None` when the record carries no paste number for this block.
    Paste { n: Option<u32> },
    /// Returned by the `Read` tool for `file_path`, as Claude passed it.
    Read { file_path: String },
    /// Returned by any other tool, such as an MCP screenshot tool.
    Tool { name: String },
}

/// One image from a session transcript, already written to the cache.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaItem {
    /// `<record uuid>-<k>`, where k counts the images in that record. Stable
    /// across reads, so a re-read of the same transcript produces the same ids.
    pub id: String,
    pub session_id: String,
    /// Absolute path of the cached image file.
    pub path: String,
    /// The block's `media_type`, such as `image/png`.
    pub media_type: String,
    pub source: MediaSource,
    /// The record's ISO 8601 timestamp, or an empty string if it has none.
    pub timestamp: String,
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
        // Most records carry neither a tool call nor an image. Checking the raw
        // bytes first skips parsing them, and image records can be megabytes.
        let has_tool_use = contains(line, b"\"tool_use\"");
        let has_image = contains(line, b"\"type\":\"image\"");
        if !has_tool_use && !has_image {
            return;
        }
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        // Subagent records. The main TUI never shows their images.
        if record.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let Some(content) = record
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
        else {
            return;
        };
        match record.get("type").and_then(Value::as_str) {
            Some("assistant") => self.remember_tool_uses(content),
            Some("user") if has_image => self.collect_images(&record, content, out),
            _ => {}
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

    fn collect_images(&self, record: &Value, content: &[Value], out: &mut Vec<MediaItem>) {
        let uuid = record.get("uuid").and_then(Value::as_str).unwrap_or("record");
        let timestamp = record
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let paste_ids: Vec<Option<u32>> = record
            .get("imagePasteIds")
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
                    for img in inner {
                        if img.get("type").and_then(Value::as_str) == Some("image") {
                            self.emit(uuid, &mut k, timestamp, img, source.clone(), out);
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
        });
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

    #[test]
    fn source_serializes_in_the_shape_the_frontend_reads() {
        let read = serde_json::to_value(MediaSource::Read { file_path: "a.png".into() }).unwrap();
        assert_eq!(read, serde_json::json!({ "kind": "read", "filePath": "a.png" }));
        let paste = serde_json::to_value(MediaSource::Paste { n: Some(3) }).unwrap();
        assert_eq!(paste, serde_json::json!({ "kind": "paste", "n": 3 }));
    }
}
