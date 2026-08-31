// The scrollable session list with its loading / empty states.
//
// Live sessions are grouped by the repo they run in and each group folds shut
// like a tree. The heading carries the repo name, so the rows underneath no
// longer repeat it and spend that width on what differs between them. The
// grouping and ordering policy — which group comes first, and when the order is
// allowed to change — lives in `@/lib/grouping`; this file renders it.
//
// Folding never hides an attention signal: a closed group's heading still says
// how many of its sessions are waiting on you, in the same amber the badges use.
//
// Sessions that ended in the last few minutes arrive with `ended_at` set and
// render in a flat "Recently ended" group at the bottom — so a session that
// finished or died while you were away doesn't just vanish. They stay flat
// rather than joining a repo group: a tombstone is not work in progress, and a
// group that exists only to hold one would appear and disappear on its own.

import { useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ChevronDown, ChevronRight, Folder, GitBranch } from "lucide-react";
import { SessionRow } from "./SessionRow";
import { useGroups } from "@/store/groups";
import { useSessions } from "@/store/sessions";
import { useSettings } from "@/store/settings";
import {
  applyFrozenOrder,
  buildGroups,
  compareSessions,
  effectiveRanks,
  type RankStore,
  type SessionGroup,
} from "@/lib/grouping";

/** The order captured while the pointer sits on the list: the groups, and the
 *  rows inside each one. */
interface FrozenOrder {
  groups: string[];
  rows: Record<string, string[]>;
}

