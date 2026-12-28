// The scrollable session list with its loading / empty states.
//
// Live sessions are grouped by the repo they run in and each group folds shut
// like a tree. The heading carries the repo name, so the rows underneath no
// longer repeat it and spend that width on what differs between them. The
// grouping and ordering policy — which group comes first, and when the order is
// allowed to change — lives in `@/lib/grouping`; this file renders it.
//
// Inside a repo group, sub-worktrees nest under their parent worktree's
// heading (`SubGroupBlock`), when that parent and its sub-worktrees hold two or
// more sessions in total.
// In manual order, a row in a sub-group moves only within it, and the
// sub-group moves as one unit among the repo group's rows.
//
// Folding never hides an attention signal: a closed group's heading still says
// how many of its sessions are waiting on you, in the same amber the badges use.
//
// Clicking the amber count in the section header scrolls to the first session in
// the list that needs you, unfolding whatever hides it. Clicking again within
// `CYCLE_MS` goes to the next one (`revealWaiting`).
//
// Right-clicking a heading opens the group's native menu, which mutes or sets
// plan review on every session under it at once. See `crate::menu` for how that
// menu says "these sessions disagree" — the panel's job here is only to hand it
// the rows the heading covers.
//
// The "Session order" setting picks between two orders. "auto" is the urgency
// order described in `@/lib/grouping`. "manual" keeps the order in
// `@/store/sessionOrder`: rows and headings can be dragged, or moved with
// Alt+Up/Down, through `@/lib/useReorder`, and a new session or group is
// appended at the end. Nothing moves on its own in manual mode, so the hover
// freeze is off there.
//
// Sessions on other PCs are part of the same list (see `@/lib/remoteSessions`).
// A group heading names the PC when all its sessions run on one other PC. It
// shows an icon when they run on several, and then each row names its own.
//
// A dock terminal in which no session runs has a row too, in the group of its
// folder (see `@/lib/bareTerminals`). It takes part in grouping and ordering
// like a session, and is not counted as one.
//
// A click on a PC's name (`PcStrip`) shows only the sessions on that PC. The filter
// is applied to the finished groups, after grouping and ordering, so it changes
// neither. Rows cannot be dragged while it is on, because a dragged sub-group
// could have hidden members that hold it at its old place. The header counts the
// hidden sessions that need you apart, and a click on that count turns the
// filter off and goes to them.
//
// Sessions that ended in the last few minutes arrive with `ended_at` set and
// render in a flat "Recently ended" group at the bottom — so a session that
// finished or died while you were away doesn't just vanish. They stay flat
// rather than joining a repo group: a tombstone is not work in progress, and a
// group that exists only to hold one would appear and disappear on its own.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ChevronDown, ChevronRight, Filter, X } from "lucide-react";
import { GroupHeading } from "./GroupHeading";
import { SessionRow, type RowReorder } from "./SessionRow";
import { TerminalRow } from "./TerminalRow";
import { useGroups } from "@/store/groups";
import { THIS_PC, useRemote } from "@/store/remote";
import { bareTerminals, newBareStore } from "@/lib/bareTerminals";
import { jobLines } from "@/lib/jobs";
import { isPending, pcOfGroup, remoteSessions } from "@/lib/remoteSessions";
import { cn } from "@/lib/utils";
import { useSessionOrder } from "@/store/sessionOrder";
import { useSessions } from "@/store/sessions";
import { useSettings } from "@/store/settings";
import { useTerminals } from "@/store/terminals";
import { useReorder } from "@/lib/useReorder";
import {
  applyFrozenOrder,
  buildGroups,
  clusterRows,
  compareSessions,
  effectiveRanks,
  projectPaths,
  type GroupHeader,
  type RankStore,
  type SessionGroup,
} from "@/lib/grouping";
import type { Session } from "@/types";

/** How long the outline stays on a session that the "needs you" count scrolled
 *  to, in milliseconds. A click on the count within this time of the last one
 *  goes to the next waiting session, and a later click starts at the first. */
const CYCLE_MS = 1500;

/** The order captured while the pointer sits on the list: the groups, and the
 *  rows inside each one. */
interface FrozenOrder {
  groups: string[];
  rows: Record<string, string[]>;
}

