// The PCs whose docks this one connects to, with their terminals. The backend
// sends the whole list on every change (`remote-update`). It is empty when no
// other PC is set up.

import { useEffect } from "react";
import { listen } from "@tauri-apps/api/event";
import { create } from "zustand";
import { seedWithRetry } from "@/lib/seed";
import type { RemotePcView } from "@/types";

interface RemoteState {
  pcs: RemotePcView[];
  ready: boolean;
  setPcs: (pcs: RemotePcView[]) => void;
}

export const useRemote = create<RemoteState>((set) => ({
  pcs: [],
  ready: false,
  setPcs: (pcs) => set({ pcs, ready: true }),
}));

/** Keeps the store up to date. Call it once in each window that uses it. */
export function useRemoteSync() {
  useEffect(() => {
    const { setPcs } = useRemote.getState();
    const pending = listen<RemotePcView[]>("remote-update", (e) => setPcs(e.payload));
    const stopSeed = seedWithRetry<RemotePcView[]>("remote_list", (pcs) => {
      if (!useRemote.getState().ready) setPcs(pcs);
    });
    return () => {
      stopSeed();
      void pending.then((unlisten) => unlisten());
    };
  }, []);
}
