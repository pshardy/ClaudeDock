// Zustand store mirroring the plans currently waiting on the user.
//
// Same discipline as the other stores: Rust owns the list, emits the whole
// payload on every change, and this replaces its contents wholesale. There is no
// client-side merge, and no optimistic update — a plan disappears from the list
// only when the backend says the session has moved past it.

import { create } from "zustand";
import type { PlanInfo } from "@/types";

interface PlanState {
  plans: PlanInfo[];
  /** True once the first payload has landed, so the window can tell "no plans"
   *  apart from "not connected yet". */
  ready: boolean;
  setPlans: (plans: PlanInfo[]) => void;
}

export const usePlans = create<PlanState>((set) => ({
  plans: [],
  ready: false,
  setPlans: (plans) => set({ plans, ready: true }),
}));
