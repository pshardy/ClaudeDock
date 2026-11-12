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
// Right-clicking a heading opens the group's native menu, which mutes or sets
// plan review on every session under it at once. See `crate::menu` for how that
// menu says "these sessions disagree" — the panel's job here is only to hand it
// the rows the heading covers.
//
// Sessions that ended in the last few minutes arrive with `ended_at` set and
// render in a flat "Recently ended" group at the bottom — so a session that
// finished or died while you were away doesn't just vanish. They stay flat
// rather than joining a repo group: a tombstone is not work in progress, and a
// group that exists only to hold one would appear and disappear on its own.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { BellOff, ChevronDown, ChevronRight, Folder, GitBranch } from "lucide-react";
import { SessionRow } from "./SessionRow";
import { cn } from "@/lib/utils";
import { useGroups } from "@/store/groups";
import { useSections } from "@/store/sections";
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
  const names = useGroups((s) => s.names);
  const toggleGroup = useGroups((s) => s.toggle);
  const renameRequest = useGroups((s) => s.renameRequest);
  const sessionRenameRequest = useSessions((s) => s.renameRequest);
  const [showEnded, setShowEnded] = useState(false);
  // Folding the whole section hides the list but keeps the header, so the
  // amber "needs you" count stays visible while it is closed.
  const sectionCollapsed = useSections((s) => s.collapsed.sessions === true);
  const toggleSection = useSections((s) => s.toggle);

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

  const groups = buildGroups(live, names);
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

  // Sessions that need an answer — the headline signal, surfaced in the section
  // header (amber) and, when the panel is closed, on the tray badge.
  const waiting = live.filter((s) => s.activity === "waiting").length;
  const EndedChevron = showEnded ? ChevronDown : ChevronRight;
  const SectionChevron = sectionCollapsed ? ChevronRight : ChevronDown;

  const freeze = useCallback(() => {
    // Keep the pin taken on the way in. Re-pinning on every pointermove would
    // let it drift forward through exactly the moves it exists to prevent.
    if (frozen.current) return;
    frozen.current = lastOrder.current;
  }, []);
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
  // nobody asked for, minutes later.
  const groupKeys = rendered.groups;
  useEffect(() => {
    if (renameRequest && !groupKeys.includes(renameRequest)) {
      useGroups.getState().clearRename();
    }
  }, [renameRequest, groupKeys]);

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
        onPointerMove={freeze}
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
      {/* px-2 matches the list's p-2, so the section arrow lines up with the
          group arrows below it. */}
      <div className="flex items-center justify-between px-2 pb-1 pt-2">
        <button
          type="button"
          onClick={() => toggleSection("sessions")}
          title={sectionCollapsed ? "Expand sessions" : "Collapse sessions"}
          aria-expanded={!sectionCollapsed}
          className="flex items-center gap-1 rounded text-left text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
        >
          <SectionChevron className="h-3 w-3 shrink-0" />
          Sessions{ready && live.length > 0 ? ` (${live.length})` : ""}
        </button>
        {waiting > 0 && (
          <span className="text-xs font-medium text-amber-300">
            {waiting} need{waiting === 1 ? "s" : ""} you
          </span>
        )}
      </div>
      {!sectionCollapsed && body}
    </div>
  );
}

