// Zustand mirror of the backend's terminal set + selection. Same wholesale-
// replace philosophy as the sessions store: the backend emits the entire
// payload on every change (`terminals-update`), and both webviews — the panel
// and the terminal viewport — subscribe to the same stream, so selection state
// has exactly one owner (Rust) and survives webview reloads.

import { create } from "zustand";
import type { TermInfo, TerminalsPayload } from "@/types";

interface TerminalsState {
  terminals: TermInfo[];
  /** Terminal currently shown in the viewport window, or null (hidden). A
   *  terminal on another PC is named by its `RemoteTerm.key`. */
  selected: string | null;
  /** The selected terminal's link flag, when it is on another PC. */
  remoteLinked: boolean;
  /** True once the first payload (event or `term_list` seed) has arrived. */
  ready: boolean;
  setPayload: (payload: TerminalsPayload) => void;
}

export const useTerminals = create<TerminalsState>((set) => ({
  terminals: [],
  selected: null,
  remoteLinked: true,
  ready: false,
  setPayload: ({ terminals, selected, remote_linked }) =>
    set({ terminals, selected, remoteLinked: remote_linked ?? true, ready: true }),
}));
