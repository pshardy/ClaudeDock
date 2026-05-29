// One session row. IDE-hosted sessions (those with a resolved window) are
// clickable and invoke the `focus_window` command with the HWND the backend
// already handed us; CLI/Desktop/SDK sessions render the same but inert (no
// window to focus). Relative time refreshes naturally — the list re-renders on
// every backend emit (~2.5s), so `now` is recomputed by the parent each time.

import { invoke } from "@tauri-apps/api/core";
import { AppWindow, BellOff, Code, ExternalLink, Terminal } from "lucide-react";
import { ContextMenu } from "radix-ui";
import type { ComponentType } from "react";
import { StatusBadge } from "./StatusBadge";
import { cn } from "@/lib/utils";
import { basename, relativeTime, shortPath } from "@/lib/format";
import { useSessions } from "@/store/sessions";
import type { Session } from "@/types";

// Hosts come from `host_from_entrypoint` in Rust: "VS Code", "CLI", "Desktop",
// "SDK", or a verbatim unknown entrypoint (e.g. a future "claude-rider").
function hostIcon(host: string): ComponentType<{ className?: string }> {
  if (host === "CLI") return Terminal;
  if (host === "Desktop") return AppWindow;
  return Code; // VS Code, JetBrains IDEs, SDK, and unknown hosts
}

export function SessionRow({ session, now }: { session: Session; now: number }) {
  const focusable = session.ide != null;
  const Icon = hostIcon(session.host);
  const stamp = session.updated_at ?? session.started_at ?? null;
  const title = session.ide ? `Focus ${session.ide.title}` : session.cwd;

  const focus = () => {
    if (!session.ide) return;
    // The backend resolves the live window from session_id (and verifies the
    // handle still belongs to the IDE process), so we send only the id. On
    // failure (e.g. an elevated IDE we can't foreground) it returns a
    // user-facing message we surface as a transient banner.
    const { setFocusError } = useSessions.getState();
    void invoke("focus_window", { sessionId: session.session_id })
      .then(() => setFocusError(null))
      .catch((err: unknown) => {
        setFocusError(typeof err === "string" ? err : "Couldn't focus that window.");
      });
  };

  const toggleMute = () => {
    // Fire-and-forget: the actor flips the flag and re-emits, so the muted
    // indicator follows from the next `sessions-update`. The only failure is the
    // actor being gone (app exiting), where there's nothing left to mute.
    void invoke("set_session_muted", {
      sessionId: session.session_id,
      muted: !session.muted,
    }).catch(() => {});
  };

  return (
    <ContextMenu.Root>
      <ContextMenu.Trigger asChild>
        <div
          role={focusable ? "button" : undefined}
          tabIndex={focusable ? 0 : undefined}
          onClick={focusable ? focus : undefined}
          onKeyDown={
            focusable
              ? (e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    focus();
                  }
                }
              : undefined
          }
          title={title}
          className={cn(
            "group flex items-center gap-3 rounded-lg border border-border/60 px-3 py-2.5 transition-colors",
            focusable
              ? "cursor-pointer hover:border-border hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              : "cursor-default",
            // Muted rows read as dialed-down so the silence is obvious at a glance.
            session.muted && "opacity-60",
          )}
        >
          <Icon className="h-4 w-4 shrink-0 text-muted-foreground" />
          <div className="min-w-0 flex-1">
            <div className="flex items-center gap-2">
              <span className="truncate text-sm font-medium text-foreground">
                {session.name?.trim() || basename(session.cwd)}
              </span>
              {focusable && (
                <ExternalLink className="h-3 w-3 shrink-0 text-muted-foreground opacity-0 transition-opacity group-hover:opacity-100" />
              )}
            </div>
            <div className="mt-0.5 flex items-center gap-1.5 text-xs text-muted-foreground">
              <span className="truncate">{shortPath(session.cwd)}</span>
              <span aria-hidden>·</span>
              <span className="shrink-0">{session.host}</span>
              {stamp != null && (
                <>
                  <span aria-hidden>·</span>
                  <span className="shrink-0 tabular-nums">{relativeTime(stamp, now)}</span>
                </>
              )}
            </div>
          </div>
          {session.muted && (
            <span
              title="Notifications muted — right-click to unmute"
              className="shrink-0 text-muted-foreground"
            >
              <BellOff className="h-3.5 w-3.5" aria-label="Notifications muted" />
            </span>
          )}
          <StatusBadge activity={session.activity} />
        </div>
      </ContextMenu.Trigger>
      <ContextMenu.Portal>
        <ContextMenu.Content
          className="z-50 min-w-[11rem] overflow-hidden rounded-md border border-border bg-popover p-1 text-popover-foreground shadow-md"
        >
          <ContextMenu.Item
            onSelect={toggleMute}
            className="flex cursor-pointer select-none items-center gap-2 rounded-sm px-2 py-1.5 text-xs outline-none transition-colors data-[highlighted]:bg-accent data-[highlighted]:text-accent-foreground"
          >
            <BellOff className="h-3.5 w-3.5" />
            {session.muted ? "Unmute notifications" : "Mute notifications"}
          </ContextMenu.Item>
        </ContextMenu.Content>
      </ContextMenu.Portal>
    </ContextMenu.Root>
  );
}
