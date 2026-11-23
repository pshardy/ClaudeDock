// Pure viewport-placement math: where the terminal window goes when shown.
//
// The viewport snaps flush against the panel on whichever side of the panel's
// monitor has more room, with the same top and height as the panel. All
// inputs and outputs are *physical* pixels, so per-monitor DPI needs no
// conversion here. Rects are the *visible* bounds (DWM extended frame
// bounds), not the outer rects: the outer rects include an invisible resize
// border, so aligning outer rects leaves the visible edges misaligned.
// `to_window_coords` converts the result back to what Tauri's setters take.
// `place_viewport` is the first placement of a terminal's viewport. After
// that, `relation_of`, `apply` and `follow` keep the viewport at the offset the
// user left it at: `term::show_viewport` uses them when the viewport is shown
// again, and `win::link_drag` uses them while either window is dragged.

/// A window rectangle in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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
/// strictly-tiled). Vertically the viewport copies the panel's top and height
/// exactly, without a work-area clamp. The user asked for the two windows to
/// line up, and a work-area clamp would break that whenever the panel itself
/// reaches past the work area.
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

    Rect { x, y: panel.y, w, h: panel.h }
}

/// Converts `target`, a visible rect, into the `(x, y, inner_w, inner_h)` that
/// `set_position` (outer position) and `set_size` (inner size) take.
///
/// The frame offsets come from the window's current `visible`, `outer` and
/// `inner` geometry. They depend only on the window style and the monitor
/// DPI, so they stay the same after the move unless the window changes
/// monitors. In that case the next show corrects the few-pixel error.
pub fn to_window_coords(target: Rect, visible: Rect, outer: Rect, inner: (i32, i32)) -> (i32, i32, i32, i32) {
    let x = target.x - (visible.x - outer.x);
    let y = target.y - (visible.y - outer.y);
    let inner_w = target.w - (visible.w - inner.0);
    let inner_h = target.h - (visible.h - inner.1);
    (x, y, inner_w, inner_h)
}

impl Rect {
    /// The same rect with the x and y axes swapped. The relation code is
    /// written for side-by-side windows only, and runs on transposed rects
    /// when the windows are stacked.
    fn transposed(self) -> Rect {
        Rect { x: self.y, y: self.x, w: self.h, h: self.w }
    }
}

/// Where one window sits relative to another, measured between visible rects.
///
/// `vertical` is false when the windows sit side by side and true when they
/// are stacked. `after` is true when the partner is right of the anchor
/// (side by side) or below it (stacked). `gap` is the distance between the
/// facing edges, and it is negative when the windows overlap. `cross` is the
/// offset along the other axis: the partner's top minus the anchor's top when
/// side by side, the partner's left minus the anchor's left when stacked.
/// Facing edges are used instead of a plain offset so that `mirrored` keeps
/// the same visual gap on the other side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Relation {
    pub vertical: bool,
    pub after: bool,
    pub gap: i32,
    pub cross: i32,
}

impl Relation {
    /// The partner moved to the anchor's opposite side on the same axis, with
    /// the same gap and cross offset.
    pub fn mirrored(self) -> Relation {
        Relation { after: !self.after, ..self }
    }
}

/// Distance between the facing edges of two rects along x. Negative when
/// their x ranges overlap.
fn separation_x(a: Rect, b: Rect) -> i32 {
    (b.x - (a.x + a.w)).max(a.x - (b.x + b.w))
}

/// Measures where `partner` sits relative to `anchor`.
///
/// The axis is the one along which the windows are further apart, so windows
/// placed one above the other are stacked and windows placed next to each
/// other are side by side. Ties count as side by side. The side is decided by
/// the centers, so an overlapping partner still gets a definite side.
pub fn relation_of(anchor: Rect, partner: Rect) -> Relation {
    let vertical = separation_x(anchor.transposed(), partner.transposed()) > separation_x(anchor, partner);
    let (a, p) = if vertical {
        (anchor.transposed(), partner.transposed())
    } else {
        (anchor, partner)
    };
    let after = 2 * p.x + p.w > 2 * a.x + a.w;
    let gap = if after { p.x - (a.x + a.w) } else { a.x - (p.x + p.w) };
    Relation { vertical, after, gap, cross: p.y - a.y }
}

