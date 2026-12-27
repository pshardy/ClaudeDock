// One session row. IDE-hosted sessions (those with a resolved window) are
// clickable and invoke the `focus_window` command; CLI/Desktop/SDK sessions
// render the same but inert (no window to focus). Relative times refresh
// naturally — the list re-renders on every backend emit (~2.5s), so `now` is
// recomputed by the parent each time.
//
// The repo is NOT on the row: the group heading above it says which repo this
// is (see SessionList), and the row spends that width on what differs between
// sessions in the same repo. It shows a path only when it runs in a subfolder
// of the repo, or when it renders outside a group ("Recently ended"). A session
// in a linked worktree groups under the main checkout, so its row shows the
// worktree's branch beside a branch icon to tell the worktrees apart.
//
// Beyond identity (title/host), a row answers three questions at a glance:
//   - WHAT is it on? A one-line detail keyed to the state: the ask while
//     waiting (the notification/question text), the submitted prompt while
//     working, the last reply once finished. With several sessions in one repo
//     this line is the only thing that tells them apart.
//   - HOW LONG? The status badge carries the time — "Needs you 14m" / "Working
//     8m" from the backend's transition stamp, the triage signal for which row
//     to attend first. The word rides the badge so the meta line below doesn't
//     repeat it (and, at the default width, doesn't collide with it).
//   - HOW FULL? The model + context fill from the session's status line
//     ("Fable 5 · ctx 72%"), dimmed once the report is stale (it only ticks
//     mid-turn). Amber/red thresholds mirror the usage strip. Both show only
//     when the "Show model and context" setting is on, except that a context
//     fill of 90% or more always shows. The meta line is left out when nothing
//     remains on it, so a session at the repo root takes two lines.
// "Recently ended" tombstones render dimmed with an "ended Xm ago" label in
// place of the live badge; they stay clickable (the IDE window may still be
// open) but lose the mute menu.
//
// When the "Session order" setting is "manual", SessionList passes `reorder`.
// The row then marks itself with `data-reorder-item` so the list's drag can name
// it, and hands Alt+Up/Down to `reorder.onMove`. The list owns the drag itself
// and swallows the click that ends one, so `activate` never sees it.
//
// A session running in a dock terminal acts as a second row for that terminal.
// It is highlighted while its terminal is the one shown in the viewport, and on
// hover it shows the same promote and close buttons as the terminal row, at the
// right end of the title line.
//
// A session on another PC (`session.remote`) has that PC's name in its color on
// the meta line and an edge in the same color. Under a heading that already
// names the PC, only the edge remains. A click shows its terminal here, and a
// session outside a dock terminal can't be opened. While the PC isn't reachable,
// the row is dimmed and shows when it was last heard from. Its actions go to
// that PC's dock, so none of them uses a window handle or a folder here.
//
// A job that the session has on another PC gets a line of its own with an arrow.
//
// Right-click opens a native Windows menu, built in `crate::menu` — an HTML menu
// can only paint inside the panel window, which is too narrow to hold one. Every
// item acts in Rust except Rename, which needs the inline input below: Rust
// emits `session-rename`, App stores the id, and the matching row opens its box.

import { invoke } from "@tauri-apps/api/core";
import { emit } from "@tauri-apps/api/event";
import {
  AppWindow,
  ArrowRight,
  BellOff,
  Code,
  ExternalLink,
  FileText,
  FileX,
  SquareTerminal,
} from "lucide-react";
import { useEffect, useState, type ComponentType } from "react";
import { PaddedTime, StatusBadge } from "./StatusBadge";
import { WhereLabel } from "./WhereLabel";
import { PcEdge, PcLabel } from "./PcLabel";
import { renameRemote } from "./RemoteTerminals";
import { cn } from "@/lib/utils";
import {
  duration,
  relativeTime,
  rowLocation,
  sessionName,
  shortPath,
} from "@/lib/format";
import { jobLines, jobStatus } from "@/lib/jobs";
import { markOf } from "@/lib/remoteSessions";
import { useRemote } from "@/store/remote";
import { useSessions } from "@/store/sessions";
import { useSettings } from "@/store/settings";
import { useTerminals } from "@/store/terminals";
import { useTerminalActions } from "@/lib/useTerminalActions";
import { TerminalActionButtons } from "./TerminalRow";
import type { Session } from "@/types";