export function SessionList() {
  const localSessions = useSessions((s) => s.sessions);
  const pcs = useRemote((s) => s.pcs);
  const pcsReady = useRemote((s) => s.ready);
  const filter = useRemote((s) => s.filter);
  const thisPc = useRemote((s) => s.thisPc);
  const clearFilter = useRemote((s) => s.clearFilter);
  const sessions = useMemo(
    () => (pcs.length > 0 ? [...localSessions, ...remoteSessions(pcs)] : localSessions),
    [localSessions, pcs],
  );
  const ownJobs = useRemote((s) => s.jobs);
  // A session with a job on the PC belongs to it as well.
  const onFilteredPc = (s: Session) =>
    filter === null ||
    (s.remote?.pc ?? THIS_PC) === filter ||
    (s.ended_at == null && jobLines(s, pcs, ownJobs).some((l) => (l.pc?.id ?? THIS_PC) === filter));
  const filterName =
    filter === null ? null : filter === THIS_PC ? thisPc : pcs.find((p) => p.id === filter)?.name;
  const sessionsReady = useSessions((s) => s.ready);
  const streamed = useSessions((s) => s.streamed);
  // The list waits for settings too, because the order depends on the
  // "Session order" setting. Drawing it before they arrive would paint one
  // frame in automatic order and then jump to the manual one.
  const settingsReady = useSettings((s) => s.settings != null);
  const ready = sessionsReady && settingsReady;
  // Hide SDK-hosted agent sessions (Rider's AI Assistant, SDK scripts) when the
  // setting is on. `host === "SDK"` is what `host_from_entrypoint` derives for
  // `entrypoint:"sdk-ts"`. Default to hiding until settings load.
  const hideSdk = useSettings((s) => s.settings?.hideSdkSessions ?? true);
  const manual = useSettings((s) => s.settings?.sessionOrder === "manual");
  const storedGroups = useSessionOrder((s) => s.groups);
  const storedRows = useSessionOrder((s) => s.rows);
  const collapsed = useGroups((s) => s.collapsed);
  const names = useGroups((s) => s.names);
  const projects = useGroups((s) => s.projects);
  const toggleGroup = useGroups((s) => s.toggle);
  const renameRequest = useGroups((s) => s.renameRequest);
  const sessionRenameRequest = useSessions((s) => s.renameRequest);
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

  const terminals = useTerminals((s) => s.terminals);
  const termsReady = useTerminals((s) => s.ready);
  const [bareStore] = useState(newBareStore);
  const { rows: bare, ids: bareIds, nextAt } = bareTerminals(
    { terminals, sessions: streamed ? localSessions : null, pcs },
    bareStore,
    now,
  );
  // The state of a terminal without a session changes with time alone.
  useEffect(() => {
    if (nextAt == null) return;
    const timer = window.setTimeout(() => forceRender((n) => n + 1), Math.max(0, nextAt - Date.now()) + 20);
    return () => window.clearTimeout(timer);
  }, [nextAt]);

  const groups = buildGroups([...live, ...bare], names, projects);
  const shown = effectiveRanks(groups, ranks, now);
  groups.sort((a, b) => {
    const byRank = shown.get(a.key)! - shown.get(b.key)!;
    if (byRank !== 0) return byRank;
    // Same slot: the group whose top session is more urgent goes first.
    return compareSessions(a.sessions[0], b.sessions[0]);
  });

  // Manual mode sorts by the stored order. A group or session the stored
  // order lacks keeps its automatic place after the known ones, and `adopt`
  // below records it there, so switching modes keeps what is on screen.
  // `storedRows` is one list for every group, which works because only the
  // relative order of a group's own sessions matters.
  const ordered = applyFrozenOrder(
    groups,
    (g) => g.key,
    manual ? storedGroups : (frozen.current?.groups ?? null),
  );
  for (const g of ordered) {
    g.sessions = applyFrozenOrder(
      g.sessions,
      (s) => s.session_id,
      manual ? storedRows : (frozen.current?.rows[g.key] ?? null),
    );
    // A sub-group's rows sit together, at the slot of its first member. This
    // runs after every order above, so the stored and frozen orders only ever
    // see clustered rows, and drag indexes match the rows on screen.
    g.sessions = clusterRows(g).sessions;
  }
  // Which sub-group each row sits in, for the drag rules in `useReorder`.
  const laneOf = new Map(ordered.flatMap((g) => [...g.subOf]));
  const rendered: FrozenOrder = {
    groups: ordered.map((g) => g.key),
    rows: Object.fromEntries(
      ordered.map((g) => [g.key, g.sessions.map((s) => s.session_id)]),
    ),
  };
  // Recorded after the render commits, not during it. A render React starts and
  // then throws away must not leave an order behind that was never painted.
  useEffect(() => {
    lastOrder.current = rendered;
  });

  // Where a project with sessions on another PC is on this one, so its group
  // stays the same after the last session here has ended.
  useEffect(() => {
    if (pcs.length === 0) return;
    const elsewhere = new Set(live.map((s) => (s.remote ? s.project?.toLowerCase() : undefined)));
    const found: Record<string, string> = {};
    for (const [name, path] of projectPaths(live)) {
      if (path && elsewhere.has(name)) found[name] = path;
    }
    useGroups.getState().rememberProjects(found);
  }, [live, pcs]);

  // What the filter leaves on screen. Everything that stores or remembers an
  // order works on `ordered`, so hidden sessions keep their places.
  const shownGroups =
    filter === null
      ? ordered
      : ordered
          .map((g) => ({ ...g, sessions: g.sessions.filter(onFilteredPc) }))
          .filter((g) => g.sessions.length > 0);
  const canReorder = manual && filter === null;

  // Manual mode: record what the stored order lacks, at the end. Session ids
  // are pruned against every session the backend still lists, hidden SDK ones
  // and "Recently ended" ones included, so neither loses its place. Pruning
  // waits for the first `sessions-update` event. The `get_sessions` seed can
  // return an empty list at startup, before the watcher's first poll, and
  // pruning against that would erase every saved row position.
  useEffect(() => {
    if (!manual || !ready) return;
    const shownRows = ordered.flatMap((g) => g.sessions.map((s) => s.session_id));
    const order = useSessionOrder.getState();
    order.adopt(
      rendered.groups,
      shownRows,
      streamed && pcsReady && termsReady
        ? new Set([
            ...sessions.map((s) => s.session_id),
            ...bareIds,
            ...order.rows.filter((id) => isPending(id, pcs)),
          ])
        : null,
    );
    // Clustering can show rows in a different order than the stored one, such
    // as a new session in a parent worktree drawn next to its sub-worktree
    // while it is stored last. Store what is shown, or the row would jump back
    // to its stored slot on its own when the sub-group dissolves.
    const onScreen = new Set(shownRows);
    const stored = useSessionOrder.getState().rows.filter((id) => onScreen.has(id));
    if (stored.some((id, i) => id !== shownRows[i])) {
      order.apply(rendered.groups, shownRows);
    }
  });

  // Switching from auto to manual stores the order on screen at that moment,
  // so the list does not jump to a manual order saved in an earlier stint.
  // A zustand listener runs inside `setSettings`, before React renders the
  // new mode, so the first manual render already reads the new order. The
  // listener ignores the change from null at launch: that is the saved mode
  // arriving, not the user switching, and the saved order must survive it.
  useEffect(
    () =>
      useSettings.subscribe((state, prev) => {
        if (
          prev.settings?.sessionOrder !== "auto" ||
          state.settings?.sessionOrder !== "manual"
        ) {
          return;
        }
        const shown = lastOrder.current;
        useSessionOrder.getState().apply(
          shown.groups,
          shown.groups.flatMap((k) => shown.rows[k] ?? []),
        );
      }),
    [],
  );

  const { listProps, view, drag, moveRow, moveSub, moveGroup } = useReorder({
    groups: shownGroups,
    itemsOf: (g) => g.sessions,
    idOf: (s) => s.session_id,
    withItems: (g, sessions) => ({ ...g, sessions }),
    laneOf: (s) => laneOf.get(s.session_id) ?? null,
    commit: (next) =>
      useSessionOrder.getState().apply(
        next.map((g) => g.key),
        next.flatMap((g) => g.sessions.map((s) => s.session_id)),
      ),
    enabled: canReorder,
  });

  // Sessions that need an answer — the headline signal, surfaced in the section
  // header (amber) and, when the panel is closed, as the amber tray lens.
  // A filter can hide some of them, and the header counts those apart.
  const allWaiting = live.filter((s) => s.activity === "waiting");
  const waiting = allWaiting.filter(onFilteredPc).length;
  const hiddenWaiting = allWaiting.length - waiting;
  // The row to scroll to after the next render. An object, so that clicking the
  // count again for the same session still runs the effect below.
  const [reveal, setReveal] = useState<{ id: string } | null>(null);
  const listRef = useRef<HTMLDivElement>(null);

  // The session the last click went to, its place among the waiting sessions,
  // and when that click happened (`performance.now()`).
  const lastReveal = useRef<{ id: string; index: number; at: number } | null>(null);
  const outlineAnim = useRef<Animation | null>(null);

  /** Scroll to a session that needs you, in the order on screen: the first one,
   *  or the one after the last click's when that click was under `CYCLE_MS` ago.
   *  After the last session it wraps to the first. Opens the repo group and the
   *  sub-group if one of them is folded, because a folded one does not render
   *  its rows. With `hidden`, it goes to the sessions that the
   *  filter hides and turns the filter off. */
  const revealWaiting = (hidden: boolean) => {
    const targets = (hidden ? ordered : shownGroups).flatMap((g) =>
      g.sessions
        .filter((s) => s.activity === "waiting" && !(hidden && onFilteredPc(s)))
        .map((s) => ({ id: s.session_id, group: g })),
    );
    if (targets.length === 0) return;
    if (hidden) clearFilter();
    const at = performance.now();
    const last = lastReveal.current;
    let index = 0;
    if (last && at - last.at < CYCLE_MS) {
      const found = targets.findIndex((t) => t.id === last.id);
      // If the last session no longer waits, the one that followed it has moved
      // into its place, so its old index is the next session.
      index = (found < 0 ? last.index : found + 1) % targets.length;
    }
    const { id, group } = targets[index];
    lastReveal.current = { id, index, at };
    const sub = group.subOf.get(id);
    useGroups.getState().setAll(sub ? [group.key, sub] : [group.key], false);
    setReveal({ id });
  };

  // Runs after the commit that unfolded the row, so the row is in the DOM.
  useEffect(() => {
    if (!reveal) return;
    const row = listRef.current?.querySelector<HTMLElement>(
      `[data-session-id="${CSS.escape(reveal.id)}"]`,
    );
    if (!row) return;
    // The list's `scroll-pt-7` keeps the centered row below the sticky heading.
    row.scrollIntoView({ block: "center", behavior: "smooth" });
    // An amber outline that fades marks the row, which matters most when the
    // list is too short to scroll.
    const outline = "0 0 0 2px var(--color-amber-300, #fcd34d)";
    // Only one row is outlined at a time.
    outlineAnim.current?.cancel();
    outlineAnim.current = row.animate(
      [
        { boxShadow: outline },
        { boxShadow: outline, offset: 0.6 },
        { boxShadow: "0 0 0 2px transparent" },
      ],
      { duration: CYCLE_MS },
    );
  }, [reveal]);

  const endedShown = ended.filter(onFilteredPc);
  const EndedChevron = showEnded ? ChevronDown : ChevronRight;

  const freeze = useCallback(() => {
    // Manual mode never reorders on its own, and a freeze there would hide a
    // drag's result until the pointer left the list.
    if (manual) return;
    // Keep the pin taken on the way in. Re-pinning on every pointermove would
    // let it drift forward through exactly the moves it exists to prevent.
    if (frozen.current) return;
    frozen.current = lastOrder.current;
  }, [manual]);
  const thaw = useCallback(() => {
    if (!frozen.current) return;
    frozen.current = null;
    // Nothing in state changed, so ask for the one render that applies the
    // order that built up while the pointer was here.
    forceRender((n) => n + 1);
  }, []);

  // A rename parked for something that is no longer here. Only the matching
  // heading or row clears the request, and the native menu stays open for as
  // long as the user leaves it there — so the last session under a heading, or
  // the session itself, can end in that window. Drop the request rather than let
  // it sit: the same repo or a resumed session would otherwise open a rename box
  // nobody asked for, minutes later. Sub-worktree headings can be renamed too,
  // so their keys count as headings that are here.
  const headingKeys = [
    ...rendered.groups,
    ...ordered.flatMap((g) => [...g.subs.keys()]),
  ].join("\n");
  useEffect(() => {
    if (renameRequest && !headingKeys.split("\n").includes(renameRequest)) {
      useGroups.getState().clearRename();
    }
  }, [renameRequest, headingKeys]);

  const liveIds = useMemo(
    () => new Set(live.map((s) => s.session_id)),
    [live],
  );
  useEffect(() => {
    // Only live rows carry a rename gesture — a tombstone's menu has no Rename —
    // so a request naming anything else can never be claimed. Read the store
    // rather than the subscribed value: the matching row's own effect runs first
    // and may already have taken this one.
    const id = useSessions.getState().renameRequest;
    if (id && !liveIds.has(id)) useSessions.getState().clearRename();
  }, [sessionRenameRequest, liveIds]);

  useEffect(() => {
    // Two ways the pointer leaves without a `pointerleave`, both of which would
    // pin the order for good: the panel hides to the tray with the cursor still
    // on the list, and a native context menu takes the pointer away. Losing
    // focus covers both, and `pointermove` below re-arms the freeze when the
    // cursor comes back without having left.
    const onVisibility = () => {
      if (document.hidden) thaw();
    };
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("blur", thaw);
    return () => {
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("blur", thaw);
    };
  }, [thaw]);

  let body;
  if (!ready) {
    body = (
      <div className="flex flex-1 items-center justify-center p-6 text-center">
        <p className="text-sm text-muted-foreground">Connecting to watcher…</p>
      </div>
    );
  } else if (live.length === 0 && bare.length === 0 && ended.length === 0) {
    body = (
      <div className="flex flex-1 flex-col items-center justify-center gap-1 p-6 text-center">
        <p className="text-sm font-medium text-foreground">No active sessions</p>
        <p className="text-xs text-muted-foreground">
          Claude Code sessions in VS Code, Rider or a terminal appear here. The + above starts one.
        </p>
      </div>
    );
  } else {
    body = (
      <div
        ref={listRef}
        onPointerEnter={freeze}
        onPointerMove={freeze}
        onPointerLeave={thaw}
        // `relative` makes this scroller the containing block of absolutely
        // positioned descendants.
        // Without it their containing block is `main`, the scroller does not
        // clip them, and the rows below the fold make the whole page scroll.
        className="relative flex-1 scroll-pt-7 overflow-y-auto"
      >
        {/* The padding sits on this inner box, not on the scroll container.
            A sticky group heading stops at the inside of its scroll
            container's padding, so padding there would let rows show above
            a stuck heading. */}
        <div className="flex flex-col gap-1.5 p-2">
          {/* The drag handlers sit on their own box, so "Recently ended",
              which cannot be reordered, stays outside it. The box is left
              out when there are no live groups, so it adds no gap above
              "Recently ended". */}
          {filterName != null && (
            <div className="flex items-center gap-1.5 rounded-md bg-accent px-2 py-1 text-xs">
              <Filter className="h-3 w-3 shrink-0 text-muted-foreground" />
              <span className="min-w-0 truncate">
                Only sessions on <span className="font-medium">{filterName}</span>
              </span>
              <button
                type="button"
                onClick={clearFilter}
                title="Show all sessions again"
                aria-label="Show all sessions again"
                className="ml-auto shrink-0 rounded text-muted-foreground transition-colors hover:text-foreground"
              >
                <X className="h-3 w-3" />
              </button>
            </div>
          )}
          {filterName != null && view.length === 0 && (
            <p className="px-2 py-3 text-center text-xs text-muted-foreground">
              No session runs on {filterName}
            </p>
          )}
          {view.length > 0 && (
            <div {...listProps} className="flex flex-col gap-1.5">
              {view.map((g) => (
                <GroupBlock
                  key={g.key}
                  group={g}
                  total={countReal(ordered.find((o) => o.key === g.key)?.sessions ?? [])}
                  now={now}
                  collapsed={collapsed[g.key] === true}
                  onToggle={() => toggleGroup(g.key)}
                  reorder={
                    canReorder
                      ? {
                          dragging: drag?.kind === "group" && drag.key === g.key,
                          draggingRow: drag?.kind === "row" ? drag.id : null,
                          draggingSub: drag?.kind === "sub" ? drag.key : null,
                          onMoveGroup: (delta) => moveGroup(g.key, delta),
                          onMoveSub: (key, delta) => moveSub(key, delta),
                          onMoveRow: (id, delta) => moveRow(g.key, id, delta),
                        }
                      : undefined
                  }
                />
              ))}
            </div>
          )}
          {endedShown.length > 0 && (
            <div className="mt-1 flex flex-col gap-1.5">
              <div className="flex items-center justify-between gap-2">
                <button
                  type="button"
                  onClick={() => setShowEnded((v) => !v)}
                  className="flex items-center gap-1 rounded px-1 py-0.5 text-xs text-muted-foreground transition-colors hover:text-foreground"
                >
                  <EndedChevron className="h-3 w-3" />
                  Recently ended ({endedShown.length})
                </button>
                <button
                  type="button"
                  onClick={() => dismissAll(endedShown)}
                  title="Clear all recently ended"
                  className="rounded px-1 py-0.5 text-xs text-muted-foreground transition-colors hover:text-foreground"
                >
                  Clear all
                </button>
              </div>
              {showEnded &&
                endedShown.map((s) => (
                  <SessionRow
                    key={s.session_id}
                    session={s}
                    now={now}
                    showPc={s.remote != null}
                  />
                ))}
            </div>
          )}
        </div>
      </div>
    );
  }

  // The header stays put while the list below scrolls: the number of sessions on
  // the left, and how many need you on the right.
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex items-center justify-between px-3 pb-1 pt-2">
        <h2 className="text-xs font-medium text-muted-foreground">
          Sessions
          {ready && live.length > 0
            ? filter !== null
              ? ` (${live.filter(onFilteredPc).length} of ${live.length})`
              : ` (${live.length})`
            : ""}
        </h2>
        <span className="flex items-center gap-2">
          {ready && waiting > 0 && (
            <button
              type="button"
              onClick={() => revealWaiting(false)}
              title={
                waiting === 1
                  ? "Scroll to the session that needs you"
                  : "Scroll to the first session that needs you — click again right away for the next one"
              }
              className="rounded text-xs font-medium text-amber-300 transition-colors hover:text-amber-200 hover:underline"
            >
              {waiting} need{waiting === 1 ? "s" : ""} you
            </button>
          )}
          {ready && hiddenWaiting > 0 && (
            <button
              type="button"
              onClick={() => revealWaiting(true)}
              title="The filter hides it. Click to show all sessions and scroll to it."
              className="rounded text-xs font-medium text-amber-300 transition-colors hover:text-amber-200 hover:underline"
            >
              {hiddenWaiting} hidden need{hiddenWaiting === 1 ? "s" : ""} you
            </button>
          )}
        </span>
      </div>
      {body}
    </div>
  );
}

