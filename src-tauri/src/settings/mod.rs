// User settings: the app's own preferences, persisted to
// `app_config_dir/settings.json` and shared with every webview (main / terminal
// / settings) via a `settings-update` event so all windows stay in lockstep.
//
// This is the single source of truth for app prefs. Two values keep an external
// authoritative source and are reflected, not duplicated:
//   - `autostart` lives in the OS (registry Run entry via tauri-plugin-autostart);
//     we read it live and toggle it, never trusting the persisted copy.
//   - pin mode's runtime effect lives in `win::topmost` (global z-order state);
//     we drive it from here so the header dropdown and the Settings window agree.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Mutex, RwLock};
use tauri::menu::CheckMenuItem;
use tauri::{AppHandle, Emitter, Manager, Runtime, Wry};
use tauri_plugin_autostart::ManagerExt;

/// The persisted + broadcast settings. `camelCase` on the wire to match the
/// frontend's invoke convention (and so the TS `AppSettings` type maps 1:1).
///
/// `serde(default)` fills a field missing from `settings.json` with its value
/// from `Default`. Without it, a file written before a field existed fails to
/// parse, and `load` silently resets every setting to its default.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Hide SDK-hosted agent sessions (e.g. Rider's AI-Assistant ACP agent),
    /// which are headless and not terminals the user opened. Default on.
    pub hide_sdk_sessions: bool,
    /// Master switch for native toasts.
    pub notifications_enabled: bool,
    /// Which state changes raise a toast while notifications are on. See
    /// `NOTIFY_ON_*` below. Per-session mute and the other gates in
    /// `notify::dispatcher` still apply.
    pub notify_on: String,
    /// Suppress toasts while this PC hosts a Steam Remote Play stream, so they
    /// do not appear on the streaming client's screen. Default on.
    pub silence_while_streaming: bool,
    /// Dock window pinning: "always" | "smart" | "off" (see `win::topmost`).
    pub pin_mode: String,
    /// Embedded-terminal font size (px), shared by all panes.
    pub terminal_font_size: u32,
    /// Embedded-terminal font. See `TERMINAL_FONT_*` below.
    pub terminal_font: String,
    /// The space between the rows of a terminal and around its text. See
    /// `TERMINAL_SPACING_*` below.
    pub terminal_spacing: String,
    /// The terminal's colors and cursor. See `TERMINAL_COLORS_*` below.
    pub terminal_colors: String,
    /// Keep the lines of a terminal to 120 characters, and center them in a
    /// wider window. Default off.
    pub terminal_limit_width: bool,
    /// Auto-run `claude` in newly created dock terminals.
    pub auto_run_claude: bool,
    /// Which sessions may hand their plan to the plan window, as a default that
    /// a per-session override can beat. See `PLAN_REVIEW_*` below.
    ///
    /// Default is `dock`: a session running in someone else's terminal (VS Code,
    /// a bare Windows Terminal) keeps asking in its own UI, where its user is
    /// already looking. Answering another window's prompt from here would be
    /// surprising, so the dock only speaks for terminals it owns.
    pub plan_review_scope: String,
    /// Launch ClaudeDock at login. Reflected from the OS at read time — the
    /// persisted value is advisory and always re-reconciled against the registry.
    pub autostart: bool,
    /// The media strip under each dock terminal, which shows the images in the
    /// terminal's Claude session. See `MEDIA_STRIP_*` below. Its height is
    /// reserved while it is expanded, so a new image never resizes the PTY.
    pub media_strip: String,
    /// The media strip starts a new group when more than this many minutes
    /// passed since the previous image. 0 turns the time limit off, so only a
    /// message from the user starts a group. `update` limits it to
    /// `MEDIA_GROUP_MINUTES_MAX`.
    pub media_group_minutes: u32,
    /// How the panel orders live sessions and their repo groups. See
    /// `SESSION_ORDER_*` below. The manual order itself is panel view state,
    /// kept in the panel's localStorage, so only the mode lives here.
    pub session_order: String,
    /// Show the model and the context fill on each session row in the panel.
    /// Default off, so a row at the repo root takes two lines instead of three.
    /// A context fill of 90% or more shows either way, because that is when the
    /// session is close to compaction.
    pub show_session_model: bool,
    /// The states whose name a session row shows beside its dot, from
    /// `NAMED_STATES`. Default: only `waiting`.
    pub named_states: Vec<String>,
    /// The default position and size of the panel and the terminal viewport,
    /// saved by "Save" under Settings > Default layout and restored by
    /// "Restore". `None` until the user saves one. A terminal
    /// with no remembered geometry of its own, such as a new one, also opens
    /// at this viewport's offset from the panel. Not part of `SettingsPatch`,
    /// because `set_default_layout` is its only writer.
    pub default_layout: Option<DefaultLayout>,
    /// Let docks on other PCs show and use this dock's terminals. Default off.
    pub remote_access: bool,
    /// Whether the dock starts without showing the panel, only as a tray icon.
    pub start_hidden: bool,
    /// The other PCs whose docks this one connects to.
    #[serde(deserialize_with = "crate::remote::lenient_pcs")]
    pub remote_pcs: Vec<crate::remote::RemotePc>,
}

