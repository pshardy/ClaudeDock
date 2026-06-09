// Wire types mirroring the Rust structs serialized over the `sessions-update`
// event and the `focus_window` command. Keep in sync with:
//   - src-tauri/src/watcher/mod.rs  (SessionSnapshot, Activity)
//   - src-tauri/src/win/mod.rs      (IdeWindow)
// serde uses the field names verbatim (snake_case) for the snapshot, and
// lowercases the Activity variants.

export type Activity = "busy" | "idle" | "waiting" | "unknown";

/** The IDE window hosting a session, resolved once at discovery (Phase 1d).
 *  `null` for CLI/Desktop/SDK sessions or when no window could be resolved. */
export interface IdeWindow {
  host: string;
  pid: number;
  /** Raw HWND as an integer; handed back to `focus_window`. */
  hwnd: number;
  title: string;
}

/** One hook we'd register in settings.json, shown in the consent dialog.
 *  Mirrors `commands::hooks::HookEntry`. */
export interface HookEntry {
  /** Lifecycle event the hook fires on (Notification / Stop / …). */
  event: string;
  /** The exact command string written to settings.json. */
  command: string;
}

/** First-run hook consent state. Mirrors `commands::hooks::ConsentState`.
 *  Only `needs_consent` should surface the dialog. */
export interface ConsentState {
  status: "ok" | "needs_consent" | "skipped" | "error";
  helper_present: boolean;
  settings_path: string;
  entries: HookEntry[];
  detail: string;
}

/** One subscription rate-limit window — the official `/usage` numbers, relayed
 *  by the status line. Mirrors `watcher::RateWindow`. */
export interface RateWindow {
  /** 0–100, server-computed against the plan's limit. */
  used_percentage: number;
  /** Unix epoch SECONDS when this window resets, or null if unreported. */
  resets_at: number | null;
}

/** Account-level plan usage, last reported by any session's status line.
 *  Mirrors `watcher::UsageState` (the `usage-update` event / `get_usage`). */
export interface UsageState {
  five_hour: RateWindow | null;
  seven_day: RateWindow | null;
  /** When this was reported, epoch ms. Old ⇒ no session has been active. */
  ts: number;
  session_id: string | null;
}

/** One running Claude Code session, as the watcher actor sees it. */
export interface Session {
  pid: number;
  session_id: string;
  cwd: string;
  host: string;
  name: string | null;
  activity: Activity;
  status_raw: string | null;
  /** Last state-change epoch-ms (poll-derived; null for IDE-hosted sessions). */
  updated_at: number | null;
  version: string | null;
  kind: string | null;
  started_at: number | null;
  ide: IdeWindow | null;
  /** User muted notifications for this session (right-click → Mute). In-memory
   *  on the backend; resets when the session ends or the app restarts. */
  muted: boolean;
}
