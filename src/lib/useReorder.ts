// Drag-to-reorder for a list of repo groups, shared by the Terminals section
// and the session list (when the "Session order" setting is "manual").
//
// A row can be dragged up and down inside its group, and a heading can be
// dragged to move its whole group. Alt+Up/Down does the same from the
// keyboard through `moveRow` and `moveGroup`. A row never leaves its group,
// because the group is the row's repo.
//
// The list marks its parts with data attributes, and the hook finds them from
// the pointer target:
//   - `data-reorder-block={groupKey}` on the element that holds a group's
//     heading and rows;
//   - `data-reorder-group={groupKey}` on the heading (GroupHeading's `dragKey`);
//   - `data-reorder-item={id}` on each row.
//
// The gestures are built from pointer events, not HTML5 drag events. Tauri's
// native file-drop channel is on, and WebView2 swallows dragstart, dragover and
// drop while it is. All handlers live on the list container, not on the rows.
// Pointer capture has to be taken on an element that stays put: the preview
// moves the dragged row's DOM node, and moving a node releases its capture,
// which would strand the drag after the first swap.

import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { moveItem } from "@/lib/grouping";

/** How far (px) the pointer must travel vertically with the button held
 *  before a press becomes a drag instead of a click. */
export const DRAG_THRESHOLD = 8;

/** A press on a row or a heading that may become a reorder drag. `from` is
 *  the item's index among the items it can move among: its group's rows for a
 *  row, all groups for a heading. */
type Press =
  | { kind: "row"; id: string; groupKey: string; y: number; from: number }
  | { kind: "group"; key: string; y: number; from: number };

/** A reorder in progress or about to be committed: the item moves to index
 *  `to`, counted the way `Press.from` is. The item is named by id or key, not
 *  by its old index, because an item can disappear while a drag runs and shift
 *  every index after it. */
export type Drag =
  | { kind: "row"; id: string; groupKey: string; to: number }
  | { kind: "group"; key: string; to: number };

export interface ReorderSpec<G extends { key: string }, T> {
  /** The groups in their current order, rows included. */
  groups: G[];
  /** A group's rows, in their current order. */
  itemsOf: (group: G) => T[];
  idOf: (item: T) => string;
  /** A copy of `group` holding `items` as its rows. */
  withItems: (group: G, items: T[]) => G;
  /** Called with the whole new order once a move is final: on release after a
   *  drag, or at once for Alt+Up/Down. Not called when nothing moved. */
  commit: (next: G[]) => void;
  /** False turns every gesture off. Default true. */
  enabled?: boolean;
}