/// The visible rects (DWM extended frame bounds) of the panel and the terminal
/// viewport, in physical pixels on the monitor layout they were saved on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultLayout {
    pub panel: crate::term::placement::Rect,
    pub terminal: crate::term::placement::Rect,
}

/// Sessions sort by urgency: a group with a waiting session rises to the top.
/// The default.
pub const SESSION_ORDER_AUTO: &str = "auto";
/// Sessions keep the order the user gives them by dragging. A new session or
/// group goes at the end, and nothing moves on its own.
pub const SESSION_ORDER_MANUAL: &str = "manual";

/// The states that a session row can name (`Settings::named_states`). They are
/// the names of `watcher::Activity` as the windows get them.
pub const NAMED_STATES: [&str; 5] = ["waiting", "busy", "background", "unseen", "idle"];
/// Geist Mono, which matches the panel's font. The default.
pub const TERMINAL_FONT_GEIST: &str = "geist-mono";
pub const TERMINAL_FONT_JETBRAINS: &str = "jetbrains-mono";
/// Cascadia Mono, which ships with Windows 11. The dock doesn't bundle it.
pub const TERMINAL_FONT_CASCADIA: &str = "cascadia";

pub const TERMINAL_SPACING_COMPACT: &str = "compact";
/// The default.
pub const TERMINAL_SPACING_NORMAL: &str = "normal";
pub const TERMINAL_SPACING_RELAXED: &str = "relaxed";

/// Colors that are all easy to read on the dark background. The default.
pub const TERMINAL_COLORS_CLEAR: &str = "clear";
/// The default colors of Windows Terminal, with a block cursor.
pub const TERMINAL_COLORS_CONSOLE: &str = "console";

/// The strip shows thumbnails. The default.
pub const MEDIA_STRIP_EXPANDED: &str = "expanded";
/// The strip is a thin bar with the image count, so the grid gets its rows back.
pub const MEDIA_STRIP_COLLAPSED: &str = "collapsed";
/// The strip is not shown at all.
pub const MEDIA_STRIP_OFF: &str = "off";

/// The largest `Settings::media_group_minutes`.
pub const MEDIA_GROUP_MINUTES_MAX: u32 = 60;

/// Toast when a session needs you (a question, a plan to approve or a permission
/// prompt) and when a turn finishes while you are away. The default.
pub const NOTIFY_ON_ALL: &str = "all";
/// Toast only when a session needs you. A turn that finishes while you are away
/// still shows as "Finished" in the panel, but raises no toast.
pub const NOTIFY_ON_NEEDS_YOU: &str = "needs-you";

/// Only dock-managed terminals show their plan here. The default.
pub const PLAN_REVIEW_DOCK: &str = "dock";
/// Every session shows its plan here, whoever is hosting it.
pub const PLAN_REVIEW_ALL: &str = "all";
/// No session does; every plan is answered in its own terminal.
pub const PLAN_REVIEW_OFF: &str = "off";

