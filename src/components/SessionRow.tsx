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
//   - HOW LONG? The time at the right end of the first line: how long it has
//     been waiting or working, else how long ago something last happened.
//   - HOW FULL? The model + context fill from the session's status line
//     ("Fable 5 · ctx 72%"), dimmed once the report is stale (it only ticks
//     mid-turn). Amber/red thresholds mirror the usage strip. Both show only
//     when the "Show model and context" setting is on, except that a context
//     fill of 90% or more always shows. The meta line is left out when nothing
//     remains on it.
// The state is the dot at the left. The "Status names" setting decides which
// states are also written out, by default only "Needs you". A row that needs you
// has an amber background. The name of an idle session is dimmer than
// the others. The icon of the program that the session runs in follows the
// name, except for a dock terminal, where most sessions run.
// "Recently ended" tombstones render dimmed with "ended Xm" in place of the
// time; they stay clickable (the IDE window may still be open) but lose the mute
// menu.
//
// When the "Session order" setting is "manual", SessionList passes `reorder`.
// The row then marks itself with `data-reorder-item` so the list's drag can name
// it, and hands Alt+Up/Down to `reorder.onMove`. The list owns the drag itself
// and swallows the click that ends one, so `activate` never sees it.
//
// A session running in a dock terminal is highlighted while its terminal is the
// one shown in the viewport. On hover, the buttons that promote and close the
// terminal take the place of the time.
//
// A session on another PC (`session.remote`) has that PC's name in its color on
// the meta line and an edge in the same color. Under a heading that already
// names the PC, only the edge remains. A session on this PC has neither. A click
// shows its terminal here, and a session outside a dock terminal can't be
// opened. While the PC isn't reachable, the row is dimmed and shows when it was
// last heard from. Its actions go to that PC's dock, so none of them uses a
// window handle or a folder here.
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
import { OFF_HOVER, ON_HOVER, rowClass, STATES, StatusDot, TerminalButtons } from "./RowParts";
import { WhereLabel } from "./WhereLabel";
import { PcEdge, PcLabel } from "./PcLabel";
import { cn } from "@/lib/utils";
import {
  duration,
  relativeTime,
  rowLocation,
  sessionName,
  shortPath,
} from "@/lib/format";
import { jobLines, jobStatus } from "@/lib/jobs";
import { renameRemote } from "@/lib/renameRemote";
import { markOf } from "@/lib/remoteSessions";
import { useRemote } from "@/store/remote";
import { useSessions } from "@/store/sessions";
import { useSettings } from "@/store/settings";
import { useTerminals } from "@/store/terminals";
import { useTerminalActions } from "@/lib/useTerminalActions";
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
  /** Name the other PC that the session runs on, because no heading above says
   *  it. */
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

  // The time at the right, with no state word: how long it's been in
  // the state that matters (waiting/working), else plain recency.
  const timeLabel =
    (session.activity === "waiting" ||
      session.activity === "busy" ||
      session.activity === "background") &&
    session.activity_since != null
      ? duration(session.activity_since, now)
      : stamp != null
        ? duration(stamp, now)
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

  const state = STATES[session.activity];
  const dot = ended
    ? { color: "bg-slate-700", pulse: false, hint: "Ended" }
    : away
      ? { color: "bg-slate-700", pulse: false, hint: `${remote.mark.name} isn't reachable` }
      : { color: state.dot, pulse: state.pulse, hint: state.hint };
  // As a boolean, so the row re-renders only when it changes.
  const named = useSettings((s) =>
    (s.settings?.namedStates ?? ["waiting"]).some((x) => x === session.activity),
  );
  const needsYou = !ended && !away && session.activity === "waiting";

  const tooltip = [
    ended || away ? null : state.hint,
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
        rowClass({
          clickable,
          focusable: clickable || reorder != null,
          selected,
          // Muted and ended rows read as dialed-down at a glance.
          dimmed: session.muted || ended || away,
          remote: remote != null,
          movable: reorder != null,
          dragging: reorder?.dragging ?? false,
        }),
        needsYou && "bg-amber-400/10",
      )}
    >
      {remote && <PcEdge color={remote.mark.color} />}
      <StatusDot {...dot} />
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
              className={cn(
                "truncate text-xs font-medium",
                session.activity === "idle" ? "text-foreground/70" : "text-foreground",
              )}
            >
              {displayName}
            </span>
          )}
          {session.host !== "Dock" && !editing && (
            <Icon className="h-3 w-3 shrink-0 text-muted-foreground" aria-label={session.host} />
          )}
          {!editing && (
            <span className="ml-auto flex shrink-0 items-center gap-1.5 whitespace-nowrap text-xs text-muted-foreground">
              {/* Only when this session carries its OWN answer, not when it
                  happens to agree with the Plan review setting. The icon says
                  which way it is set, so an override that switches plan review
                  off doesn't read as "on". */}
              {session.plan_review != null && !ended && (
                <span
                  title={
                    session.plan_review
                      ? "Plans open in a window for this session, overriding the Plan window setting. Right-click to change."
                      : "Plans are answered in this session's terminal, overriding the Plan window setting. Right-click to change."
                  }
                >
                  {session.plan_review ? (
                    <FileText className="h-3 w-3" aria-label="Plan window overridden: opens in a window" />
                  ) : (
                    <FileX className="h-3 w-3" aria-label="Plan window overridden: answered in its terminal" />
                  )}
                </span>
              )}
              {session.muted && !ended && (
                <span title="Notifications muted — right-click to unmute">
                  <BellOff className="h-3 w-3" aria-label="Notifications muted" />
                </span>
              )}
              {named && !ended && !away && <span className={cn("font-medium", state.text)}>{state.label}</span>}
              {ended ? (
                <span className="tabular-nums">ended {relativeTime(session.ended_at ?? now, now)}</span>
              ) : away ? (
                <span className="font-medium">Not reachable</span>
              ) : (
                <>
                  <span className={cn("tabular-nums", clickable && OFF_HOVER)}>{timeLabel}</span>
                  {managed ? (
                    <TerminalButtons
                      alive={termAlive}
                      promote={remote ? undefined : termActions.promote}
                      close={termActions.close}
                    />
                  ) : (
                    clickable && (
                      <span className={ON_HOVER}>
                        <ExternalLink className="h-3 w-3" aria-hidden />
                      </span>
                    )
                  )}
                </>
              )}
            </span>
          )}
        </div>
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
        {/* overflow-hidden is the hard stop: the path truncates (it has min-w-0,
            so it can shrink to ellipsis), and anything still over budget clips
            at this box. Under a
            repo heading the path is the subfolder the session runs in, and
            empty for the common case of running at the root. */}
        {((showPc && remote) || away || loc.worktree || where || metaModel || metaCtx != null || metaAgents != null) && (
          <div className="mt-0.5 flex items-center gap-1.5 overflow-hidden text-[11px] text-muted-foreground">
            {[
              showPc && remote && <PcLabel key="pc" mark={remote.mark} className="shrink-0" />,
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
    </div>
  );

  // The menu itself is native and lives in `crate::menu`: which items a
  // tombstone gets, and which a live row gets, is decided there.
  return row;
}
