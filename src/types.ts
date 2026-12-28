// Wire types mirroring the Rust structs serialized over the `sessions-update`
// event and the `focus_window` command. Keep in sync with:
//   - src-tauri/src/watcher/mod.rs  (SessionSnapshot, Activity)
//   - src-tauri/src/win/mod.rs      (IdeWindow)
// serde uses the field names verbatim (snake_case) for the snapshot, and
// lowercases the Activity variants.

// "background" = the turn ended but a background task the agent launched is still
// running; it'll be re-invoked when the task finishes. Distinct from "idle" so the
// row reads "still working, you can type" rather than "done" — and it never toasts.
// "waiting" = the session needs you: a question, a plan or a permission prompt.
// "unseen" = the turn finished while you weren't looking and you haven't looked
// since. It needs nothing from you, so it reads as "Finished".
export type Activity = "busy" | "idle" | "unseen" | "waiting" | "unknown" | "background";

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
  /** This hook can answer a permission prompt, not just observe one. Today only
   *  `PermissionRequest` can, and the consent dialog says so separately. */
  decides_permissions: boolean;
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

/** The weekly limit that applies only to Fable models. Mirrors
 *  `watcher::FableUsage`. */
export interface FableUsage {
  window: RateWindow;
  /** When the reading was taken, epoch ms. */
  ts: number;
}

/** Account-level plan usage, last reported by any session's status line.
 *  Mirrors `watcher::UsageState` (the `usage-update` event / `get_usage`). */
export interface UsageState {
  five_hour: RateWindow | null;
  seven_day: RateWindow | null;
  /** Null until the first reading, and for an account with no Fable limit. It
   *  has its own `ts`, because it does not come from the status line. */
  fable: FableUsage | null;
  /** When this was reported, epoch ms. Old ⇒ no session has been active. */
  ts: number;
  session_id: string | null;
}

/** A linked worktree that a session or terminal runs in, made by
 *  `git worktree add`. Mirrors `repo::Worktree`. */
export interface Worktree {
  /** The worktree's own top folder. */
  root: string;
  /** The branch it has checked out, or null when its HEAD is detached. */
  branch: string | null;
  /** The top folder of the worktree this one is a sub-worktree of, or null.
   *  A worktree named `network-tests-chars` has the parent `network-tests`
   *  when the repo has a worktree by that name. The session list nests
   *  sub-worktrees under their parent (`buildGroups` in `@/lib/grouping`). */
  parent: string | null;
}

/** One dock-managed embedded terminal. Mirrors `term::TermInfo` (rides the
 *  `terminals-update` event / `term_list` command). */
export interface TermInfo {
  id: string;
  /** Normalized working directory the shell started in. */
  cwd: string;
  /** Display name; defaults to the cwd's folder name. */
  title: string;
  /** The repo `cwd` sits in — the key the panel groups terminals under. For a
   *  linked worktree it is the main checkout. Null when no `.git` exists above
   *  the folder; the panel then groups by the folder itself. Resolved when the
   *  terminal is created and when a restarted panel reattaches it. */
  repo_root: string | null;
  /** The linked worktree `cwd` sits in, or null outside a worktree. Resolved
   *  at the same times as `repo_root`. */
  worktree: Worktree | null;
  shell_pid: number;
  created_at: number;
  /** False once the shell exited — scrollback stays viewable until closed. */
  alive: boolean;
  exit_code: number | null;
  /** Whether the viewport is linked to the dock while this terminal is
   *  selected: dragging either window moves both. New terminals start linked. */
  linked: boolean;
  /** Rows and columns to show the terminal at, while a dock on another PC
   *  decides its size. Absent when this window decides. */
  imposed_size?: [number, number];
  /** Whether it was opened to run Claude. */
  for_claude: boolean;
}

/** How busy a PC is. Mirrors `load::Load`. A value that can't be read is null. */
export interface PcLoad {
  /** Percent over all cores. */
  cpu: number | null;
  memory: MemoryUse | null;
  cards: { name: string; load: number | null; memory: MemoryUse | null }[];
}

export interface MemoryUse {
  used_mb: number;
  total_mb: number;
}

/** Whole-state payload both webviews mirror. Mirrors `term::TerminalsPayload`. */
export interface TerminalsPayload {
  terminals: TermInfo[];
  /** The terminal shown in the viewport window, or null when it's hidden. It
   *  is the id of a terminal in `terminals`, or the `key` of a remote one. */
  selected: string | null;
  /** The link flag of the selected terminal when it is on another PC. */
  remote_linked: boolean | null;
}

