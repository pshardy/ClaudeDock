// The [+] button, which opens a dock terminal that runs `claude` (unless that is
// turned off in Settings):
//   - A press that is dragged out of the panel and released over a folder in
//     Explorer (an open window, a folder icon or the desktop) opens one there.
//     The backend waits for the release and finds the folder under the pointer.
//     A real OLE drag can't work, because Windows never tells a drag source
//     which folder took the drop. This is always a folder of this PC.
//   - A click opens a menu: a folder picker, the folders on this PC that Claude
//     Code has run in, and the other PCs. Choosing a PC replaces the menu's
//     content with that PC's folders, because the panel is too narrow for a
//     submenu beside it. Another PC has no picker, because its folders can't be
//     browsed from here.
// The folder lists are read when they are shown.
//
// A folder from Explorer that is dropped anywhere on the panel opens a terminal
// too. Of several folders only the first counts, and a file stands for the
// folder it is in.

import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { ChevronLeft, ChevronRight, FolderOpen, Monitor, Plus } from "lucide-react";
import { DropdownMenu } from "radix-ui";
import { parentPath, relativeTime } from "@/lib/format";
import { markOf } from "@/lib/remoteSessions";
import { cn } from "@/lib/utils";
import { useSessions } from "@/store/sessions";
import type { RecentProject, RemotePcView } from "@/types";

function surfaceError(err: unknown) {
  useSessions
    .getState()
    .setFocusError(typeof err === "string" ? err : "Couldn't open a terminal there.");
}

/** Opens a terminal in `cwd`, on this PC or on another one. */
function createIn(cwd: string, pc?: RemotePcView) {
  void (
    pc ? invoke("remote_open", { pc: pc.id, cwd, resume: null }) : invoke("term_create", { cwd })
  ).catch(surfaceError);
}

async function chooseFolder() {
  const dir = await openDialog({ directory: true, title: "New Claude terminal in folder…" });
  if (typeof dir === "string" && dir) createIn(dir);
}

/** How far (px) the pointer must travel with the button held before a press
 *  becomes a drag instead of a click (Manhattan distance). */
const DRAG_THRESHOLD = 8;

const ITEM =
  "flex cursor-pointer select-none items-center gap-2 rounded-sm px-2 py-1.5 text-xs outline-none transition-colors data-[highlighted]:bg-accent data-[disabled]:cursor-default data-[disabled]:opacity-60";

