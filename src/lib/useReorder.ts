// Drag-to-reorder for a list of repo groups, shared by the Terminals section
// and the session list (when the "Session order" setting is "manual").
//
// A row can be dragged up and down inside its group, and a heading can be
// dragged to move its whole group. Alt+Up/Down does the same from the
// keyboard through `moveRow` and `moveGroup`. A row never leaves its group,
// because the group is the row's repo.
//
// A group can also hold sub-groups, which `laneOf` describes: rows with the
// same non-null lane form one sub-group, and their rows sit together. A row in
// a sub-group moves only among the rows of that sub-group. Inside its group,
// a sub-group moves as one unit among the group's units, which are its
// sub-groups and its plain rows; a plain row moves the same way. Its heading
// is dragged, or moved with `moveSub`. Without `laneOf` every row is its own
// unit, so a row moves among all the rows of its group, as before sub-groups.
//
// The list marks its parts with data attributes, and the hook finds them from
// the pointer target:
//   - `data-reorder-block={groupKey}` on the element that holds a group's
//     heading and rows;
//   - `data-reorder-group={groupKey}` on the heading (GroupHeading's `dragKey`);
//   - `data-reorder-sub-block={laneKey}` on the element that holds a
//     sub-group's heading and rows;
//   - `data-reorder-sub={laneKey}` on a sub-group's heading;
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
 *  the item's index among the items it can move among: for a row in a
 *  sub-group, that sub-group's rows; for a plain row or a sub-group heading,
 *  its group's units; for a group heading, all groups. */
type Press =
  | { kind: "row"; id: string; groupKey: string; lane: string | null; y: number; from: number }
  | { kind: "sub"; key: string; groupKey: string; y: number; from: number }
  | { kind: "group"; key: string; y: number; from: number };

/** A reorder in progress or about to be committed: the item moves to index
 *  `to`, counted the way `Press.from` is. The item is named by id or key, not
 *  by its old index, because an item can disappear while a drag runs and shift
 *  every index after it. A row also carries the sub-group it was in when the
 *  move started, because `to` counts within that sub-group or among the
 *  group's units, and the move is dropped if a poll changed which. */
export type Drag =
  | { kind: "row"; id: string; groupKey: string; lane: string | null; to: number }
  | { kind: "sub"; key: string; groupKey: string; to: number }
  | { kind: "group"; key: string; to: number };

/** `items` split into units: each run of items with the same non-null lane is
 *  one unit, and every other item is a unit of its own. */
function unitsOf<T>(items: T[], laneOf: (item: T) => string | null): T[][] {
  const units: T[][] = [];
  let lane: string | null = null;
  for (const item of items) {
    const l = laneOf(item);
    if (l != null && l === lane) {
      units[units.length - 1].push(item);
    } else {
      units.push([item]);
    }
    lane = l;
  }
  return units;
}

export interface ReorderSpec<G extends { key: string }, T> {
  /** The groups in their current order, rows included. */
  groups: G[];
  /** A group's rows, in their current order. */
  itemsOf: (group: G) => T[];
  idOf: (item: T) => string;
  /** A copy of `group` holding `items` as its rows. */
  withItems: (group: G, items: T[]) => G;
  /** The sub-group a row belongs to, or null for a plain row. Rows of one
   *  sub-group must sit together in `itemsOf`. Leave it unset when the list
   *  has no sub-groups. */
  laneOf?: (item: T) => string | null;
  /** Called with the whole new order once a move is final: on release after a
   *  drag, or at once for Alt+Up/Down. Not called when nothing moved. */
  commit: (next: G[]) => void;
  /** False turns every gesture off. Default true. */
  enabled?: boolean;
}

const noLane = () => null;

/** How the pure move functions below read a list of groups. */
export interface OrderAccess<G extends { key: string }, T> {
  itemsOf: (group: G) => T[];
  idOf: (item: T) => string;
  withItems: (group: G, items: T[]) => G;
  laneOf: (item: T) => string | null;
}

/** Where row `id` sits in group `g`: its sub-group (null for a plain row), its
 *  index among what it moves among, and how many of those there are. Null when
 *  the row is not in `g`. */
export function rowPlace<G extends { key: string }, T>(
  a: OrderAccess<G, T>,
  g: G,
  id: string,
) {
  const items = a.itemsOf(g);
  const item = items.find((t) => a.idOf(t) === id);
  if (item === undefined) return null;
  const lane = a.laneOf(item);
  if (lane == null) {
    const units = unitsOf(items, a.laneOf);
    return {
      lane,
      from: units.findIndex((u) => u.some((t) => a.idOf(t) === id)),
      count: units.length,
    };
  }
  const laneItems = items.filter((t) => a.laneOf(t) === lane);
  return {
    lane,
    from: laneItems.findIndex((t) => a.idOf(t) === id),
    count: laneItems.length,
  };
}

/** The group holding sub-group `key`, its units, and the sub-group's index
 *  among them. Null when no group holds it. */
export function subPlace<G extends { key: string }, T>(
  a: OrderAccess<G, T>,
  groups: G[],
  key: string,
) {
  for (const g of groups) {
    const units = unitsOf(a.itemsOf(g), a.laneOf);
    const from = units.findIndex((u) => a.laneOf(u[0]) === key);
    if (from >= 0) return { group: g, units, from };
  }
  return null;
}

/** `groups` with `drag` applied, or `groups` itself when the move changes
 *  nothing or the item is gone. */
