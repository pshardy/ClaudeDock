// Zustand store mirroring the backend's account-usage report. Like the session
// store, the backend pushes whole values (`usage-update`) and the store replaces
// wholesale; null until the first report (API-key setups never produce one).

import { create } from "zustand";
import type { UsageState } from "@/types";

interface UsageStore {
  usage: UsageState | null;
  setUsage: (usage: UsageState | null) => void;
}

export const useUsage = create<UsageStore>((set) => ({
  usage: null,
  setUsage: (usage) => set({ usage }),
}));
