// The terminals of other PCs, below this PC's own in the Terminals section. Each
// PC has one heading in its color, and its terminals are in the order that its
// own dock gives them. They can't be dragged, because that order belongs to the
// other dock.

import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ChevronDown, ChevronRight, SquareTerminal } from "lucide-react";
import { DOT, TerminalActionButtons } from "./TerminalRow";
import { PcEdge, PcLabel } from "./PcLabel";
import { cn } from "@/lib/utils";
import { sessionName, shortPath } from "@/lib/format";
import { markOf, remoteSessions } from "@/lib/remoteSessions";
import { useTerminalActions } from "@/lib/useTerminalActions";
import { useGroups } from "@/store/groups";
import { useRemote } from "@/store/remote";
import { useSessions } from "@/store/sessions";
import { useTerminals } from "@/store/terminals";
import type { RemotePcView, RemoteTerm, Session } from "@/types";

export function RemoteTerminals() {
  const pcs = useRemote((s) => s.pcs);
  return pcs
    .filter((pc) => pc.terminals.length > 0)
    .map((pc) => <PcTerminals key={pc.id} pc={pc} />);
}

function PcTerminals({ pc }: { pc: RemotePcView }) {
  const key = `pc/${pc.id}`;
  const folded = useGroups((s) => s.termCollapsed[key] === true);
  const toggle = useGroups((s) => s.toggleTerm);
  const Chevron = folded ? ChevronRight : ChevronDown;
  const mark = markOf(pc);
  const reachable = pc.status === "connected";
  const sessions = remoteSessions([pc]).filter((s) => s.ended_at == null);
  return (
    <div className="mt-1.5 flex flex-col gap-1">
      <button
        type="button"
        onClick={() => toggle(key)}
        aria-expanded={!folded}
        title={`Terminals on ${pc.name}. Click to ${folded ? "expand" : "collapse"}.`}
        className="-mx-0.5 flex items-center gap-1.5 rounded px-0.5 py-1 text-left text-xs text-muted-foreground"
      >
        <Chevron className="h-3 w-3 shrink-0" />
        <PcLabel mark={mark} className={cn("text-[11px]", !reachable && "opacity-60")} />
        <span className="shrink-0 tabular-nums">{pc.terminals.length}</span>
        {!reachable && <span className="shrink-0">not reachable</span>}
        <span aria-hidden className="ml-1 h-px min-w-3 flex-1 bg-border" />
      </button>
      {!folded &&
        pc.terminals.map((t) => (
          <RemoteTerminalRow
            key={t.key}
            pc={pc}
            color={mark.color}
            term={t}
            session={sessions.find((s) => s.remote?.terminalKey === t.key) ?? null}
          />
        ))}
    </div>
  );
}

function RemoteTerminalRow({
  pc,
  color,
  term,
  session,
}: {
  pc: RemotePcView;
  color: string;
  term: RemoteTerm;
  /** The live Claude session in it, if any. */
  session: Session | null;
}) {
  const selected = useTerminals((s) => s.selected === term.key);
  const [draft, setDraft] = useState<string | null>(null);
  const reachable = pc.status === "connected";
  const name = session ? sessionName(session) : term.title;
  const { close } = useTerminalActions(term.id, session?.session_id ?? null, name, term.alive, pc);

  const toggle = () => {
    if (draft !== null) return;
    void invoke("term_select", { id: selected ? null : term.key }).catch((err: unknown) => {
      useSessions
        .getState()
        .setFocusError(typeof err === "string" ? err : "Couldn't show that terminal.");
    });
  };

  const commit = () => {
    const next = draft?.trim();
    setDraft(null);
    if (!next || next === name) return;
    renameRemote(pc.id, session?.remote?.id ?? null, term.id, next);
  };

  return (
    <div
      role="button"
      tabIndex={0}
      onClick={toggle}
      onKeyDown={(e) => {
        if (e.target === e.currentTarget && (e.key === "Enter" || e.key === " ")) {
          e.preventDefault();
          toggle();
        }
      }}
      title={`${term.cwd}\nOn ${pc.name}\n${selected ? "Click to hide the terminal window" : "Click to show this terminal"}`}
      className={cn(
        "group relative flex cursor-pointer select-none items-center gap-2 overflow-hidden rounded-md border border-border/60 px-2.5 py-1.5 transition-colors hover:border-border hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
        selected && "border-border bg-accent",
      )}
    >
      <PcEdge color={color} />
      <div
        className={cn(
          "flex min-w-0 flex-1 items-center gap-2",
          (!term.alive || !reachable) && "opacity-60",
        )}
      >
        <SquareTerminal className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
        {draft !== null ? (
          <input
            autoFocus
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
            onClick={(e) => e.stopPropagation()}
            onBlur={commit}
            onKeyDown={(e) => {
              e.stopPropagation();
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
              if (reachable) setDraft(name);
            }}
            className="truncate text-xs font-medium text-foreground"
          >
            {name}
          </span>
        )}
        <span className="min-w-0 truncate text-xs text-muted-foreground">{shortPath(term.cwd)}</span>
      </div>
      {!term.alive && (
        <span className="shrink-0 whitespace-nowrap text-xs text-muted-foreground">
          exited{term.exit_code != null && term.exit_code !== 0 ? ` (${term.exit_code})` : ""}
        </span>
      )}
      {session && reachable && (
        <span
          title={`Claude session ${DOT[session.activity].label}`}
          className={cn("h-2 w-2 shrink-0 rounded-full", DOT[session.activity].dot)}
        />
      )}
      {reachable && (
        <TerminalActionButtons
          alive={term.alive}
          close={close}
          className="opacity-0 transition-opacity group-hover:opacity-100"
        />
      )}
    </div>
  );
}

/** Gives a session on another PC and the terminal it runs in a new name. */
export function renameRemote(
  pc: string,
  session: string | null,
  terminal: string | null,
  name: string,
) {
  void invoke("remote_rename", { pc, session, terminal, name }).catch((err: unknown) => {
    useSessions
      .getState()
      .setFocusError(typeof err === "string" ? err : "Couldn't rename it.");
  });
}
