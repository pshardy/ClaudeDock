// `file_links_exist` and `file_link_open`: open a file that a dock terminal
// printed a reference to.
//
// Claude Code refers to files in two ways, and the viewport (XtermPane) catches
// both. A markdown link becomes an OSC 8 hyperlink whose URI is the path as
// Claude wrote it: usually relative to the session's folder, with no `file:`
// scheme. A plain `path:line` reference arrives as text, and the viewport's link
// provider matches it. Either way the viewport sends the raw link text and the
// terminal's folder, and this module resolves it against the filesystem.
//
// A resolved path opens as follows:
//   - a folder opens in Explorer;
//   - a text file opens in VS Code at the referenced line;
//   - any other file opens with its Windows default app.
// Text files skip the Windows default because it is usually wrong for source
// code. `.ts` is registered to Media Player (the MPEG transport stream format),
// and `.tsx`, `.rs` and `.json` have no default, so Windows would show its "How
// do you want to open this file?" dialog. Without VS Code, text files fall back
// to the Windows default.
//
// Link targets come from terminal output, which any program can write, so a
// link can name anything. Two rules follow from that. A file that Windows would
// execute when opened is selected in Explorer instead (see `runs_code`); VS Code
// never executes a file, so text files skip this check. And a UNC target
// (`\\host\share`) is refused, because touching it makes Windows contact that
// host over SMB and possibly send the user's NTLM credentials. A relative path
// under a terminal that itself runs in a network folder is still allowed.
//
// Both commands are async because Tauri runs a synchronous command on the main
// thread, and a path on a slow or network drive would freeze the UI. The file
// system work runs on the blocking thread pool.

use std::io::Read;
use std::path::{Path, PathBuf};

/// For each candidate, whether it names an existing file or folder. The
/// viewport's link provider calls this before it underlines a plain-text path,
/// so text that only looks like a path (`e.g.`, `v2.1`) never becomes a link.
#[tauri::command]
pub async fn file_links_exist(cwd: String, candidates: Vec<String>) -> Vec<bool> {
    tauri::async_runtime::spawn_blocking(move || {
        candidates
            .iter()
            .map(|c| resolve(&cwd, c).is_some())
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// Open the file or folder that `target` names. `target` is the raw link text:
/// a path that is absolute or relative to `cwd`, or a `file:` URI. It may end
/// with a line reference (`:42`, `:42:7`, `:42-50` or `#L42`) or with a
/// markdown heading fragment (`#usage`), which is ignored.
#[tauri::command]
pub async fn file_link_open(cwd: String, target: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || open_target(&cwd, &target))
        .await
        .map_err(|e| format!("Couldn't open the link: {e}"))?
}

/// Returns the absolute path of the image or video that `target` names, for
/// the viewport's hover preview, and adds that one file to the asset protocol
/// scope so the webview can load it. `target` is resolved like a link to open.
/// Returns `None` for a missing file, a folder, or a file whose extension is
/// not in `preview_kind`. The scope grows only by files the user hovered.
#[tauri::command]
pub async fn media_preview_src(app: tauri::AppHandle, cwd: String, target: String) -> Option<String> {
    let path = tauri::async_runtime::spawn_blocking(move || {
        let (path, _) = resolve(&cwd, &target)?;
        (path.is_file() && preview_kind(&path).is_some()).then_some(path)
    })
    .await
    .ok()??;
    use tauri::Manager;
    if let Err(e) = app.asset_protocol_scope().allow_file(&path) {
        crate::logging::log(&format!("PREVIEW scope refused {}: {e}", path.display()));
        return None;
    }
    Some(path.to_string_lossy().into_owned())
}

/// Opens a media strip image in its Windows default program, or with `reveal`,
/// selects it in Explorer. `original` is the file Claude read, when there is
/// one. It is used if it still exists, and otherwise `cached` is, the copy
/// decoded from the transcript. Only image and video files are accepted (see
/// `preview_kind`), so a path taken from a transcript can never run a program.
/// UNC paths are refused, for the reason in the module comment. Returns the
/// path that was opened.
#[tauri::command]
pub async fn media_open(cached: String, original: Option<String>, reveal: bool) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = original
            .filter(|p| !is_unc(p))
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from(&cached));
        if is_unc(&path.to_string_lossy()) || !path.is_file() {
            return Err(format!("No such file: {}", path.display()));
        }
        if preview_kind(&path).is_none() {
            return Err(format!("Not an image or video: {}", path.display()));
        }
        crate::logging::log(&format!("MEDIA {} {}", if reveal { "reveal" } else { "open" }, path.display()));
        let result = if reveal {
            tauri_plugin_opener::reveal_item_in_dir(&path)
        } else {
            tauri_plugin_opener::open_path(&path, None::<&str>)
        };
        result
            .map(|_| path.to_string_lossy().into_owned())
            .map_err(|e| format!("Couldn't open {}: {e}", path.display()))
    })
    .await
    .map_err(|e| format!("Couldn't open the file: {e}"))?
}

