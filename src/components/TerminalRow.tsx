// One dock-terminal row in the panel's Terminals section. Click shows that
// terminal in the viewport window beside the dock (clicking the selected row
// again hides the viewport); the hover ✕ closes the terminal outright — which
// kills whatever runs inside, so the tooltip says so. Dead shells stay listed
// ("exited") so their last output remains viewable until explicitly closed.
//
// When a Claude session runs inside (the watcher joins it via
// `dock_terminal_id`), the row carries that session's live status dot — the
// same colors as the session rows — so the terminal list alone answers "which
// of my quick sessions needs me".
//
// Rows can be dragged to rearrange them, or moved with Alt+Up/Down. The drag
// itself is driven by TerminalSection, which owns the list and measures the
// rows; a row only marks itself with `data-term-id` so the drag can name it.

import { useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { SquareArrowOutUpRight, SquareTerminal, X } from "lucide-react";
import { cn } from "@/lib/utils";
import { sessionName, shortPath } from "@/lib/format";
import { useSessions } from "@/store/sessions";
import { useTerminals } from "@/store/terminals";
import type { Activity, Session, TermInfo } from "@/types";

/** Mirror of the StatusBadge dot colors, dot-only — rows here are compact. */
const DOT: Record<Activity, { dot: string; pulse: boolean; label: string }> = {
  waiting: { dot: "bg-amber-400", pulse: true, label: "waiting for you" },
  busy: { dot: "bg-emerald-400", pulse: true, label: "working" },
  background: { dot: "bg-sky-400", pulse: true, label: "running a background task" },
  idle: { dot: "bg-slate-400", pulse: false, label: "idle" },
  unknown: { dot: "bg-slate-600", pulse: false, label: "state unknown" },
};

export function TerminalRow({
  term,
  selected,
  dragging,
  consumeDrag,
}: {
  term: TermInfo;
  selected: boolean;
  /** True while this row is the one being dragged to a new position. */
  dragging: boolean;
  /** Whether the click now arriving is the tail of a completed reorder drag.
   *  Reading it clears the flag, so call it exactly once per click. */
  consumeDrag: () => boolean;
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
    if (consumeDrag()) return; // that click was the end of a reorder drag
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

  /** Keyboard reorder: shift this row `delta` places, clamped to the list. The
   *  order lives in Rust, so read the current index straight from the mirror
   *  rather than subscribing to it — this row doesn't re-render on order. */
  const move = (delta: number) => {
    const list = useTerminals.getState().terminals;
    const from = list.findIndex((t) => t.id === term.id);
    const to = from + delta;
    if (from < 0 || to < 0 || to >= list.length) return;
    void invoke("term_reorder", { id: term.id, toIndex: to }).catch(() => {});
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

  const close = (e: React.MouseEvent) => {
    e.stopPropagation();
    void invoke("term_close", { id: term.id }).catch(() => {});
  };

  // "Promote to full terminal": hand the terminal off to a standalone window
  // that keeps running after Claude Dock closes, then drop this row. A live
  // ConPTY can't be migrated between processes, so the backend resumes the
  // running session (claude --resume) in the new window; a bare shell just
  // reopens in its folder.
  //
  // A ref (not state) guards against a double-click firing two promotes — that
  // would spawn two windows and resume the same session twice (two writers on
  // one transcript). The row unmounts on success so the guard resets itself;
  // on failure we clear it so a retry is possible.
  const promoting = useRef(false);
  const promote = (e: React.MouseEvent) => {
    e.stopPropagation();
    if (promoting.current) return;
    promoting.current = true;
    void invoke("term_promote", { id: term.id, resumeSessionId: sessionId }).catch(
      (err: unknown) => {
        promoting.current = false;
        useSessions
          .getState()
          .setFocusError(
            typeof err === "string" ? err : "Couldn't promote that terminal.",
          );
      },
    );
  };

  return (
    <div
      role="button"
      tabIndex={0}
      data-term-id={term.id}
      onClick={toggle}
      onKeyDown={(e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          toggle();
          return;
        }
        // Alt+Up/Down moves the row — the keyboard route to what dragging does.
        if (e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
          e.preventDefault();
          move(e.key === "ArrowUp" ? -1 : 1);
        }
      }}
      title={`${term.cwd}\n${selected ? "Click to hide the terminal window" : "Click to show this terminal"}\nDrag to reorder (or Alt+↑/↓)`}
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
        <span className="min-w-0 truncate text-xs text-muted-foreground">
          {shortPath(term.cwd)}
        </span>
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
      {term.alive && (
        <button
          type="button"
          onClick={promote}
          title="Promote to full terminal — reopens it in a standalone window that keeps running after Claude Dock closes (a running Claude session is resumed)"
          aria-label="Promote to full terminal"
          className="flex h-5 w-5 shrink-0 items-center justify-center rounded text-muted-foreground opacity-0 transition-opacity hover:bg-background hover:text-foreground group-hover:opacity-100"
        >
          <SquareArrowOutUpRight className="h-3 w-3" />
        </button>
      )}
      <button
        type="button"
        onClick={close}
        title={
          term.alive
            ? "Close terminal (ends anything running in it)"
            : "Remove from the list"
        }
        aria-label="Close terminal"
        className="flex h-5 w-5 shrink-0 items-center justify-center rounded text-muted-foreground opacity-0 transition-opacity hover:bg-background hover:text-foreground group-hover:opacity-100"
      >
        <X className="h-3 w-3" />
      </button>
    </div>
  );
}
