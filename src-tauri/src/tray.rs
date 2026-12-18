// Tray status lens: the tray icon is a lens whose colour says what the sessions
// are doing, so you can read it with the panel closed. Amber means at least one
// session needs you, green means at least one is working, and slate means all
// are idle. The tooltip gives the count behind the colour. The actor drives it
// off the canonical session map (see `actor::emit`), so the tray can never
// disagree with the panel.
//
// The three lenses are PNGs in icons/tray/, decoded at compile time by
// `include_image!`. Their SVG sources sit beside them. The app icon is a red
// lens instead, and the tray never shows it, because a red tray icon would read
// as an error.

use crate::watcher::Activity;
use tauri::image::Image;
use tauri::{AppHandle, Runtime};

/// The tray's id, shared with the builder in `lib.rs` so we can look it up.
pub const TRAY_ID: &str = "claudedock-tray";

/// What the tray lens shows. One status covers every session, and the most
/// urgent one wins: a session that needs you beats one that is working, which
/// beats idle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayStatus {
    Idle,
    Working,
    NeedsYou,
}

/// How many of the sessions the panel shows need you, and how many are working.
/// The actor compares the last value it pushed with the new one, and touches the
/// tray only when they differ.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrayCounts {
    /// Sessions in `Activity::Waiting`, shown in the panel as "Needs you".
    pub waiting: usize,
    /// Sessions in `Activity::Busy`, or in `Activity::Background` because a
    /// background task they started is still running.
    pub working: usize,
}

impl TrayCounts {
    /// Counts the given activities. Pass only the sessions the panel shows, so
    /// that hidden SDK sessions don't change the lens.
    pub fn from_activities<'a>(activities: impl IntoIterator<Item = &'a Activity>) -> Self {
        let mut counts = Self::default();
        for activity in activities {
            match activity {
                Activity::Waiting => counts.waiting += 1,
                Activity::Busy | Activity::Background => counts.working += 1,
                // A finished turn you haven't seen (`Unseen`) needs nothing from
                // you, so the lens treats it as idle.
                Activity::Idle | Activity::Unseen | Activity::Unknown => {}
            }
        }
        counts
    }

    /// The status the lens shows for these counts.
    pub fn status(&self) -> TrayStatus {
        if self.waiting > 0 {
            TrayStatus::NeedsYou
        } else if self.working > 0 {
            TrayStatus::Working
        } else {
            TrayStatus::Idle
        }
    }

    /// The tooltip: the app's name, and the count behind the lens colour.
    fn tooltip(&self) -> String {
        let name = crate::devbuild::DISPLAY_NAME;
        let plural = |n: usize| if n == 1 { "session" } else { "sessions" };
        match self.status() {
            TrayStatus::NeedsYou => {
                let verb = if self.waiting == 1 { "needs" } else { "need" };
                format!("{name} — {} {} {verb} you", self.waiting, plural(self.waiting))
            }
            TrayStatus::Working => {
                format!("{name} — {} {} working", self.working, plural(self.working))
            }
            TrayStatus::Idle => name.to_string(),
        }
    }
}

/// The lens image for a status.
fn lens(status: TrayStatus) -> Image<'static> {
    match status {
        TrayStatus::Idle => tauri::include_image!("icons/tray/lens-slate.png"),
        TrayStatus::Working => tauri::include_image!("icons/tray/lens-green.png"),
        TrayStatus::NeedsYou => tauri::include_image!("icons/tray/lens-amber.png"),
    }
}

/// The icon the tray starts with, before the actor reports any sessions.
pub fn initial_icon() -> Image<'static> {
    lens(TrayStatus::Idle)
}

/// Sets the tray's lens and tooltip for the given counts. Callable from any
/// thread, such as the actor's, because the tray change runs on the main thread.
pub fn set_status<R: Runtime>(app: &AppHandle<R>, counts: TrayCounts) {
    let app = app.clone();
    let _ = app.clone().run_on_main_thread(move || {
        let Some(tray) = app.tray_by_id(TRAY_ID) else { return };
        let _ = tray.set_icon(Some(lens(counts.status())));
        let _ = tray.set_tooltip(Some(counts.tooltip()));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_you_beats_working_beats_idle() {
        use Activity::*;
        let c = TrayCounts::from_activities(&[Idle, Busy, Waiting, Unseen]);
        assert_eq!(c, TrayCounts { waiting: 1, working: 1 });
        assert_eq!(c.status(), TrayStatus::NeedsYou);

        let c = TrayCounts::from_activities(&[Idle, Background, Unknown]);
        assert_eq!(c.status(), TrayStatus::Working);

        let c = TrayCounts::from_activities(&[Idle, Unseen, Unknown]);
        assert_eq!(c.status(), TrayStatus::Idle);
        assert_eq!(TrayCounts::default().status(), TrayStatus::Idle);
    }

    #[test]
    fn tooltip_gives_the_count_behind_the_colour() {
        let name = crate::devbuild::DISPLAY_NAME;
        let t = |waiting, working| TrayCounts { waiting, working }.tooltip();
        assert_eq!(t(1, 3), format!("{name} — 1 session needs you"));
        assert_eq!(t(2, 0), format!("{name} — 2 sessions need you"));
        assert_eq!(t(0, 1), format!("{name} — 1 session working"));
        assert_eq!(t(0, 0), name);
    }

    #[test]
    fn every_lens_decodes() {
        for status in [TrayStatus::Idle, TrayStatus::Working, TrayStatus::NeedsYou] {
            let img = lens(status);
            assert!(img.width() > 0 && img.height() > 0);
            assert_eq!(img.rgba().len(), (img.width() * img.height() * 4) as usize);
        }
    }
}
