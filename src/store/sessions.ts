// Zustand store mirroring the backend's canonical session set. The backend emits
// the *entire* list every poll cycle and on every hook change, so the store just
// replaces its contents wholesale — there's no client-side merge to get wrong.

import { create } from "zustand";
import type { Session } from "@/types";

interface SessionState {
  /** Latest full session list from the backend. */
  sessions: Session[];
  /** True once the first `sessions-update` has arrived — distinguishes "still
   *  connecting" from "connected, zero sessions". */
  ready: boolean;
  /** True once a `sessions-update` event has arrived. The `get_sessions` seed
   *  sets `ready` but not this, because at startup it can return an empty
   *  list before the watcher's first poll. Code that deletes state for
   *  sessions that are gone must wait for this. */
  streamed: boolean;
  /** User-facing message from the last failed focus attempt (e.g. an elevated
   *  IDE we can't foreground), or null. App shows it as a transient banner. */
  focusError: string | null;
  /** Session id whose row should open its inline rename box, or null. The
   *  native context menu's "Rename" is the only item the backend can't finish
   *  on its own, so it emits `session-rename` and App parks the id here. The
   *  row that matches opens its box and clears this. */
  renameRequest: string | null;
  /** Replace the list. `fromEvent` is true for a `sessions-update` event and
   *  false for the `get_sessions` seed. */
  setSessions: (sessions: Session[], fromEvent?: boolean) => void;
  setFocusError: (message: string | null) => void;
  requestRename: (sessionId: string) => void;
  clearRename: () => void;
}

export const useSessions = create<SessionState>((set) => ({
  sessions: [],
  ready: false,
  streamed: false,
  focusError: null,
  renameRequest: null,
  setSessions: (sessions, fromEvent = false) =>
    set((s) => ({ sessions, ready: true, streamed: s.streamed || fromEvent })),
  setFocusError: (focusError) => set({ focusError }),
  requestRename: (sessionId) => set({ renameRequest: sessionId }),
  clearRename: () => set({ renameRequest: null }),
}));
