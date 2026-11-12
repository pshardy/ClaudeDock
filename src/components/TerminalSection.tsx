// The panel's Terminals section — dock-managed embedded terminals, listed above
// the sessions (these are the ones the user explicitly created, so they get top
// billing). The header is always visible so the [+] affordance exists before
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
// Rows can also be dragged up and down to rearrange them. The gesture is built
// from pointer events, not HTML5 drag events: Tauri's native file-drop channel
// (above) is on, and WebView2 swallows dragstart/dragover/drop while it is. The
// order itself lives in Rust — see `term::TermState::order`.

import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";
import { ChevronDown, ChevronRight, Plus } from "lucide-react";
import { DropdownMenu } from "radix-ui";
import { cn } from "@/lib/utils";
import { parentPath, relativeTime } from "@/lib/format";
import { TerminalRow } from "./TerminalRow";
import { useSections } from "@/store/sections";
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

/** How far (px) the pointer must travel with the button held before a press
 *  becomes a drag instead of a click. Used by both gestures here: the [+]
 *  drag-out (Manhattan distance) and a row reorder (vertical only). */
const DRAG_THRESHOLD = 8;

export function TerminalSection() {
  const terminals = useTerminals((s) => s.terminals);
  const selected = useTerminals((s) => s.selected);
  // Folding hides the rows only. The header, with [+] and the recent-folders
  // menu, stays, and a folder dropped on the panel still opens a terminal.
  const collapsed = useSections((s) => s.collapsed.terminals === true);
  const toggleSection = useSections((s) => s.toggle);
  const toggleCollapsed = () => toggleSection("terminals");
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

  // Row reordering. The rows are measured from this container, so the section
  // owns the gesture and TerminalRow only forwards its pointer events.
  const listRef = useRef<HTMLDivElement>(null);
  // The press that may become a reorder drag: which row, where it started, and
  // where that row sat when it did.
  const rowPressRef = useRef<{ id: string; y: number; index: number } | null>(null);
  const rowDraggedRef = useRef(false);
  // Live drop target while a drag runs; drives the preview order below.
  const [rowDrag, setRowDrag] = useState<{ id: string; to: number } | null>(null);

  /** Which slot the pointer is over, by row midpoint. Read off the rendered
   *  (preview) rows, which is stable here because every row is one height. */
  const indexAt = (y: number) => {
    const rows = Array.from(listRef.current?.children ?? []) as HTMLElement[];
    for (let i = 0; i < rows.length; i++) {
      const r = rows[i].getBoundingClientRect();
      if (y < r.top + r.height / 2) return i;
    }
    return Math.max(0, rows.length - 1);
  };

  // All three handlers live on the list container, not on the rows. Pointer
  // capture has to be taken on an element that stays put: reshuffling the
  // preview moves the dragged row's DOM node, and moving a node releases its
  // capture, which would strand the drag after the first swap.
  const onListPointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    // Clear first, unconditionally: a drag that ended away from its row gets no
    // click to consume the flag, and a stale one would eat the next real click.
    rowDraggedRef.current = false;
    if (e.button !== 0) return;
    const row = (e.target as HTMLElement).closest<HTMLElement>("[data-term-id]");
    if (!row) return;
    // The ✕, the ↗ and the rename input own their own gestures.
    if ((e.target as HTMLElement).closest("button, input")) return;
    const id = row.dataset.termId!;
    rowPressRef.current = {
      id,
      y: e.clientY,
      index: terminals.findIndex((t) => t.id === id),
    };
  };

  const onListPointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    const press = rowPressRef.current;
    if (!press) return;
    // A press released outside the list (before the threshold, so we never
    // captured) leaves the press behind. Drop it rather than letting the next
    // button-up hover start a phantom drag.
    if (e.buttons === 0) {
      rowPressRef.current = null;
      return;
    }
    if (!rowDraggedRef.current) {
      if (Math.abs(e.clientY - press.y) < DRAG_THRESHOLD) return;
      rowDraggedRef.current = true;
      e.currentTarget.setPointerCapture(e.pointerId);
    }
    setRowDrag({ id: press.id, to: indexAt(e.clientY) });
  };

  const onListPointerUp = (e: React.PointerEvent<HTMLDivElement>) => {
    const press = rowPressRef.current;
    const drop = rowDrag;
    rowPressRef.current = null;
    setRowDrag(null);
    try {
      e.currentTarget.releasePointerCapture(e.pointerId);
    } catch {
      // capture may already be gone; nothing to release
    }
    if (!rowDraggedRef.current || !press || !drop) return;
    if (drop.to !== press.index) {
      void invoke("term_reorder", { id: drop.id, toIndex: drop.to }).catch(surfaceError);
    }
  };

  /** The gesture was taken away (a system gesture, the window losing the
   *  pointer). Abandon the drag; the rows snap back to the mirrored order. */
  const onListPointerCancel = () => {
    rowPressRef.current = null;
    rowDraggedRef.current = false;
    setRowDrag(null);
  };

  /** The browser synthesizes a click after pointerup; a completed reorder drag
   *  must not also toggle the viewport. Reading it clears it, same as [+]. */
  const consumeRowDrag = () => {
    const was = rowDraggedRef.current;
    rowDraggedRef.current = false;
    return was;
  };

  // What the list shows: the mirrored order normally, the in-progress drop
  // position while dragging. Rows keep `key={t.id}`, so nothing remounts.
  const view = useMemo(() => {
    if (!rowDrag) return terminals;
    const from = terminals.findIndex((t) => t.id === rowDrag.id);
    if (from < 0 || from === rowDrag.to) return terminals;
    const next = terminals.slice();
    next.splice(rowDrag.to, 0, next.splice(from, 1)[0]);
    return next;
  }, [terminals, rowDrag]);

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
      className={cn(
        "border-b border-border px-2 pb-2 pt-1.5 transition-colors",
        dragOver && "bg-accent/40",
      )}
    >
      {/* No extra side padding: the section's px-2 already lines the arrow up
          with the terminal rows below it. */}
      <div className="flex items-center justify-between pb-1">
        <button
          type="button"
          onClick={toggleCollapsed}
          title={collapsed ? "Expand terminals" : "Collapse terminals"}
          aria-expanded={!collapsed}
          className={cn(
            "flex min-w-0 items-center gap-1 rounded text-left text-xs font-medium transition-colors hover:text-foreground",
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
          className="flex flex-col gap-1"
        >
          {view.map((t) => (
            <TerminalRow
              key={t.id}
              term={t}
              selected={t.id === selected}
              dragging={rowDrag?.id === t.id}
              consumeDrag={consumeRowDrag}
            />
          ))}
        </div>
      )}
    </div>
  );
}
