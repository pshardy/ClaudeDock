// One dock-terminal row in the panel's Terminals section. Click shows that
// terminal in the viewport window beside the dock (clicking the selected row
// again hides the viewport). The hover ✕ closes the terminal, which kills
// whatever runs inside, so it asks for confirmation first and the tooltip says
// so. Dead shells stay listed ("exited") so their last output remains viewable
// until explicitly closed. The ✕ on a dead shell removes the row without asking.
//
// When a Claude session runs inside (the watcher joins it via
// `dock_terminal_id`), the row carries that session's live status dot — the
// same colors as the session rows — so the terminal list alone answers "which
// of my quick sessions needs me".
//
// Rows sit under a repo heading (see TerminalSection), so the row shows only
// the part of its folder below that heading's path, and nothing at all for a
// terminal at the repo root.
//
// Rows can be dragged to rearrange them inside their group, or moved with
// Alt+Up/Down. The drag itself is driven by `@/lib/useReorder`, which
// TerminalSection attaches to the list; it measures the rows and swallows the
// click that ends a drag, so `toggle` never sees it. A row only marks itself
// with `data-reorder-item` so the drag can name it, and hands Alt+Up/Down to
// `onMove`.

import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { SquareArrowOutUpRight, SquareTerminal, X } from "lucide-react";
import { cn } from "@/lib/utils";
import { rowLocation, sessionName } from "@/lib/format";
import { WhereLabel } from "./WhereLabel";
import { useSessions } from "@/store/sessions";
import { useTerminalActions } from "@/lib/useTerminalActions";
import type { Activity, Session, TermInfo } from "@/types";

/** Mirror of the StatusBadge dot colors, dot-only — rows here are compact. */
export const DOT: Record<Activity, { dot: string; pulse: boolean; label: string }> = {
  waiting: { dot: "bg-amber-400", pulse: true, label: "needs you" },
  busy: { dot: "bg-emerald-400", pulse: true, label: "working" },
  background: { dot: "bg-sky-400", pulse: true, label: "running a background task" },
  unseen: { dot: "bg-foreground", pulse: false, label: "idle, finished while you were away" },
  idle: { dot: "bg-slate-400", pulse: false, label: "idle" },
  unknown: { dot: "bg-slate-600", pulse: false, label: "state unknown" },
};

