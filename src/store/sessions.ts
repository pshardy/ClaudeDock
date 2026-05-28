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
  setSessions: (sessions: Session[]) => void;
}

export const useSessions = create<SessionState>((set) => ({
  sessions: [],
  ready: false,
  setSessions: (sessions) => set({ sessions, ready: true }),
}));