export function useReorder<G extends { key: string }, T>(spec: ReorderSpec<G, T>) {
  const { groups, itemsOf, idOf, withItems, commit, enabled = true } = spec;

  /** `groups` with `drag` applied, or `groups` itself when the move changes
   *  nothing or the item is gone. */
  const preview = (drag: Drag): G[] => {
    if (drag.kind === "group") {
      const from = groups.findIndex((g) => g.key === drag.key);
      return from < 0 || from === drag.to ? groups : moveItem(groups, from, drag.to);
    }
    const g = groups.find((x) => x.key === drag.groupKey);
    const from = g ? itemsOf(g).findIndex((t) => idOf(t) === drag.id) : -1;
    if (!g || from < 0 || from === drag.to) return groups;
    return groups.map((x) => (x === g ? withItems(x, moveItem(itemsOf(x), from, drag.to)) : x));
  };

  const listRef = useRef<HTMLDivElement>(null);
  const pressRef = useRef<Press | null>(null);
  const draggedRef = useRef(false);
  // Drop slots measured when the drag starts (see `measureSlots`).
  const slotsRef = useRef<number[]>([]);
  // Live drop target while a drag runs; drives the preview order.
  const [drag, setDrag] = useState<Drag | null>(null);

  /** The list's top edge on screen now. Slots are kept relative to it, so a
   *  list that scrolls during the drag still drops where the pointer is. */
  const listTop = () => listRef.current?.getBoundingClientRect().top ?? 0;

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
        ? `[data-reorder-block="${CSS.escape(press.groupKey)}"] [data-reorder-item]`
        : "[data-reorder-block]";
    const top = list.getBoundingClientRect().top;
    return Array.from(list.querySelectorAll<HTMLElement>(selector)).map((el) => {
      const r = el.getBoundingClientRect();
      return r.top + r.height / 2 - top;
    });
  };

  /** The index the dragged item lands at, counted in the list without it:
   *  how many of the other items have their midpoint above the pointer. */
  const slotAt = (clientY: number, from: number) => {
    const y = clientY - listTop();
    return slotsRef.current.filter((mid, i) => i !== from && mid < y).length;
  };

  const onPointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    // Clear first, unconditionally: a drag that ended away from its row gets no
    // click to consume the flag, and a stale one would eat the next real click.
    draggedRef.current = false;
    if (!enabled || e.button !== 0) return;
    const target = e.target as HTMLElement;
    const heading = target.closest<HTMLElement>("[data-reorder-group]");
    if (heading) {
      const key = heading.dataset.reorderGroup!;
      pressRef.current = {
        kind: "group",
        key,
        y: e.clientY,
        from: groups.findIndex((g) => g.key === key),
      };
      return;
    }
    const row = target.closest<HTMLElement>("[data-reorder-item]");
    if (!row) return;
    // Buttons and the rename input inside a row own their own gestures.
    if (target.closest("button, input")) return;
    const id = row.dataset.reorderItem!;
    const group = groups.find((g) => itemsOf(g).some((t) => idOf(t) === id));
    if (!group) return;
    pressRef.current = {
      kind: "row",
      id,
      groupKey: group.key,
      y: e.clientY,
      from: itemsOf(group).findIndex((t) => idOf(t) === id),
    };
  };

  const onPointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    const press = pressRef.current;
    if (!press) return;
    // A press released outside the list (before the threshold, so we never
    // captured) leaves the press behind. Drop it rather than letting the next
    // button-up hover start a phantom drag.
    if (e.buttons === 0) {
      pressRef.current = null;
      return;
    }
    if (!draggedRef.current) {
      if (Math.abs(e.clientY - press.y) < DRAG_THRESHOLD) return;
      draggedRef.current = true;
      slotsRef.current = measureSlots(press);
      e.currentTarget.setPointerCapture(e.pointerId);
    }
    const to = slotAt(e.clientY, press.from);
    // Only a new drop slot re-renders; most pointer moves stay in the same one.
    if (drag && drag.kind === press.kind && drag.to === to) return;
    setDrag(
      press.kind === "row"
        ? { kind: "row", id: press.id, groupKey: press.groupKey, to }
        : { kind: "group", key: press.key, to },
    );
  };

  const onPointerUp = (e: React.PointerEvent<HTMLDivElement>) => {
    const drop = drag;
    pressRef.current = null;
    setDrag(null);
    try {
      e.currentTarget.releasePointerCapture(e.pointerId);
    } catch {
      // capture may already be gone; nothing to release
    }
    if (!draggedRef.current) return;
    // The click the browser sends after this pointerup arrives in the same
    // task, and `onClickCapture` swallows it. Clearing the flag on the next
    // task covers a release that produces no click, so a stale flag can never
    // swallow a later keyboard Enter.
    setTimeout(() => {
      draggedRef.current = false;
    }, 0);
    if (!drop) return;
    const next = preview(drop);
    if (next !== groups) commit(next);
  };

  /** The gesture was taken away (a system gesture, the window losing the
   *  pointer). Abandon the drag; the rows snap back to the committed order. */
  const onPointerCancel = () => {
    pressRef.current = null;
    draggedRef.current = false;
    setDrag(null);
  };

  /** Swallow the click that ends a drag, so it neither activates a row nor
   *  folds a group. It runs in the capture phase on the container because the
   *  container holds pointer capture: the click usually targets the container
   *  itself and never reaches the row or the heading. */
  const onClickCapture = (e: React.MouseEvent<HTMLDivElement>) => {
    if (!draggedRef.current) return;
    draggedRef.current = false;
    e.stopPropagation();
    e.preventDefault();
  };

  // Keyboard moves. Moving an item down makes React move its DOM node, and the
  // webview drops focus from a node that is moved. The moved element is kept
  // here, and the effect below gives focus back once the new order renders.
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
    if (!enabled) return;
    const g = groups.find((x) => x.key === groupKey);
    const from = g ? itemsOf(g).findIndex((t) => idOf(t) === id) : -1;
    if (!g || from < 0) return;
    const to = from + delta;
    if (to < 0 || to >= itemsOf(g).length) return;
    rememberFocus();
    commit(preview({ kind: "row", id, groupKey, to }));
  };

  /** Alt+Up/Down on a heading: move the whole group `delta` places. */
  const moveGroup = (key: string, delta: number) => {
    if (!enabled) return;
    const from = groups.findIndex((g) => g.key === key);
    const to = from + delta;
    if (from < 0 || to < 0 || to >= groups.length) return;
    rememberFocus();
    commit(preview({ kind: "group", key, to }));
  };

  // What the list shows: the committed order normally, the in-progress drop
  // position while dragging. Rows and blocks keep their keys, so nothing
  // remounts. `preview` reads only `groups` and accessors that never change
  // what they return, so `groups` and `drag` are the whole dependency list.
  const view = useMemo(() => (drag ? preview(drag) : groups), [groups, drag]);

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

  return {
    /** The list's ref and handlers. Spread them on the element that holds
     *  every group block. */
    listProps: {
      ref: listRef,
      onPointerDown,
      onPointerMove,
      onPointerUp,
      onPointerCancel,
      onClickCapture,
    },
    /** The groups to render: `groups`, or the drop preview during a drag. */
    view,
    /** The drag in progress, or null. */
    drag,
    moveRow,
    moveGroup,
  };
}