/** A terminal of a dock on another PC. Mirrors `remote::client::TermView`. */
export interface RemoteTerm {
  /** What `term_select` takes to show it. */
  key: string;
  /** Its id on that PC. */
  id: string;
  title: string;
  /** The folder on that PC. Only for display. */
  cwd: string;
  alive: boolean;
  exit_code: number | null;
  created_at: number;
  imposed_size: [number, number] | null;
  /** Whether it was opened to run Claude. */
  for_claude: boolean;
}

/** A Claude session of a dock on another PC. Mirrors
 *  `remote::client::SessionView`. The fields mean the same as in `Session`. */
export interface RemoteSessionView {
  /** Names the session here. Never equal to a local session's id. */
  key: string;
  /** The `key` of the terminal it runs in, or null outside a dock terminal. */
  terminal_key: string | null;
  /** Its id and its terminal's id on that PC. */
  id: string;
  terminal: string | null;
  cwd: string;
  repo_root: string | null;
  worktree: Worktree | null;
  project: string | null;
  host: string;
  name: string | null;
  ai_title: string | null;
  custom_name: string | null;
  /** An `Activity`, or a value that only a newer dock knows. */
  activity: string;
  activity_since: number | null;
  updated_at: number | null;
  started_at: number | null;
  current_task: string | null;
  waiting_message: string | null;
  last_reply: string | null;
  model: string | null;
  context_pct: number | null;
  status_ts: number | null;
  agents: number;
  muted: boolean;
  ended_at: number | null;
  end_reason: string | null;
}

/** A PC whose dock this one connects to. Mirrors `remote::client::PcView`. */
export interface RemotePcView {
  id: string;
  name: string;
  /** The color the user chose, a name in `@/lib/pcColor`, or null. */
  color: string | null;
  status: "connecting" | "connected" | "unreachable";
  /** Why the last attempt to connect failed. */
  error: string | null;
  /** When the PC last sent anything (epoch ms), or null before the first
   *  connection. Up to date only while it isn't connected. */
  last_contact: number | null;
  /** The last known terminals and sessions, also while it isn't connected. */
  terminals: RemoteTerm[];
  sessions: RemoteSessionView[];
  /** Whether `sessions` was received since the dock started. */
  sessions_known: boolean;
  /** Its jobs, without the failures that the user cleared here. */
  jobs: Job[];
  /** Whether a tool there has a job file, also while it has no jobs. For an
   *  older dock, whether it has sent a job since this dock started. */
  has_job_tool: boolean;
}

/** The jobs of this PC. Mirrors `jobs::Own`. */
export interface OwnJobs {
  /** Without the failures that the user cleared. */
  jobs: Job[];
  has_tool: boolean;
}

/** A job that a tool runs on a PC. Mirrors `jobs::Job`. Times are epoch ms. */
export interface Job {
  id: string;
  name: string;
  /** running, waiting, failed, interrupted, or another word from the tool. */
  state: string;
  added: number | null;
  started: number | null;
  ended: number | null;
  /** Who asked for it. */
  by: string | null;
  /** The Claude session that asked for it, which can run on any PC. */
  session_id: string | null;
  /** The name of the graphics card it uses. */
  card: string | null;
  /** It measures time, so other work there would disturb it. */
  timing: boolean;
  reason: string | null;
}

/** One place in the back/forward history: a dock terminal, or the external
 *  window that hosts a session. Mirrors `nav::NavEntry`. */
export type NavEntry =
  | { kind: "terminal"; id: string }
  | { kind: "window"; hwnd: number; pid: number };

/** The entry that back and forward each lead to, or null when there is none.
 *  Mirrors `nav::NavPayload` (the `nav-update` event / `nav_state`). */
export interface NavState {
  back: NavEntry | null;
  forward: NavEntry | null;
  /** Rises with each payload sent, so a late, older one can be ignored. */
  seq: number;
}

/** One folder Claude Code has run in, offered by the panel's [+] menu.
 *  Mirrors `projects::RecentProject`. */
export interface RecentProject {
  /** The real working directory, backslash-normalized. */
  path: string;
  /** Last path segment — the menu's label. */
  name: string;
  /** Newest transcript mtime in this folder, epoch ms. */
  last_used: number;
}