/** One repo's heading plus its rows. The heading sticks to the top of the
 *  scroll area, so a long group still says which repo you are looking at.
 *
 *  Right-click opens the group's native menu, which changes every session under
 *  the heading at once (mute, plan review) — see `crate::menu`. The panel hands
 *  it the session ids, because the panel is the side that knows which rows the
 *  heading covers and which the "hide SDK sessions" setting keeps off screen.
 *
 *  Renaming a group renames the HEADING, not the sessions. The name is panel
 *  state (see `@/store/groups`), so the menu asks this component to do it: Rust
 *  emits `group-rename`, App parks the key, and the heading it names opens its
 *  box or clears its name.
 *
 *  Sub-worktree groups (see `@/lib/grouping`) render inside the block as
 *  `SubGroupBlock`s, with the same menu, fold and rename on their headings. */
function GroupBlock({
  group,
  total,
  now,
  collapsed,
  onToggle,
  reorder,
}: {
  group: SessionGroup;
  /** How many sessions the group has, when a filter may hide some of them. */
  total?: number;
  now: number;
  collapsed: boolean;
  onToggle: () => void;
  /** Set in manual order, when the heading and the rows can be moved. */
  reorder?: GroupReorder;
}) {
  const renameRequest = useGroups((s) => s.renameRequest);
  const clearRename = useGroups((s) => s.clearRename);
  const label = group.label;
  // The heading only claims mute when it is true of every session. Anything less
  // is the rows' own business, and they carry their own bell.
  const allMuted = areAllMuted(group.sessions);
  const count = countReal(group.sessions);
  // `group.sessions` is already clustered, so this only splits it into entries.
  const { entries } = clusterRows(group);
  const pc = pcOfGroup(group.sessions);
  const mixed = pc === "mixed";

  const rowReorder = (id: string): RowReorder | undefined =>
    reorder && {
      dragging: reorder.draggingRow === id,
      groupLabel: label,
      onMove: (delta) => reorder.onMoveRow(id, delta),
    };

  return (
    <div
      data-reorder-block={group.key}
      className={cn("flex flex-col gap-0.5", reorder?.dragging && "opacity-80")}
    >
      <GroupHeading
        group={group}
        count={count}
        total={total}
        pc={pc}
        collapsed={collapsed}
        onToggle={onToggle}
        allMuted={allMuted}
        renameRequested={renameRequest === group.key}
        onRenameRequestTaken={clearRename}
        onContextMenu={(e) => openGroupMenu(e, group, group.sessions)}
        dragKey={reorder ? group.key : undefined}
        dragging={reorder?.dragging ?? false}
        onKeyDown={
          reorder
            ? (e) => {
                if (e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
                  e.preventDefault();
                  reorder.onMoveGroup(e.key === "ArrowUp" ? -1 : 1);
                }
              }
            : undefined
        }
        title={`${group.path}\n${count} session${count === 1 ? "" : "s"} — click to ${
          collapsed ? "expand" : "collapse"
        }, double-click to rename, right-click for group actions${
          reorder ? ", drag to move the group (or Alt+↑/↓)" : ""
        }`}
      />
      {!collapsed && (
        <div className="flex flex-col gap-0.5">
          {entries.map((e) =>
            e.kind === "row" ? (
              <Row
                key={e.session.session_id}
                session={e.session}
                now={now}
                relativeTo={group.path}
                showPc={mixed}
                reorder={rowReorder(e.session.session_id)}
              />
            ) : (
              <SubGroupBlock
                key={e.sub.key}
                sub={e.sub}
                sessions={e.sessions}
                repoPath={group.path}
                showPc={mixed}
                now={now}
                reorder={reorder}
              />
            ),
          )}
        </div>
      )}
    </div>
  );
}

