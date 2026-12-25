// The panel header's back and forward buttons. They step through the sessions
// the user visited, and each tooltip names the session it leads to. A button
// with nowhere to go is disabled.

import { ChevronLeft, ChevronRight } from "lucide-react";
import { sessionName } from "@/lib/format";
import { navigate, type NavDirection } from "@/lib/useMouseNav";
import { useNav } from "@/store/nav";
import { useSessions } from "@/store/sessions";
import { useTerminals } from "@/store/terminals";
import type { NavEntry, Session } from "@/types";

/** The name of the entry's session, as its row shows it. A terminal with no live
 *  session uses its own title. A window with several sessions uses the window
 *  title, because the entry stands for all of them. Null when there is no entry,
 *  or its target just closed. */
function useEntryName(entry: NavEntry | null): string | null {
  const title = useTerminals((s) =>
    entry?.kind === "terminal"
      ? (s.terminals.find((t) => t.id === entry.id)?.title ?? null)
      : null,
  );
  const hosted = useSessions((s) => {
    if (!entry) return null;
    const inEntry = (x: Session) =>
      x.ended_at == null &&
      (entry.kind === "terminal"
        ? x.dock_terminal_id === entry.id
        : x.ide?.hwnd === entry.hwnd && x.ide.pid === entry.pid);
    const found = s.sessions.filter(inEntry);
    if (found.length === 0) return null;
    if (entry.kind === "window" && found.length > 1) return found[0].ide?.title ?? null;
    return sessionName(found[0]);
  });
  return hosted ?? title;
}

function NavButton({ direction }: { direction: NavDirection }) {
  const entry = useNav((s) => s[direction]);
  const name = useEntryName(entry);
  const label = direction === "back" ? "Back" : "Forward";
  const Icon = direction === "back" ? ChevronLeft : ChevronRight;
  return (
    <button
      type="button"
      onClick={() => navigate(direction)}
      disabled={!entry}
      title={name ? `${label} to “${name}”` : label}
      aria-label={label}
      className="flex h-6 w-6 items-center justify-center rounded text-muted-foreground transition-colors enabled:hover:bg-accent enabled:hover:text-foreground disabled:opacity-30"
    >
      <Icon className="h-4 w-4" />
    </button>
  );
}

export function NavButtons() {
  return (
    <div className="flex items-center">
      <NavButton direction="back" />
      <NavButton direction="forward" />
    </div>
  );
}