impl Default for Settings {
    fn default() -> Self {
        Settings {
            hide_sdk_sessions: true,
            notifications_enabled: true,
            notify_on: NOTIFY_ON_ALL.to_string(),
            silence_while_streaming: true,
            pin_mode: "smart".to_string(),
            terminal_font_size: 14,
            terminal_font: TERMINAL_FONT_GEIST.to_string(),
            terminal_spacing: TERMINAL_SPACING_NORMAL.to_string(),
            terminal_colors: TERMINAL_COLORS_CLEAR.to_string(),
            terminal_limit_width: false,
            auto_run_claude: true,
            plan_review_scope: PLAN_REVIEW_DOCK.to_string(),
            autostart: false,
            media_strip: MEDIA_STRIP_EXPANDED.to_string(),
            media_group_minutes: 5,
            session_order: SESSION_ORDER_AUTO.to_string(),
            show_session_model: false,
            named_states: vec!["waiting".to_string()],
            default_layout: None,
            remote_access: false,
            start_hidden: false,
            remote_pcs: Vec::new(),
        }
    }
}

impl Settings {
    /// Drops unknown and repeated states, which can come from the same places as
    /// an unknown font. The rest get the order of `NAMED_STATES`.
    fn check_named_states(&mut self) {
        let known = NAMED_STATES.iter().map(|s| s.to_string());
        self.named_states = known.filter(|s| self.named_states.contains(s)).collect();
    }

    /// Replaces an unknown font, spacing or colors with the default, because
    /// the terminal window would not know how to draw it. The value can come
    /// from a window, or from a settings file that was edited by hand or
    /// written by a newer dock.
    fn check_terminal_look(&mut self) {
        let fix = |value: &mut String, known: &[&str], default: &str| {
            if !known.contains(&value.as_str()) {
                *value = default.to_string();
            }
        };
        fix(
            &mut self.terminal_font,
            &[TERMINAL_FONT_GEIST, TERMINAL_FONT_JETBRAINS, TERMINAL_FONT_CASCADIA],
            TERMINAL_FONT_GEIST,
        );
        fix(
            &mut self.terminal_spacing,
            &[TERMINAL_SPACING_COMPACT, TERMINAL_SPACING_NORMAL, TERMINAL_SPACING_RELAXED],
            TERMINAL_SPACING_NORMAL,
        );
        fix(
            &mut self.terminal_colors,
            &[TERMINAL_COLORS_CLEAR, TERMINAL_COLORS_CONSOLE],
            TERMINAL_COLORS_CLEAR,
        );
    }
}

/// A partial update from a window: only the fields the user actually touched are
/// `Some`. Sending a patch (rather than a full `Settings`) is what makes
/// concurrent edits from different surfaces safe — a font-size change can never
/// carry a stale `autostart`/`pinMode` and revert what another window just set.
/// All-`None` (e.g. `..Default::default()`) is a valid no-op patch.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPatch {
    pub hide_sdk_sessions: Option<bool>,
    pub notifications_enabled: Option<bool>,
    pub notify_on: Option<String>,
    pub silence_while_streaming: Option<bool>,
    pub pin_mode: Option<String>,
    pub terminal_font_size: Option<u32>,
    pub terminal_font: Option<String>,
    pub terminal_spacing: Option<String>,
    pub terminal_colors: Option<String>,
    pub terminal_limit_width: Option<bool>,
    pub auto_run_claude: Option<bool>,
    pub plan_review_scope: Option<String>,
    pub autostart: Option<bool>,
    pub media_strip: Option<String>,
    pub media_group_minutes: Option<u32>,
    pub session_order: Option<String>,
    pub show_session_model: Option<bool>,
    pub named_states: Option<Vec<String>>,
    pub remote_access: Option<bool>,
    pub start_hidden: Option<bool>,
    pub remote_pcs: Option<Vec<crate::remote::RemotePc>>,
}

/// In-memory canonical settings, written by `update` and read by commands and
/// backend gates. `RwLock` because reads (the notify gate, terminal spawn) far
/// outnumber writes (a user toggling a switch).
pub type SettingsStore = RwLock<Settings>;

