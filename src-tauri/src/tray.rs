// Tray attention badge: while any session is Waiting, the tray icon gains a red
// dot (bottom-right) and the tooltip says how many sessions need you — insight
// with the panel closed. The actor drives it off the canonical map (see
// `actor::emit`), so the badge can never disagree with the panel.
//
// The badged bitmap is the bundled icon with a disc composited over it in plain
// pixel math — no image crate, no extra asset to keep in sync with the icon.
// Both variants are built once and cached; swaps happen only when the waiting
// count crosses zero (the actor gates on count change).

use std::sync::OnceLock;
use tauri::{AppHandle, Runtime};

/// The tray's id, shared with the builder in `lib.rs` so we can look it up.
pub const TRAY_ID: &str = "claudedock-tray";

struct Icons {
    width: u32,
    height: u32,
    base: Vec<u8>,
    badged: Vec<u8>,
}

static ICONS: OnceLock<Option<Icons>> = OnceLock::new();

fn icons<R: Runtime>(app: &AppHandle<R>) -> &'static Option<Icons> {
    ICONS.get_or_init(|| {
        let icon = app.default_window_icon()?;
        let (width, height) = (icon.width(), icon.height());
        let base = icon.rgba().to_vec();
        let badged = draw_badge(base.clone(), width, height);
        Some(Icons {
            width,
            height,
            base,
            badged,
        })
    })
}

/// Composite a solid red disc (bottom-right, ~quarter of the icon, 1px
/// anti-aliased rim) over an RGBA buffer.
fn draw_badge(mut rgba: Vec<u8>, width: u32, height: u32) -> Vec<u8> {
    let (cx, cy) = (width as f32 * 0.70, height as f32 * 0.70);
    let radius = width.min(height) as f32 * 0.28;
    for y in 0..height {
        for x in 0..width {
            let d = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
            // 1 inside the disc, 0 outside, a linear ramp across the rim pixel.
            let cov = (radius - d + 0.5).clamp(0.0, 1.0);
            if cov > 0.0 {
                let i = ((y * width + x) * 4) as usize;
                let blend = |dst: u8, src: f32| {
                    (dst as f32 * (1.0 - cov) + src * cov).round() as u8
                };
                rgba[i] = blend(rgba[i], 239.0); // red-500, matching the panel
                rgba[i + 1] = blend(rgba[i + 1], 68.0);
                rgba[i + 2] = blend(rgba[i + 2], 68.0);
                rgba[i + 3] = blend(rgba[i + 3], 255.0);
            }
        }
    }
    rgba
}

/// Swap the tray icon + tooltip for the given waiting-session count. Callable
/// from any thread (the actor's); tray mutation is marshalled to main.
pub fn set_attention<R: Runtime>(app: &AppHandle<R>, waiting: usize) {
    let app = app.clone();
    let _ = app.clone().run_on_main_thread(move || {
        let Some(icons) = icons(&app) else { return };
        let Some(tray) = app.tray_by_id(TRAY_ID) else { return };
        let buf = if waiting > 0 { &icons.badged } else { &icons.base };
        let img = tauri::image::Image::new(buf, icons.width, icons.height);
        let _ = tray.set_icon(Some(img));
        let tooltip = match waiting {
            0 => "Claude Dock".to_string(),
            1 => "Claude Dock — 1 session needs you".to_string(),
            n => format!("Claude Dock — {n} sessions need you"),
        };
        let _ = tray.set_tooltip(Some(tooltip));
    });
}

#[cfg(test)]
mod tests {
    use super::draw_badge;

    #[test]
    fn badge_paints_the_disc_and_leaves_the_rest_alone() {
        // 16x16 transparent canvas: the disc center turns opaque red, the
        // top-left corner stays untouched.
        let (w, h) = (16u32, 16u32);
        let out = draw_badge(vec![0u8; (w * h * 4) as usize], w, h);
        let px = |x: u32, y: u32| {
            let i = ((y * w + x) * 4) as usize;
            (out[i], out[i + 1], out[i + 2], out[i + 3])
        };
        assert_eq!(px(11, 11), (239, 68, 68, 255), "disc center is solid red");
        assert_eq!(px(0, 0), (0, 0, 0, 0), "far corner untouched");
    }
}
