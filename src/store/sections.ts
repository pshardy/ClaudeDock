// The panel's two top-level sections, Terminals and Sessions: which ones the
// user folded shut, and the order they are shown in.
//
// This is view state, like the repo-group folds in `@/store/groups`, so it lives
// in localStorage and never reaches the backend. The webview keeps localStorage
// in the app's data folder, so both survive a restart. Folding a section hides
// its rows but keeps its header, so the Terminals [+] button and the Sessions
// "needs you" count stay visible while the section is closed.
//
// The order changes when the user drags a section header (`startSectionDrag`)
// or presses Alt+Up/Down on it (`moveSection`). While a drag runs, `preview`
// holds the order on screen; the saved `order` changes only on release.

import { create } from "zustand";

const KEY = "claudedock.collapsedSections";
const ORDER_KEY = "claudedock.sectionOrder";

/** The panel sections that can fold and move. */
export type SectionKey = "terminals" | "sessions";

const ALL: SectionKey[] = ["terminals", "sessions"];

function isSectionKey(k: unknown): k is SectionKey {
  return k === "terminals" || k === "sessions";
}

type Collapsed = Partial<Record<SectionKey, true>>;

function readJson(key: string): unknown {
  try {
    const raw = window.localStorage.getItem(key);
    return raw ? JSON.parse(raw) : null;
  } catch {
    // A private-mode or wiped store reads as "nothing saved".
    return null;
  }
}

function writeJson(key: string, value: unknown) {
  try {
    window.localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // Failing to persist view state must not break the panel.
  }
}

function load(): Collapsed {
  const parsed = readJson(KEY);
  if (!Array.isArray(parsed)) return {};
  const out: Collapsed = {};
  for (const k of parsed as unknown[]) {
    if (isSectionKey(k)) out[k] = true;
  }
  return out;
}

/** The saved order. Unknown and repeated keys are dropped, and a section the
 *  saved list lacks is appended in its default place, so a stale or damaged
 *  entry can never hide a section. */
function loadOrder(): SectionKey[] {
  const parsed = readJson(ORDER_KEY);
  const out: SectionKey[] = [];
  if (Array.isArray(parsed)) {
    for (const k of parsed as unknown[]) {
      if (isSectionKey(k) && !out.includes(k)) out.push(k);
    }
  }
  for (const k of ALL) {
    if (!out.includes(k)) out.push(k);
  }
  return out;
}

interface SectionState {
  collapsed: Collapsed;
  /** The saved top-to-bottom order. */
  order: SectionKey[];
  /** The order on screen while a header drag runs, or null. */
  preview: SectionKey[] | null;
  /** The section whose header is being dragged, or null. */
  dragging: SectionKey | null;
  toggle: (key: SectionKey) => void;
  setOrder: (order: SectionKey[]) => void;
}

export const useSections = create<SectionState>((set) => ({
  collapsed: load(),
  order: loadOrder(),
  preview: null,
  dragging: null,
  toggle: (key) =>
    set((s) => {
      const next = { ...s.collapsed };
      if (next[key]) delete next[key];
      else next[key] = true;
      writeJson(KEY, Object.keys(next));
      return { collapsed: next };
    }),
  setOrder: (order) => {
    writeJson(ORDER_KEY, order);
    set({ order });
  },
}));

/** `order` with `key` moved to index `to`. */
function moveTo(order: SectionKey[], key: SectionKey, to: number): SectionKey[] {
  const rest = order.filter((k) => k !== key);
  rest.splice(Math.max(0, Math.min(to, rest.length)), 0, key);
  return rest;
}

/** Alt+Up/Down on a section header: move that section `delta` places.
 *
 *  The move remounts the Terminals section (see App), so its header loses
 *  focus. On the next frame, after React has rendered the new order, focus
 *  goes back to the header marked `data-section-header={key}`, but only when
 *  it fell to the body. */