/// The tray's "Start at login" checkbox, parked in managed state so both the
/// tray menu handler and the Settings window (via `update`) can keep its
/// checkmark in sync. Mutex-wrapped to be `Sync` for `manage`.
pub struct AutostartItem(pub Mutex<CheckMenuItem<Wry>>);

fn settings_path<R: Runtime>(app: &AppHandle<R>) -> PathBuf {
    app.path()
        .app_config_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("settings.json")
}

/// Load settings from disk at startup, tolerating a missing or unparseable file
/// (→ defaults), then overlay the live OS autostart state. Call once before
/// `manage`-ing the store.
pub fn load<R: Runtime>(app: &AppHandle<R>) -> Settings {
    let mut settings = std::fs::read_to_string(settings_path(app))
        .ok()
        .and_then(|c| serde_json::from_str::<Settings>(&c).ok())
        .unwrap_or_default();
    settings.check_terminal_look();
    settings.check_named_states();
    settings.autostart = app.autolaunch().is_enabled().unwrap_or(false);
    settings
}

/// Persist settings to `settings.json` (best-effort; a write failure is logged
/// by the caller path, never fatal).
pub fn save<R: Runtime>(app: &AppHandle<R>, settings: &Settings) {
    let path = settings_path(app);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(settings) {
        let _ = std::fs::write(path, json);
    }
}

/// Current settings from the managed store. Before `setup` manages the store,
/// this reads `settings.json` from disk instead.
///
/// Tauri creates the windows before `setup` runs, so a webview can call
/// `get_settings` while the store does not exist yet. Returning defaults then
/// was a bug: the panel kept the default "auto" session order for the whole
/// run, because no `settings-update` event follows to correct it. Switching
/// back to "manual" afterwards then saved the automatic order over the user's.
pub fn read<R: Runtime>(app: &AppHandle<R>) -> Settings {
    match app.try_state::<SettingsStore>() {
        Some(s) => s.read().unwrap_or_else(|p| p.into_inner()).clone(),
        None => load(app),
    }
}