/** After this long without a status-line report, model/ctx read as stale and
 *  dim — same window as the usage strip's. */
const STATUS_STALE_MS = 15 * 60 * 1000;

// Hosts come from `host_from_entrypoint` in Rust: "VS Code", "CLI", "Desktop",
// "SDK", a verbatim unknown entrypoint (e.g. a future "claude-rider") — or
// "Dock" when the actor tags a session as living in one of our own terminals.
function hostIcon(host: string): ComponentType<{ className?: string }> {
  if (host === "Dock" || host === "CLI") return SquareTerminal;
  if (host === "Desktop") return AppWindow;
  return Code; // VS Code, JetBrains IDEs, SDK, and unknown hosts
}

/** Calm until it matters — mirrors the helper's status-line thresholds. */
function ctxColor(pct: number): string | null {
  if (pct >= 90) return "text-red-400";
  if (pct >= 70) return "text-amber-300";
  return null;
}

/** What a row needs when the user can move it (manual session order). */
export interface RowReorder {
  /** True while this row is the one being dragged to a new position. */
  dragging: boolean;
  /** The heading's label, for the tooltip. */
  groupLabel: string;
  /** Move this row `delta` places inside its group (Alt+Up/Down). */
  onMove: (delta: number) => void;
}

export function SessionRow({
  session,
  now,
  relativeTo,
  reorder,
  showPc = false,
}: {
  session: Session;
  now: number;
  /** Name the PC the session runs on, because no heading above says it. */
  showPc?: boolean;
  /** The group's repo root, when the row renders under one. The meta line then
   *  shows only the part of the cwd below it — usually nothing, since most
   *  sessions start at the root — because the heading already names the repo.
   *  Left out for the flat "Recently ended" list, which has no heading, so
   *  those rows keep the two-segment path they always showed. */
  relativeTo?: string;
  /** Set when the row can be dragged or moved with Alt+Up/Down. */
  reorder?: RowReorder;
}) {
  const ended = session.ended_at != null;
  const remote = session.remote;
  const away = remote != null && !remote.reachable;
  const thisPc = useRemote((s) => s.thisPc);
  const pcs = useRemote((s) => s.pcs);
  const ownJobs = useRemote((s) => s.jobs);
  const jobs = ended ? [] : jobLines(session, pcs, ownJobs);
  // Dock-hosted sessions are "focusable" too — the backend routes the same
  // focus_window command to showing their terminal in the viewport.
  const focusable =
    session.ide != null || session.dock_terminal_id != null || remote?.terminalKey != null;
  // A recently-ended dock session: its terminal is gone, so clicking reopens a
  // fresh one in the same folder and resumes the conversation (see `reopen`)
  // rather than trying to focus a window that no longer exists.
  const reopenable = ended && session.host === "Dock" && !away;
  const clickable = reopenable || (focusable && !(remote && ended));
  const Icon = hostIcon(session.host);
  // Where this session sits, in as few characters as the context allows. Under
  // a heading that is the worktree's branch, if any, and the subfolder.
  const loc =
    relativeTo != null
      ? // The heading's folder is one of this PC.
        rowLocation(session.cwd, session.worktree, remote ? (session.repo_root ?? session.cwd) : relativeTo)
      : { worktree: null, path: shortPath(session.cwd) };
  const where = loc.path;
  const stamp = session.updated_at ?? session.started_at ?? null;
  const displayName = sessionName(session);
  // Right-click → Rename, or double-click the name. Enter/blur commits, Esc cancels.
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState("");
  const showModel = useSettings((s) => s.settings?.showSessionModel ?? false);

  // The dock terminal this session runs in, if it is still listed. Selected as
  // primitives so the row re-renders only when one of them changes.
  const termId = remote ? remote.terminalId : session.dock_terminal_id;
  const localAlive = useTerminals((s) =>
    termId == null ? null : (s.terminals.find((t) => t.id === termId)?.alive ?? null),
  );
  const remoteAlive = useRemote((s) =>
    remote?.terminalKey == null
      ? null
      : (s.pcs
          .find((p) => p.id === remote.pc)
          ?.terminals.find((t) => t.key === remote.terminalKey)?.alive ?? null),
  );
  const termAlive = remote ? remoteAlive : localAlive;
  /** What the terminal is called in the selection. */
  const termKey = remote ? remote.terminalKey : session.dock_terminal_id;
  const termSelected = useTerminals((s) => termKey != null && s.selected === termKey);
  const managed = !ended && termId != null && termAlive != null;
  const selected = managed && termSelected;
  const termActions = useTerminalActions(
    termId ?? "",
    session.session_id,
    displayName,
    termAlive === true,
    remote && { id: remote.pc, name: remote.mark.name },
  );

  // What the row says under the title, keyed to the state (see header comment).
  const detail = ended
    ? (session.last_reply ?? session.current_task)
    : session.activity === "waiting"
      ? (session.waiting_message ?? session.last_reply ?? session.current_task)
      : session.activity === "busy" || session.activity === "background"
        ? session.current_task
        : (session.last_reply ?? session.current_task);

  // The time shown beside the status, with no state word: how long it's been in
  // the state that matters (waiting/working), else plain recency. The word lives
  // on the badge (or the "ended" tag), so a "waiting" here never sits next to a
  // "Needs you" badge. Ended rows carry their own "ended Xm ago" in the badge slot.
  const timeLabel =
    (session.activity === "waiting" ||
      session.activity === "busy" ||
      session.activity === "background") &&
    session.activity_since != null
      ? duration(session.activity_since, now)
      : stamp != null
        ? relativeTime(stamp, now)
        : null;

  const ctx =
    session.context_pct != null
      ? Math.min(100, Math.max(0, Math.round(session.context_pct)))
      : null;
  const statusStale =
    session.status_ts != null && now - session.status_ts > STATUS_STALE_MS;
  // Which tokens the meta line carries (see the header comment).
  const metaModel = showModel ? session.model : null;
  const metaCtx = ctx != null && (showModel || ctx >= 90) ? ctx : null;
  const metaAgents = session.agents > 0 && !ended ? session.agents : null;

  const tooltip = [
    session.cwd,
    remote ? `On ${remote.mark.name}${away ? ", which isn't reachable" : ""}` : null,
    session.worktree
      ? `Worktree ${session.worktree.branch ? `on ${session.worktree.branch}` : "with a detached HEAD"}`
      : null,
    [
      session.host,
      session.model,
      ctx != null ? `context ${ctx}% full` : null,
    ]
      .filter(Boolean)
      .join(" · "),
    detail,
    session.agents > 0 && !ended
      ? `${session.agents} subagent${session.agents === 1 ? "" : "s"} running`
      : null,
    ended
      ? `Ended${session.end_reason ? ` (${session.end_reason})` : ""} ${relativeTime(session.ended_at ?? now, now)}`
      : null,
    session.ide
      ? `Click to focus ${session.ide.title}`
      : reopenable
        ? "Click to reopen and resume this session"
        : termKey
          ? "Click to show its dock terminal"
          : remote && !ended
            ? "Runs outside a dock terminal, so it can't be opened from here"
            : null,
    reorder ? `Drag to reorder within ${reorder.groupLabel} (or Alt+↑/↓)` : null,
  ]
    .filter(Boolean)
    .join("\n");

  const focus = () => {
    if (!focusable) return;
    // The backend resolves the live host from session_id — an IDE window (with
    // handle-identity checks) or a dock terminal (shown in the viewport) — so
    // we send only the id. On failure (e.g. an elevated IDE we can't
    // foreground, or a closed terminal) it returns a user-facing message we
    // surface as a transient banner.
    const { setFocusError } = useSessions.getState();
    if (remote) {
      void invoke("term_select", { id: remote.terminalKey })
        .then(() => setFocusError(null))
        .catch((err: unknown) => {
          setFocusError(typeof err === "string" ? err : "Couldn't show that terminal.");
        });
      return;
    }
    // A dock session selects its terminal, and the media viewer closes if that
    // is another terminal. Any other session leaves the selection as it is, so
    // the viewer has to be told to close. The click alone closes it, even if
    // focusing the session's window then fails.
    if (session.dock_terminal_id == null) {
      void emit("media-viewer-close").catch(() => {});
    }
    void invoke("focus_window", { sessionId: session.session_id })
      .then(() => setFocusError(null))
      .catch((err: unknown) => {
        setFocusError(typeof err === "string" ? err : "Couldn't focus that window.");
      });
  };

  const reopen = () => {
    // Spawn a fresh dock terminal in the ended session's folder, auto-running
    // `claude --resume <id>` to pick the conversation back up. `term_create`
    // selects the new terminal, so it becomes the active viewport. Once the
    // resumed session registers, the watcher drops this tombstone (its id is
    // live again) and a live row takes its place.
    const { setFocusError } = useSessions.getState();
    void (
      remote
        ? invoke("remote_open", { pc: remote.pc, cwd: session.cwd, resume: remote.id })
        : invoke("term_create", { cwd: session.cwd, resumeSessionId: session.session_id })
    )
      .then(() => setFocusError(null))
      .catch((err: unknown) => {
        setFocusError(
          typeof err === "string" ? err : "Couldn't reopen that terminal.",
        );
      });
  };

  // Ended dock rows reopen+resume; everything else focuses its live window.
  const activate = reopenable ? reopen : focus;

  const startRename = () => {
    setDraft(displayName);
    setEditing(true);
  };

  const openMenu = (e: React.MouseEvent) => {
    // While the rename box is open, leave the event alone so the webview's own
    // text menu (copy, paste) can appear instead of ours.
    if (editing) return;
    e.preventDefault();
    e.stopPropagation();
    // This does not resolve until the menu closes — Windows runs a popup menu
    // in its own message loop. By then the chosen item has already acted, and
    // the row catches up on the next `sessions-update`.
    // While a PC isn't reachable, none of its menu's actions could be done.
    if (away) return;
    void (
      remote
        ? invoke("remote_session_menu", { key: session.session_id })
        : invoke("open_session_menu", { sessionId: session.session_id })
    ).catch(() => {});
  };

  // "Rename" is the one menu item the backend can't finish on its own — it puts
  // an input on this row. Rust emits `session-rename`, App parks the id here,
  // and the row it names opens its box and clears the request.
  const renameRequest = useSessions((st) => st.renameRequest);
  useEffect(() => {
    if (renameRequest !== session.session_id) return;
    useSessions.getState().clearRename();
    setDraft(sessionName(session));
    setEditing(true);
  }, [renameRequest, session]);

  const commitRename = () => {
    setEditing(false);
    const name = draft.trim();
    if (!name || name === displayName) return;
    if (remote) {
      renameRemote(remote.pc, remote.id, remote.terminalId, name);
      return;
    }
    void invoke("set_session_name", {
      sessionId: session.session_id,
      name,
    }).catch(() => {});
    // A dock terminal and the session running inside it share one name.
    if (session.dock_terminal_id) {
      void invoke("term_rename", {
        id: session.dock_terminal_id,
        title: name,
      }).catch(() => {});
    }
  };

  const row = (
    <div
      role={clickable ? "button" : undefined}
      // A row that only moves still takes focus, so Alt+Up/Down can reach it.
      tabIndex={clickable || reorder ? 0 : undefined}
      // SessionList finds the row by this when it scrolls to a session.
      data-session-id={session.session_id}
      data-reorder-item={reorder ? session.session_id : undefined}
      onClick={clickable ? activate : undefined}
      onContextMenu={openMenu}
      onKeyDown={(e) => {
        // Enter or Space on a button inside the row belongs to that button.
        // Calling preventDefault here would cancel the button's click.
        if (
          clickable &&
          e.target === e.currentTarget &&
          (e.key === "Enter" || e.key === " ")
        ) {
          e.preventDefault();
          activate();
          return;
        }
        // Alt+Up/Down moves the row, the keyboard route to what dragging does.
        if (reorder && e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
          e.preventDefault();
          reorder.onMove(e.key === "ArrowUp" ? -1 : 1);
        }
      }}
      title={tooltip}
      className={cn(
        "group flex items-center gap-3 rounded-lg border border-border/60 px-3 py-2.5 transition-colors",
        clickable
          ? "cursor-pointer hover:border-border hover:bg-accent"
          : "cursor-default",
        (clickable || reorder) &&
          "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
        reorder && "touch-none select-none",
        // Muted and ended rows read as dialed-down at a glance.
        (session.muted || ended || away) && "opacity-60",
        selected && "border-border bg-accent",
        remote && "relative overflow-hidden",
        reorder?.dragging && "border-ring bg-accent opacity-80 shadow-lg",
      )}
    >
      {remote && <PcEdge color={remote.mark.color} />}
      {/* The row is `items-center`, which would float a lone icon between the
          title and the lines under it. `self-start` pins this column to the top
          instead, and `pt-0.5` centres the 16px icon on the 20px title line, so
          the host icon reads as belonging to the name. Anything stacked below it
          then lines up with the metadata line. */}
      <div className="flex shrink-0 flex-col items-center gap-1 self-start pt-0.5">
        <Icon className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
        {/* Only when this session carries its OWN answer, not when it happens to
            agree with the Plan review setting. The icon says which way it is set,
            so an override that switches plan review off doesn't read as "on". */}
        {session.plan_review != null && !ended && (
          <span
            title={
              session.plan_review
                ? "Plans open in a window for this session, overriding the Plan window setting. Right-click to change."
                : "Plans are answered in this session's terminal, overriding the Plan window setting. Right-click to change."
            }
            className="text-muted-foreground"
          >
            {session.plan_review ? (
              <FileText
                className="h-3.5 w-3.5"
                aria-label="Plan window overridden: opens in a window"
              />
            ) : (
              <FileX
                className="h-3.5 w-3.5"
                aria-label="Plan window overridden: answered in its terminal"
              />
            )}
          </span>
        )}
      </div>
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2">
          {editing ? (
            <input
              autoFocus
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onClick={(e) => e.stopPropagation()}
              onBlur={commitRename}
              onKeyDown={(e) => {
                e.stopPropagation(); // keep Space/Enter from activating the row
                if (e.key === "Enter") commitRename();
                if (e.key === "Escape") setEditing(false);
              }}
              aria-label="Session name"
              className="w-full min-w-0 border-b border-ring bg-transparent text-xs font-medium text-foreground outline-none"
            />
          ) : (
            <span
              // Double-click the name to rename (same gesture as a terminal row);
              // the context menu's "Rename" is the conflict-free path.
              onDoubleClick={(e) => {
                e.stopPropagation();
                if (!ended && !away) startRename();
              }}
              title={ended ? displayName : `${displayName} — double-click to rename`}
              className="truncate text-xs font-medium text-foreground"
            >
              {displayName}
            </span>
          )}
          {managed && !editing && !away && (
            // The buttons are 20px tall and the title line is 16px. The -2px
            // margins let them overlap the row's padding, so showing them on
            // hover does not change the row's height. They also show while the
            // row or a button has keyboard focus. Focus left on the row by a
            // mouse click is not keyboard focus, so it does not keep them shown.
            <div className="-my-0.5 ml-auto hidden shrink-0 items-center gap-0.5 group-hover:flex group-focus-visible:flex group-has-[:focus-visible]:flex">
              <TerminalActionButtons
                alive={termAlive}
                promote={remote ? undefined : termActions.promote}
                close={termActions.close}
              />
            </div>
          )}
          {clickable && !managed && !editing && (
            <ExternalLink className="h-3 w-3 shrink-0 text-muted-foreground opacity-0 transition-opacity group-hover:opacity-100" />
          )}
        </div>
        {/* overflow-hidden is the hard stop: the path truncates (it has min-w-0,
            so it can shrink to ellipsis), and anything still over budget clips
            at this box rather than painting across the status badge. Under a
            repo heading the path is the subfolder the session runs in, and
            empty for the common case of running at the root. */}
        {(showPc || away || loc.worktree || where || metaModel || metaCtx != null || metaAgents != null) && (
          <div className="mt-0.5 flex items-center gap-1.5 overflow-hidden text-[11px] text-muted-foreground">
            {[
              showPc && (
                <PcLabel key="pc" mark={remote?.mark} name={thisPc} className="shrink-0" />
              ),
              away && remote.lastContact != null && (
                <span key="contact" className="shrink-0">
                  last contact {relativeTime(remote.lastContact, now)}
                </span>
              ),
              (loc.worktree || where) && (
                <WhereLabel key="where" worktree={loc.worktree} path={where} />
              ),
              metaModel && (
                <span key="model" className="shrink-0">
                  {metaModel}
                </span>
              ),
              metaCtx != null && (
                <span
                  key="ctx"
                  className={cn(
                    "shrink-0 tabular-nums",
                    ctxColor(metaCtx),
                    statusStale && "opacity-60",
                  )}
                >
                  ctx {metaCtx}%
                </span>
              ),
              metaAgents != null && (
                <span key="agents" className="shrink-0 text-emerald-300">
                  {metaAgents} agent{metaAgents === 1 ? "" : "s"}
                </span>
              ),
            ]
              .filter(Boolean)
              .flatMap((token, i) =>
                i === 0
                  ? [token]
                  : [
                      <span key={`sep${i}`} aria-hidden>
                        ·
                      </span>,
                      token,
                    ],
              )}
          </div>
        )}
        {detail && (
          <div
            className={cn(
              "mt-0.5 truncate text-xs",
              !ended && session.activity === "waiting"
                ? "text-amber-200/90"
                : "text-muted-foreground",
            )}
          >
            {detail}
          </div>
        )}
        {jobs.map(({ pc, jobs: [first, ...more] }) => (
          <div
            key={pc?.id ?? ""}
            title={[first, ...more].map((j) => `${j.name}: ${jobStatus(j, now)}`).join("\n")}
            className="mt-0.5 flex min-w-0 items-center gap-1 text-xs text-muted-foreground"
          >
            <ArrowRight className="h-3 w-3 shrink-0" aria-hidden />
            <span className="truncate">
              {more.length > 0 ? `${more.length + 1} jobs` : "Job"} on{" "}
              <span style={pc ? { color: markOf(pc).color } : undefined}>{pc?.name ?? thisPc}</span> ·{" "}
              {pc && pc.status !== "connected" ? "not reachable" : jobStatus(first, now)}
            </span>
          </div>
        ))}
      </div>
      {session.muted && !ended && (
        <span
          title="Notifications muted — right-click to unmute"
          className="shrink-0 text-muted-foreground"
        >
          <BellOff className="h-3.5 w-3.5" aria-label="Notifications muted" />
        </span>
      )}
      {ended ? (
        <span className="shrink-0 whitespace-nowrap text-xs text-muted-foreground">
          ended <PaddedTime label={relativeTime(session.ended_at ?? now, now)} />
        </span>
      ) : away ? (
        <span className="shrink-0 whitespace-nowrap text-xs font-medium text-muted-foreground">
          Not reachable
        </span>
      ) : (
        <StatusBadge activity={session.activity} detail={timeLabel} />
      )}
    </div>
  );

  // The menu itself is native and lives in `crate::menu`: which items a
  // tombstone gets, and which a live row gets, is decided there.
  return row;
}