export function moveSection(key: SectionKey, delta: number) {
  const { order, setOrder } = useSections.getState();
  const from = order.indexOf(key);
  const to = from + delta;
  if (from < 0 || to < 0 || to >= order.length) return;
  setOrder(moveTo(order, key, to));
  requestAnimationFrame(() => {
    const active = document.activeElement;
    if (active != null && active !== document.body) return;
    document
      .querySelector<HTMLElement>(`[data-section-header="${key}"]`)
      ?.focus();
  });
}

/** How far (px) the pointer must travel before a header press becomes a drag.
 *  A shorter press stays a click, which folds the section. */
const DRAG_THRESHOLD = 8;

/** How far (px) into another section the pointer must reach before the
 *  dragged section moves past it. Half the section's height when that is
 *  smaller, so a short folded section still swaps. A fixed depth matters
 *  because the Sessions section fills the rest of the panel, and its midpoint
 *  can be far below the window's visible content. */
const SWAP_DEPTH = 48;

/** Begin a possible drag of a section header. Call it from the header's
 *  `onPointerDown`; each section's root element must carry
 *  `data-section={key}` so the drag can measure it.
 *
 *  The drag takes pointer capture on `document.body`, not on the header,
 *  because swapping the sections remounts the Terminals header (see App), and
 *  capture on a removed node is lost. Because the release then lands on the
 *  body, the browser sends no click to the header, so a drag never also folds
 *  it. */
export function startSectionDrag(
  key: SectionKey,
  e: { button: number; pointerId: number; clientY: number },
) {
  if (e.button !== 0) return;
  const pointerId = e.pointerId;
  const startY = e.clientY;
  let dragged = false;
  // Trigger lines of the other sections, measured once when the drag starts.
  // Measuring the live preview would flip the order back and forth, because
  // the sections differ in height.
  let lines: { key: SectionKey; y: number }[] = [];

  const finish = (commit: boolean) => {
    window.removeEventListener("pointermove", onMove);
    window.removeEventListener("pointerup", onUp);
    window.removeEventListener("pointercancel", onCancel);
    window.removeEventListener("blur", onCancel);
    if (!dragged) return;
    try {
      document.body.releasePointerCapture(pointerId);
    } catch {
      // capture may already be gone; nothing to release
    }
    const { preview, order, setOrder } = useSections.getState();
    useSections.setState({ preview: null, dragging: null });
    if (commit && preview && preview.join() !== order.join()) setOrder(preview);
  };

  const onMove = (ev: PointerEvent) => {
    if (ev.pointerId !== pointerId) return;
    // The button came up somewhere we never heard about.
    if (ev.buttons === 0) {
      finish(false);
      return;
    }
    if (!dragged) {
      if (Math.abs(ev.clientY - startY) < DRAG_THRESHOLD) return;
      dragged = true;
      lines = Array.from(document.querySelectorAll<HTMLElement>("[data-section]"))
        .filter((el) => el.dataset.section !== key)
        .map((el) => {
          const r = el.getBoundingClientRect();
          return {
            key: el.dataset.section as SectionKey,
            y: r.top + Math.min(r.height / 2, SWAP_DEPTH),
          };
        });
      try {
        document.body.setPointerCapture(pointerId);
      } catch {
        // Without capture the drag still works inside the window.
      }
      useSections.setState({ dragging: key });
    }
    const { order, preview } = useSections.getState();
    const others = order.filter((k) => k !== key);
    const to = others.filter((k) => {
      const line = lines.find((l) => l.key === k);
      return line != null && ev.clientY > line.y;
    }).length;
    const next = moveTo(order, key, to);
    // Most pointer moves keep the same order; only a change re-renders.
    if (preview?.join() !== next.join()) useSections.setState({ preview: next });
  };

  const onUp = (ev: PointerEvent) => {
    if (ev.pointerId === pointerId) finish(true);
  };
  const onCancel = () => finish(false);

  window.addEventListener("pointermove", onMove);
  window.addEventListener("pointerup", onUp);
  window.addEventListener("pointercancel", onCancel);
  window.addEventListener("blur", onCancel);
}
