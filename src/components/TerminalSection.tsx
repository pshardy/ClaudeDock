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
// keyboard. The gestures live in `@/lib/useReorder`, which the session list
// shares. Every move sends the whole new order (`term_set_order`), because a
// group move shifts several terminals at once.

import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";
import { ChevronDown, ChevronRight, Plus } from "lucide-react";
import { DropdownMenu } from "radix-ui";
import { cn } from "@/lib/utils";
import { parentPath, relativeTime } from "@/lib/format";
import { buildTermGroups, flattenGroups, type TermGroup } from "@/lib/grouping";
import { useReorder } from "@/lib/useReorder";
import { GroupHeading } from "./GroupHeading";
import { RemoteTerminals } from "./RemoteTerminals";
import { TerminalRow } from "./TerminalRow";
import { useGroups } from "@/store/groups";
import { useRemote } from "@/store/remote";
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
 *  on [+] becomes a drag-out instead of a click (Manhattan distance). */
const DRAG_THRESHOLD = 8;

export function TerminalSection() {
  const terminals = useTerminals((s) => s.terminals);
  /** With the terminals of other PCs. */
  const total =
    terminals.length + useRemote((s) => s.pcs.reduce((n, pc) => n + pc.terminals.length, 0));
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

  // Reordering. The hook owns both gestures (see `@/lib/useReorder`);
  // TerminalRow and GroupHeading only mark themselves for it.
  const { listProps, view, drag, moveRow, moveGroup } = useReorder({
    groups,
    itemsOf: (g) => g.terms,
    idOf: (t) => t.id,
    withItems: (g, terms) => ({ ...g, terms }),
    commit: sendOrder,
  });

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
                : `Terminals${total > 0 ? ` (${total})` : ""}`}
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
        <div {...listProps} className="flex flex-col gap-1.5">
          {view.map((g) => {
            const folded = groupCollapsed[g.key] === true;
            const groupDragging = drag?.kind === "group" && drag.key === g.key;
            return (
              <div
                key={g.key}
                data-reorder-block={g.key}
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
      {!collapsed && <RemoteTerminals />}
    </div>
  );
}