/// Apply a partial update: merge the patch into the current settings, run side
/// effects only for fields that actually changed, persist, and broadcast
/// `settings-update` to all windows. Returns the reconciled settings (autostart
/// reflects the real OS result, which can differ if the registry write failed).
///
/// This is the one mutation path — both the `set_settings` command and the tray
/// autostart item go through it. The whole read-merge-write happens under the
/// store's write lock so two concurrent updates (e.g. the tray and the settings
/// window) serialize instead of clobbering each other, and a patch only ever
/// touches the fields it names — so no surface can revert another's change.
pub fn update<R: Runtime>(app: &AppHandle<R>, patch: SettingsPatch) -> Settings {
    let Some(store) = app.try_state::<SettingsStore>() else {
        // Store not managed yet (pre-setup) — nothing to update.
        return Settings::default();
    };

    let mut guard = store.write().unwrap_or_else(|p| p.into_inner());
    let prev = guard.clone();
    let mut next = prev.clone();
    if let Some(v) = patch.hide_sdk_sessions {
        next.hide_sdk_sessions = v;
    }
    if let Some(v) = patch.notifications_enabled {
        next.notifications_enabled = v;
    }
    if let Some(v) = patch.notify_on {
        // An unknown value falls back to the default, so a bad value never
        // silences toasts the user did not choose to silence.
        next.notify_on = match v.as_str() {
            NOTIFY_ON_NEEDS_YOU => NOTIFY_ON_NEEDS_YOU.to_string(),
            _ => NOTIFY_ON_ALL.to_string(),
        };
    }
    if let Some(v) = patch.silence_while_streaming {
        next.silence_while_streaming = v;
    }
    if let Some(v) = patch.pin_mode {
        next.pin_mode = v;
    }
    if let Some(v) = patch.terminal_font_size {
        next.terminal_font_size = v;
    }
    if let Some(v) = patch.terminal_font {
        next.terminal_font = v;
    }
    if let Some(v) = patch.terminal_spacing {
        next.terminal_spacing = v;
    }
    if let Some(v) = patch.terminal_colors {
        next.terminal_colors = v;
    }
    if let Some(v) = patch.terminal_limit_width {
        next.terminal_limit_width = v;
    }
    next.check_terminal_look();
    next.check_named_states();
    if let Some(v) = patch.auto_run_claude {
        next.auto_run_claude = v;
    }
    if let Some(v) = patch.plan_review_scope {
        // Unknown values would silently disable plan review, so an unrecognized
        // string falls back to the default rather than being stored.
        next.plan_review_scope = match v.as_str() {
            PLAN_REVIEW_ALL => PLAN_REVIEW_ALL.to_string(),
            PLAN_REVIEW_OFF => PLAN_REVIEW_OFF.to_string(),
            _ => PLAN_REVIEW_DOCK.to_string(),
        };
    }
    if let Some(v) = patch.autostart {
        next.autostart = v;
    }
    if let Some(v) = patch.media_strip {
        // An unknown value falls back to the default instead of being stored,
        // because the terminal window would not know how to draw it.
        next.media_strip = match v.as_str() {
            MEDIA_STRIP_COLLAPSED => MEDIA_STRIP_COLLAPSED.to_string(),
            MEDIA_STRIP_OFF => MEDIA_STRIP_OFF.to_string(),
            _ => MEDIA_STRIP_EXPANDED.to_string(),
        };
    }
    if let Some(v) = patch.media_group_minutes {
        next.media_group_minutes = v.min(MEDIA_GROUP_MINUTES_MAX);
    }
    if let Some(v) = patch.session_order {
        // An unknown value falls back to the default, because the panel only
        // knows how to draw these two orders.
        next.session_order = match v.as_str() {
            SESSION_ORDER_MANUAL => SESSION_ORDER_MANUAL.to_string(),
            _ => SESSION_ORDER_AUTO.to_string(),
        };
    }
    if let Some(v) = patch.show_session_model {
        next.show_session_model = v;
    }
    if let Some(v) = patch.named_states {
        next.named_states = v;
    }
    if let Some(v) = patch.start_hidden {
        next.start_hidden = v;
    }
    if let Some(v) = patch.remote_access {
        next.remote_access = v;
    }
    if let Some(v) = patch.remote_pcs {
        next.remote_pcs = v;
    }

    // Pin mode → dock z-order. Idempotent, but only touch it on change.
    if next.pin_mode != prev.pin_mode {
        #[cfg(windows)]
        crate::win::topmost::set_mode(&next.pin_mode);
    }

    // Autostart → OS registry. The registry is the source of truth; reconcile
    // `next.autostart` to whatever actually took effect, and sync the tray box.
    if next.autostart != prev.autostart {
        let mgr = app.autolaunch();
        let res = if next.autostart { mgr.enable() } else { mgr.disable() };
        if let Err(e) = res {
            crate::logging::log(&format!("autostart toggle failed: {e}"));
        }
        next.autostart = mgr.is_enabled().unwrap_or(prev.autostart);
        set_autostart_checked(app, next.autostart);
        crate::logging::log(&format!(
            "autostart {}",
            if next.autostart { "enabled" } else { "disabled" }
        ));
    }

    *guard = next.clone();
    drop(guard); // release before the file write + emit (no I/O under the lock)

    save(app, &next);
    let _ = app.emit("settings-update", &next);
    if next.remote_access != prev.remote_access || next.remote_pcs != prev.remote_pcs {
        crate::remote::settings_changed(app, &next);
    }
    next
}

/// Replaces the saved default layout, persists the settings, and broadcasts
/// `settings-update` to all windows. Returns the new settings. Before `setup`
/// manages the store, nothing is saved and the settings on disk are returned.
pub fn set_default_layout<R: Runtime>(app: &AppHandle<R>, layout: Option<DefaultLayout>) -> Settings {
    let Some(store) = app.try_state::<SettingsStore>() else {
        return load(app);
    };
    let next = {
        let mut guard = store.write().unwrap_or_else(|p| p.into_inner());
        guard.default_layout = layout;
        guard.clone()
    };
    save(app, &next);
    let _ = app.emit("settings-update", &next);
    next
}

