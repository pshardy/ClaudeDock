// The PCs whose docks this one connects to, with their sessions and terminals.
// The backend sends the whole list on every change (`remote-update`). It is
// empty when no other PC is set up.
//
// The store also has the panel's filter by PC, which lasts until the panel
// reloads.

import { useEffect } from "react";
import { listen } from "@tauri-apps/api/event";
import { create } from "zustand";
import { seedWithRetry } from "@/lib/seed";
import type { RemotePcView } from "@/types";

/** Stands for this PC in `filter`. It is no valid id of another PC. */
export const THIS_PC = "";

interface RemoteState {
  pcs: RemotePcView[];
  ready: boolean;
  /** This PC's name. */
  thisPc: string;
  /** The id of the PC that the session list shows, or null for all of them. */
  filter: string | null;
  setPcs: (pcs: RemotePcView[]) => void;
  /** Filters by a PC, or turns the filter off when it is already on for it. */
  toggleFilter: (id: string) => void;
  clearFilter: () => void;
}

export const useRemote = create<RemoteState>((set) => ({
  pcs: [],
  ready: false,
  thisPc: "This PC",
  filter: null,
  setPcs: (pcs) =>
    set((s) => ({
      pcs,
      ready: true,
      // A PC that is gone has no button left to turn its filter off.
      filter:
        pcs.length > 0 && (s.filter === THIS_PC || pcs.some((p) => p.id === s.filter))
          ? s.filter
          : null,
    })),
  toggleFilter: (id) => set((s) => ({ filter: s.filter === id ? null : id })),
  clearFilter: () => set({ filter: null }),
}));

/** Keeps the store up to date. Call it once in each window that uses it. */
export function useRemoteSync() {
  useEffect(() => {
    const { setPcs } = useRemote.getState();
    const pending = listen<RemotePcView[]>("remote-update", (e) => setPcs(e.payload));
    const stopSeed = seedWithRetry<RemotePcView[]>("remote_list", (pcs) => {
      if (!useRemote.getState().ready) setPcs(pcs);
    });
    const stopName = seedWithRetry<string>("remote_this_pc", (thisPc) =>
      useRemote.setState({ thisPc }),
    );
    return () => {
      stopSeed();
      stopName();
      void pending.then((unlisten) => unlisten());
    };
  }, []);
}
