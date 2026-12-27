// The images and videos of a session on another PC, for the media strip.
//
// The dock there sends the list for each terminal that is open here. A file
// itself is asked for in parts, only when the window shows it. The window loads
// it from an address of the form
// `http://remote-media.localhost/<pc>/<terminal>/<item>`, which only the dock's
// own windows can use, and which `respond` serves. Nothing is written to a file
// here, and the answers forbid the webview to keep them.

use super::client::RemoteManager;
use super::proto::{self, Action};
use crate::media::MediaItem;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};
use tauri::http::{header, Request, Response, StatusCode};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, Runtime, UriSchemeResponder};

pub const SCHEME: &str = "remote-media";

/// The most bytes in one part. Terminal output waits while one is sent.
const PART: u64 = 128 * 1024;

/// The fewest bytes in a part that isn't the last one, and the longest time for
/// one answer to the window. A faulty dock could otherwise keep a request going
/// forever.
const MIN_PART: usize = 16 * 1024;
const ANSWER_WITHIN: Duration = Duration::from_secs(60);

/// How many requests of the window are answered at once.
const WORKERS: usize = 4;

/// The most bytes in one answer to the window. It asks for a longer video in
/// ranges. An image comes in one answer, so this also limits an image.
const MAX_ANSWER: u64 = 64 * 1024 * 1024;

/// The most bytes in an answer to a request for a range.
const MAX_RANGE: u64 = 1024 * 1024;

/// How many of a terminal's items are listed.
pub const MAX_ITEMS: usize = 2000;

/// One part of a file, as the dock that has the file answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Part {
    /// In base64.
    pub data: String,
    /// The size of the whole file.
    pub total: u64,
}

/// The types that are shown. Each is an image or a video that can't hold code,
/// which leaves out SVG.
fn shown_type(media_type: &str) -> Option<&'static str> {
    const SHOWN: [&str; 11] = [
        "image/png", "image/jpeg", "image/gif", "image/webp", "image/bmp", "image/avif", "image/x-icon",
        "video/mp4", "video/webm", "video/quicktime", "video/ogg",
    ];
    SHOWN.into_iter().find(|t| *t == media_type)
}

/// The id under which another PC knows an item. The item's own id can be a path,
/// which has no place in an address.
pub fn public_id(id: &str) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    id.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Reads a part of an item's file on this PC, for a dock on another PC. Only
/// files that the media strip here lists for the terminal can be read.
pub fn read_part<R: Runtime>(app: &AppHandle<R>, terminal: &str, item: &str, offset: u64) -> Result<Part, String> {
    let gone = || "That image is no longer there.".to_string();
    let list = app.try_state::<crate::media::MediaState>().ok_or_else(gone)?.get(terminal);
    let item = list.items.iter().find(|i| public_id(&i.id) == item).ok_or_else(gone)?;
    let mut file = std::fs::File::open(&item.path).map_err(|_| gone())?;
    let total = file.metadata().map_err(|_| gone())?.len();
    let mut data = Vec::new();
    file.seek(SeekFrom::Start(offset)).and_then(|_| file.take(PART).read_to_end(&mut data)).map_err(|_| gone())?;
    Ok(Part { data: STANDARD.encode(data), total })
}

/// Makes the items of `terminal` on `pc` ready for the window: safe texts, and
/// the address in place of the path.
pub fn accept(pc: &str, terminal: &str, mut items: Vec<MediaItem>) -> Vec<MediaItem> {
    use crate::media::reader::MediaSource;
    items.truncate(MAX_ITEMS);
    items.retain_mut(|i| {
        let text = |t: &mut String| *t = proto::clean(t, 1000);
        text(&mut i.session_id);
        text(&mut i.timestamp);
        match &mut i.source {
            MediaSource::Paste { .. } => {}
            MediaSource::Tool { name } => text(name),
            MediaSource::Read { file_path } | MediaSource::Video { file_path } | MediaSource::File { file_path } => {
                text(file_path)
            }
        }
        i.path = format!("http://{SCHEME}.localhost/{pc}/{terminal}/{}", i.id);
        proto::is_id(&i.id) && shown_type(&i.media_type).is_some()
    });
    items
}

/// The first and the last byte that a `Range` header asks for. Only the forms
/// `bytes=a-` and `bytes=a-b`, which are the ones that a video player uses.
fn range(header: &str) -> Option<(u64, Option<u64>)> {
    let (from, to) = header.trim().strip_prefix("bytes=")?.split_once('-')?;
    let to = if to.is_empty() { None } else { Some(to.parse().ok()?) };
    Some((from.parse().ok()?, to))
}

