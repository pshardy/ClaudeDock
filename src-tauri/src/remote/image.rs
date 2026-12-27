// Pastes an image into a terminal of another PC.
//
// Claude Code reads a pasted image from the clipboard of the PC that it runs on.
// For a session on another PC, that is the wrong clipboard. So the dock here
// sends the image as a PNG, in parts, and the dock there saves it as a file and
// answers with the path. Pasting the path of an image into Claude Code attaches
// the image.
//
// The dock that receives an image chooses the folder and the file name itself.
// It deletes the files after a day. Claude Code has its own copy by then.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The most bytes of the PNG in one part. It is small, so that a slow connection
/// delivers each part long before the dock there counts it as silence
/// (`proto::DEAD_AFTER`).
const PART: usize = 64 * 1024;

/// The largest PNG that is sent or accepted.
const MAX_IMAGE: usize = 30 * 1024 * 1024;

const KEPT: Duration = Duration::from_secs(24 * 3600);
const PRUNE_EVERY: Duration = Duration::from_secs(3600);

const PNG_START: &[u8] = b"\x89PNG\r\n\x1a\n";

/// An RGBA image as a PNG.
pub fn to_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let written = encoder.write_header().and_then(|mut w| w.write_image_data(rgba));
    written.map_err(|e| format!("Couldn't read the image from the clipboard: {e}"))?;
    Ok(out)
}

/// The parts to send, each with whether it is the last one.
pub fn parts(png: &[u8]) -> Result<Vec<(String, bool)>, String> {
    if png.len() > MAX_IMAGE {
        return Err(format!("The image is too large. The limit is {} MB.", MAX_IMAGE / 1024 / 1024));
    }
    let count = png.len().div_ceil(PART);
    Ok(png.chunks(PART).enumerate().map(|(i, c)| (STANDARD.encode(c), i + 1 == count)).collect())
}

/// An image that is arriving from one other dock.
#[derive(Default)]
pub struct Incoming {
    data: Vec<u8>,
}

impl Incoming {
    /// Takes a part. Returns the whole image after the last one. `first` drops
    /// what is left of an image that never arrived completely.
    pub fn take(&mut self, first: bool, part: &str, last: bool) -> Result<Option<Vec<u8>>, String> {
        if first {
            self.data.clear();
        }
        let bytes = STANDARD.decode(part).map_err(|_| "The image arrived damaged.".to_string())?;
        if self.data.len() + bytes.len() > MAX_IMAGE {
            self.data = Vec::new();
            return Err("The image is too large.".to_string());
        }
        self.data.extend(bytes);
        if !last {
            return Ok(None);
        }
        let image = std::mem::take(&mut self.data);
        if !image.starts_with(PNG_START) {
            return Err("The image arrived damaged.".to_string());
        }
        Ok(Some(image))
    }
}

/// Deletes old images now and every hour while the dock runs.
pub fn start_pruning() {
    std::thread::spawn(|| loop {
        if let Some(dir) = folder().filter(|d| is_own(d)) {
            prune(&dir, KEPT);
        }
        std::thread::sleep(PRUNE_EVERY);
    });
}

/// Whether `dir` is a real folder. A link could lead to somebody else's files.
fn is_own(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// Deletes the images in `dir` that are older than `kept`, and no other file.
fn prune(dir: &Path, kept: Duration) {
    for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = file.file_name();
        let ours = name.to_str().is_some_and(|n| n.starts_with("image-") && n.ends_with(".png"));
        let age = file.metadata().and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok());
        if ours && age.is_some_and(|a| a > kept) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

/// Saves an image that arrived, and returns its path.
pub fn save(png: &[u8]) -> Result<String, String> {
    let dir = folder().ok_or("There is no folder for the image.")?;
    let failed = |e: std::io::Error| format!("The image couldn't be saved there: {e}");
    std::fs::create_dir_all(&dir).map_err(failed)?;
    if !is_own(&dir) {
        return Err("The folder for pasted images there is a link, so nothing was saved.".to_string());
    }
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = dir.join(format!("image-{}-{n}.png", chrono::Utc::now().timestamp_millis()));
    std::fs::write(&path, png).map_err(failed)?;
    Ok(path.to_string_lossy().into_owned())
}

/// A folder of the dock's own, which other users of the PC can't read.
fn folder() -> Option<PathBuf> {
    let root = if crate::devbuild::IS_DEBUG { "ClaudeDock-dev" } else { "ClaudeDock" };
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(root).join("pasted"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_arrives_as_it_was_sent() {
        let (w, h) = (600u32, 600u32);
        // Noise, so that the PNG is larger than one part.
        let mut x = 1u32;
        let rgba: Vec<u8> = (0..w * h * 4)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect();
        let png = to_png(&rgba, w, h).unwrap();
        let parts = parts(&png).unwrap();
        assert!(parts.len() > 1);
        let mut incoming = Incoming::default();
        // An earlier image broke off.
        assert_eq!(incoming.take(true, &parts[0].0, false), Ok(None));
        let mut got = None;
        for (i, (part, last)) in parts.iter().enumerate() {
            got = incoming.take(i == 0, part, *last).unwrap();
            assert_eq!(got.is_some(), *last);
        }
        assert!(got.unwrap() == png);
    }

    #[test]
    fn only_old_pasted_images_are_deleted() {
        let dir = std::env::temp_dir().join(format!("claude-dock-pasted-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["image-1-0.png", "notes.txt"] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        prune(&dir, KEPT);
        assert!(dir.join("image-1-0.png").exists());
        std::thread::sleep(Duration::from_millis(20));
        prune(&dir, Duration::from_millis(1));
        assert!(!dir.join("image-1-0.png").exists() && dir.join("notes.txt").exists());
        assert!(is_own(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!is_own(&dir));
    }

    #[test]
    fn only_a_png_of_a_sensible_size_is_accepted() {
        let mut incoming = Incoming::default();
        assert!(incoming.take(true, &STANDARD.encode(b"MZ program"), true).is_err());
        assert!(incoming.take(true, "not base64!", true).is_err());
        let part = STANDARD.encode(vec![0u8; MAX_IMAGE / 2 + 1]);
        assert!(incoming.take(true, &part, false).is_ok());
        assert!(incoming.take(false, &part, false).is_err());
        assert!(parts(&vec![0u8; MAX_IMAGE + 1]).is_err());
        assert!(to_png(&[0; 3], 1, 1).is_err());
    }
}