export function applyDrag<G extends { key: string }, T>(
  a: OrderAccess<G, T>,
  groups: G[],
  drag: Drag,
): G[] {
  if (drag.kind === "group") {
    const from = groups.findIndex((g) => g.key === drag.key);
    return from < 0 || from === drag.to ? groups : moveItem(groups, from, drag.to);
  }
  const replace = (g: G, items: T[]) =>
    groups.map((x) => (x === g ? a.withItems(x, items) : x));
  if (drag.kind === "sub") {
    const place = subPlace(a, groups, drag.key);
    if (!place || place.group.key !== drag.groupKey || place.from === drag.to) {
      return groups;
    }
    return replace(place.group, moveItem(place.units, place.from, drag.to).flat());
  }
  const g = groups.find((x) => x.key === drag.groupKey);
  const place = g ? rowPlace(a, g, drag.id) : null;
  if (!g || !place || place.from < 0 || place.from === drag.to) return groups;
  // The row joined or left a sub-group since the move started, so `to` counts
  // in a different list than `from` now does.
  if (place.lane !== drag.lane) return groups;
  const items = a.itemsOf(g);
  if (place.lane == null) {
    return replace(g, moveItem(unitsOf(items, a.laneOf), place.from, drag.to).flat());
  }
  // A row inside a sub-group: reorder that sub-group's rows and put them back
  // into the slots they came from, so nothing else moves.
  const slots = items.flatMap((t, i) => (a.laneOf(t) === place.lane ? [i] : []));
  const moved = moveItem(
    slots.map((i) => items[i]),
    place.from,
    drag.to,
  );
  const next = items.slice();
  slots.forEach((p, k) => {
    next[p] = moved[k];
  });
  return replace(g, next);
}

export function useReorder<G extends { key: string }, T>(spec: ReorderSpec<G, T>) {
  const { groups, itemsOf, idOf, withItems, commit, enabled = true, laneOf = noLane } = spec;
  const access: OrderAccess<G, T> = { itemsOf, idOf, withItems, laneOf };
  const preview = (drag: Drag) => applyDrag(access, groups, drag);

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
   *  rows of its sub-group for a row in one, its group's units for a plain row
   *  or a sub-group heading, every group block for a group heading. They are
   *  measured once, before the preview moves anything. Groups differ in
   *  height, so measuring the live preview would make the drop slot flip
   *  between two positions as the blocks swap under the pointer. */
  const measureSlots = (press: Press) => {
    const list = listRef.current;
    if (!list) return [];
    let els: HTMLElement[];
    if (press.kind === "group") {
      els = Array.from(list.querySelectorAll<HTMLElement>("[data-reorder-block]"));
    } else {
      const block = `[data-reorder-block="${CSS.escape(press.groupKey)}"]`;
      const lane = press.kind === "row" ? press.lane : null;
      if (lane != null) {
        els = Array.from(
          list.querySelectorAll<HTMLElement>(
            `${block} [data-reorder-sub-block="${CSS.escape(lane)}"] [data-reorder-item]`,
          ),
        );
      } else {
        // The group's units: its sub-group blocks, and the rows outside them.
        els = Array.from(
          list.querySelectorAll<HTMLElement>(
            `${block} [data-reorder-sub-block], ${block} [data-reorder-item]`,
          ),
        ).filter(
          (el) =>
            el.hasAttribute("data-reorder-sub-block") ||
            el.closest("[data-reorder-sub-block]") == null,
        );
      }
    }
    const top = list.getBoundingClientRect().top;
    return els.map((el) => {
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
    const subHeading = target.closest<HTMLElement>("[data-reorder-sub]");
    if (subHeading) {
      const key = subHeading.dataset.reorderSub!;
      const place = subPlace(access, groups, key);
      if (!place) return;
      pressRef.current = {
        kind: "sub",
        key,
        groupKey: place.group.key,
        y: e.clientY,
        from: place.from,
      };
      return;
    }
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
    const place = group ? rowPlace(access, group, id) : null;
    if (!group || !place) return;
    pressRef.current = {
      kind: "row",
      id,
      groupKey: group.key,
      lane: place.lane,
      y: e.clientY,
      from: place.from,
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
        ? { kind: "row", id: press.id, groupKey: press.groupKey, lane: press.lane, to }
        : press.kind === "sub"
          ? { kind: "sub", key: press.key, groupKey: press.groupKey, to }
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

  /** Alt+Up/Down on a row: move it `delta` places among what it moves among,
   *  which is its sub-group's rows, or its group's units for a plain row. */
  const moveRow = (groupKey: string, id: string, delta: number) => {
    if (!enabled) return;
    const g = groups.find((x) => x.key === groupKey);
    const place = g ? rowPlace(access, g, id) : null;
    if (!place || place.from < 0) return;
    const to = place.from + delta;
    if (to < 0 || to >= place.count) return;
    rememberFocus();
    commit(preview({ kind: "row", id, groupKey, lane: place.lane, to }));
  };

  /** Alt+Up/Down on a sub-group heading: move the sub-group `delta` places
   *  among its group's units. */
  const moveSub = (key: string, delta: number) => {
    if (!enabled) return;
    const place = subPlace(access, groups, key);
    if (!place) return;
    const to = place.from + delta;
    if (to < 0 || to >= place.units.length) return;
    rememberFocus();
    commit(preview({ kind: "sub", key, groupKey: place.group.key, to }));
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
    moveSub,
    moveGroup,
  };
}
