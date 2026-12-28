// The row of a dock terminal in which no Claude session runs, in the session
// list. Usually Claude did not start there, so the row says "No session" in red.
// A click shows the terminal, which tells why, and a second click hides it. The
// close button is always visible, because closing is what most of these need.
// See `@/lib/bareTerminals` for when a terminal gets this row.

import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { rowClass, StatusDot, TerminalButtons } from "./RowParts";
import { PcEdge, PcLabel } from "./PcLabel";
import { WhereLabel } from "./WhereLabel";
import type { RowReorder } from "./SessionRow";
import { cn } from "@/lib/utils";
import { rowLocation, sessionName } from "@/lib/format";
import { renameRemote } from "@/lib/renameRemote";
import { useTerminalActions } from "@/lib/useTerminalActions";
import { useSessions } from "@/store/sessions";
import { useTerminals } from "@/store/terminals";
import type { Session } from "@/types";

type Bare = NonNullable<Session["bare"]>;

/** `error` colors the row red. */
function describe({ state, exitCode }: Bare): { label: string; error: boolean; hint: string } {
  switch (state) {
    case "starting":
      return { label: "Starting…", error: false, hint: "Claude is starting" };
    case "none":
      return { label: "No session", error: true, hint: "No Claude session runs in this terminal" };
    case "plain":
      return { label: "No session", error: false, hint: "No Claude session runs in this terminal" };
    case "exited":
      return {
        label: exitCode ? `Exited (${exitCode})` : "Exited",
        error: !!exitCode,
        hint: "The shell has ended. Its output stays until you close it.",
      };
  }
}

export function TerminalRow({
  session,
  bare,
  relativeTo,
  showPc,
  reorder,
}: {
  session: Session;
  bare: Bare;
  /** The path of the heading above the row. */
  relativeTo: string;
  /** Name the PC of a terminal on another PC. */
  showPc: boolean;
  reorder?: RowReorder;
}) {
  const { remote } = session;
  const away = remote != null && !remote.reachable;
  const termId = (remote ? remote.terminalId : session.dock_terminal_id) ?? "";
  const termKey = remote ? remote.terminalKey : termId;
  const selected = useTerminals((s) => s.selected === termKey);
  const name = sessionName(session);
  const [draft, setDraft] = useState<string | null>(null);
  const { promote, close } = useTerminalActions(
    termId,
    null,
    name,
    bare.alive,
    remote && { id: remote.pc, name: remote.mark.name },
  );
  const { label, error, hint } = away
    ? { label: "Not reachable", error: false, hint: `${remote.mark.name} isn't reachable` }
    : describe(bare);
  const loc = rowLocation(
    session.cwd,
    session.worktree,
    remote ? (session.repo_root ?? session.cwd) : relativeTo,
  );

  const toggle = () => {
    if (draft !== null) return;
    void invoke("term_select", { id: selected ? null : termKey }).catch((err: unknown) => {
      useSessions
        .getState()
        .setFocusError(typeof err === "string" ? err : "Couldn't show that terminal.");
    });
  };

  const commit = () => {
    const next = draft?.trim();
    setDraft(null);
    if (!next || next === name) return;
    if (remote) renameRemote(remote.pc, null, termId, next);
    else void invoke("term_rename", { id: termId, title: next }).catch(() => {});
  };

  return (
    <div
      role="button"
      tabIndex={0}
      data-session-id={session.session_id}
      data-reorder-item={reorder ? session.session_id : undefined}
      onClick={toggle}
      onKeyDown={(e) => {
        // Enter or Space on a button inside the row belongs to that button.
        if (e.target === e.currentTarget && (e.key === "Enter" || e.key === " ")) {
          e.preventDefault();
          toggle();
        } else if (reorder && e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
          e.preventDefault();
          reorder.onMove(e.key === "ArrowUp" ? -1 : 1);
        }
      }}
      title={[
        session.cwd,
        remote && `On ${remote.mark.name}`,
        hint,
        selected ? "Click to hide the terminal window" : "Click to show this terminal",
        reorder && `Drag to reorder within ${reorder.groupLabel} (or Alt+↑/↓)`,
      ]
        .filter(Boolean)
        .join("\n")}
      className={rowClass({
        clickable: true,
        focusable: true,
        selected,
        dimmed: away,
        remote: remote != null,
        movable: reorder != null,
        dragging: reorder?.dragging ?? false,
      })}
    >
      {remote && <PcEdge color={remote.mark.color} />}
      <StatusDot color={error ? "bg-red-400" : "bg-slate-500"} pulse={false} hint={hint} />
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2">
          {draft !== null ? (
            <input
              autoFocus
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onClick={(e) => e.stopPropagation()}
              onBlur={commit}
              onKeyDown={(e) => {
                e.stopPropagation(); // keep Space/Enter from toggling the row
                if (e.key === "Enter") commit();
                if (e.key === "Escape") setDraft(null);
              }}
              aria-label="Terminal name"
              className="w-full min-w-0 border-b border-ring bg-transparent text-xs font-medium text-foreground outline-none"
            />
          ) : (
            <span
              onDoubleClick={(e) => {
                e.stopPropagation();
                if (!away) setDraft(name);
              }}
              title={`${name} — double-click to rename`}
              className="truncate text-xs font-medium text-foreground"
            >
              {name}
            </span>
          )}
          <span className="ml-auto flex shrink-0 items-center gap-1 text-xs">
            <span className={cn("whitespace-nowrap", error ? "font-medium text-red-400" : "text-muted-foreground")}>
              {label}
            </span>
            {!away && (
              <TerminalButtons
                alive={bare.alive}
                promote={remote ? undefined : promote}
                close={close}
                closeAlways
              />
            )}
          </span>
        </div>
        {((showPc && remote) || loc.worktree || loc.path) && (
          <div className="mt-0.5 flex items-center gap-1.5 overflow-hidden text-[11px] text-muted-foreground">
            {showPc && remote && <PcLabel mark={remote.mark} className="shrink-0" />}
            {(loc.worktree || loc.path) && <WhereLabel worktree={loc.worktree} path={loc.path} />}
          </div>
        )}
      </div>
    </div>
  );
}