/// Whether the webview can preview the file, judged by its extension:
/// `"image"`, `"video"`, or `None`. The video formats are the ones WebView2
/// plays without extra codecs.
fn preview_kind(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "avif" => Some("image"),
        "mp4" | "webm" | "m4v" | "mov" => Some("video"),
        _ => None,
    }
}

fn open_target(cwd: &str, target: &str) -> Result<(), String> {
    let (path, fref) =
        resolve(cwd, target).ok_or_else(|| format!("No such file or folder: {target}"))?;
    crate::logging::log(&format!("LINK open {}", path.display()));

    if path.is_file() && is_text(&path) && open_in_vscode(&path, &fref) {
        return Ok(());
    }
    if path.is_file() && runs_code(&path) {
        return tauri_plugin_opener::reveal_item_in_dir(&path)
            .map_err(|e| format!("Couldn't show {}: {e}", path.display()));
    }
    tauri_plugin_opener::open_path(&path, None::<&str>)
        .map_err(|e| format!("Couldn't open {}: {e}", path.display()))
}

/// A link target split into its path and the line and column it points at.
#[derive(Debug, PartialEq)]
struct FileRef {
    path: String,
    line: Option<u32>,
    col: Option<u32>,
}

/// Split link text into a path and an optional line and column. A `file:` URI
/// becomes a plain path, percent-decoded. Text with no line reference keeps
/// its whole text as the path.
fn parse(target: &str) -> FileRef {
    let mut path = target.trim();
    let mut line = None;
    let mut col = None;

    if let Some((head, frag)) = path.rsplit_once('#') {
        if let Some((l, c)) = parse_fragment(frag) {
            path = head;
            line = Some(l);
            col = c;
        }
    }
    if line.is_none() {
        if let Some((head, l, c)) = split_line_suffix(path) {
            path = head;
            line = Some(l);
            col = c;
        }
    }
    FileRef {
        path: strip_file_scheme(path),
        line,
        col,
    }
}

/// A GitHub-style fragment: `L42`, `L42C7`, `L42-L50`, or a bare `42`.
fn parse_fragment(frag: &str) -> Option<(u32, Option<u32>)> {
    let frag = frag.split('-').next()?;
    let frag = frag.strip_prefix('L').unwrap_or(frag);
    match frag.split_once(['C', 'c']) {
        Some((l, c)) => Some((number(l)?, Some(number(c)?))),
        None => Some((number(frag)?, None)),
    }
}

/// A trailing `:42`, `:42:7` or `:42-50`, returned as the text before it plus
/// the line and column. A drive letter's colon never matches, because a line
/// reference must be all digits.
fn split_line_suffix(s: &str) -> Option<(&str, u32, Option<u32>)> {
    let (head, last) = s.rsplit_once(':')?;
    if let Some((first, end)) = last.split_once('-') {
        number(end)?;
        return Some((head, number(first)?, None));
    }
    let last = number(last)?;
    match head.rsplit_once(':') {
        Some((path, prev)) if number(prev).is_some() => Some((path, number(prev)?, Some(last))),
        _ => Some((head, last, None)),
    }
}

fn number(s: &str) -> Option<u32> {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

/// Turn a `file:` URI into a path; return any other text unchanged.
/// `file:///D:/x` becomes `D:/x`. The host `localhost` or this computer's name
/// means a local file, the form many tools emit (`file://MYPC/D:/x`). Any other
/// host becomes the UNC path `//host/share`, which `resolve` refuses.
fn strip_file_scheme(s: &str) -> String {
    if !s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")) {
        return s.to_string();
    }
    let rest = &s[5..];
    let path = match rest.strip_prefix("//") {
        None => rest.to_string(),
        Some(r) => {
            let (host, tail) = r.split_once('/').unwrap_or((r, ""));
            let local = host.is_empty()
                || host.eq_ignore_ascii_case("localhost")
                || std::env::var("COMPUTERNAME").is_ok_and(|n| host.eq_ignore_ascii_case(&n));
            if !local {
                format!("//{r}")
            } else if has_drive(tail) {
                tail.to_string()
            } else {
                format!("/{tail}")
            }
        }
    };
    percent_decode(&path)
}

