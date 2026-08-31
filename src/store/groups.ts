// Which repo groups the user has folded shut in the session list.
//
// This is view state, not app state: it never leaves the panel window and the
// backend has no opinion about it. So it lives in localStorage rather than in
// the shared settings the backend owns. A group you fold stays folded across
// restarts, keyed by its repo path, which is stable across sessions coming and
// going.
//
// Folding never hides an attention signal — the collapsed header still carries
// the count of sessions waiting on you (see SessionList), and the tray badge
// counts them regardless.

import { create } from "zustand";

const KEY = "claudedock.collapsedGroups";

/** Group keys the user folded. A `Record` (not a `Set`) so it round-trips
 *  through JSON without a converter. */
type Collapsed = Record<string, true>;

function load(): Collapsed {
  try {
    const raw = window.localStorage.getItem(KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return {};
    const out: Collapsed = {};
    for (const k of parsed) {
      if (typeof k === "string") out[k] = true;
    }
    return out;
  } catch {
    // A private-mode or wiped store reads as "nothing folded", which is the
    // right default anyway.
    return {};
  }
}

function save(collapsed: Collapsed) {
  try {
    window.localStorage.setItem(KEY, JSON.stringify(Object.keys(collapsed)));
  } catch {
    // Fold state is a convenience; failing to persist it must not break the list.
  }
}

interface GroupState {
  collapsed: Collapsed;
  toggle: (key: string) => void;
  /** Fold or unfold every key at once — the header's expand/collapse-all. */
  setAll: (keys: string[], collapsed: boolean) => void;
}

export const useGroups = create<GroupState>((set) => ({
  collapsed: load(),
  toggle: (key) =>
    set((s) => {
      const next = { ...s.collapsed };
      if (next[key]) delete next[key];
      else next[key] = true;
      save(next);
      return { collapsed: next };
    }),
  setAll: (keys, collapsed) =>
    set((s) => {
      const next = { ...s.collapsed };
      for (const k of keys) {
        if (collapsed) next[k] = true;
        else delete next[k];
      }
      save(next);
      return { collapsed: next };
    }),
}));
