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
import type { Job, OwnJobs, RemotePcView } from "@/types";
import { invoke } from "@tauri-apps/api/core";

/** Stands for this PC in `filter`. It is no valid id of another PC. */
export const THIS_PC = "";

interface RemoteState {
  pcs: RemotePcView[];
  /** This PC's jobs. */
  jobs: Job[];
  /** Whether a tool has a job file on this PC, also while it has no jobs. */
  hasJobTool: boolean;
  /** The PC whose details are open, or null. They close when the panel reloads,
   *  because open details keep that PC measuring. */
  open: string | null;
  ready: boolean;
  /** This PC's name. */
  thisPc: string;
  /** The id of the PC that the session list shows, or null for all of them. */
  filter: string | null;
  setPcs: (pcs: RemotePcView[]) => void;
  /** Filters by a PC, or turns the filter off when it is already on for it. */
  toggleFilter: (id: string) => void;
  clearFilter: () => void;
  setOpen: (id: string | null) => void;
}

export const useRemote = create<RemoteState>((set) => ({
  pcs: [],
  jobs: [],
  hasJobTool: false,
  open: null,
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
      open: s.open === THIS_PC || pcs.some((p) => p.id === s.open) ? s.open : null,
    })),
  toggleFilter: (id) => set((s) => ({ filter: s.filter === id ? null : id })),
  clearFilter: () => set({ filter: null }),
  setOpen: (open) => set({ open }),
}));

/** Opens a PC's details when the user clicked a notification about it. Only for
 *  the panel: the first window that asks for the PC takes it. */
export function useOpenAskedPc() {
  useEffect(() => {
    const open = () =>
      void invoke<string | null>("pc_to_open")
        .then((pc) => pc != null && useRemote.setState({ open: pc }))
        .catch(() => {});
    const pending = listen("pc-open", open);
    // The click may have started the dock, before this window was ready.
    open();
    return () => void pending.then((unlisten) => unlisten());
  }, []);
}

/** Keeps the store up to date. Call it once in each window that uses it. */
export function useRemoteSync() {
  useEffect(() => {
    const { setPcs } = useRemote.getState();
    const setOwn = (own: OwnJobs) =>
      useRemote.setState({ jobs: own.jobs, hasJobTool: own.has_tool });
    const pending = listen<RemotePcView[]>("remote-update", (e) => setPcs(e.payload));
    const stopSeed = seedWithRetry<RemotePcView[]>("remote_list", (pcs) => {
      if (!useRemote.getState().ready) setPcs(pcs);
    });
    const stopName = seedWithRetry<string>("remote_this_pc", (thisPc) =>
      useRemote.setState({ thisPc }),
    );
    const pendingJobs = listen<OwnJobs>("jobs-update", (e) => setOwn(e.payload));
    const stopJobs = seedWithRetry<OwnJobs>("job_list", setOwn);
    return () => {
      stopSeed();
      stopName();
      stopJobs();
      for (const p of [pending, pendingJobs]) void p.then((unlisten) => unlisten());
    };
  }, []);
}
