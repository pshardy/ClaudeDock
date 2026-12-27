// The [+] button of another PC: a menu of the folders that Claude Code was used
// in there. Picking one opens a terminal in it on that PC and shows it here. The
// list is read when the menu opens. There is no folder picker, because the
// folders of another PC can't be browsed from here.

import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Plus } from "lucide-react";
import { DropdownMenu } from "radix-ui";
import { parentPath, relativeTime } from "@/lib/format";
import { useSessions } from "@/store/sessions";
import type { RecentProject, RemotePcView } from "@/types";

export function NewRemoteTerminal({ pc }: { pc: RemotePcView }) {
  /** Null while the list loads, and the reason when it couldn't be read. */
  const [folders, setFolders] = useState<RecentProject[] | string | null>(null);

  const onOpenChange = (open: boolean) => {
    if (!open) return;
    setFolders(null);
    void invoke<RecentProject[]>("remote_folders", { pc: pc.id })
      .then(setFolders)
      .catch((err: unknown) => setFolders(typeof err === "string" ? err : "Couldn't read them."));
  };

  const create = (cwd: string) => {
    void invoke("remote_open", { pc: pc.id, cwd, resume: null }).catch((err: unknown) => {
      useSessions
        .getState()
        .setFocusError(typeof err === "string" ? err : "Couldn't open a terminal there.");
    });
  };

  const note = (text: string) => (
    <div className="px-2 py-1.5 text-xs text-muted-foreground">{text}</div>
  );
  const now = Date.now();

  return (
    <DropdownMenu.Root onOpenChange={onOpenChange}>
      <DropdownMenu.Trigger asChild>
        <button
          type="button"
          title={`New terminal on ${pc.name}, in a folder used there before`}
          aria-label={`New terminal on ${pc.name}`}
          className="flex h-5 w-5 shrink-0 items-center justify-center rounded text-muted-foreground outline-none transition-colors hover:bg-accent hover:text-foreground focus-visible:ring-1 focus-visible:ring-ring aria-expanded:bg-accent aria-expanded:text-foreground"
        >
          <Plus className="h-3.5 w-3.5" />
        </button>
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content
          align="end"
          sideOffset={6}
          className="z-50 max-h-[60vh] min-w-[15rem] max-w-[24rem] overflow-y-auto rounded-md border border-border bg-popover p-1 text-popover-foreground shadow-md"
        >
          {folders === null
            ? note("Reading…")
            : typeof folders === "string"
              ? note(folders)
              : folders.length === 0
                ? note(`Claude Code has not run anywhere on ${pc.name} yet.`)
                : folders.map((f) => (
                    <DropdownMenu.Item
                      key={f.path}
                      onSelect={() => create(f.path)}
                      title={`${f.path}\nOpen a terminal here on ${pc.name}`}
                      className="flex cursor-pointer select-none items-center gap-2 rounded-sm px-2 py-1.5 text-xs outline-none transition-colors data-[highlighted]:bg-accent"
                    >
                      <span className="flex min-w-0 flex-1 flex-col">
                        <span className="truncate font-medium text-foreground">{f.name}</span>
                        <span className="truncate text-muted-foreground">
                          {parentPath(f.path) || f.path}
                        </span>
                      </span>
                      <span className="shrink-0 whitespace-nowrap text-muted-foreground">
                        {relativeTime(f.last_used, now)}
                      </span>
                    </DropdownMenu.Item>
                  ))}
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  );
}
