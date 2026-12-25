// Zustand mirror of the backend's back/forward history: only the entry each
// direction leads to. The backend sends the whole payload on every change
// (`nav-update`), and the store replaces it unless a newer one already arrived.

import { create } from "zustand";
import type { NavState } from "@/types";

interface NavStore extends NavState {
  /** True once the first payload (event or `nav_state` seed) has arrived. */
  ready: boolean;
  setNav: (nav: NavState) => void;
}

export const useNav = create<NavStore>((set) => ({
  back: null,
  forward: null,
  ready: false,
  seq: 0,
  setNav: ({ back, forward, seq }) =>
    set((s) => (s.ready && seq < s.seq ? s : { back, forward, seq, ready: true })),
}));
