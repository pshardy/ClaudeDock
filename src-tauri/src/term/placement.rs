// Pure viewport-placement math: where the terminal window goes when shown.
//
// The viewport snaps flush against the panel on whichever side of the panel's
// monitor has more room, height-matched to the panel, clamped into the work
// area. All inputs and outputs are *physical* pixels (what `outer_position` /
// `outer_size` / `GetMonitorInfoW` report), so per-monitor DPI needs no
// conversion here. Recomputed on every show — the panel may have moved.

/// A window rectangle in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Never shrink the viewport below this — a terminal narrower than ~360px
/// physical is unusable and xterm's fit would go to a silly column count.
const MIN_W: i32 = 360;

/// Compute the viewport rect beside `panel` within the monitor `work` area.
///
/// `desired_w` is the width to keep if it fits (the user's last size, persisted
/// by the window-state plugin); `gap` is the visual gutter between the two
/// windows. Side choice: whichever side of the panel has more free width gets
/// the viewport; the width is clamped to that side's space (floored at
/// `MIN_W`, which may overlap the panel on a very narrow monitor — usable beats
/// strictly-tiled). Vertically the viewport matches the panel, clamped into
/// the work area.
pub fn place_viewport(panel: Rect, work: Rect, desired_w: i32, gap: i32) -> Rect {
    let space_left = (panel.x - work.x - gap).max(0);
    let space_right = ((work.x + work.w) - (panel.x + panel.w) - gap).max(0);

    // Prefer the roomier side; ties go right (the user's stated default).
    let (side_right, space) = if space_right >= space_left {
        (true, space_right)
    } else {
        (false, space_left)
    };

    let w = desired_w.min(space).max(MIN_W).min(work.w);
    let x = if side_right {
        panel.x + panel.w + gap
    } else {
        panel.x - gap - w
    };
    // Clamp horizontally into the work area (covers the MIN_W-overflow case).
    let x = x.max(work.x).min(work.x + work.w - w);

    let h = panel.h.min(work.h);
    let y = panel.y.max(work.y).min(work.y + work.h - h);

    Rect { x, y, w, h }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Rect = Rect { x: 0, y: 0, w: 2560, h: 1400 };

    #[test]
    fn panel_at_right_edge_places_viewport_to_its_left() {
        let panel = Rect { x: 2160, y: 100, w: 380, h: 540 };
        let r = place_viewport(panel, WORK, 720, 8);
        assert_eq!(r, Rect { x: 2160 - 8 - 720, y: 100, w: 720, h: 540 });
    }

    #[test]
    fn panel_at_left_edge_places_viewport_to_its_right() {
        let panel = Rect { x: 20, y: 100, w: 380, h: 540 };
        let r = place_viewport(panel, WORK, 720, 8);
        assert_eq!(r, Rect { x: 20 + 380 + 8, y: 100, w: 720, h: 540 });
    }

    #[test]
    fn width_shrinks_to_the_available_side_space() {
        // Panel near the right edge with only 500px to its right and lots to
        // the left — the left side wins and the full width fits there.
        let panel = Rect { x: 2000, y: 0, w: 60, h: 540 };
        let r = place_viewport(panel, WORK, 720, 8);
        assert!(r.x + r.w <= panel.x, "should sit fully left of the panel");
        assert_eq!(r.w, 720);

        // Now a desired width larger than either side: clamps to the bigger.
        let r = place_viewport(panel, WORK, 5000, 8);
        assert_eq!(r.w, 2000 - 8); // left space
        assert_eq!(r.x, 0);
    }

    #[test]
    fn min_width_holds_even_when_it_overlaps_the_panel() {
        // Tiny monitor: neither side has 360px free. The viewport keeps MIN_W
        // and is clamped inside the work area (overlap accepted).
        let work = Rect { x: 0, y: 0, w: 700, h: 500 };
        let panel = Rect { x: 160, y: 0, w: 380, h: 500 };
        let r = place_viewport(panel, work, 720, 8);
        assert_eq!(r.w, 360);
        assert!(r.x >= work.x && r.x + r.w <= work.x + work.w);
    }

    #[test]
    fn vertical_clamps_keep_the_viewport_inside_the_work_area() {
        // Panel hanging off the bottom: viewport y pulls up to fit.
        let panel = Rect { x: 2160, y: 1200, w: 380, h: 540 };
        let r = place_viewport(panel, WORK, 720, 8);
        assert_eq!(r.h, 540);
        assert_eq!(r.y, 1400 - 540);

        // Panel taller than the work area: height clamps to it.
        let tall = Rect { x: 2160, y: -50, w: 380, h: 2000 };
        let r = place_viewport(tall, WORK, 720, 8);
        assert_eq!(r.h, 1400);
        assert_eq!(r.y, 0);
    }

    #[test]
    fn ties_prefer_the_right_side() {
        let work = Rect { x: 0, y: 0, w: 2000, h: 600 };
        let panel = Rect { x: 800, y: 0, w: 400, h: 600 }; // 800 free each side
        let r = place_viewport(panel, work, 500, 0);
        assert_eq!(r.x, 1200, "equal space should land right of the panel");
        assert_eq!(r.w, 500);
    }
}