/** What a repo group's block needs to move its parts in manual order. */
interface GroupReorder {
  /** This group is the one being dragged. */
  dragging: boolean;
  /** The id of the row being dragged, if any. */
  draggingRow: string | null;
  /** The key of the sub-group being dragged, if any. */
  draggingSub: string | null;
  onMoveGroup: (delta: number) => void;
  onMoveSub: (key: string, delta: number) => void;
  onMoveRow: (id: string, delta: number) => void;
}

/** A sub-worktree group inside a repo group: a parent worktree's heading and
 *  the sessions of that worktree and its sub-worktrees. It folds, renames and
 *  opens the group menu the way a repo heading does, keyed by the parent
 *  worktree's lowercased path. Its heading does not stick, and its rows are
 *  indented behind a thin line so the nesting reads at a glance. */
function SubGroupBlock({
  sub,
  sessions,
  repoPath,
  showPc,
  now,
  reorder,
}: {
  sub: GroupHeader;
  /** Members, in the order they show. */
  sessions: Session[];
  /** The repo group's path. Rows show their location relative to it. */
  repoPath: string;
  /** The repo group has sessions on several PCs, so each row names its own. */
  showPc: boolean;
  now: number;
  reorder?: GroupReorder;
}) {
  const collapsed = useGroups((s) => s.collapsed[sub.key] === true);
  const toggle = useGroups((s) => s.toggle);
  const renameRequest = useGroups((s) => s.renameRequest);
  const clearRename = useGroups((s) => s.clearRename);
  const allMuted = areAllMuted(sessions);
  const count = countReal(sessions);

  const rowReorder = (id: string): RowReorder | undefined =>
    reorder && {
      dragging: reorder.draggingRow === id,
      groupLabel: sub.label,
      onMove: (delta) => reorder.onMoveRow(id, delta),
    };

  return (
    <div
      data-reorder-sub-block={sub.key}
      className={cn(
        "flex flex-col gap-0.5",
        reorder?.draggingSub === sub.key && "opacity-80",
      )}
    >
      <GroupHeading
        nested
        group={sub}
        count={count}
        collapsed={collapsed}
        onToggle={() => toggle(sub.key)}
        allMuted={allMuted}
        renameRequested={renameRequest === sub.key}
        onRenameRequestTaken={clearRename}
        onContextMenu={(e) => openGroupMenu(e, sub, sessions)}
        dragKey={reorder ? sub.key : undefined}
        dragging={reorder?.draggingSub === sub.key}
        onKeyDown={
          reorder
            ? (e) => {
                if (e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
                  e.preventDefault();
                  reorder.onMoveSub(sub.key, e.key === "ArrowUp" ? -1 : 1);
                }
              }
            : undefined
        }
        title={`${sub.path}\nThis worktree and its sub-worktrees: ${count} session${count === 1 ? "" : "s"} — click to ${
          collapsed ? "expand" : "collapse"
        }, double-click to rename, right-click for group actions${
          reorder ? ", drag to move the group (or Alt+↑/↓)" : ""
        }`}
      />
      {!collapsed && (
        <div className="ml-1.5 flex flex-col gap-0.5 border-l border-border pl-2">
          {sessions.map((s) => (
            <Row
              key={s.session_id}
              session={s}
              now={now}
              relativeTo={repoPath}
              showPc={showPc}
              reorder={rowReorder(s.session_id)}
            />
          ))}
        </div>
      )}
    </div>
  );
}

