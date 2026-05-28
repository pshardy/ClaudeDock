// The tray panel. Subscribes once to the backend's `sessions-update` stream and
// mirrors it into the Zustand store; everything below renders from there.
//
// The window is frameless (a tray panel), so the header doubles as the drag
// handle (`data-tauri-drag-region`) and the ✕ button hides it back to the tray.
// Full window chrome / pinning polish is Phase 4.

import { useEffect } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { SessionList } from "@/components/SessionList";
import { useSessions } from "@/store/sessions";
import type { Session } from "@/types";

function App() {
  const setSessions = useSessions((s) => s.setSessions);
  const count = useSessions((s) => s.sessions.length);
  const ready = useSessions((s) => s.ready);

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

  const hidePanel = () => {
    void getCurrentWindow().hide();
  };

  return (
    <main className="flex h-screen w-screen flex-col bg-background text-foreground">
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
    </main>
  );
}

export default App;
