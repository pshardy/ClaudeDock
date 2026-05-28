// The scrollable session list with its loading / empty states. Ordering puts the
// states that need the user first (waiting > working > idle > unknown), then
// most-recent activity, with a stable session-id tiebreak so rows don't jitter
// between equal entries on each re-render.

import { useMemo } from "react";
import { SessionRow } from "./SessionRow";
import { useSessions } from "@/store/sessions";
import type { Activity, Session } from "@/types";

const PRIORITY: Record<Activity, number> = {
  waiting: 0,
  busy: 1,
  idle: 2,
  unknown: 3,
};

function sortSessions(sessions: Session[]): Session[] {
  return [...sessions].sort((a, b) => {
    const byState = PRIORITY[a.activity] - PRIORITY[b.activity];
    if (byState !== 0) return byState;
    const at = a.updated_at ?? a.started_at ?? 0;
    const bt = b.updated_at ?? b.started_at ?? 0;
    if (bt !== at) return bt - at; // most-recent first
    return a.session_id.localeCompare(b.session_id);
  });
}

export function SessionList() {
  const sessions = useSessions((s) => s.sessions);
  const ready = useSessions((s) => s.ready);
  const ordered = useMemo(() => sortSessions(sessions), [sessions]);
  // Recomputed each render; the list re-renders on every backend emit (~2.5s),
  // which is frequent enough to keep relative timestamps fresh without a ticker.
  const now = Date.now();

  if (!ready) {
    return (
      <div className="flex flex-1 items-center justify-center p-6 text-center">
        <p className="text-sm text-muted-foreground">Connecting to watcher…</p>
      </div>
    );
  }

  if (ordered.length === 0) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center gap-1 p-6 text-center">
        <p className="text-sm font-medium text-foreground">No active sessions</p>
        <p className="text-xs text-muted-foreground">
          Claude Code sessions in VS Code, Rider, or the CLI will appear here.
        </p>
      </div>
    );
  }

  return (
    <div className="flex flex-1 flex-col gap-1.5 overflow-y-auto p-2">
      {ordered.map((s) => (
        <SessionRow key={s.session_id} session={s} now={now} />
      ))}
    </div>
  );
}
