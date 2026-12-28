// Zustand store mirroring the backend's canonical app settings. The backend owns
// the source of truth and emits the full `AppSettings` on every change; this
// store just replaces its contents wholesale (same discipline as the sessions
// store). Shared by the main panel (SDK filter, pin), the terminal window (font,
// spacing, colors), and the Settings window (every control).

import { useEffect } from "react";
import { create } from "zustand";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { AppSettings } from "@/types";

interface SettingsState {
  /** Latest settings from the backend, or null until the first read/event. */
  settings: AppSettings | null;
  setSettings: (settings: AppSettings) => void;
}

export const useSettings = create<SettingsState>((set) => ({
  settings: null,
  setSettings: (settings) => set({ settings }),
}));

/** Subscribe to the backend's `settings-update` stream and seed once from
 *  `get_settings`. Same subscribe-then-seed ordering as the other streams in
 *  the app; safe to mount in every window that reads settings. */
export function useSettingsSync(): void {
  const setSettings = useSettings((s) => s.setSettings);
  useEffect(() => {
    const pending = listen<AppSettings>("settings-update", (e) => {
      setSettings(e.payload);
    });
    void invoke<AppSettings>("get_settings").then((s) => {
      if (useSettings.getState().settings == null) setSettings(s);
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, [setSettings]);
}

/** Apply a partial settings change: optimistically update this window's store,
 *  send ONLY the changed fields to the backend, then adopt the reconciled result
 *  (autostart may differ if the OS write failed). Sending just the patch — not a
 *  full object built from a possibly-stale snapshot — is what prevents one window
 *  from reverting a field another window just changed. The backend also
 *  broadcasts `settings-update` to the other windows. Reverts on failure. */
export async function updateSettings(patch: Partial<AppSettings>): Promise<void> {
  const current = useSettings.getState().settings;
  if (current) useSettings.getState().setSettings({ ...current, ...patch }); // optimistic
  try {
    const reconciled = await invoke<AppSettings>("set_settings", { patch });
    useSettings.getState().setSettings(reconciled);
  } catch {
    try {
      useSettings.getState().setSettings(await invoke<AppSettings>("get_settings"));
    } catch {
      // leave the optimistic value; next emit will correct it
    }
  }
}