/** How many of the rows are sessions, and not terminals without one. */
function countReal(sessions: Session[]): number {
  return sessions.filter((s) => !s.bare).length;
}

/** Whether every session is muted. A terminal without a session can't be. */
function areAllMuted(sessions: Session[]): boolean {
  const real = sessions.filter((s) => !s.bare);
  return real.length > 0 && real.every((s) => s.muted);
}

/** A row of the list: a session, or a terminal without one. */
function Row({
  session,
  now,
  relativeTo,
  showPc,
  reorder,
}: {
  session: Session;
  now: number;
  relativeTo: string;
  showPc: boolean;
  reorder?: RowReorder;
}) {
  const { bare } = session;
  const common = { session, relativeTo, showPc, reorder };
  return bare ? <TerminalRow bare={bare} {...common} /> : <SessionRow now={now} {...common} />;
}

/** Remove these sessions from "Recently ended", each on its own PC. */
function dismissAll(sessions: Session[]) {
  if (sessions.some((s) => !s.remote)) void invoke("dismiss_ended", {}).catch(() => {});
  const { setFocusError } = useSessions.getState();
  for (const { remote } of sessions) {
    // A PC that isn't reachable refuses at once, with a message that says so.
    if (!remote) continue;
    void invoke("remote_dismiss", { pc: remote.pc, session: remote.id }).catch((err: unknown) => {
      setFocusError(typeof err === "string" ? err : "Couldn't remove it there.");
    });
  }
}

