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
}
