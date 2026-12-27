// Stops all animations in the panel while nobody can be looking at it.
// `win::unseen` says when and why. The class `unseen` does it, in index.css.

import { useEffect } from "react";
import { listen } from "@tauri-apps/api/event";
import { seedWithRetry } from "@/lib/seed";

export function useUnseen() {
  useEffect(() => {
    let told = false;
    const set = (unseen: boolean) => document.documentElement.classList.toggle("unseen", unseen);
    const pending = listen<boolean>("panel-unseen", (e) => {
      told = true;
      set(e.payload);
    });
    const stopSeed = seedWithRetry<boolean>("panel_unseen", (unseen) => {
      if (!told) set(unseen);
    });
    return () => {
      stopSeed();
      void pending.then((unlisten) => unlisten());
    };
  }, []);
}