/// Places a rect of size `(w, h)` beside `anchor` according to `rel`.
pub fn apply(anchor: Rect, rel: Relation, (w, h): (i32, i32)) -> Rect {
    if rel.vertical {
        return apply(anchor.transposed(), Relation { vertical: false, ..rel }, (h, w)).transposed();
    }
    let x = if rel.after {
        anchor.x + anchor.w + rel.gap
    } else {
        anchor.x - rel.gap - w
    };
    Rect { x, y: anchor.y + rel.cross, w, h }
}

/// How many pixels of `r` stick out of `work` along the relation's axis, on
/// both ends together. Zero means the rect fits along that axis.
fn overflow(r: Rect, work: Rect, vertical: bool) -> i32 {
    let (r, work) = if vertical { (r.transposed(), work.transposed()) } else { (r, work) };
    (work.x - r.x).max(0) + ((r.x + r.w) - (work.x + work.w)).max(0)
}

/// Computes where the partner window goes while `anchor` is dragged, and the
/// relation to keep using for the rest of the drag.
///
/// The partner keeps `rel` unless that would push it past an edge of `work`,
/// the work area of the anchor's monitor, along the relation's axis. That is
/// the left or right edge for side-by-side windows, and the top or bottom edge
/// for stacked ones. In that case the partner moves to the anchor's opposite
/// side, but only if it sticks out less there. The returned relation is the one
/// that was used, so a caller that feeds it back on the next mouse move keeps
/// the partner on its new side until that side overflows in turn. Overflow
/// along the other axis is ignored.
pub fn follow(anchor: Rect, rel: Relation, size: (i32, i32), work: Rect) -> (Rect, Relation) {
    let placed = apply(anchor, rel, size);
    let over = overflow(placed, work, rel.vertical);
    if over > 0 {
        let flipped = rel.mirrored();
        let alt = apply(anchor, flipped, size);
        if overflow(alt, work, rel.vertical) < over {
            return (alt, flipped);
        }
    }
    (placed, rel)
}

/// Where an unlinked viewport reopens, given its remembered rect `r` and the
/// full bounds and work area of the monitor that holds most of it.
///
/// A rect that lies entirely on `monitor` is returned unchanged, even if it
/// overlaps the taskbar. The panel can reach a few pixels past the work area,
/// such as 2 px at 150% scaling when it sits on the taskbar, and a viewport
/// aligned with it must reopen still aligned. Only a rect that sticks out of
/// its monitor, because a monitor was unplugged or rearranged, is pulled into
/// the work area with `clamp_into`.
pub fn reopen_rect(r: Rect, monitor: Rect, work: Rect) -> Rect {
    let inside = r.x >= monitor.x
        && r.y >= monitor.y
        && r.x + r.w <= monitor.x + monitor.w
        && r.y + r.h <= monitor.y + monitor.h;
    if inside {
        r
    } else {
        clamp_into(r, work)
    }
}

/// Where a saved rect goes when it is restored, given the full bounds and work
/// area of the monitor that holds most of it.
///
/// Like `reopen_rect`, a rect that lies entirely on `monitor` is returned
/// unchanged. A rect that sticks out of its monitor is first shrunk to fit
/// `work`, then moved into it. Shrinking matters when the rect was saved on a
/// larger monitor that is no longer connected; `clamp_into` alone would leave
/// the rect's far edge off screen.
pub fn fit_onto(r: Rect, monitor: Rect, work: Rect) -> Rect {
    if reopen_rect(r, monitor, work) == r {
        return r;
    }
    clamp_into(Rect { w: r.w.min(work.w), h: r.h.min(work.h), ..r }, work)
}