/** One running Claude Code session, as the watcher actor sees it. */
export interface Session {
  pid: number;
  session_id: string;
  cwd: string;
  /** The repo `cwd` sits in — the key the panel groups rows under. For a
   *  linked worktree it is the main checkout, so a repo's worktree sessions
   *  share its heading. Null when no `.git` exists above the folder; the list
   *  then groups by the folder itself. */
  repo_root: string | null;
  /** The repository's name, or null outside one. Sessions of one repository on
   *  several PCs are grouped by it. */
  project: string | null;
  /** The linked worktree `cwd` sits in, or null outside a worktree. The row
   *  shows its branch, because the heading names only the main checkout. */
  worktree: Worktree | null;
  host: string;
  name: string | null;
  /** Conversation's auto-generated title (Claude Code's latest `aiTitle`), or
   *  null before one exists. Updates as the conversation evolves. */
  ai_title: string | null;
  /** User rename (right-click → Rename); wins over `ai_title`/`name`. In-memory
   *  on the backend, cleared when the session ends or the app restarts. */
  custom_name: string | null;
  activity: Activity;
  status_raw: string | null;
  /** Last state-change epoch-ms (poll-derived; null for IDE-hosted sessions). */
  updated_at: number | null;
  version: string | null;
  kind: string | null;
  started_at: number | null;
  ide: IdeWindow | null;
  /** Dock-managed terminal hosting this session (host shows "Dock"); clicking
   *  the row shows that terminal in the viewport instead of a Win32 focus. */
  dock_terminal_id: string | null;
  /** User muted notifications for this session (right-click → Mute). In-memory
   *  on the backend; resets when the session ends or the app restarts. */
  muted: boolean;
  /** Per-session override for "does this session's plan open the plan window?".
   *  null follows the global `planReviewScope`. */
  plan_review: boolean | null;
  /** Last submitted prompt, one bounded line — what the session is working on. */
  current_task: string | null;
  /** What it's blocked on while waiting (notification message / pending
   *  question). Cleared the moment work resumes. */
  waiting_message: string | null;
  /** First line of the last assistant message — what it just finished saying. */
  last_reply: string | null;
  /** When `activity` last changed (epoch ms) — drives "waiting 14m". */
  activity_since: number | null;
  /** Model + context-window fill from this session's status line; `status_ts`
   *  (epoch ms) says how fresh they are (they only tick mid-turn). */
  model: string | null;
  context_pct: number | null;
  status_ts: number | null;
  /** Subagents active right now. */
  agents: number;
  /** Tombstone marker (epoch ms): set only on "recently ended" entries. */
  ended_at: number | null;
  end_reason: string | null;
  /** Set for a session on another PC (see `@/lib/remoteSessions`). Its
   *  `session_id` is then the `key` of its `RemoteSessionView`, and its folders
   *  are only for display. */
  remote?: {
    pc: string;
    mark: { name: string; color: string };
    reachable: boolean;
    /** When that PC last sent anything (epoch ms). */
    lastContact: number | null;
    /** The session's and its terminal's id there. */
    id: string;
    terminalId: string | null;
    terminalKey: string | null;
  };
  /** Set for a dock terminal in which no session runs (see
   *  `@/lib/bareTerminals`). The fields about a conversation are then empty. */
  bare?: {
    /** "starting": Claude may still be starting. "none": it did not start, or it
     *  has ended. "plain": the same, but the terminal was not opened to run
     *  Claude. "exited": the shell has ended. */
    state: "starting" | "none" | "plain" | "exited";
    alive: boolean;
    exitCode: number | null;
  };
}

/** A state that a session row can name. The backend's `NAMED_STATES`. */
export type NamedState = Exclude<Activity, "unknown">;

/** App settings — mirrors the Rust `Settings` struct (camelCase on the wire).
 *  The backend owns the canonical copy; every window reads it via `get_settings`
 *  and stays in sync through the `settings-update` event. */