/// Reconcile the tray "Start at login" checkmark, if the item is managed.
fn set_autostart_checked<R: Runtime>(app: &AppHandle<R>, checked: bool) {
    if let Some(item) = app.try_state::<AutostartItem>() {
        let guard = item.0.lock().unwrap_or_else(|p| p.into_inner());
        let _ = guard.set_checked(checked);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::placement::Rect;

    #[test]
    fn settings_without_default_layout_load_with_none() {
        // A settings.json written before `defaultLayout` existed.
        let s: Settings = serde_json::from_str(r#"{"pinMode":"always"}"#).unwrap();
        assert_eq!(s.pin_mode, "always");
        assert_eq!(s.default_layout, None);
    }

    #[test]
    fn settings_without_notify_on_toast_on_every_change() {
        // A settings.json written before `notifyOn` existed keeps the old
        // behavior: finished turns still toast.
        let s: Settings = serde_json::from_str(r#"{"notificationsEnabled":true}"#).unwrap();
        assert_eq!(s.notify_on, NOTIFY_ON_ALL);
    }

    #[test]
    fn settings_without_media_group_minutes_use_five() {
        // A settings.json written before `mediaGroupMinutes` existed.
        let s: Settings = serde_json::from_str(r#"{"mediaStrip":"collapsed"}"#).unwrap();
        assert_eq!(s.media_strip, MEDIA_STRIP_COLLAPSED);
        assert_eq!(s.media_group_minutes, 5);
    }

    #[test]
    fn settings_without_a_terminal_look_get_the_default_one() {
        // A settings.json written before the look could be chosen.
        let s: Settings = serde_json::from_str(r#"{"terminalFontSize":16}"#).unwrap();
        assert_eq!(s.terminal_font_size, 16);
        // The values `src/terminal/look.ts` knows.
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["terminalFont"], "geist-mono");
        assert_eq!(json["terminalSpacing"], "normal");
        assert_eq!(json["terminalColors"], "clear");
        assert_eq!(json["terminalLimitWidth"], false);
        assert_eq!(json["namedStates"], serde_json::json!(["waiting"]));
    }

    #[test]
    fn unknown_and_repeated_named_states_are_dropped() {
        let mut s: Settings =
            serde_json::from_str(r#"{"namedStates":["idle","unknown","busy","idle"]}"#).unwrap();
        s.check_named_states();
        assert_eq!(s.named_states, ["busy", "idle"]);
        s.named_states.clear();
        s.check_named_states();
        assert!(s.named_states.is_empty(), "every name can be hidden");
    }

    #[test]
    fn only_an_unknown_terminal_look_is_replaced() {
        let mut s: Settings = serde_json::from_str(
            r#"{"terminalFont":"fira","terminalSpacing":"compact","terminalColors":""}"#,
        )
        .unwrap();
        s.check_terminal_look();
        assert_eq!(s.terminal_font, TERMINAL_FONT_GEIST);
        assert_eq!(s.terminal_spacing, TERMINAL_SPACING_COMPACT);
        assert_eq!(s.terminal_colors, TERMINAL_COLORS_CLEAR);
    }

    #[test]
    fn default_layout_round_trips_in_the_frontend_shape() {
        let layout = DefaultLayout {
            panel: Rect { x: -7, y: 695, w: 363, h: 695 },
            terminal: Rect { x: 364, y: 695, w: 1230, h: 695 },
        };
        let s = Settings { default_layout: Some(layout), ..Settings::default() };
        let json = serde_json::to_value(&s).unwrap();
        // The field names `src/types.ts` reads.
        assert_eq!(json["defaultLayout"]["panel"]["x"], -7);
        assert_eq!(json["defaultLayout"]["terminal"]["w"], 1230);
        let back: Settings = serde_json::from_value(json).unwrap();
        assert_eq!(back.default_layout, Some(layout));
    }
}