/// Moves `r` horizontally and vertically into `work`, keeping its size. A rect
/// larger than `work` is aligned to the work area's left or top edge.
pub fn clamp_into(r: Rect, work: Rect) -> Rect {
    let x = r.x.min(work.x + work.w - r.w).max(work.x);
    let y = r.y.min(work.y + work.h - r.h).max(work.y);
    Rect { x, y, ..r }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Rect = Rect { x: 0, y: 0, w: 2560, h: 1400 };

    #[test]
    fn relation_round_trips_through_apply() {
        let anchor = Rect { x: 1000, y: 200, w: 380, h: 540 };
        for partner in [
            Rect { x: 1388, y: 230, w: 720, h: 500 }, // right, 8 px gap
            Rect { x: 200, y: 150, w: 720, h: 600 },  // left, 80 px gap
            Rect { x: 1300, y: 200, w: 720, h: 540 }, // right, overlapping
        ] {
            let rel = relation_of(anchor, partner);
            assert_eq!(apply(anchor, rel, (partner.w, partner.h)), partner);
        }
        assert_eq!(
            relation_of(anchor, Rect { x: 1300, y: 200, w: 720, h: 540 }).gap,
            -80
        );
    }

    #[test]
    fn follow_keeps_the_offset_while_it_fits() {
        let rel = Relation { vertical: false, after: true, gap: 8, cross: 30 };
        let anchor = Rect { x: 500, y: 100, w: 380, h: 540 };
        let (r, kept) = follow(anchor, rel, (720, 540), WORK);
        assert_eq!(r, Rect { x: 888, y: 130, w: 720, h: 540 });
        assert_eq!(kept, rel);
    }

    #[test]
    fn follow_flips_when_the_partner_leaves_the_work_area() {
        let rel = Relation { vertical: false, after: true, gap: 8, cross: 0 };
        // The partner would end at 2000 + 380 + 8 + 720 = 3108, past 2560.
        let anchor = Rect { x: 2000, y: 100, w: 380, h: 540 };
        let (r, used) = follow(anchor, rel, (720, 540), WORK);
        assert!(!used.after);
        assert_eq!(r.x, 2000 - 8 - 720);
        assert_eq!(used.gap, 8);
    }

    #[test]
    fn follow_stays_flipped_while_the_new_side_fits() {
        // After the flip the relation is "left". Dragging back toward the
        // middle keeps it on the left, because the left side still fits.
        let rel = Relation { vertical: false, after: false, gap: 8, cross: 0 };
        let anchor = Rect { x: 1200, y: 100, w: 380, h: 540 };
        let (_, used) = follow(anchor, rel, (720, 540), WORK);
        assert_eq!(used, rel);
    }

    #[test]
    fn follow_keeps_the_side_when_the_other_side_is_worse() {
        // A narrow monitor where both sides overflow: the right side sticks
        // out 120 px, the left side 220 px, so no flip.
        let work = Rect { x: 0, y: 0, w: 1000, h: 800 };
        let rel = Relation { vertical: false, after: true, gap: 0, cross: 0 };
        let anchor = Rect { x: 200, y: 0, w: 500, h: 540 };
        let (_, used) = follow(anchor, rel, (420, 540), work);
        assert_eq!(used, rel);
    }

    #[test]
    fn viewport_drives_the_panel_through_the_inverted_relation() {
        // The drag measures the panel relative to the viewport. The panel is
        // left of the viewport, so dragging the viewport to the monitor's left
        // edge pushes the panel off-screen, and it flips right.
        let panel = Rect { x: 600, y: 100, w: 380, h: 540 };
        let vp = Rect { x: 988, y: 100, w: 720, h: 540 };
        let rel = relation_of(vp, panel); // panel relative to the viewport
        assert!(!rel.after);
        let dragged = Rect { x: 100, ..vp };
        let (r, used) = follow(dragged, rel, (panel.w, panel.h), WORK);
        assert!(used.after);
        assert_eq!(r.x, 100 + 720 + 8);
    }

    #[test]
    fn stacked_windows_get_a_vertical_relation() {
        let panel = Rect { x: 1000, y: 700, w: 380, h: 540 };
        let vp = Rect { x: 900, y: 100, w: 720, h: 592 }; // above, 8 px gap
        let rel = relation_of(panel, vp);
        assert_eq!(rel, Relation { vertical: true, after: false, gap: 8, cross: -100 });
        assert_eq!(apply(panel, rel, (vp.w, vp.h)), vp);
        // Side by side stays horizontal even with a large vertical offset.
        let beside = Rect { x: 1388, y: 400, w: 720, h: 540 };
        assert!(!relation_of(panel, beside).vertical);
    }

    #[test]
    fn follow_flips_stacked_windows_at_the_top_edge() {
        // The viewport sits above the panel. Dragging the panel up to y = 300
        // would put the viewport at 300 - 8 - 540 = -248, past the top, so it
        // moves below the panel instead.
        let rel = Relation { vertical: true, after: false, gap: 8, cross: -100 };
        let anchor = Rect { x: 1000, y: 300, w: 380, h: 540 };
        let (r, used) = follow(anchor, rel, (720, 540), WORK);
        assert!(used.vertical && used.after);
        assert_eq!(r, Rect { x: 900, y: 300 + 540 + 8, w: 720, h: 540 });
    }

    #[test]
    fn clamp_into_pulls_a_rect_back_onto_the_work_area() {
        let r = Rect { x: 3000, y: -100, w: 720, h: 540 };
        assert_eq!(clamp_into(r, WORK), Rect { x: 2560 - 720, y: 0, w: 720, h: 540 });
        let inside = Rect { x: 100, y: 100, w: 720, h: 540 };
        assert_eq!(clamp_into(inside, WORK), inside);
    }

    #[test]
    fn reopen_keeps_a_rect_that_overlaps_only_the_taskbar() {
        // Measured on a 7680 x 2160 monitor at 150% scaling with a 72 px
        // taskbar. The viewport is aligned with the panel, whose bottom edge
        // is at 2090, 2 px below the work area. Clamping into the work area
        // used to move it to y = 1041, 2 px above the panel.
        let monitor = Rect { x: 0, y: 0, w: 7680, h: 2160 };
        let work = Rect { x: 0, y: 0, w: 7680, h: 2088 };
        let vp = Rect { x: 545, y: 1043, w: 1849, h: 1047 };
        assert_eq!(reopen_rect(vp, monitor, work), vp);
    }

    #[test]
    fn reopen_pulls_a_rect_that_leaves_its_monitor_into_the_work_area() {
        let monitor = Rect { x: 0, y: 0, w: 2560, h: 1440 };
        let off_right = Rect { x: 2200, y: 100, w: 720, h: 540 };
        assert_eq!(reopen_rect(off_right, monitor, WORK), Rect { x: 2560 - 720, ..off_right });
        let off_bottom = Rect { x: 100, y: 1000, w: 720, h: 540 };
        assert_eq!(reopen_rect(off_bottom, monitor, WORK), Rect { y: 1400 - 540, ..off_bottom });
    }

    #[test]
    fn fit_onto_keeps_a_rect_on_its_monitor_and_shrinks_one_too_large() {
        let monitor = Rect { x: 0, y: 0, w: 2560, h: 1440 };
        // On the monitor and overlapping only the taskbar: unchanged.
        let on = Rect { x: 100, y: 900, w: 380, h: 540 };
        assert_eq!(fit_onto(on, monitor, WORK), on);
        // Saved 2000 px tall on a larger monitor: shrunk to the work area's
        // height and aligned to its top.
        let tall = Rect { x: 100, y: 50, w: 380, h: 2000 };
        assert_eq!(fit_onto(tall, monitor, WORK), Rect { x: 100, y: 0, w: 380, h: 1400 });
        // Small enough but off the right edge: moved, not resized.
        let off = Rect { x: 2400, y: 100, w: 380, h: 540 };
        assert_eq!(fit_onto(off, monitor, WORK), Rect { x: 2560 - 380, ..off });
        // Covering the whole monitor height, taskbar included: still on the
        // monitor, so not shrunk to the work area.
        let full = Rect { x: 0, y: 0, w: 380, h: 1440 };
        assert_eq!(fit_onto(full, monitor, WORK), full);
    }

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
    fn top_and_height_match_the_panel_even_past_the_work_area() {
        // Panel 2 px below the work area's bottom edge, as a panel snapped to
        // the taskbar measures at 150% scaling.
        let panel = Rect { x: 2160, y: 860, w: 380, h: 542 };
        let r = place_viewport(panel, WORK, 720, 8);
        assert_eq!((r.y, r.h), (860, 542));

        // Panel taller than the work area.
        let tall = Rect { x: 2160, y: -50, w: 380, h: 2000 };
        let r = place_viewport(tall, WORK, 720, 8);
        assert_eq!((r.y, r.h), (-50, 2000));
    }

    #[test]
    fn window_coords_add_back_the_frame_offsets() {
        // Geometry measured on the terminal window at 150% scaling: no
        // invisible border on top, 9 px on the left, right and bottom, and a
        // 2 px visible border around the client area.
        let visible = Rect { x: 573, y: 1032, w: 1822, h: 1060 };
        let outer = Rect { x: 564, y: 1032, w: 1840, h: 1069 };
        let inner = (1818, 1056);
        let target = Rect { x: 100, y: 200, w: 800, h: 600 };
        assert_eq!(to_window_coords(target, visible, outer, inner), (91, 200, 796, 596));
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