export function NewTerminal({
  pcs,
  onHint,
}: {
  pcs: RemotePcView[];
  /** Receives what a running drag will do, or null when it has ended. */
  onHint: (hint: string | null) => void;
}) {
  const [open, setOpen] = useState(false);
  /** The other PC whose folders the menu shows, or null for the first page. */
  const [page, setPage] = useState<string | null>(null);
  const pagePc = pcs.find((p) => p.id === page);
  const pressRef = useRef<{ x: number; y: number } | null>(null);
  const draggedRef = useRef(false);
  const clickedRef = useRef(false);

  useEffect(() => {
    // Tauri's own channel, which gives real paths. HTML5 drag events are off
    // while it is on.
    const pending = getCurrentWebview().onDragDropEvent(({ payload }) => {
      if (payload.type === "enter") onHint("Drop folder → new Claude terminal");
      else if (payload.type === "leave") onHint(null);
      else if (payload.type === "drop") {
        onHint(null);
        if (payload.paths[0]) createIn(payload.paths[0]);
      }
    });
    return () => void pending.then((unlisten) => unlisten());
  }, [onHint]);

  const onOpenChange = (next: boolean) => {
    setOpen(next);
    if (next) setPage(null);
  };

  return (
    <DropdownMenu.Root open={open} onOpenChange={onOpenChange}>
      <DropdownMenu.Trigger asChild>
        <button
          type="button"
          onPointerDown={(e) => {
            // Radix would open the menu on the press, before it is clear
            // whether this is a click or a drag. It leaves a prevented event
            // alone.
            e.preventDefault();
            if (e.button !== 0) return;
            pressRef.current = { x: e.screenX, y: e.screenY };
            draggedRef.current = false;
            e.currentTarget.setPointerCapture(e.pointerId);
          }}
          onPointerMove={(e) => {
            const press = pressRef.current;
            if (!press || draggedRef.current) return;
            if (Math.abs(e.screenX - press.x) + Math.abs(e.screenY - press.y) < DRAG_THRESHOLD) return;
            draggedRef.current = true;
            onHint("Release over a folder in Explorer…");
            // Settles on release.
            void invoke("term_drag_create")
              .catch(surfaceError)
              .finally(() => onHint(null));
          }}
          onPointerUp={(e) => {
            pressRef.current = null;
            if (e.currentTarget.hasPointerCapture(e.pointerId)) {
              e.currentTarget.releasePointerCapture(e.pointerId);
            }
          }}
          onClick={() => {
            // The browser sends a click after a drag as well. Keys open the
            // menu through Radix and send none.
            if (draggedRef.current) {
              draggedRef.current = false;
              return;
            }
            clickedRef.current = true;
            onOpenChange(!open);
          }}
          title="New Claude terminal — click to choose a folder, or drag onto a folder in Explorer"
          aria-label="New terminal"
          className="flex h-6 w-6 shrink-0 touch-none items-center justify-center rounded text-foreground outline-none transition-colors hover:bg-accent focus-visible:ring-1 focus-visible:ring-ring aria-expanded:bg-accent"
        >
          <Plus className="h-4 w-4" />
        </button>
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content
          align="end"
          sideOffset={6}
          collisionPadding={8}
          onCloseAutoFocus={(e) => {
            // After a click, focus on the button would only show an outline.
            if (clickedRef.current) e.preventDefault();
            clickedRef.current = false;
          }}
          className="z-50 flex max-h-[min(70vh,var(--radix-dropdown-menu-content-available-height))] w-[17rem] flex-col rounded-md border border-border bg-popover p-1 text-popover-foreground shadow-md"
        >
          {pagePc ? (
            <>
              <DropdownMenu.Item
                key="back"
                onSelect={(e) => {
                  e.preventDefault(); // keep the menu open
                  setPage(null);
                }}
                aria-label="Back"
                className={cn(ITEM, "shrink-0 font-medium")}
                style={{ color: markOf(pagePc).color }}
              >
                <ChevronLeft className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                <Monitor className="h-3.5 w-3.5 shrink-0" />
                <span className="truncate">{pagePc.name}</span>
              </DropdownMenu.Item>
              <Folders key={pagePc.id} pc={pagePc} />
            </>
          ) : (
            <>
              <DropdownMenu.Item
                key="choose"
                onSelect={() => void chooseFolder().catch(surfaceError)}
                className={cn(ITEM, "shrink-0 font-medium")}
              >
                <FolderOpen className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                Choose a folder…
              </DropdownMenu.Item>
              <Folders key="this" />
              {pcs.length > 0 && (
                <div className="mt-1 max-h-[25vh] shrink-0 overflow-y-auto border-t border-border pt-1">
                  {pcs.map((pc) => {
                    const away = pc.status !== "connected";
                    return (
                      <DropdownMenu.Item
                        key={pc.id}
                        disabled={away}
                        onSelect={(e) => {
                          e.preventDefault(); // keep the menu open
                          setPage(pc.id);
                        }}
                        className={cn(ITEM, "font-medium")}
                        style={{ color: markOf(pc).color }}
                      >
                        <Monitor className="h-3.5 w-3.5 shrink-0" />
                        <span className="truncate">{pc.name}</span>
                        <span className="ml-auto shrink-0 font-normal text-muted-foreground">
                          {away ? "not reachable" : <ChevronRight className="h-3.5 w-3.5" />}
                        </span>
                      </DropdownMenu.Item>
                    );
                  })}
                </div>
              )}
            </>
          )}
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  );
}

/** The folders that Claude Code has run in, newest first. */
function Folders({ pc }: { pc?: RemotePcView }) {
  /** Null while the list loads, and the reason when it couldn't be read. */
  const [folders, setFolders] = useState<RecentProject[] | string | null>(null);
  const id = pc?.id;
  useEffect(() => {
    let current = true;
    void (
      id == null
        ? invoke<RecentProject[]>("recent_projects")
        : invoke<RecentProject[]>("remote_folders", { pc: id })
    )
      .catch((err: unknown) => (typeof err === "string" ? err : "Couldn't read them."))
      .then((r) => current && setFolders(r));
    return () => {
      current = false;
    };
  }, [id]);

  const note =
    folders === null
      ? "Reading…"
      : typeof folders === "string"
        ? folders
        : folders.length === 0
          ? `No folders yet. Claude Code has not run anywhere${pc ? ` on ${pc.name}` : ""}.`
          : null;
  const now = Date.now();
  return (
    <>
      <DropdownMenu.Label className="shrink-0 px-2 pb-0.5 pt-1.5 text-[11px] text-muted-foreground">
        {pc ? "Recent folders there" : "Recent on this PC"}
      </DropdownMenu.Label>
      <div className="min-h-0 overflow-y-auto">
        {note != null || !Array.isArray(folders) ? (
          <div className="px-2 py-1.5 text-xs text-muted-foreground">{note}</div>
        ) : (
          folders.map((f) => (
            <DropdownMenu.Item
              key={f.path}
              onSelect={() => createIn(f.path, pc)}
              title={`${f.path}\nOpen a new Claude terminal here${pc ? ` on ${pc.name}` : ""}`}
              className={ITEM}
            >
              <span className="flex min-w-0 flex-1 flex-col">
                <span className="truncate font-medium text-foreground">{f.name}</span>
                {/* Folders with the same name are common, such as two
                    checkouts of one repository. */}
                <span className="truncate text-muted-foreground">{parentPath(f.path) || f.path}</span>
              </span>
              <span className="shrink-0 whitespace-nowrap text-muted-foreground">
                {relativeTime(f.last_used, now)}
              </span>
            </DropdownMenu.Item>
          ))
        )}
      </div>
    </>
  );
}