/// Answers a request of the window later, on one of a few threads of its own.
/// Slow answers of one PC then can't take the threads that the dock needs for
/// everything else.
pub fn serve<R: Runtime>(app: &AppHandle<R>, window: &str, request: Request<Vec<u8>>, responder: UriSchemeResponder) {
    type Work = Box<dyn FnOnce() + Send>;
    static QUEUE: OnceLock<Mutex<mpsc::Sender<Work>>> = OnceLock::new();
    if window != "terminal" {
        return responder.respond(failed(StatusCode::NOT_FOUND));
    }
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Work>();
        let rx = Arc::new(Mutex::new(rx));
        for _ in 0..WORKERS {
            let rx = rx.clone();
            std::thread::spawn(move || loop {
                let work = rx.lock().unwrap_or_else(|p| p.into_inner()).recv();
                match work {
                    Ok(work) => work(),
                    Err(_) => return,
                }
            });
        }
        Mutex::new(tx)
    });
    let app = app.clone();
    let work: Work = Box::new(move || responder.respond(respond(&app, &request)));
    let _ = queue.lock().unwrap_or_else(|p| p.into_inner()).send(work);
}

fn failed(status: StatusCode) -> Response<Vec<u8>> {
    Response::builder().status(status).body(Vec::new()).unwrap_or_default()
}

fn respond<R: Runtime>(app: &AppHandle<R>, request: &Request<Vec<u8>>) -> Response<Vec<u8>> {
    let path: Vec<&str> = request.uri().path().trim_start_matches('/').split('/').collect();
    let [pc, terminal, item] = path[..] else { return failed(StatusCode::NOT_FOUND) };
    let Some(mgr) = app.try_state::<RemoteManager>() else { return failed(StatusCode::NOT_FOUND) };
    let kind = mgr
        .media(pc, terminal)
        .and_then(|m| m.items.into_iter().find(|i| i.id == item))
        .and_then(|i| shown_type(&i.media_type));
    let Some(kind) = kind else { return failed(StatusCode::NOT_FOUND) };
    let asked = request.headers().get(header::RANGE).and_then(|v| range(v.to_str().ok()?));

    let from = asked.map_or(0, |(from, _)| from);
    let most = match asked {
        Some((_, to)) => to.map_or(MAX_RANGE, |to| to.saturating_sub(from).saturating_add(1)).min(MAX_RANGE),
        None => MAX_ANSWER,
    };
    let started = Instant::now();
    let mut body = Vec::new();
    let total = loop {
        let at = from + body.len() as u64;
        let action = Action::Media { terminal: terminal.to_string(), item: item.to_string(), offset: at };
        let Some(part) = mgr.ask(pc, action).ok().and_then(|o| o.media) else {
            return failed(StatusCode::BAD_GATEWAY);
        };
        let Ok(data) = STANDARD.decode(&part.data) else { return failed(StatusCode::BAD_GATEWAY) };
        if asked.is_none() && part.total > MAX_ANSWER {
            return failed(StatusCode::PAYLOAD_TOO_LARGE);
        }
        let end = data.is_empty() || at + data.len() as u64 >= part.total;
        if !end && (data.len() < MIN_PART || started.elapsed() > ANSWER_WITHIN) {
            return failed(StatusCode::BAD_GATEWAY);
        }
        body.extend(data);
        if end || body.len() as u64 >= most {
            break part.total;
        }
    };
    body.truncate(most as usize);
    let mut answer = Response::builder()
        .header(header::CONTENT_TYPE, kind)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::ACCEPT_RANGES, "bytes");
    if asked.is_some() {
        if body.is_empty() {
            return failed(StatusCode::RANGE_NOT_SATISFIABLE);
        }
        let last = from + body.len() as u64 - 1;
        answer = answer
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {from}-{last}/{total}"));
    }
    answer.body(body).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_of_a_video_player_are_read() {
        assert_eq!(range("bytes=0-"), Some((0, None)));
        assert_eq!(range("bytes=100-199"), Some((100, Some(199))));
        for bad in ["bytes=-5", "bytes=a-b", "items=1-2", "bytes=1-2,4-5"] {
            assert_eq!(range(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_harmless_items_with_an_address_here_are_taken() {
        let item = |id: &str, kind: &str| -> MediaItem {
            serde_json::from_value(serde_json::json!({
                "id": id, "sessionId": "s", "path": "C:\\Windows\\win.ini", "mediaType": kind,
                "source": {"kind": "read", "filePath": "a\u{1b}[31m.png"}, "timestamp": "", "turn": 1
            }))
            .unwrap()
        };
        let items = accept("desk", "t1-0", vec![item("u-0", "image/png"), item("u-1", "image/svg+xml"), item("../x", "image/png")]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, "http://remote-media.localhost/desk/t1-0/u-0");
        assert_eq!(items[0].source, crate::media::reader::MediaSource::Read { file_path: "a[31m.png".into() });
    }
}
