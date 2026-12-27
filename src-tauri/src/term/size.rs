// Which viewer decides the size of a terminal.
//
// A pseudo-terminal has one size, and the program in it draws for that size.
// When the dock's own window and a dock on another PC show the same terminal,
// each has room for a different number of rows and columns. The viewer that the
// user used last decides. The others show the terminal at that size and take
// over when the user clicks or types in them.
//
// Without a viewer on another PC, the dock's own window always decides, and
// nothing here changes what it does.

use crate::ptyhost::fanout::ViewerId;

/// Rows and columns.
pub type Grid = (u16, u16);

/// The sizes that the viewers of one terminal have room for.
#[derive(Debug, Default)]
pub struct SizeShare {
    wanted: Vec<(ViewerId, Grid)>,
    /// The remote viewer that decides. `None` means the dock's own window.
    remote_owner: Option<u64>,
    /// The size last given to the terminal.
    applied: Option<Grid>,
    /// A remote viewer that decided has left, and nobody has used the terminal
    /// since.
    vacant: bool,
}

impl SizeShare {
    fn owner(&self) -> ViewerId {
        self.remote_owner.map_or(ViewerId::Local, ViewerId::Remote)
    }

    fn apply_owner(&mut self) -> Option<Grid> {
        let owner = self.owner();
        let grid = self.wanted.iter().find(|(v, _)| *v == owner).map(|(_, g)| *g)?;
        // Windows redraws the whole screen on every resize, also to the same
        // size. The dock's own window has always sent each one, and still does.
        if owner != ViewerId::Local && self.applied == Some(grid) {
            return None;
        }
        self.applied = Some(grid);
        Some(grid)
    }

    /// Records how much room `viewer` has. Returns the size to give the
    /// terminal, if this viewer decides.
    pub fn want(&mut self, viewer: ViewerId, grid: Grid) -> Option<Grid> {
        match self.wanted.iter_mut().find(|(v, _)| *v == viewer) {
            Some(slot) => slot.1 = grid,
            None => self.wanted.push((viewer, grid)),
        }
        if viewer == self.owner() {
            self.apply_owner()
        } else {
            None
        }
    }

    /// The user works in `viewer` now, so it decides from here on. Returns the
    /// size to give the terminal, if that changed who decides.
    pub fn used(&mut self, viewer: ViewerId) -> Option<Grid> {
        self.vacant = false;
        if viewer == self.owner() {
            return None;
        }
        self.remote_owner = match viewer {
            ViewerId::Local => None,
            ViewerId::Remote(n) => Some(n),
        };
        self.apply_owner()
    }

    /// `viewer` lost its connection and is back. It decides again if it did
    /// before and nobody used the terminal in the meantime. Returns the size to
    /// give the terminal then.
    pub fn reclaim(&mut self, viewer: ViewerId) -> Option<Grid> {
        if self.vacant {
            self.used(viewer)
        } else {
            None
        }
    }

    /// `viewer` no longer shows the terminal. If it decided, the dock's own
    /// window does again. Returns the size to give the terminal then. It is
    /// `None` when that window never showed the terminal, and the terminal
    /// keeps its size.
    pub fn left(&mut self, viewer: ViewerId) -> Option<Grid> {
        self.wanted.retain(|(v, _)| *v != viewer);
        if viewer == ViewerId::Local || viewer != self.owner() {
            return None;
        }
        self.remote_owner = None;
        self.vacant = true;
        self.apply_owner()
    }

    /// The size that `viewer` must show, when another viewer decides it.
    pub fn imposed_on(&self, viewer: ViewerId) -> Option<Grid> {
        if viewer == self.owner() {
            None
        } else {
            self.applied
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL: ViewerId = ViewerId::Local;
    const A: ViewerId = ViewerId::Remote(1);
    const B: ViewerId = ViewerId::Remote(2);

    #[test]
    fn the_only_window_always_decides() {
        let mut s = SizeShare::default();
        assert_eq!(s.want(LOCAL, (30, 100)), Some((30, 100)));
        // Repeated, because the window sends its size on every fit.
        assert_eq!(s.want(LOCAL, (30, 100)), Some((30, 100)));
        assert_eq!(s.used(LOCAL), None);
        assert_eq!(s.imposed_on(LOCAL), None);
    }

    #[test]
    fn the_viewer_used_last_decides() {
        let mut s = SizeShare::default();
        s.want(LOCAL, (30, 100));
        assert_eq!(s.want(A, (50, 200)), None);
        assert_eq!(s.imposed_on(A), Some((30, 100)));
        assert_eq!(s.used(A), Some((50, 200)));
        assert_eq!(s.imposed_on(LOCAL), Some((50, 200)));
        assert_eq!(s.imposed_on(A), None);
        // The window can still be resized, and takes effect when it is used.
        assert_eq!(s.want(LOCAL, (20, 80)), None);
        assert_eq!(s.used(LOCAL), Some((20, 80)));
        assert_eq!(s.imposed_on(A), Some((20, 80)));
    }

    #[test]
    fn a_viewer_that_decides_before_it_knows_its_size_takes_effect_later() {
        let mut s = SizeShare::default();
        s.want(LOCAL, (30, 100));
        assert_eq!(s.used(A), None);
        assert_eq!(s.imposed_on(LOCAL), Some((30, 100)), "nothing changed yet");
        assert_eq!(s.want(A, (50, 200)), Some((50, 200)));
    }

    #[test]
    fn the_window_decides_again_when_the_other_viewer_leaves() {
        let mut s = SizeShare::default();
        s.want(LOCAL, (30, 100));
        s.want(A, (50, 200));
        s.want(B, (40, 90));
        s.used(A);
        assert_eq!(s.left(B), None, "it did not decide");
        assert_eq!(s.left(A), Some((30, 100)));
        assert_eq!(s.imposed_on(LOCAL), None);
    }

    #[test]
    fn a_viewer_that_comes_back_decides_only_if_nobody_worked_meanwhile() {
        let mut s = SizeShare::default();
        s.want(LOCAL, (30, 100));
        s.want(A, (50, 200));
        s.used(A);
        s.left(A);
        s.want(B, (50, 200));
        assert_eq!(s.reclaim(B), Some((50, 200)), "a short interruption");
        s.left(B);
        s.used(LOCAL);
        s.want(A, (50, 200));
        assert_eq!(s.reclaim(A), None, "the user works at the window now");
        assert_eq!(s.imposed_on(A), Some((30, 100)));
    }

    #[test]
    fn a_remote_viewer_with_the_present_size_causes_no_redraw() {
        let mut s = SizeShare::default();
        s.want(LOCAL, (30, 100));
        s.want(A, (30, 100));
        assert_eq!(s.used(A), None);
        assert_eq!(s.want(A, (30, 100)), None);
        assert_eq!(s.imposed_on(LOCAL), Some((30, 100)), "but it decides now");
    }

    #[test]
    fn a_terminal_the_window_never_showed_keeps_its_size() {
        let mut s = SizeShare::default();
        s.want(A, (50, 200));
        assert_eq!(s.used(A), Some((50, 200)));
        assert_eq!(s.left(A), None);
        assert_eq!(s.imposed_on(LOCAL), None);
    }
}
