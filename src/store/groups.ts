// What the user has done to the repo groups in the session list and in the
// Terminals section: which ones are folded shut, and which ones they renamed.
//
// Names are shared between the two sections: both key on the lowercased repo
// path, so renaming a repo heading renames it in both. Folds are kept apart,
// because folding a repo's sessions says nothing about its terminals.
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
// the count of sessions waiting on you (see SessionList), and the tray lens
// turns amber for them regardless.

import { create } from "zustand";
import { projectKey } from "@/lib/grouping";
import { useSessionOrder } from "@/store/sessionOrder";

const COLLAPSED_KEY = "claudedock.collapsedGroups";
const TERM_COLLAPSED_KEY = "claudedock.collapsedTermGroups";
const NAMES_KEY = "claudedock.groupNames";
const PROJECTS_KEY = "claudedock.projectFolders";

/** Group keys the user folded. A `Record` (not a `Set`) so it round-trips
 *  through JSON without a converter. */
type Collapsed = Record<string, true>;

/** Group key → the name the user gave that heading. */
type Names = Record<string, string>;

function loadCollapsed(key: string): Collapsed {
  const parsed = read(key);
  if (!Array.isArray(parsed)) return {};
  const out: Collapsed = {};
  for (const k of parsed) {
    if (typeof k === "string") out[k] = true;
  }
  return out;
}

function loadNames(key: string): Names {
  const parsed = read(key);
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
  /** Session groups the user folded. */
  collapsed: Collapsed;
  /** Terminal groups the user folded, kept apart from `collapsed`. */
  termCollapsed: Collapsed;
  names: Names;
  /** The folder on this PC of each project that also has sessions on another
   *  PC, by its lowercased name. See `buildGroups` in `@/lib/grouping`. */
  projects: Record<string, string>;
  /** Group key whose heading should open its inline rename box, or null. Same
   *  round trip the session rows use: the native menu can't put an input on the
   *  heading, so Rust emits `group-rename` and App parks the key here. */
  renameRequest: string | null;
  toggle: (key: string) => void;
  /** Fold or unfold one terminal group. */
  toggleTerm: (key: string) => void;
  /** Fold or unfold every key at once. */
  setAll: (keys: string[], collapsed: boolean) => void;
  /** Name a group, or clear the name with an empty string. */
  rename: (key: string, name: string) => void;
  /** Remember where projects are on this PC. */
  rememberProjects: (found: Record<string, string>) => void;
  requestRename: (key: string) => void;
  clearRename: () => void;
}

export const useGroups = create<GroupState>((set) => ({
  collapsed: loadCollapsed(COLLAPSED_KEY),
  termCollapsed: loadCollapsed(TERM_COLLAPSED_KEY),
  names: loadNames(NAMES_KEY),
  projects: loadNames(PROJECTS_KEY),
  renameRequest: null,
  toggle: (key) =>
    set((s) => {
      const next = { ...s.collapsed };
      if (next[key]) delete next[key];
      else next[key] = true;
      write(COLLAPSED_KEY, Object.keys(next));
      return { collapsed: next };
    }),
  toggleTerm: (key) =>
    set((s) => {
      const next = { ...s.termCollapsed };
      if (next[key]) delete next[key];
      else next[key] = true;
      write(TERM_COLLAPSED_KEY, Object.keys(next));
      return { termCollapsed: next };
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
  rememberProjects: (found) =>
    set((s) => {
      if (Object.entries(found).every(([k, v]) => s.projects[k] === v)) return s;
      const projects = { ...s.projects, ...found };
      const names = { ...s.names };
      const collapsed = { ...s.collapsed };
      for (const [project, path] of Object.entries(found)) {
        if (s.projects[project] === path) continue;
        // Until now the group had a key of its own. What the user did to it
        // goes along to the folder's key.
        const from = projectKey(project);
        const to = path.toLowerCase();
        if (names[from] && !names[to]) names[to] = names[from];
        if (collapsed[from]) collapsed[to] = true;
        delete names[from];
        delete collapsed[from];
        useSessionOrder.getState().moveGroupKey(from, to);
      }
      write(PROJECTS_KEY, projects);
      write(NAMES_KEY, names);
      write(COLLAPSED_KEY, Object.keys(collapsed));
      return { projects, names, collapsed };
    }),
  requestRename: (key) => set({ renameRequest: key }),
  clearRename: () => set({ renameRequest: null }),
}));