export function TerminalRow({
  term,
  selected,
  dragging,
  relativeTo,
  groupLabel,
  onMove,
}: {
  term: TermInfo;
  selected: boolean;
  /** The path of the heading this row sits under. */
  relativeTo: string;
  /** The heading's label, for the tooltip. */
  groupLabel: string;
  /** Move this row `delta` places inside its group (Alt+Up/Down). */
  onMove: (delta: number) => void;
  /** True while this row is the one being dragged to a new position. */
  dragging: boolean;
}) {
  // The live Claude session running inside this terminal, if any (ended ones
  // drop their dot — the shell may outlive the session). Selected as primitives
  // (not the session object) so the row only re-renders when one of these
  // actually changes, not on every ~2.5s emit that replaces the array wholesale.
  const matchTerm = (x: Session) =>
    x.dock_terminal_id === term.id && x.ended_at == null;
  const activity = useSessions((s) => s.sessions.find(matchTerm)?.activity ?? null);
  const sessionId = useSessions((s) => s.sessions.find(matchTerm)?.session_id ?? null);
  const hostedName = useSessions((s) => {
    const x = s.sessions.find(matchTerm);
    return x ? sessionName(x) : null;
  });
  // A terminal hosting a Claude session shares its name (the conversation title);
  // a bare shell, or one whose session ended, shows its own title (folder/rename).
  const displayName = hostedName ?? term.title;
  // Double-click the title to rename; Enter/blur commits, Escape cancels.
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState("");

  const toggle = () => {
    if (editing) return; // a rename in progress shouldn't flip the viewport
    // Selecting an already-selected row hides the viewport — same affordance
    // as its own ✕, reachable without leaving the panel.
    void invoke("term_select", { id: selected ? null : term.id }).catch(
      (err: unknown) => {
        useSessions
          .getState()
          .setFocusError(typeof err === "string" ? err : "Couldn't show that terminal.");
      },
    );
  };

  const commitRename = () => {
    setEditing(false);
    const title = draft.trim();
    if (!title || title === displayName) return;
    void invoke("term_rename", { id: term.id, title }).catch(() => {});
    // Share the name with the Claude session running inside, if any.
    if (sessionId) {
      void invoke("set_session_name", { sessionId, name: title }).catch(() => {});
    }
  };

  const { promote, close } = useTerminalActions(term.id, sessionId, displayName, term.alive);

  return (
    <div
      role="button"
      tabIndex={0}
      data-reorder-item={term.id}
      onClick={toggle}
      onKeyDown={(e) => {
        // Enter or Space on a button inside the row belongs to that button.
        // Calling preventDefault here would cancel the button's click.
        if (e.target === e.currentTarget && (e.key === "Enter" || e.key === " ")) {
          e.preventDefault();
          toggle();
          return;
        }
        // Alt+Up/Down moves the row — the keyboard route to what dragging does.
        if (e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
          e.preventDefault();
          onMove(e.key === "ArrowUp" ? -1 : 1);
        }
      }}
      title={`${term.cwd}\n${selected ? "Click to hide the terminal window" : "Click to show this terminal"}\nDrag to reorder within ${groupLabel} (or Alt+↑/↓)`}
      className={cn(
        "group flex cursor-pointer touch-none select-none items-center gap-2 rounded-md border border-border/60 px-2.5 py-1.5 transition-colors hover:border-border hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
        selected && "border-border bg-accent",
        !term.alive && "opacity-60",
        dragging && "border-ring bg-accent opacity-80 shadow-lg",
      )}
    >
      <SquareTerminal className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
      <div className="flex min-w-0 flex-1 items-baseline gap-1.5 overflow-hidden">
        {editing ? (
          <input
            autoFocus
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
            onClick={(e) => e.stopPropagation()}
            onBlur={commitRename}
            onKeyDown={(e) => {
              e.stopPropagation(); // keep Space/Enter from toggling the row
              if (e.key === "Enter") commitRename();
              if (e.key === "Escape") setEditing(false);
            }}
            aria-label="Terminal name"
            className="w-full min-w-0 border-b border-ring bg-transparent text-xs font-medium text-foreground outline-none"
          />
        ) : (
          <span
            onDoubleClick={(e) => {
              e.stopPropagation();
              setDraft(displayName);
              setEditing(true);
            }}
            title={`${displayName} — double-click to rename`}
            className="truncate text-xs font-medium text-foreground"
          >
            {displayName}
          </span>
        )}
        <WhereLabel
          {...rowLocation(term.cwd, term.worktree, relativeTo)}
          className="text-xs text-muted-foreground"
        />
      </div>
      {!term.alive && (
        <span className="shrink-0 whitespace-nowrap text-xs text-muted-foreground">
          exited{term.exit_code != null && term.exit_code !== 0 ? ` (${term.exit_code})` : ""}
        </span>
      )}
      {activity && (
        <span
          title={`Claude session ${DOT[activity].label}`}
          className="relative flex h-2 w-2 shrink-0"
        >
          {DOT[activity].pulse && (
            <span
              className={cn(
                "absolute inline-flex h-full w-full animate-ping rounded-full opacity-75",
                DOT[activity].dot,
              )}
            />
          )}
          <span
            className={cn("relative inline-flex h-2 w-2 rounded-full", DOT[activity].dot)}
          />
        </span>
      )}
      <TerminalActionButtons
        alive={term.alive}
        promote={promote}
        close={close}
        className="opacity-0 transition-opacity group-hover:opacity-100"
      />
    </div>
  );
}

/** The hover buttons of a dock terminal: promote it to a standalone window, and
 *  close it. A terminal on another PC has no `promote`, because the window would
 *  open there. A dead shell has nothing to promote, so it only gets the close
 *  button, which then removes it from the list. `className` sets how the
 *  buttons hide while the row is not hovered. */
export function TerminalActionButtons({
  alive,
  promote,
  close,
  className,
}: {
  alive: boolean;
  promote?: (e: React.MouseEvent) => void;
  close: (e: React.MouseEvent) => void;
  className?: string;
}) {
  const button =
    "flex h-5 w-5 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-background hover:text-foreground";
  return (
    <>
      {alive && promote && (
        <button
          type="button"
          onClick={promote}
          title="Promote to full terminal — reopens it in a standalone window that keeps running after Claude Dock closes (a running Claude session is resumed)"
          aria-label="Promote to full terminal"
          className={cn(button, className)}
        >
          <SquareArrowOutUpRight className="h-3 w-3" />
        </button>
      )}
      <button
        type="button"
        onClick={close}
        title={
          alive ? "Close terminal (ends anything running in it)" : "Remove from the list"
        }
        aria-label="Close terminal"
        className={cn(button, className)}
      >
        <X className="h-3 w-3" />
      </button>
    </>
  );
}