/** Layout the heading keeps whether it is showing a name or an input box. */
const HEADER_CLASS =
  "sticky top-0 z-10 -mx-0.5 flex items-center gap-1.5 rounded bg-background px-0.5 py-1 text-xs";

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
 *  box or clears its name. */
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
  const rename = useGroups((s) => s.rename);
  const renameRequest = useGroups((s) => s.renameRequest);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState("");

  // `buildGroups` already resolved the user's name against the folder's, so the
  // heading never has to decide that twice.
  const label = group.label;
  const Chevron = collapsed ? ChevronRight : ChevronDown;
  // A repo and a loose folder are different things to be working in, and the
  // icon is the cheapest way to say which this is.
  const Icon = group.isRepo ? GitBranch : Folder;
  // The heading only claims mute when it is true of every session. Anything less
  // is the rows' own business, and they carry their own bell.
  const allMuted = group.sessions.every((s) => s.muted);

  useEffect(() => {
    if (renameRequest !== group.key) return;
    useGroups.getState().clearRename();
    setDraft(label);
    setEditing(true);
  }, [renameRequest, group.key, label]);

  const commit = () => {
    setEditing(false);
    // Opening the box and clicking away must change nothing. Without this, a
    // blur would store the name already on show — pinning a heading that was
    // tracking its folder, and offering "Reset to folder name" for a group
    // nobody renamed. Clearing the box still resets: "" never equals the label.
    if (draft.trim() === label) return;
    rename(group.key, draft);
  };

  const openMenu = (e: React.MouseEvent) => {
    // While the rename box is open, leave the event alone so the webview's own
    // text menu (copy, paste) can appear instead of ours.
    if (editing) return;
    e.preventDefault();
    e.stopPropagation();
    // Does not resolve until the menu closes — Windows runs a popup menu in its
    // own message loop. The chosen item acts a moment LATER, on the next
    // event-loop turn, so this resolving says nothing about what was picked; the
    // heading catches up on the next `sessions-update`.
    //
    // The one failure worth showing is every session under this heading ending
    // between the right-click and the menu being built. Nothing opens then, and
    // without this the click would look like it did nothing at all.
    void invoke("open_group_menu", {
      groupKey: group.key,
      label,
      renamed: group.renamed,
      sessionIds: group.sessions.map((s) => s.session_id),
    }).catch((err: unknown) => {
      useSessions
        .getState()
        .setFocusError(
          typeof err === "string" ? err : "Couldn't open that group's menu.",
        );
    });
  };

  return (
    <div className="flex flex-col gap-1.5">
      {editing ? (
        <div className={HEADER_CLASS}>
          <Chevron className="h-3 w-3 shrink-0 text-muted-foreground" />
          <Icon className="h-3 w-3 shrink-0 text-muted-foreground" />
          <input
            autoFocus
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
            onBlur={commit}
            onKeyDown={(e) => {
              e.stopPropagation();
              if (e.key === "Enter") commit();
              if (e.key === "Escape") setEditing(false);
            }}
            aria-label="Group name"
            placeholder={group.folderLabel}
            className="w-full min-w-0 border-b border-ring bg-transparent text-xs font-medium text-foreground outline-none"
          />
        </div>
      ) : (
        <button
          type="button"
          onClick={onToggle}
          onDoubleClick={() => {
            setDraft(label);
            setEditing(true);
          }}
          onContextMenu={openMenu}
          title={`${group.path}\n${group.sessions.length} session${
            group.sessions.length === 1 ? "" : "s"
          } — click to ${
            collapsed ? "expand" : "collapse"
          }, double-click to rename, right-click for group actions`}
          className={cn(
            HEADER_CLASS,
            "text-left text-muted-foreground transition-colors hover:text-foreground",
          )}
        >
          <Chevron className="h-3 w-3 shrink-0" />
          <Icon className="h-3 w-3 shrink-0" />
          <span className="truncate font-medium text-foreground">{label}</span>
          {/* Only when another heading shows the same name. */}
          {group.qualifier && (
            <span className="min-w-0 truncate opacity-70">{group.qualifier}</span>
          )}
          <span className="shrink-0 tabular-nums">{group.sessions.length}</span>
          {allMuted && (
            <BellOff
              className="h-3 w-3 shrink-0"
              aria-label="Every session here is muted"
            />
          )}
          {/* Folded, the rows can't show their own amber badges — so the heading
              carries the count instead. Open, the badges say it already. */}
          {collapsed && group.waiting > 0 && (
            <span className="shrink-0 font-medium text-amber-300">
              {group.waiting} waiting
            </span>
          )}
        </button>
      )}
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
