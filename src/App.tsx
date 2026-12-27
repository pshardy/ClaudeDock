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
import { Check, Pin, PinOff, Settings as SettingsIcon } from "lucide-react";
import { DropdownMenu } from "radix-ui";
import { SessionList } from "@/components/SessionList";
import { ConfirmPopover } from "@/components/ConfirmPopover";
import { ConsentDialog } from "@/components/ConsentDialog";
import { NavButtons } from "@/components/NavButtons";
import { PcStrip } from "@/components/PcStrip";
import { TerminalSection } from "@/components/TerminalSection";
import { UsageStrip } from "@/components/UsageStrip";
import { useGroups } from "@/store/groups";
import { useNav } from "@/store/nav";
import { useUnseen } from "@/lib/useUnseen";
import { useOpenAskedPc, useRemoteSync } from "@/store/remote";
import { useSections } from "@/store/sections";
import { useSessions } from "@/store/sessions";
import { useSettings, useSettingsSync, updateSettings } from "@/store/settings";
import { useTerminals } from "@/store/terminals";
import { PIN_MODES } from "@/lib/pinModes";
import { seedWithRetry } from "@/lib/seed";
import { useMouseNav } from "@/lib/useMouseNav";
import { useUsage } from "@/store/usage";
import type { AppSettings, ConsentState, NavState, Session, TerminalsPayload, UsageState } from "@/types";