fn has_drive(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Decode `%XX` escapes. A `%` that is not followed by 2 hex digits is kept.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(hi), Some(lo)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(hi << 4 | lo);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}

/// The existing file or folder that `target` names, with its parsed line
/// reference. A relative path resolves against `cwd`, and a leading `~` against
/// the user's profile folder. A UNC target is refused (see the module comment).
/// A path that does not exist as written is tried again in 2 other forms: with
/// a `#fragment` removed, because a markdown link may point at a heading; and
/// percent-decoded, because a markdown link may encode a space as `%20`.
fn resolve(cwd: &str, target: &str) -> Option<(PathBuf, FileRef)> {
    let fref = parse(target);
    let mut tries = vec![fref.path.clone()];
    if let Some((head, _)) = fref.path.rsplit_once('#') {
        tries.push(head.to_string());
    }
    if fref.path.contains('%') {
        tries.push(percent_decode(&fref.path));
    }
    let path = tries
        .iter()
        .filter(|p| !p.is_empty() && !is_unc(p))
        .map(|p| absolute(cwd, p))
        .find(|p| p.exists())?;
    Some((path, fref))
}

/// Whether a path names a network share or a device namespace: it starts with
/// 2 separators, as in `\\host\share`, `//host/share`, `\\?\` and `\\.\`.
fn is_unc(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 2 && matches!(b[0], b'\\' | b'/') && matches!(b[1], b'\\' | b'/')
}

fn absolute(cwd: &str, path: &str) -> PathBuf {
    let path = path.replace('/', "\\");
    if let Some(rest) = path.strip_prefix("~\\") {
        if let Some(home) = std::env::var_os("USERPROFILE") {
            return Path::new(&home).join(rest);
        }
    }
    // `join` replaces `cwd` when `path` is absolute, and keeps only the drive
    // of `cwd` when `path` is rooted without one (`\x`).
    Path::new(cwd).join(path)
}

/// Whether opening this file with its default app could run code. Covers the
/// extensions in PATHEXT, plus the shortcuts, installers, scripts and help
/// formats that Windows' Attachment Manager treats as high risk.
fn runs_code(path: &Path) -> bool {
    #[rustfmt::skip]
    const EXTRA: &[&str] = &[
        "exe", "com", "bat", "cmd", "vb", "vbs", "vbe", "js", "jse", "ws", "wsc", "wsf", "wsh",
        "sct", "msc", "msh", "ps1", "ps1xml", "ps2", "psc1", "psm1", "lnk", "url", "website",
        "scr", "pif", "cpl", "msi", "msp", "mst", "msix", "msixbundle", "appx", "appxbundle",
        "application", "appref-ms", "hta", "chm", "hlp", "reg", "jar", "gadget", "inf", "ins",
        "isp", "scf", "shb", "shs", "xll", "settingcontent-ms", "library-ms", "search-ms",
        "searchconnector-ms", "diagcab", "py", "pyw", "dll", "sys",
    ];
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let ext = ext.to_ascii_lowercase();
    if EXTRA.contains(&ext.as_str()) {
        return true;
    }
    std::env::var("PATHEXT").is_ok_and(|v| {
        v.split(';')
            .any(|p| p.trim_start_matches('.').eq_ignore_ascii_case(&ext))
    })
}

/// Whether a file is text: its first 8 KB contain no NUL byte. This is the
/// check git uses. It sends a UTF-16 text file to the Windows default instead
/// of VS Code, which is acceptable because such files are rare in a repo.
fn is_text(path: &Path) -> bool {
    let mut buf = [0u8; 8192];
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let n = f.read(&mut buf).unwrap_or(0);
    !buf[..n].contains(&0)
}

/// Open `path` in VS Code at the referenced line, through the `code` command
/// on PATH. Returns false when VS Code is not installed or did not start.
#[cfg(windows)]
fn open_in_vscode(path: &Path, fref: &FileRef) -> bool {
    use std::os::windows::process::CommandExt;

    /// `code` is a batch file, so it runs inside cmd.exe. This flag stops that
    /// console from flashing on screen.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let path_var = std::env::var("PATH").unwrap_or_default();
    let Some(code) = crate::term::find_in_path(&path_var, "code.cmd") else {
        return false;
    };
    // `-g file:line:col` opens the file at that position.
    let mut goto = path.display().to_string();
    if let Some(line) = fref.line {
        goto.push_str(&format!(":{line}"));
        if let Some(col) = fref.col {
            goto.push_str(&format!(":{col}"));
        }
    }
    std::process::Command::new(code)
        .arg("-g")
        .arg(goto)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .is_ok()
}

