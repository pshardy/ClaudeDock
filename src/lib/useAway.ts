// Stops all animations in this window while nobody uses the PC. `win::idle` says
// why. The class `user-away` does it, in index.css.

import { useEffect } from "react";
import { listen } from "@tauri-apps/api/event";
import { seedWithRetry } from "@/lib/seed";

export function useAway() {
  useEffect(() => {
    let told = false;
    const set = (away: boolean) => document.documentElement.classList.toggle("user-away", away);
    const pending = listen<boolean>("user-away", (e) => {
      told = true;
      set(e.payload);
    });
    const stopSeed = seedWithRetry<boolean>("user_away", (away) => {
      if (!told) set(away);
    });
    return () => {
      stopSeed();
      void pending.then((unlisten) => unlisten());
    };
  }, []);
}
