// The scrollable session list with its loading / empty states. Ordering puts the
// states that need the user first (waiting > working > idle > unknown); within
// waiting, the longest-waiting session sorts to the top (that's the one to
// answer first), the rest by most-recent activity, with a stable session-id
// tiebreak so rows don't jitter between equal entries on each re-render.
//
// Sessions that ended in the last few minutes arrive with `ended_at` set and
// render in a collapsed "Recently ended" group at the bottom — so a session
// that finished or died while you were away doesn't just vanish.

import { useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ChevronDown, ChevronRight } from "lucide-react";
import { SessionRow } from "./SessionRow";
import { useSessions } from "@/store/sessions";
import { useSettings } from "@/store/settings";
import type { Activity, Session } from "@/types";

const PRIORITY: Record<Activity, number> = {
  waiting: 0,
  busy: 1,
  // Still doing work (a background task), just not blocking on you — sorts below
  // active work but above idle/done.
  background: 2,
  idle: 3,
  unknown: 4,
};

function sortSessions(sessions: Session[]): Session[] {
  return [...sessions].sort((a, b) => {
    const byState = PRIORITY[a.activity] - PRIORITY[b.activity];
    if (byState !== 0) return byState;
    if (a.activity === "waiting") {
      // Longest-waiting first — triage order.
      const as = a.activity_since ?? Number.MAX_SAFE_INTEGER;
      const bs = b.activity_since ?? Number.MAX_SAFE_INTEGER;
      if (as !== bs) return as - bs;
    }
    const at = a.updated_at ?? a.started_at ?? 0;
    const bt = b.updated_at ?? b.started_at ?? 0;
    if (bt !== at) return bt - at; // most-recent first
    return a.session_id.localeCompare(b.session_id);
  });
}

export function SessionList() {
  const sessions = useSessions((s) => s.sessions);
  const ready = useSessions((s) => s.ready);
  // Hide SDK-hosted agent sessions (Rider's AI Assistant, SDK scripts) when the
  // setting is on. `host === "SDK"` is what `host_from_entrypoint` derives for
  // `entrypoint:"sdk-ts"`. Default to hiding until settings load.
  const hideSdk = useSettings((s) => s.settings?.hideSdkSessions ?? true);
  const [showEnded, setShowEnded] = useState(false);
  const visible = useMemo(
    () => (hideSdk ? sessions.filter((s) => s.host !== "SDK") : sessions),
    [sessions, hideSdk],
  );
  const live = useMemo(
    () => sortSessions(visible.filter((s) => s.ended_at == null)),
    [visible],
  );
  const ended = useMemo(
    () =>
      visible
        .filter((s) => s.ended_at != null)
        .sort((a, b) => (b.ended_at ?? 0) - (a.ended_at ?? 0)),
    [visible],
  );
  // Recomputed each render; the list re-renders on every backend emit (~2.5s),
  // which is frequent enough to keep relative timestamps fresh without a ticker.
  const now = Date.now();
  // Sessions that need an answer — the headline signal, surfaced in the section
  // header (amber) and, when the panel is closed, on the tray badge.
  const waiting = live.filter((s) => s.activity === "waiting").length;
  const Chevron = showEnded ? ChevronDown : ChevronRight;

  let body;
  if (!ready) {
    body = (
      <div className="flex flex-1 items-center justify-center p-6 text-center">
        <p className="text-sm text-muted-foreground">Connecting to watcher…</p>
      </div>
    );
  } else if (live.length === 0 && ended.length === 0) {
    body = (
      <div className="flex flex-1 flex-col items-center justify-center gap-1 p-6 text-center">
        <p className="text-sm font-medium text-foreground">No active sessions</p>
        <p className="text-xs text-muted-foreground">
          Claude Code sessions in VS Code, Rider, or the CLI will appear here.
        </p>
      </div>
    );
  } else {
    body = (
      <div className="flex flex-1 flex-col gap-1.5 overflow-y-auto p-2">
        {live.map((s) => (
          <SessionRow key={s.session_id} session={s} now={now} />
        ))}
        {ended.length > 0 && (
          <div className="mt-1 flex flex-col gap-1.5">
            <div className="flex items-center justify-between gap-2">
              <button
                type="button"
                onClick={() => setShowEnded((v) => !v)}
                className="flex items-center gap-1 rounded px-1 py-0.5 text-xs text-muted-foreground transition-colors hover:text-foreground"
              >
                <Chevron className="h-3 w-3" />
                Recently ended ({ended.length})
              </button>
              <button
                type="button"
                onClick={() => void invoke("dismiss_ended", {}).catch(() => {})}
                title="Clear all recently ended"
                className="rounded px-1 py-0.5 text-xs text-muted-foreground transition-colors hover:text-foreground"
              >
                Clear all
              </button>
            </div>
            {showEnded &&
              ended.map((s) => <SessionRow key={s.session_id} session={s} now={now} />)}
          </div>
        )}
      </div>
    );
  }

  // A titled section header that mirrors the Terminals section above: label +
  // live count on the left, the "needs you" attention signal on the right. The
  // header stays put while the body below scrolls (and renders under it for the
  // empty / connecting states).
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex items-center justify-between px-3 pb-1 pt-2">
        <span className="text-xs font-medium text-muted-foreground">
          Sessions{ready && live.length > 0 ? ` (${live.length})` : ""}
        </span>
        {waiting > 0 && (
          <span className="text-xs font-medium text-amber-300">
            {waiting} need{waiting === 1 ? "s" : ""} you
          </span>
        )}
      </div>
      {body}
    </div>
  );
}