#[cfg(not(windows))]
fn open_in_vscode(_path: &Path, _fref: &FileRef) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_kind_accepts_only_images_and_videos() {
        assert_eq!(preview_kind(Path::new(r"D:\x\Shot.PNG")), Some("image"));
        assert_eq!(preview_kind(Path::new("clip.mp4")), Some("video"));
        assert_eq!(preview_kind(Path::new("notes.md")), None);
        assert_eq!(preview_kind(Path::new("no_extension")), None);
    }

    fn fr(path: &str, line: Option<u32>, col: Option<u32>) -> FileRef {
        FileRef {
            path: path.to_string(),
            line,
            col,
        }
    }

    #[test]
    fn parses_line_suffixes() {
        assert_eq!(parse("src/a.ts"), fr("src/a.ts", None, None));
        assert_eq!(parse("src/a.ts:42"), fr("src/a.ts", Some(42), None));
        assert_eq!(parse("src/a.ts:42:7"), fr("src/a.ts", Some(42), Some(7)));
        assert_eq!(parse("src/a.ts:42-50"), fr("src/a.ts", Some(42), None));
        assert_eq!(parse(r"D:\x\a.rs:9"), fr(r"D:\x\a.rs", Some(9), None));
        assert_eq!(parse(r"D:\x\a.rs"), fr(r"D:\x\a.rs", None, None));
    }

    #[test]
    fn parses_fragments() {
        assert_eq!(parse("a.ts#L42"), fr("a.ts", Some(42), None));
        assert_eq!(parse("a.ts#L42C7"), fr("a.ts", Some(42), Some(7)));
        assert_eq!(parse("a.ts#L42-L50"), fr("a.ts", Some(42), None));
        assert_eq!(parse("a.md#heading"), fr("a.md#heading", None, None));
    }

    #[test]
    fn strips_file_uris() {
        assert_eq!(parse("file:///D:/x/a%20b.ts").path, "D:/x/a b.ts");
        assert_eq!(parse("file://localhost/D:/x").path, "D:/x");
        assert_eq!(parse("file://server/share/a").path, "//server/share/a");
        let host = std::env::var("COMPUTERNAME").unwrap_or_default();
        if !host.is_empty() {
            assert_eq!(parse(&format!("file://{host}/D:/x")).path, "D:/x");
        }
        assert_eq!(parse("FILE:///D:/x#L3"), fr("D:/x", Some(3), None));
        assert_eq!(
            parse("file:///D:/x/a.ts:42"),
            fr("D:/x/a.ts", Some(42), None)
        );
    }

    #[test]
    fn percent_decode_keeps_bad_escapes() {
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("a%zzb"), "a%zzb");
        assert_eq!(percent_decode("%4"), "%4");
    }

    #[test]
    fn resolves_relative_to_cwd() {
        let cwd = env!("CARGO_MANIFEST_DIR");
        let (p, f) = resolve(cwd, "src/commands/file_link.rs:10").unwrap();
        assert!(p.ends_with(r"src\commands\file_link.rs"));
        assert_eq!(f.line, Some(10));
        assert!(resolve(cwd, "src").is_some());
        assert!(resolve(cwd, "Cargo.toml#dependencies").is_some());
        assert!(resolve(cwd, "e.g.").is_none());
        assert!(resolve(cwd, "").is_none());
    }

    #[test]
    fn refuses_unc_targets() {
        let cwd = env!("CARGO_MANIFEST_DIR");
        assert!(resolve(cwd, r"\\localhost\c$\Windows").is_none());
        assert!(resolve(cwd, "//localhost/c$/Windows").is_none());
        assert!(resolve(cwd, "file://localhost2/share/x").is_none());
        assert!(resolve(cwd, r"\\?\C:\Windows").is_none());
        assert!(resolve(cwd, "%5C%5Clocalhost%5Cc$%5CWindows").is_none());
    }

    #[test]
    fn flags_executables() {
        assert!(runs_code(Path::new("a.EXE")));
        assert!(runs_code(Path::new("setup.lnk")));
        assert!(!runs_code(Path::new("a.png")));
        assert!(!runs_code(Path::new("Makefile")));
    }
}