/** Open the native group menu for a heading, repo or sub-worktree, over
 *  `sessions`. GroupHeading calls this only from the heading button, never
 *  while its rename box is open, so the webview's own text menu (copy, paste)
 *  still appears in the box. */
function openGroupMenu(
  e: React.MouseEvent,
  heading: GroupHeader,
  sessions: Session[],
) {
  e.preventDefault();
  e.stopPropagation();
  const real = sessions.filter((s) => !s.bare);
  // Nothing in the menu could be done without a session, or while none of the
  // PCs is reachable. The heading can still be renamed with a double-click.
  if (real.every((s) => s.remote && !s.remote.reachable)) return;
  // Does not resolve until the menu closes — Windows runs a popup menu in its
  // own message loop. The chosen item acts a moment LATER, on the next
  // event-loop turn, so this resolving says nothing about what was picked; the
  // heading catches up on the next `sessions-update`.
  //
  // The one failure worth showing is every session under this heading ending
  // between the right-click and the menu being built. Nothing opens then, and
  // without this the click would look like it did nothing at all.
  void invoke("open_group_menu", {
    groupKey: heading.key,
    label: heading.label,
    renamed: heading.renamed,
    sessionIds: real.filter((s) => !s.remote).map((s) => s.session_id),
    remoteKeys: real.filter((s) => s.remote?.reachable).map((s) => s.session_id),
  }).catch((err: unknown) => {
    useSessions
      .getState()
      .setFocusError(
        typeof err === "string" ? err : "Couldn't open that group's menu.",
      );
  });
}
