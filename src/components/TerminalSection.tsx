// The panel's Terminals section — dock-managed embedded terminals. By default it
// sits above the sessions, because these are the ones the user explicitly
// created; dragging either section header swaps the two, and the order is kept
// in `@/store/sections`. A swap remounts this component (see App), so state
// that must survive one belongs in a store. The header is always visible so the [+] affordance exists before
// the first terminal does; rows appear under it as terminals are created.
//
// Four ways in, all spawning a terminal that auto-runs `claude` (the locked
// default — the dock types the command into the user's own shell; Claude Dock
// itself makes no AI calls):
//   - clicking [+] opens a native folder picker;
//   - press-and-DRAG from [+], releasing over a folder in Explorer (an open
//     window, a folder icon, or the desktop) — the backend waits for the
//     release and resolves what's under the cursor (a real OLE drag can't
//     work: Windows never tells a drag source which folder took the drop);
//   - the chevron beside [+] lists the folders Claude Code has already run in,
//     newest first, so a repo you work in daily is two clicks and never a
//     folder picker (the list is built on demand in Rust — see `projects`);
//   - dragging a folder from Explorer anywhere onto the panel (the section
//     highlights while a drag hovers; a dropped *file* opens at its parent —
//     the backend resolves that). First dropped path wins; a multi-select drop
//     deliberately doesn't mass-spawn terminals.
// Errors surface through the same transient banner slot focus errors use.
//
// Terminals are grouped under one heading per repo, like the session list, and
// a terminal outside any repo gets a heading for its own folder. The headings
// fold, and their names are shared with the session list (`@/store/groups`).
// Unlike the session list, nothing here reorders by urgency: the order is the
// user's, kept in Rust (`term::TermState::order`), and a group sits where its
// first terminal sits in that order (`buildTermGroups`).
//
// Rows can be dragged up and down inside their group, and a heading can be
// dragged to move its whole group. Alt+Up/Down does the same from the
// keyboard. Every move sends the whole new order (`term_set_order`), because a
// group move shifts several terminals at once. The gestures are built from
// pointer events, not HTML5 drag events: Tauri's native file-drop channel
// (above) is on, and WebView2 swallows dragstart/dragover/drop while it is.

import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";
import { ChevronDown, ChevronRight, Plus } from "lucide-react";
import { DropdownMenu } from "radix-ui";
import { cn } from "@/lib/utils";
import { parentPath, relativeTime } from "@/lib/format";
import { buildTermGroups, flattenGroups, moveItem, type TermGroup } from "@/lib/grouping";
import { GroupHeading } from "./GroupHeading";
import { TerminalRow } from "./TerminalRow";
import { useGroups } from "@/store/groups";
import { moveSection, startSectionDrag, useSections } from "@/store/sections";
import { useSessions } from "@/store/sessions";
import { useTerminals } from "@/store/terminals";
import type { RecentProject } from "@/types";

function surfaceError(err: unknown) {
  useSessions
    .getState()
    .setFocusError(
      typeof err === "string" ? err : "Couldn't open a terminal there.",
    );
}

/** Spawn a dock terminal in `dir`, auto-running `claude` per the user's
 *  setting. Module-level (not a closure) so the drop handler's one-shot effect
 *  and the menu can share it without capturing stale state. */
function createIn(dir: string) {
  void invoke("term_create", { cwd: dir }).catch(surfaceError);
}

/** Send a new terminal order to Rust, which owns it. */
function sendOrder(groups: TermGroup[]) {
  void invoke("term_set_order", { ids: flattenGroups(groups) }).catch(surfaceError);
}

/** How far (px) the pointer must travel with the button held before a press
 *  becomes a drag instead of a click. Used by every gesture here: the [+]
 *  drag-out (Manhattan distance) and the row and group reorders (vertical
 *  only). */
const DRAG_THRESHOLD = 8;

/** A press on a row or a heading that may become a reorder drag. `from` is
 *  the item's index among the items it can move among: its group's rows for a
 *  row, all groups for a heading. */
