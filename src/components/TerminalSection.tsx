// The panel's Terminals section — dock-managed embedded terminals, listed above
// the sessions (these are the ones the user explicitly created, so they get top
// billing). The header is always visible so the [+] affordance exists before
// the first terminal does; rows appear under it as terminals are created.
//
// Two ways in, both spawning a terminal that auto-runs `claude` (the locked
// default — the dock types the command into the user's own shell; ClaudeDock
// itself makes no AI calls):
//   - [+] opens a native folder picker;
//   - dragging a folder from Explorer anywhere onto the panel (the section
//     highlights while a drag hovers; a dropped *file* opens at its parent —
//     the backend resolves that). First dropped path wins; a multi-select drop
//     deliberately doesn't mass-spawn terminals.
// Errors surface through the same transient banner slot focus errors use.

import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";
import { Plus } from "lucide-react";
import { cn } from "@/lib/utils";
import { TerminalRow } from "./TerminalRow";
import { useSessions } from "@/store/sessions";
import { useTerminals } from "@/store/terminals";

function surfaceError(err: unknown) {
  useSessions
    .getState()
    .setFocusError(
      typeof err === "string" ? err : "Couldn't open a terminal there.",
    );
}

export function TerminalSection() {
  const terminals = useTerminals((s) => s.terminals);
  const selected = useTerminals((s) => s.selected);
  const [dragOver, setDragOver] = useState(false);

  const createInFolder = async () => {
    const dir = await open({
      directory: true,
      title: "New Claude terminal in folder…",
    });
    if (typeof dir !== "string" || !dir) return; // picker cancelled
    try {
      await invoke("term_create", { cwd: dir });
    } catch (err: unknown) {
      surfaceError(err);
    }
  };

  useEffect(() => {
    // Native file drag-and-drop (Tauri delivers real paths; HTML5 drag events
    // are disabled when this channel is on). Drop anywhere on the panel.
    const pending = getCurrentWebview().onDragDropEvent((event) => {
      const t = event.payload.type;
      if (t === "enter") setDragOver(true);
      else if (t === "leave") setDragOver(false);
      else if (t === "drop") {
        setDragOver(false);
        const first = event.payload.paths[0];
        if (first) {
          void invoke("term_create", { cwd: first }).catch(surfaceError);
        }
      }
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, []);

  return (
    <div
      className={cn(
        "border-b border-border px-2 pb-2 pt-1.5 transition-colors",
        dragOver && "bg-accent/40",
      )}
    >
      <div className="flex items-center justify-between px-1 pb-1">
        <span
          className={cn(
            "text-xs font-medium",
            dragOver ? "text-foreground" : "text-muted-foreground",
          )}
        >
          {dragOver
            ? "Drop folder → new Claude terminal"
            : `Terminals${terminals.length > 0 ? ` (${terminals.length})` : ""}`}
        </span>
        <button
          type="button"
          onClick={() => void createInFolder()}
          title="New Claude terminal in a folder…"
          aria-label="New terminal"
          className="flex h-5 w-5 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
        >
          <Plus className="h-3.5 w-3.5" />
        </button>
      </div>
      {terminals.length > 0 && (
        <div className="flex flex-col gap-1">
          {terminals.map((t) => (
            <TerminalRow key={t.id} term={t} selected={t.id === selected} />
          ))}
        </div>
      )}
    </div>
  );
}