function App() {
  const setSessions = useSessions((s) => s.setSessions);
  const focusError = useSessions((s) => s.focusError);
  const setFocusError = useSessions((s) => s.setFocusError);
  const requestRename = useSessions((s) => s.requestRename);

  const setUsage = useUsage((s) => s.setUsage);
  const setTerminals = useTerminals((s) => s.setPayload);
  const setNav = useNav((s) => s.setNav);
  const termsFirst = useSections((s) => (s.preview ?? s.order)[0] === "terminals");

  const [consent, setConsent] = useState<ConsentState | null>(null);
  const [installing, setInstalling] = useState(false);
  const [installError, setInstallError] = useState<string | null>(null);
  // Pin mode lives in the shared settings store (backend-owned, persisted, and
  // also editable from the Settings window). The backend applies the saved mode
  // to the dock at startup, so here we only read it for the icon and write
  // changes back. Default "smart" until the first settings read arrives, the
  // same default as the backend's `Settings::default`.
  useSettingsSync();
  useMouseNav();
  useRemoteSync();
  useOpenAskedPc();
  useUnseen();
  const pinMode = useSettings((s) => s.settings?.pinMode ?? "smart");

  useEffect(() => {
    // The backend emits the full canonical list on every change, so we just
    // replace the store contents each time.
    const pending = listen<Session[]>("sessions-update", (e) => {
      setSessions(e.payload, true);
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
    // Account-usage stream (the 5h/weekly plan windows). Same pattern as the
    // session list: subscribe first, then seed from the registry so the strip
    // isn't blank until the next report; skip the seed if a live event won.
    const pending = listen<UsageState>("usage-update", (e) => {
      setUsage(e.payload);
    });
    void invoke<UsageState | null>("get_usage").then((u) => {
      if (u && useUsage.getState().usage == null) setUsage(u);
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, [setUsage]);

  useEffect(() => {
    // Dock-terminal stream (list + viewport selection). Same subscribe-then-
    // seed ordering as the session list.
    const pending = listen<TerminalsPayload>("terminals-update", (e) => {
      setTerminals(e.payload);
    });
    // Retried, because after a restart or an upgrade the backend may still
    // be picking up running terminals when this page loads (see seedWithRetry).
    const stopSeed = seedWithRetry<TerminalsPayload>("term_list", (p) => {
      if (!useTerminals.getState().ready) setTerminals(p);
    });
    return () => {
      stopSeed();
      void pending.then((unlisten) => unlisten());
    };
  }, [setTerminals]);

  useEffect(() => {
    // Back/forward targets. Same subscribe-then-seed ordering.
    const pending = listen<NavState>("nav-update", (e) => {
      setNav(e.payload);
    });
    const stopSeed = seedWithRetry<NavState>("nav_state", (n) => {
      if (!useNav.getState().ready) setNav(n);
    });
    return () => {
      stopSeed();
      void pending.then((unlisten) => unlisten());
    };
  }, [setNav]);

  useEffect(() => {
    // The result of a back/forward step taken in either window: a message when
    // it failed, or null when it worked.
    const pending = listen<string | null>("nav-error", (e) => {
      setFocusError(e.payload);
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, [setFocusError]);

  useEffect(() => {
    // "Rename" in a session's native context menu. Every other item in that menu
    // acts in Rust, but this one has to put an input on the row, so the backend
    // sends the session id here and the matching row opens its box.
    const pending = listen<string>("session-rename", (e) => {
      requestRename(e.payload);
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, [requestRename]);

  useEffect(() => {
    // "Rename group" / "Reset to folder name" in a repo group's native menu.
    // Group names are panel state (localStorage), so the backend can only ask:
    // it sends the group's key and whether this is a reset. A reset clears the
    // name here; a rename opens the box on the matching heading.
    const pending = listen<{ key: string; reset: boolean }>("group-rename", (e) => {
      const { key, reset } = e.payload;
      if (reset) useGroups.getState().rename(key, "");
      else useGroups.getState().requestRename(key);
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, []);

  useEffect(() => {
    // First-run hook consent. Only "needs_consent" prompts; "ok"/"skipped"/
    // "error" stay silent (the backend logs the latter). Surface the window
    // anyway: the panel opens on launch, but the user may already have hidden it
    // to the tray by the time this probe returns. With "Start in the tray", the
    // question waits until the user opens the panel.
    void Promise.all([
      invoke<ConsentState>("hook_consent_state"),
      invoke<AppSettings>("get_settings"),
    ])
      .then(([state, settings]) => {
        if (state.status === "needs_consent") {
          setConsent(state);
          if (settings.startHidden) return;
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

  useEffect(() => {
    // Dev only: the debug build loads from the Vite dev server, which can briefly
    // disconnect and strand the webview on an error page. Ping the backend so its
    // watchdog can reload us if these pings stop. Compiled to a no-op in
    // production builds (which embed the frontend and never disconnect).
    if (!import.meta.env.DEV) return;
    const ping = () => void invoke("dev_heartbeat").catch(() => {});
    ping();
    const id = window.setInterval(ping, 2000);
    return () => window.clearInterval(id);
  }, []);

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
      {/* "deep" makes the whole header, title text included, a drag handle.
          A bare attribute only drags when the header element itself is
          clicked. Buttons inside still click, because Tauri skips them. */}
      <header
        data-tauri-drag-region="deep"
        className="flex select-none items-center justify-between border-b border-border px-4 py-3"
      >
        <div className="flex items-center gap-2">
          <h1 className="text-sm font-semibold tracking-tight">Claude Dock</h1>
          <NavButtons />
        </div>
        <div className="flex items-center gap-1">
          <button
            type="button"
            onClick={() => void invoke("toggle_settings").catch(() => {})}
            title="Settings"
            aria-label="Settings"
            className="flex h-6 w-6 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
          >
            <SettingsIcon className="h-3.5 w-3.5" />
          </button>
          <DropdownMenu.Root>
            <DropdownMenu.Trigger asChild>
              <button
                type="button"
                aria-label="Pin mode"
                title={`Pin: ${PIN_MODES.find((m) => m.value === pinMode)!.label}`}
                className={`flex h-6 w-6 items-center justify-center rounded outline-none transition-colors hover:bg-accent hover:text-foreground focus-visible:ring-1 focus-visible:ring-ring aria-expanded:bg-accent ${
                  pinMode === "always" ? "text-foreground" : "text-muted-foreground"
                }`}
              >
                {pinMode === "off" ? (
                  <PinOff className="h-3.5 w-3.5" />
                ) : (
                  <Pin className="h-3.5 w-3.5" />
                )}
              </button>
            </DropdownMenu.Trigger>
            <DropdownMenu.Portal>
              <DropdownMenu.Content
                align="end"
                sideOffset={6}
                // Don't return focus to the trigger on close. Radix's default
                // refocus leaves the pin button focused (a stray focus ring) and,
                // because the button sits in the drag-region header, that parked
                // focus is what made a later activating click start a stuck window
                // drag. Dropping focus back to the body restores the known-good
                // state the window has on first open.
                onCloseAutoFocus={(e) => e.preventDefault()}
                className="z-50 min-w-[14rem] overflow-hidden rounded-md border border-border bg-popover p-1 text-popover-foreground shadow-md"
              >
                {PIN_MODES.map((m) => (
                  <DropdownMenu.Item
                    key={m.value}
                    onSelect={() => void updateSettings({ pinMode: m.value })}
                    className="flex cursor-pointer select-none items-start gap-2 rounded-sm px-2 py-1.5 text-xs outline-none transition-colors data-[highlighted]:bg-accent"
                  >
                    <Check
                      className={`mt-0.5 h-3.5 w-3.5 shrink-0 ${
                        pinMode === m.value ? "opacity-100" : "opacity-0"
                      }`}
                    />
                    <span className="flex flex-col">
                      <span className="font-medium text-foreground">{m.label}</span>
                      <span className="text-muted-foreground">{m.hint}</span>
                    </span>
                  </DropdownMenu.Item>
                ))}
              </DropdownMenu.Content>
            </DropdownMenu.Portal>
          </DropdownMenu.Root>
          <button
            type="button"
            onClick={hidePanel}
            title="Hide to tray (re-open from the tray icon)"
            aria-label="Hide to tray"
            className="flex h-6 w-6 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
          >
            ✕
          </button>
        </div>
      </header>

      <UsageStrip />
      <PcStrip />

      {/* The user's section order, or the order on screen while a header drag
          runs. Terminals renders in one of two slots, so swapping the sections
          remounts Terminals and never moves the Sessions DOM node. Moving that
          node would reset the scroll position of the session list and drop
          focus from it. Terminals keeps its state in stores, so a remount
          loses little. */}
      {termsFirst && <TerminalSection key="terminals-top" />}
      <SessionList />
      {!termsFirst && <TerminalSection key="terminals-bottom" />}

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

      <ConfirmPopover />
    </main>
  );
}

export default App;