type Press =
  | { kind: "row"; id: string; groupKey: string; y: number; from: number }
  | { kind: "group"; key: string; y: number; from: number };

/** A reorder in progress or about to be sent: the item moves to index `to`,
 *  counted the way `Press.from` is. The item is named by id or key, not by its
 *  old index, because a terminal can close while a drag runs and shift every
 *  index after it. */
type Drag =
  | { kind: "row"; id: string; groupKey: string; to: number }
  | { kind: "group"; key: string; to: number };

/** `groups` with `drag` applied, or `groups` itself when the move changes
 *  nothing or the item is gone. A row moves only inside its own group. */
function preview(groups: TermGroup[], drag: Drag): TermGroup[] {
  if (drag.kind === "group") {
    const from = groups.findIndex((g) => g.key === drag.key);
    return from < 0 || from === drag.to ? groups : moveItem(groups, from, drag.to);
  }
  const g = groups.find((x) => x.key === drag.groupKey);
  const from = g ? g.terms.findIndex((t) => t.id === drag.id) : -1;
  if (!g || from < 0 || from === drag.to) return groups;
  return groups.map((x) =>
    x === g ? { ...x, terms: moveItem(x.terms, from, drag.to) } : x,
  );
}

export function TerminalSection() {
  const terminals = useTerminals((s) => s.terminals);
  const selected = useTerminals((s) => s.selected);
  // Folding hides the rows only. The header, with [+] and the recent-folders
  // menu, stays, and a folder dropped on the panel still opens a terminal.
  const collapsed = useSections((s) => s.collapsed.terminals === true);
  const toggleSection = useSections((s) => s.toggle);
  const toggleCollapsed = () => toggleSection("terminals");
  const isFirst = useSections((s) => (s.preview ?? s.order)[0] === "terminals");
  const sectionDragging = useSections((s) => s.dragging === "terminals");
  const Chevron = collapsed ? ChevronRight : ChevronDown;
  const [dragOver, setDragOver] = useState(false);
  // The recent-folders menu. `recents` is null until the first read returns.
  const [recentsOpen, setRecentsOpen] = useState(false);
  const [recents, setRecents] = useState<RecentProject[] | null>(null);
  // Drag-out state: where the press started, whether it became a drag (which
  // suppresses the synthesized click), and the header hint while one runs.
  const pressRef = useRef<{ x: number; y: number } | null>(null);
  const draggedRef = useRef(false);
  const [dragOut, setDragOut] = useState(false);

  // Grouping. The waiting ids are selected as one string, so this section
  // re-renders only when that set changes, not on every sessions emit.
  const names = useGroups((s) => s.names);
  const groupCollapsed = useGroups((s) => s.termCollapsed);
  const toggleGroup = useGroups((s) => s.toggleTerm);
  const waitingKey = useSessions((s) =>
    s.sessions
      .filter(
        (x) => x.dock_terminal_id != null && x.ended_at == null && x.activity === "waiting",
      )
      .map((x) => x.dock_terminal_id)
      .join("\n"),
  );
  const groups = useMemo(
    () =>
      buildTermGroups(
        terminals,
        names,
        new Set(waitingKey ? waitingKey.split("\n") : []),
      ),
    [terminals, names, waitingKey],
  );

  // Reordering. Rows and headings are measured from this container, so the
  // section owns both gestures; TerminalRow and GroupHeading only mark
  // themselves with `data-term-id` and `data-term-group`.
  const listRef = useRef<HTMLDivElement>(null);
  // The press that may become a drag: what was pressed, where the press
  // started, and where the item sat at that moment.
  const pressItemRef = useRef<Press | null>(null);
  const itemDraggedRef = useRef(false);
  // Drop slots measured when the drag starts (see `measureSlots`).
  const slotsRef = useRef<number[]>([]);
  // Live drop target while a drag runs; drives the preview order below.
  const [drag, setDrag] = useState<Drag | null>(null);

  /** The vertical midpoints of the items the pressed one can move among: the
   *  rows of its own group for a row, every group block for a heading. They
   *  are measured once, before the preview moves anything. Groups differ in
   *  height, so measuring the live preview would make the drop slot flip
   *  between two positions as the blocks swap under the pointer. */
  const measureSlots = (press: Press) => {
    const list = listRef.current;
    if (!list) return [];
    const selector =
      press.kind === "row"
        ? `[data-term-block="${CSS.escape(press.groupKey)}"] [data-term-id]`
        : "[data-term-block]";
    return Array.from(list.querySelectorAll<HTMLElement>(selector)).map((el) => {
      const r = el.getBoundingClientRect();
      return r.top + r.height / 2;
    });
  };

  /** The index the dragged item lands at, counted in the list without it:
   *  how many of the other items have their midpoint above the pointer. Rows
   *  are measured inside their own group, so a row drag stays in its group. */
  const slotAt = (y: number, from: number) =>
    slotsRef.current.filter((mid, i) => i !== from && mid < y).length;

  // All four handlers live on the list container, not on the rows. Pointer
  // capture has to be taken on an element that stays put: reshuffling the
  // preview moves the dragged row's DOM node, and moving a node releases its
  // capture, which would strand the drag after the first swap.
  const onListPointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    // Clear first, unconditionally: a drag that ended away from its row gets no
    // click to consume the flag, and a stale one would eat the next real click.
    itemDraggedRef.current = false;
    if (e.button !== 0) return;
    const target = e.target as HTMLElement;
    const heading = target.closest<HTMLElement>("[data-term-group]");
    if (heading) {
      const key = heading.dataset.termGroup!;
      pressItemRef.current = {
        kind: "group",
        key,
        y: e.clientY,
        from: groups.findIndex((g) => g.key === key),
      };
      return;
    }
    const row = target.closest<HTMLElement>("[data-term-id]");
    if (!row) return;
    // The ✕, the ↗ and the rename input own their own gestures.
    if (target.closest("button, input")) return;
    const id = row.dataset.termId!;
    const group = groups.find((g) => g.terms.some((t) => t.id === id));
    if (!group) return;
    pressItemRef.current = {
      kind: "row",
      id,
      groupKey: group.key,
      y: e.clientY,
      from: group.terms.findIndex((t) => t.id === id),
    };
  };

  const onListPointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    const press = pressItemRef.current;
    if (!press) return;
    // A press released outside the list (before the threshold, so we never
    // captured) leaves the press behind. Drop it rather than letting the next
    // button-up hover start a phantom drag.
    if (e.buttons === 0) {
      pressItemRef.current = null;
      return;
    }
    if (!itemDraggedRef.current) {
      if (Math.abs(e.clientY - press.y) < DRAG_THRESHOLD) return;
      itemDraggedRef.current = true;
      slotsRef.current = measureSlots(press);
      e.currentTarget.setPointerCapture(e.pointerId);
    }
    const to = slotAt(e.clientY, press.from);
    // Only a new drop slot re-renders; most pointer moves stay in the same one.
    const cur = drag;
    if (cur && cur.kind === press.kind && cur.to === to) return;
    setDrag(
      press.kind === "row"
        ? { kind: "row", id: press.id, groupKey: press.groupKey, to }
        : { kind: "group", key: press.key, to },
    );
  };

  const onListPointerUp = (e: React.PointerEvent<HTMLDivElement>) => {
    const drop = drag;
    pressItemRef.current = null;
    setDrag(null);
    try {
      e.currentTarget.releasePointerCapture(e.pointerId);
    } catch {
      // capture may already be gone; nothing to release
    }
    if (!itemDraggedRef.current) return;
    // The click the browser sends after this pointerup arrives in the same
    // task, and `onListClickCapture` swallows it. Clearing the flag on the next
    // task covers a release that produces no click, so a stale flag can never
    // swallow a later keyboard Enter.
    setTimeout(() => {
      itemDraggedRef.current = false;
    }, 0);
    if (!drop) return;
    const next = preview(groups, drop);
    if (next !== groups) sendOrder(next);
  };

  /** The gesture was taken away (a system gesture, the window losing the
   *  pointer). Abandon the drag; the rows snap back to the mirrored order. */
  const onListPointerCancel = () => {
    pressItemRef.current = null;
    itemDraggedRef.current = false;
    setDrag(null);
  };

  /** Swallow the click that ends a drag, so it neither toggles the viewport
   *  nor folds a group. It runs in the capture phase on the container because
   *  the container holds pointer capture: the click usually targets the
   *  container itself and never reaches the row or the heading. */
  const onListClickCapture = (e: React.MouseEvent<HTMLDivElement>) => {
    if (!itemDraggedRef.current) return;
    itemDraggedRef.current = false;
    e.stopPropagation();
    e.preventDefault();
  };

  // Keyboard moves. Moving an item down makes React move its DOM node, and the
  // webview drops focus from a node that is moved. The moved element is kept
  // here, and the effect below gives focus back once Rust's new order renders.
  // It expires after 2 seconds, and it refocuses only when focus fell to the
  // body, so it never takes focus from something the user chose since.
  const pendingFocusRef = useRef<{ el: HTMLElement; until: number } | null>(null);
  const rememberFocus = () => {
    const el = document.activeElement;
    pendingFocusRef.current =
      el instanceof HTMLElement ? { el, until: Date.now() + 2000 } : null;
  };

  /** Alt+Up/Down on a row: move it `delta` places inside its group. */
  const moveRow = (groupKey: string, id: string, delta: number) => {
    const g = groups.find((x) => x.key === groupKey);
    const from = g ? g.terms.findIndex((t) => t.id === id) : -1;
    if (!g || from < 0) return;
    const to = from + delta;
    if (to < 0 || to >= g.terms.length) return;
    rememberFocus();
    sendOrder(preview(groups, { kind: "row", id, groupKey, to }));
  };

  /** Alt+Up/Down on a heading: move the whole group `delta` places. */
  const moveGroup = (key: string, delta: number) => {
    const from = groups.findIndex((g) => g.key === key);
    const to = from + delta;
    if (from < 0 || to < 0 || to >= groups.length) return;
    rememberFocus();
    sendOrder(preview(groups, { kind: "group", key, to }));
  };

  // What the list shows: the mirrored order normally, the in-progress drop
  // position while dragging. Rows and blocks keep their keys, so nothing
  // remounts.
  const view = useMemo(() => (drag ? preview(groups, drag) : groups), [groups, drag]);

  useLayoutEffect(() => {
    const pending = pendingFocusRef.current;
    if (!pending) return;
    if (Date.now() > pending.until) {
      pendingFocusRef.current = null;
      return;
    }
    const lost = document.activeElement == null || document.activeElement === document.body;
    if (lost && pending.el.isConnected) {
      pending.el.focus();
      pendingFocusRef.current = null;
    }
  }, [view]);

  // Recomputed each render, the same way the session list does it. The menu is
  // short-lived, so a captured instant would never visibly drift anyway.
  const now = Date.now();

  const createInFolder = async () => {
    const dir = await open({
      directory: true,
      title: "New Claude terminal in folder…",
    });
    if (typeof dir !== "string" || !dir) return; // picker cancelled
    createIn(dir);
  };

  // Read the list when the menu opens rather than on a timer: it is a
  // directory walk in Rust, and it only has to be right at the moment it is
  // shown. The previous list stays up while the new one loads, so re-opening
  // the menu never flashes empty.
  const onRecentsOpenChange = (next: boolean) => {
    setRecentsOpen(next);
    if (!next) return;
    void invoke<RecentProject[]>("recent_projects")
      .then(setRecents)
      .catch(() => setRecents([]));
  };

  const onPlusPointerDown = (e: React.PointerEvent<HTMLButtonElement>) => {
    if (e.button !== 0) return;
    pressRef.current = { x: e.screenX, y: e.screenY };
    draggedRef.current = false;
    e.currentTarget.setPointerCapture(e.pointerId);
  };

  const onPlusPointerMove = (e: React.PointerEvent<HTMLButtonElement>) => {
    const press = pressRef.current;
    if (!press || draggedRef.current) return;
    if (
      Math.abs(e.screenX - press.x) + Math.abs(e.screenY - press.y) >=
      DRAG_THRESHOLD
    ) {
      // It's a drag: hand off to the backend, which waits for the release and
      // resolves the folder under the cursor. The promise settles on release.
      draggedRef.current = true;
      setDragOut(true);
      void invoke("term_drag_create")
        .catch(surfaceError)
        .finally(() => setDragOut(false));
    }
  };

  const onPlusPointerUp = (e: React.PointerEvent<HTMLButtonElement>) => {
    pressRef.current = null;
    try {
      e.currentTarget.releasePointerCapture(e.pointerId);
    } catch {
      // capture may already be gone; nothing to release
    }
  };

  const onPlusClick = () => {
    // The browser synthesizes a click after pointerup; a completed drag must
    // not ALSO open the picker. Keyboard activation still lands here.
    if (draggedRef.current) {
      draggedRef.current = false;
      return;
    }
    void createInFolder();
  };

  useEffect(() => {
    // Native file drag-and-drop (Tauri delivers real paths; HTML5 drag events
    // are disabled when this channel is on). Drop anywhere on the panel.
    const pending = getCurrentWebview().onDragDropEvent((event) => {
      const t = event.payload.type;
      if (t === "enter") setDragOver(true);
      else if (t === "leave") setDragOver(false);
      else if (t === "drop") {
        setDragOver(false);
        const first = event.payload.paths[0];
        if (first) {
          createIn(first);
        }
      }
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, []);

  return (
    <div
      data-section="terminals"
      className={cn(
        // The border separates this section from Sessions, on whichever side
        // Sessions is.
        "border-border px-2 pb-2 pt-1.5 transition-colors",
        isFirst ? "border-b" : "border-t",
        dragOver && "bg-accent/40",
        sectionDragging && "bg-accent/40 opacity-80",
      )}
    >
      {/* No extra side padding: the section's px-2 already lines the arrow up
          with the terminal rows below it. */}
      <div className="flex items-center justify-between pb-1">
        <button
          type="button"
          onClick={toggleCollapsed}
          data-section-header="terminals"
          onPointerDown={(e) => startSectionDrag("terminals", e)}
          onKeyDown={(e) => {
            if (e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
              e.preventDefault();
              moveSection("terminals", e.key === "ArrowUp" ? -1 : 1);
            }
          }}
          title={`${
            collapsed ? "Expand terminals" : "Collapse terminals"
          } — drag to move the section (or Alt+↑/↓)`}
          aria-expanded={!collapsed}
          className={cn(
            "flex min-w-0 touch-none select-none items-center gap-1 rounded text-left text-xs font-medium transition-colors hover:text-foreground",
            dragOver || dragOut ? "text-foreground" : "text-muted-foreground",
          )}
        >
          <Chevron className="h-3 w-3 shrink-0" />
          <span className="truncate">
            {dragOver
              ? "Drop folder → new Claude terminal"
              : dragOut
                ? "Release over a folder in Explorer…"
                : `Terminals${terminals.length > 0 ? ` (${terminals.length})` : ""}`}
          </span>
        </button>
        <div className="flex items-center gap-0.5">
          <button
            type="button"
            onClick={onPlusClick}
            onPointerDown={onPlusPointerDown}
            onPointerMove={onPlusPointerMove}
            onPointerUp={onPlusPointerUp}
            title="New Claude terminal — click to pick a folder, or drag onto a folder in Explorer"
            aria-label="New terminal"
            className="flex h-5 w-5 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
          >
            <Plus className="h-3.5 w-3.5" />
          </button>
          {/* Split-button companion to [+]. It carries no drag gesture, so it
              can own pointerdown the way Radix wants, leaving the [+] drag-out
              above untouched. */}
          <DropdownMenu.Root open={recentsOpen} onOpenChange={onRecentsOpenChange}>
            <DropdownMenu.Trigger asChild>
              <button
                type="button"
                title="Recent folders — open a Claude terminal in a folder you have used before"
                aria-label="Recent folders"
                className="flex h-5 w-5 items-center justify-center rounded text-muted-foreground outline-none transition-colors hover:bg-accent hover:text-foreground focus-visible:ring-1 focus-visible:ring-ring aria-expanded:bg-accent aria-expanded:text-foreground"
              >
                <ChevronDown className="h-3.5 w-3.5" />
              </button>
            </DropdownMenu.Trigger>
            <DropdownMenu.Portal>
              <DropdownMenu.Content
                align="end"
                sideOffset={6}
                className="z-50 max-h-[60vh] min-w-[15rem] max-w-[24rem] overflow-y-auto rounded-md border border-border bg-popover p-1 text-popover-foreground shadow-md"
              >
                {recents === null ? (
                  <div className="px-2 py-1.5 text-xs text-muted-foreground">Reading…</div>
                ) : recents.length === 0 ? (
                  <div className="px-2 py-1.5 text-xs text-muted-foreground">
                    No folders yet — Claude Code has not run anywhere.
                  </div>
                ) : (
                  recents.map((r) => (
                    <DropdownMenu.Item
                      key={r.path}
                      onSelect={() => createIn(r.path)}
                      title={`${r.path}\nOpen a new Claude terminal here`}
                      className="flex cursor-pointer select-none items-center gap-2 rounded-sm px-2 py-1.5 text-xs outline-none transition-colors data-[highlighted]:bg-accent"
                    >
                      <span className="flex min-w-0 flex-1 flex-col">
                        <span className="truncate font-medium text-foreground">{r.name}</span>
                        {/* The folder name alone is often ambiguous — sibling
                            checkouts differ only by a version suffix, and a
                            worktree leaf is often just "project". The parent
                            path rides along so the rows are tellable apart. */}
                        <span className="truncate text-muted-foreground">
                          {parentPath(r.path) || r.path}
                        </span>
                      </span>
                      <span className="shrink-0 whitespace-nowrap text-muted-foreground">
                        {relativeTime(r.last_used, now)}
                      </span>
                    </DropdownMenu.Item>
                  ))
                )}
              </DropdownMenu.Content>
            </DropdownMenu.Portal>
          </DropdownMenu.Root>
        </div>
      </div>
      {!collapsed && terminals.length > 0 && (
        <div
          ref={listRef}
          onPointerDown={onListPointerDown}
          onPointerMove={onListPointerMove}
          onPointerUp={onListPointerUp}
          onPointerCancel={onListPointerCancel}
          onClickCapture={onListClickCapture}
          className="flex flex-col gap-1.5"
        >
          {view.map((g) => {
            const folded = groupCollapsed[g.key] === true;
            const groupDragging = drag?.kind === "group" && drag.key === g.key;
            return (
              <div
                key={g.key}
                data-term-block={g.key}
                className={cn("flex flex-col gap-1", groupDragging && "opacity-80")}
              >
                <GroupHeading
                  group={g}
                  count={g.terms.length}
                  collapsed={folded}
                  onToggle={() => toggleGroup(g.key)}
                  dragKey={g.key}
                  dragging={groupDragging}
                  onKeyDown={(e) => {
                    if (e.altKey && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
                      e.preventDefault();
                      moveGroup(g.key, e.key === "ArrowUp" ? -1 : 1);
                    }
                  }}
                  title={`${g.path}\n${g.terms.length} terminal${
                    g.terms.length === 1 ? "" : "s"
                  } — click to ${
                    folded ? "expand" : "collapse"
                  }, double-click to rename, drag to move the group (or Alt+↑/↓)`}
                />
                {!folded &&
                  g.terms.map((t) => (
                    <TerminalRow
                      key={t.id}
                      term={t}
                      selected={t.id === selected}
                      dragging={drag?.kind === "row" && drag.id === t.id}
                      relativeTo={g.path}
                      groupLabel={g.label}
                      onMove={(delta) => moveRow(g.key, t.id, delta)}
                    />
                  ))}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
