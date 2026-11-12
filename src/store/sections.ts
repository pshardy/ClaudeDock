// Which of the panel's two top-level sections, Terminals and Sessions, the user
// folded shut.
//
// This is view state, like the repo-group folds in `@/store/groups`, so it lives
// in localStorage and never reaches the backend. Folding a section hides its
// rows but keeps its header, so the Terminals [+] button and the Sessions
// "needs you" count stay visible while the section is closed.

import { create } from "zustand";

const KEY = "claudedock.collapsedSections";

/** The panel sections that can fold. */
export type SectionKey = "terminals" | "sessions";

type Collapsed = Partial<Record<SectionKey, true>>;

function load(): Collapsed {
  try {
    const raw = window.localStorage.getItem(KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : null;
    if (!Array.isArray(parsed)) return {};
    const out: Collapsed = {};
    for (const k of parsed as unknown[]) {
      if (k === "terminals" || k === "sessions") out[k] = true;
    }
    return out;
  } catch {
    // A private-mode or wiped store reads as "nothing folded".
    return {};
  }
}

interface SectionState {
  collapsed: Collapsed;
  toggle: (key: SectionKey) => void;
}

export const useSections = create<SectionState>((set) => ({
  collapsed: load(),
  toggle: (key) =>
    set((s) => {
      const next = { ...s.collapsed };
      if (next[key]) delete next[key];
      else next[key] = true;
      try {
        window.localStorage.setItem(KEY, JSON.stringify(Object.keys(next)));
      } catch {
        // Failing to persist a fold must not break the panel.
      }
      return { collapsed: next };
    }),
}));
