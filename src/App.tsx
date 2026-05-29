// The tray panel. Subscribes once to the backend's `sessions-update` stream and
// mirrors it into the Zustand store; everything below renders from there.
//
// On first run it also asks the backend whether the Claude hooks still need
// installing (`hook_consent_state`); if so it surfaces the window and shows the
// consent dialog. Focus failures (e.g. an elevated IDE) arrive in the store as
// `focusError` and show as a transient banner.
//
// The window is frameless (a tray panel), so the header doubles as the drag
// handle (`data-tauri-drag-region`) and the ✕ button hides it back to the tray.

import { useEffect, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { SessionList } from "@/components/SessionList";
import { ConsentDialog } from "@/components/ConsentDialog";
import { useSessions } from "@/store/sessions";
import type { ConsentState, Session } from "@/types";

function App() {
  const setSessions = useSessions((s) => s.setSessions);
  const count = useSessions((s) => s.sessions.length);
  const ready = useSessions((s) => s.ready);
  const focusError = useSessions((s) => s.focusError);
  const setFocusError = useSessions((s) => s.setFocusError);

  const [consent, setConsent] = useState<ConsentState | null>(null);
  const [installing, setInstalling] = useState(false);
  const [installError, setInstallError] = useState<string | null>(null);

  useEffect(() => {
    // The backend emits the full canonical list on every change, so we just
    // replace the store contents each time.
    const pending = listen<Session[]>("sessions-update", (e) => {
      setSessions(e.payload);
    });
    // Seed immediately so the panel isn't blank until the next poll emit (~2.5s).
    // Subscribe first, then seed; skip the seed if a live event already arrived,
    // so a slow seed can't overwrite fresher data.
    void invoke<Session[]>("get_sessions").then((list) => {
      if (!useSessions.getState().ready) setSessions(list);
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, [setSessions]);

  useEffect(() => {
    // First-run hook consent. Only "needs_consent" prompts; "ok"/"skipped"/
    // "error" stay silent (the backend logs the latter). Surface the window so
    // the prompt is actually seen — the panel starts hidden in the tray.
    void invoke<ConsentState>("hook_consent_state")
      .then((state) => {
        if (state.status === "needs_consent") {
          setConsent(state);
          const w = getCurrentWindow();
          void w.show();
          void w.setFocus();
        }
      })
      .catch(() => {
        // A failed probe shouldn't block the panel; the user can still install
        // from the tray menu.
      });
  }, []);

  useEffect(() => {
    // The tray's "Install / update Claude hooks" item asks us to show the
    // consent dialog on demand (so a manual install also gets the prompt + the
    // exact entries), regardless of whether hooks are already current.
    const pending = listen("open-hook-consent", () => {
      void invoke<ConsentState>("hook_consent_state").then((state) => {
        setConsent(state);
        const w = getCurrentWindow();
        void w.show();
        void w.setFocus();
      });
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, []);

  useEffect(() => {
    if (!focusError) return;
    const t = setTimeout(() => setFocusError(null), 6000);
    return () => clearTimeout(t);
  }, [focusError, setFocusError]);

  const hidePanel = () => {
    void getCurrentWindow().hide();
  };

  const handleInstall = () => {
    setInstalling(true);
    setInstallError(null);
    void invoke<string>("install_hooks")
      .then(() => setConsent(null))
      .catch((err: unknown) => {
        setInstallError(typeof err === "string" ? err : "Install failed.");
      })
      .finally(() => setInstalling(false));
  };

  const handleSkip = () => {
    void invoke("skip_hook_consent").finally(() => setConsent(null));
  };

  return (
    <main className="relative flex h-screen w-screen flex-col bg-background text-foreground">
      <header
        data-tauri-drag-region
        className="flex select-none items-center justify-between border-b border-border px-4 py-3"
      >
        <div data-tauri-drag-region className="flex items-baseline gap-2">
          <h1 className="text-sm font-semibold tracking-tight">ClaudeDock</h1>
          {ready && (
            <span className="text-xs text-muted-foreground">
              {count === 0 ? "no sessions" : count === 1 ? "1 session" : `${count} sessions`}
            </span>
          )}
        </div>
        <button
          type="button"
          onClick={hidePanel}
          title="Hide to tray (re-open from the tray icon)"
          aria-label="Hide to tray"
          className="flex h-6 w-6 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
        >
          ✕
        </button>
      </header>

      <SessionList />

      {focusError && (
        <div
          role="status"
          className="border-t border-destructive/30 bg-destructive/10 px-4 py-2 text-xs text-destructive"
        >
          {focusError}
        </div>
      )}

      {consent && (
        <ConsentDialog
          consent={consent}
          installing={installing}
          error={installError}
          onInstall={handleInstall}
          onSkip={handleSkip}
        />
      )}
    </main>
  );
}

export default App;