export interface AppSettings {
  /** Hide SDK-hosted agent sessions (e.g. Rider's AI-Assistant ACP agent). */
  hideSdkSessions: boolean;
  /** Master switch for native toasts. */
  notificationsEnabled: boolean;
  /** Which state changes raise a toast while notifications are on.
   *  "needs-you" = only a question, a plan to approve or a permission prompt;
   *  "all" = those, and a turn that finishes while the user is away. */
  notifyOn: "needs-you" | "all";
  /** Suppress toasts while this PC hosts a Steam Remote Play stream. */
  silenceWhileStreaming: boolean;
  /** Dock window pinning. */
  pinMode: "always" | "smart" | "off";
  /** Embedded-terminal font size (px). */
  terminalFontSize: number;
  /** Embedded-terminal font. "cascadia" is Cascadia Mono from Windows. */
  terminalFont: "geist-mono" | "jetbrains-mono" | "cascadia";
  /** The space between the rows of a terminal and around its text. */
  terminalSpacing: "compact" | "normal" | "relaxed";
  /** The terminal's colors and cursor. "console" looks like a Windows
   *  Terminal with its default colors. */
  terminalColors: "clear" | "console";
  /** Keep the lines of a terminal to 120 characters, and center them in a
   *  wider window. */
  terminalLimitWidth: boolean;
  /** Auto-run `claude` in newly created dock terminals. */
  autoRunClaude: boolean;
  /** Which sessions may hand their plan to the plan window, by default.
   *  "dock" = only terminals Claude Dock started; "all" = every session;
   *  "off" = none. A per-session override (`Session.plan_review`) beats it. */
  planReviewScope: "dock" | "all" | "off";
  /** Launch Claude Dock at login (reflected from the OS). */
  autostart: boolean;
  /** The media strip under each dock terminal. "expanded" shows thumbnails
   *  and reserves their height; "collapsed" is a thin bar with the image
   *  count; "off" hides the strip. */
  mediaStrip: "expanded" | "collapsed" | "off";
  /** The media strip starts a new group when more than this many minutes
   *  passed since the previous image. 0 means that only a message from the
   *  user starts a group. */
  mediaGroupMinutes: number;
  /** How the panel orders live sessions. "auto" sorts by urgency, so a group
   *  with a waiting session rises to the top. "manual" keeps the order the user
   *  drags, and appends new sessions and groups at the end. */
  sessionOrder: "auto" | "manual";
  /** Show the model and the context fill on each session row. A context fill
   *  of 90% or more shows even when this is off. */
  showSessionModel: boolean;
  /** The states whose name a session row shows beside its dot. */
  namedStates: NamedState[];
  /** The saved default position and size of the panel and the terminal
   *  viewport, or null until one is saved. Written only by the
   *  `save_default_layout` command, never through `set_settings`. */
  defaultLayout: DefaultLayout | null;
  /** Let docks on other PCs show and use this dock's terminals. */
  remoteAccess: boolean;
  /** Start as a tray icon, without showing the panel. */
  startHidden: boolean;
  /** The other PCs whose docks this one connects to. */
  remotePcs: RemotePcSetting[];
}

/** One other PC in the settings. Mirrors `remote::RemotePc`. */
export interface RemotePcSetting {
  /** Letters, digits, `-` and `_`. */
  id: string;
  /** Empty means the name that the PC reports. */
  name: string;
  /** The program that connects to that PC's dock, and its arguments. */
  command: string[];
  /** A name in `@/lib/pcColor`. Absent means the color for the PC's name. */
  color?: string;
}

/** A window rectangle in physical pixels. Mirrors the Rust `placement::Rect`. */
export interface PixelRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** Visible rects of the panel and the terminal viewport, as saved by
 *  "Save" or "Save for all" under Settings > Default layout. */
export interface DefaultLayout {
  panel: PixelRect;
  terminal: PixelRect;
}

/** Where a transcript image or video came from — mirrors the Rust
 *  `MediaSource`. "video": a video file named in the session's text;
 *  `filePath` is absolute. "file": an image file named in the session's text
 *  that Claude did not read; `filePath` is absolute.
 *  "paste": pasted by the user; `n` is the number the TUI shows as
 *  `[Image #N]`. "read": returned by the Read tool for `filePath`.
 *  "tool": returned by any other tool, such as an MCP screenshot tool. */
export type MediaSource =
  | { kind: "paste"; n: number | null }
  | { kind: "read"; filePath: string }
  | { kind: "tool"; name: string }
  | { kind: "video"; filePath: string }
  | { kind: "file"; filePath: string };

/** One image from a session transcript — mirrors the Rust `MediaItem`.
 *  `path` is the cached image file, loaded through the asset protocol. */
export interface MediaItem {
  id: string;
  sessionId: string;
  path: string;
  mediaType: string;
  source: MediaSource;
  /** ISO 8601, or an empty string if the transcript record has none. */
  timestamp: string;
  /** How many messages the user had sent when the item appeared. Two items
   *  with the same `turn` have no user message between them. */
  turn: number;
}

/** A terminal's images — mirrors the Rust `TermMedia`. */
export interface TermMedia {
  sessionId: string | null;
  items: MediaItem[];
}

/** Payload of the `term-media` event. `items` holds only new images, unless
 *  `reset` is true; then the terminal switched sessions and `items` is the
 *  new session's complete list. */
export interface TermMediaEvent {
  terminalId: string;
  sessionId: string;
  items: MediaItem[];
  reset: boolean;
}

/** One plan waiting on the user — mirrors the Rust `PlanInfo`.
 *  Sent whole on every change via the `plan-update` event; the plan window
 *  never merges, it replaces. */
export interface PlanInfo {
  /** Claude Code's id for the `ExitPlanMode` call. The primary key. */
  toolUseId: string;
  sessionId: string;
  sessionName: string | null;
  cwd: string | null;
  shortCwd: string | null;
  /** First markdown heading in the plan. */
  title: string;
  /** The plan itself, full markdown. */
  planMd: string;
  receivedAt: number;
  /** The user chose to answer in the terminal; this card is now read-only. */
  answeredElsewhere: boolean;
}

/** Payload of `plan-update` and the `plan_get` command. Oldest first. */
export interface PlanPayload {
  plans: PlanInfo[];
}