export function SessionList() {
  const sessions = useSessions((s) => s.sessions);
  const ready = useSessions((s) => s.ready);
  // Hide SDK-hosted agent sessions (Rider's AI Assistant, SDK scripts) when the
  // setting is on. `host === "SDK"` is what `host_from_entrypoint` derives for
  // `entrypoint:"sdk-ts"`. Default to hiding until settings load.
  const hideSdk = useSettings((s) => s.settings?.hideSdkSessions ?? true);
  const collapsed = useGroups((s) => s.collapsed);
  const toggleGroup = useGroups((s) => s.toggle);
  const [showEnded, setShowEnded] = useState(false);

  const visible = useMemo(
    () => (hideSdk ? sessions.filter((s) => s.host !== "SDK") : sessions),
    [sessions, hideSdk],
  );
  const live = useMemo(() => visible.filter((s) => s.ended_at == null), [visible]);
  const ended = useMemo(
    () =>
      visible
        .filter((s) => s.ended_at != null)
        .sort((a, b) => (b.ended_at ?? 0) - (a.ended_at ?? 0)),
    [visible],
  );

  // Recomputed each render; the list re-renders on every backend emit (~2.5s),
  // which is frequent enough to keep relative timestamps fresh without a ticker.
  // That cadence is also what lets the demote hold below expire without a timer.
  const now = Date.now();

  // Rank memory for the demote hold, and the order pinned while the pointer is
  // on the list. Both survive renders and neither belongs in state — writing to
  // them must not itself cause a render.
  const ranks = useRef<RankStore>(new Map()).current;
  const frozen = useRef<FrozenOrder | null>(null);
  // Mirror of what we rendered last, so entering the list can pin exactly what
  // is on screen at that moment.
  const lastOrder = useRef<FrozenOrder>({ groups: [], rows: {} });
  const [, forceRender] = useState(0);

  const groups = buildGroups(live);
  const shown = effectiveRanks(groups, ranks, now);
  groups.sort((a, b) => {
    const byRank = shown.get(a.key)! - shown.get(b.key)!;
    if (byRank !== 0) return byRank;
    // Same slot: the group whose top session is more urgent goes first.
    return compareSessions(a.sessions[0], b.sessions[0]);
  });

  const ordered = applyFrozenOrder(
    groups,
    (g) => g.key,
    frozen.current?.groups ?? null,
  );
  for (const g of ordered) {
    g.sessions = applyFrozenOrder(
      g.sessions,
      (s) => s.session_id,
      frozen.current?.rows[g.key] ?? null,
    );
  }
  lastOrder.current = {
    groups: ordered.map((g) => g.key),
    rows: Object.fromEntries(
      ordered.map((g) => [g.key, g.sessions.map((s) => s.session_id)]),
    ),
  };

  // Sessions that need an answer — the headline signal, surfaced in the section
  // header (amber) and, when the panel is closed, on the tray badge.
  const waiting = live.filter((s) => s.activity === "waiting").length;
  const EndedChevron = showEnded ? ChevronDown : ChevronRight;

  const freeze = () => {
    frozen.current = lastOrder.current;
  };
  const thaw = () => {
    if (!frozen.current) return;
    frozen.current = null;
    // Nothing in state changed, so ask for the one render that applies the
    // order that built up while the pointer was here.
    forceRender((n) => n + 1);
  };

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
      <div
        onPointerEnter={freeze}
        onPointerLeave={thaw}
        className="flex flex-1 flex-col gap-1.5 overflow-y-auto p-2"
      >
        {ordered.map((g) => (
          <GroupBlock
            key={g.key}
            group={g}
            now={now}
            collapsed={collapsed[g.key] === true}
            onToggle={() => toggleGroup(g.key)}
          />
        ))}
        {ended.length > 0 && (
          <div className="mt-1 flex flex-col gap-1.5">
            <div className="flex items-center justify-between gap-2">
              <button
                type="button"
                onClick={() => setShowEnded((v) => !v)}
                className="flex items-center gap-1 rounded px-1 py-0.5 text-xs text-muted-foreground transition-colors hover:text-foreground"
              >
                <EndedChevron className="h-3 w-3" />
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
              ended.map((s) => (
                <SessionRow key={s.session_id} session={s} now={now} />
              ))}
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

/** One repo's heading plus its rows. The heading sticks to the top of the
 *  scroll area, so a long group still says which repo you are looking at. */
function GroupBlock({
  group,
  now,
  collapsed,
  onToggle,
}: {
  group: SessionGroup;
  now: number;
  collapsed: boolean;
  onToggle: () => void;
}) {
  const Chevron = collapsed ? ChevronRight : ChevronDown;
  // A repo and a loose folder are different things to be working in, and the
  // icon is the cheapest way to say which this is.
  const Icon = group.isRepo ? GitBranch : Folder;

  return (
    <div className="flex flex-col gap-1.5">
      <button
        type="button"
        onClick={onToggle}
        title={`${group.path}\n${group.sessions.length} session${
          group.sessions.length === 1 ? "" : "s"
        } — click to ${collapsed ? "expand" : "collapse"}`}
        className="sticky top-0 z-10 -mx-0.5 flex items-center gap-1.5 rounded bg-background px-0.5 py-1 text-left text-xs text-muted-foreground transition-colors hover:text-foreground"
      >
        <Chevron className="h-3 w-3 shrink-0" />
        <Icon className="h-3 w-3 shrink-0" />
        <span className="truncate font-medium text-foreground">{group.label}</span>
        {group.qualifier && (
          <span className="min-w-0 truncate opacity-70">{group.qualifier}</span>
        )}
        <span className="shrink-0 tabular-nums">{group.sessions.length}</span>
        {/* Folded, the rows can't show their own amber badges — so the heading
            carries the count instead. Open, the badges say it already. */}
        {collapsed && group.waiting > 0 && (
          <span className="shrink-0 font-medium text-amber-300">
            {group.waiting} waiting
          </span>
        )}
      </button>
      {!collapsed && (
        <div className="flex flex-col gap-1.5">
          {group.sessions.map((s) => (
            <SessionRow
              key={s.session_id}
              session={s}
              now={now}
              relativeTo={group.path}
            />
          ))}
        </div>
      )}
    </div>
  );
}
