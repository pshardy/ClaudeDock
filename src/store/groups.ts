// What the user has done to the repo groups in the session list: which ones are
// folded shut, and which ones they renamed.
//
// Both are view state, not app state. They never leave the panel window and the
// backend has no opinion about either, so they live in localStorage rather than
// in the settings the backend owns. Each is keyed by the group's repo path,
// which stays the same as sessions come and go, so a fold or a name survives a
// restart. The native group menu is built in Rust, so it is handed the current
// name as a parameter (see `commands::group_menu`) rather than reading it here.
//
// Renaming a GROUP is not renaming its sessions. The heading takes the new name
// and the rows keep their own, because sessions in one repo need to stay
// tellable apart — giving them all one name would destroy exactly that.
//
// Folding never hides an attention signal — the collapsed heading still carries
// the count of sessions waiting on you (see SessionList), and the tray badge
// counts them regardless.

import { create } from "zustand";

const COLLAPSED_KEY = "claudedock.collapsedGroups";
const NAMES_KEY = "claudedock.groupNames";

/** Group keys the user folded. A `Record` (not a `Set`) so it round-trips
 *  through JSON without a converter. */
type Collapsed = Record<string, true>;

/** Group key → the name the user gave that heading. */
type Names = Record<string, string>;

function loadCollapsed(): Collapsed {
  const parsed = read(COLLAPSED_KEY);
  if (!Array.isArray(parsed)) return {};
  const out: Collapsed = {};
  for (const k of parsed) {
    if (typeof k === "string") out[k] = true;
  }
  return out;
}

function loadNames(): Names {
  const parsed = read(NAMES_KEY);
  if (parsed == null || typeof parsed !== "object" || Array.isArray(parsed)) {
    return {};
  }
  const out: Names = {};
  for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
    if (typeof v === "string" && v.trim()) out[k] = v;
  }
  return out;
}

function read(key: string): unknown {
  try {
    const raw = window.localStorage.getItem(key);
    return raw ? JSON.parse(raw) : null;
  } catch {
    // A private-mode or wiped store reads as "nothing saved", which is the right
    // default anyway.
    return null;
  }
}

function write(key: string, value: unknown) {
  try {
    window.localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // Both of these are conveniences; failing to persist one must not break the
    // list.
  }
}

interface GroupState {
  collapsed: Collapsed;
  names: Names;
  /** Group key whose heading should open its inline rename box, or null. Same
   *  round trip the session rows use: the native menu can't put an input on the
   *  heading, so Rust emits `group-rename` and App parks the key here. */
  renameRequest: string | null;
  toggle: (key: string) => void;
  /** Fold or unfold every key at once. */
  setAll: (keys: string[], collapsed: boolean) => void;
  /** Name a group, or clear the name with an empty string. */
  rename: (key: string, name: string) => void;
  requestRename: (key: string) => void;
  clearRename: () => void;
}

export const useGroups = create<GroupState>((set) => ({
  collapsed: loadCollapsed(),
  names: loadNames(),
  renameRequest: null,
  toggle: (key) =>
    set((s) => {
      const next = { ...s.collapsed };
      if (next[key]) delete next[key];
      else next[key] = true;
      write(COLLAPSED_KEY, Object.keys(next));
      return { collapsed: next };
    }),
  setAll: (keys, collapsed) =>
    set((s) => {
      const next = { ...s.collapsed };
      for (const k of keys) {
        if (collapsed) next[k] = true;
        else delete next[k];
      }
      write(COLLAPSED_KEY, Object.keys(next));
      return { collapsed: next };
    }),
  rename: (key, name) =>
    set((s) => {
      const next = { ...s.names };
      const trimmed = name.trim();
      if (trimmed) next[key] = trimmed;
      else delete next[key];
      write(NAMES_KEY, next);
      return { names: next };
    }),
  requestRename: (key) => set({ renameRequest: key }),
  clearRename: () => set({ renameRequest: null }),
}));
