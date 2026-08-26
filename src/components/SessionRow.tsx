// One session row. IDE-hosted sessions (those with a resolved window) are
// clickable and invoke the `focus_window` command; CLI/Desktop/SDK sessions
// render the same but inert (no window to focus). Relative times refresh
// naturally — the list re-renders on every backend emit (~2.5s), so `now` is
// recomputed by the parent each time.
//
// Beyond identity (title/path/host), a row answers three questions at a glance:
//   - WHAT is it on? A one-line detail keyed to the state: the ask while
//     waiting (the notification/question text), the submitted prompt while
//     working, the last reply once finished. With several sessions in one
//     folder this line is the only thing that tells them apart.
//   - HOW LONG? The status badge carries the time — "Waiting 14m" / "Working
//     8m" from the backend's transition stamp, the triage signal for which row
//     to attend first. The word rides the badge so the meta line below doesn't
//     repeat it (and, at the default width, doesn't collide with it).
//   - HOW FULL? The model + context fill from the session's status line
//     ("Fable 5 · ctx 72%"), dimmed once the report is stale (it only ticks
//     mid-turn). Amber/red thresholds mirror the usage strip.
// "Recently ended" tombstones render dimmed with an "ended Xm ago" label in
// place of the live badge; they stay clickable (the IDE window may still be
// open) but lose the mute menu.

import { invoke } from "@tauri-apps/api/core";
import {
  AppWindow,
  BellOff,
  Code,
  Check,
  ChevronRight,
  ExternalLink,
  FileText,
  FileX,
  Pencil,
  RotateCcw,
  SquareTerminal,
  Terminal,
  X,
} from "lucide-react";
import { ContextMenu } from "radix-ui";
import { useState, type ComponentType } from "react";
import { StatusBadge } from "./StatusBadge";
import { cn } from "@/lib/utils";
import { duration, relativeTime, sessionName, shortPath } from "@/lib/format";
import { useSessions } from "@/store/sessions";
import { useSettings } from "@/store/settings";
import type { Session } from "@/types";

/** After this long without a status-line report, model/ctx read as stale and
 *  dim — same window as the usage strip's. */
const STATUS_STALE_MS = 15 * 60 * 1000;

// Hosts come from `host_from_entrypoint` in Rust: "VS Code", "CLI", "Desktop",
// "SDK", a verbatim unknown entrypoint (e.g. a future "claude-rider") — or
// "Dock" when the actor tags a session as living in one of our own terminals.
function hostIcon(host: string): ComponentType<{ className?: string }> {
  if (host === "Dock") return SquareTerminal;
  if (host === "CLI") return Terminal;
  if (host === "Desktop") return AppWindow;
  return Code; // VS Code, JetBrains IDEs, SDK, and unknown hosts
}

/** Calm until it matters — mirrors the helper's status-line thresholds. */
function ctxColor(pct: number): string | null {
  if (pct >= 90) return "text-red-400";
  if (pct >= 70) return "text-amber-300";
  return null;
}

/** Shared popup-surface classes for the context menu and its submenus.
 *
 *  The dock panel is a small window, so a menu opened near an edge used to lose
 *  its bottom items outright. `max-h` binds the surface to the height Radix
 *  measured and `overflow-y-auto` scrolls the rest, and every Content passes
 *  `collisionPadding` so it is never flush to the edge.
 *
 *  There is deliberately no `max-w`. Constraining the width made the widest item
 *  overflow sideways instead, and a box with `overflow-y` set gets `overflow-x:
 *  auto` for free — so it grew a horizontal scrollbar. Width is left to the
 *  content, which is short fixed strings, and Radix shifts the whole menu inward
 *  when it would not fit. `overflow-x-hidden` states the x-axis explicitly so
 *  the scrollbar cannot come back. */
const MENU_CONTENT =
  "z-50 max-h-[var(--radix-popper-available-height)] min-w-[11rem] " +
  "overflow-y-auto overflow-x-hidden rounded-md border " +
  "border-border bg-popover p-1 text-popover-foreground shadow-md";

/** Submenus get a narrower floor than the root menu. The panel is about 360
 *  logical pixels wide; at the root menu's 11rem the two side by side no longer
 *  fit, so Radix flipped the submenu back over the left edge. Keeping this at
 *  9rem lets the submenu open to the right and stay inside the window. */
const MENU_SUBCONTENT = MENU_CONTENT.replace("min-w-[11rem]", "min-w-[9rem]");

/** One clickable line in that menu. */
const MENU_ITEM =
  "flex cursor-pointer select-none items-center gap-2 rounded-sm px-2 py-1.5 text-xs " +
  "outline-none transition-colors data-[highlighted]:bg-accent " +
  "data-[highlighted]:text-accent-foreground";

/** Keeps every menu clear of the window edge. */
const MENU_COLLISION_PADDING = 8;

/** The three answers to "where does this session's plan get reviewed?".
 *  `inherit` means "no override — follow the Plan review setting". */
type PlanChoice = "inherit" | "window" | "terminal";

/** One option in the plan-review submenu. Radix reserves the indicator slot for
 *  every item, so the labels line up whether or not they are the selected one. */
function PlanRadio({
  value,
  current,
  children,
}: {
  value: PlanChoice;
  current: PlanChoice;
  children: React.ReactNode;
}) {
  return (
    <ContextMenu.RadioItem value={value} className={`${MENU_ITEM} pl-2`}>
      <span className="flex h-3.5 w-3.5 shrink-0 items-center justify-center">
        {current === value && <Check className="h-3.5 w-3.5" />}
      </span>
      <span className="whitespace-nowrap">{children}</span>
    </ContextMenu.RadioItem>
  );
}

export function SessionRow({ session, now }: { session: Session; now: number }) {
  const ended = session.ended_at != null;
  // The global plan-review default, which the per-session override can beat.
  const scope = useSettings((st) => st.settings?.planReviewScope) ?? "dock";
  // Dock-hosted sessions are "focusable" too — the backend routes the same
  // focus_window command to showing their terminal in the viewport.
  const focusable = session.ide != null || session.dock_terminal_id != null;
  // A recently-ended dock session: its terminal is gone, so clicking reopens a
  // fresh one in the same folder and resumes the conversation (see `reopen`)
  // rather than trying to focus a window that no longer exists.
  const reopenable = ended && session.host === "Dock";
  const clickable = focusable || reopenable;
  const Icon = hostIcon(session.host);
  const stamp = session.updated_at ?? session.started_at ?? null;
  const displayName = sessionName(session);
  // Right-click → Rename, or double-click the name. Enter/blur commits, Esc cancels.
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState("");

  // What the row says under the title, keyed to the state (see header comment).
  const detail = ended
    ? (session.last_reply ?? session.current_task)
    : session.activity === "waiting"
      ? (session.waiting_message ?? session.last_reply ?? session.current_task)
      : session.activity === "busy" || session.activity === "background"
        ? session.current_task
        : (session.last_reply ?? session.current_task);

  // The time shown beside the status, with no state word: how long it's been in
  // the state that matters (waiting/working), else plain recency. The word lives
  // on the badge (or the "ended" tag), so a "waiting" here never sits next to a
  // "Waiting" badge. Ended rows carry their own "ended Xm ago" in the badge slot.
  const timeLabel =
    (session.activity === "waiting" ||
      session.activity === "busy" ||
      session.activity === "background") &&
    session.activity_since != null
      ? duration(session.activity_since, now)
      : stamp != null
        ? relativeTime(stamp, now)
        : null;

  const ctx =
    session.context_pct != null
      ? Math.min(100, Math.max(0, Math.round(session.context_pct)))
      : null;
  const statusStale =
    session.status_ts != null && now - session.status_ts > STATUS_STALE_MS;

  const tooltip = [
    session.cwd,
    [
      session.host,
      session.model,
      ctx != null ? `context ${ctx}% full` : null,
    ]
      .filter(Boolean)
      .join(" · "),
    detail,
    session.agents > 0 && !ended
      ? `${session.agents} subagent${session.agents === 1 ? "" : "s"} running`
      : null,
    ended
      ? `Ended${session.end_reason ? ` (${session.end_reason})` : ""} ${relativeTime(session.ended_at ?? now, now)}`
      : null,
    session.ide
      ? `Click to focus ${session.ide.title}`
      : reopenable
        ? "Click to reopen and resume this session"
        : session.dock_terminal_id
          ? "Click to show its dock terminal"
          : null,
  ]
    .filter(Boolean)
    .join("\n");

  const focus = () => {
    if (!focusable) return;
    // The backend resolves the live host from session_id — an IDE window (with
    // handle-identity checks) or a dock terminal (shown in the viewport) — so
    // we send only the id. On failure (e.g. an elevated IDE we can't
    // foreground, or a closed terminal) it returns a user-facing message we
    // surface as a transient banner.
    const { setFocusError } = useSessions.getState();
    void invoke("focus_window", { sessionId: session.session_id })
      .then(() => setFocusError(null))
      .catch((err: unknown) => {
        setFocusError(typeof err === "string" ? err : "Couldn't focus that window.");
      });
  };

  const reopen = () => {
    // Spawn a fresh dock terminal in the ended session's folder, auto-running
    // `claude --resume <id>` to pick the conversation back up. `term_create`
    // selects the new terminal, so it becomes the active viewport. Once the
    // resumed session registers, the watcher drops this tombstone (its id is
    // live again) and a live row takes its place.
    const { setFocusError } = useSessions.getState();
    void invoke("term_create", {
      cwd: session.cwd,
      resumeSessionId: session.session_id,
    })
      .then(() => setFocusError(null))
      .catch((err: unknown) => {
        setFocusError(
          typeof err === "string" ? err : "Couldn't reopen that terminal.",
        );
      });
  };

  // Ended dock rows reopen+resume; everything else focuses its live window.
  const activate = reopenable ? reopen : focus;

  const dismiss = () => {
    // Fire-and-forget: the actor drops the tombstone and re-emits, so the row
    // disappears on the next sessions-update. The only failure is the actor
    // being gone (app exiting), where there's nothing left to dismiss.
    void invoke("dismiss_ended", { sessionId: session.session_id }).catch(() => {});
  };

  const startRename = () => {
    setDraft(displayName);
    setEditing(true);
  };

  const commitRename = () => {
    setEditing(false);
    const name = draft.trim();
    if (!name || name === displayName) return;
    void invoke("set_session_name", {
      sessionId: session.session_id,
      name,
    }).catch(() => {});
    // A dock terminal and the session running inside it share one name.
    if (session.dock_terminal_id) {
      void invoke("term_rename", {
        id: session.dock_terminal_id,
        title: name,
      }).catch(() => {});
    }
  };

  const resetName = () => {
    // Clear the manual override on both sides — the name falls back to the
    // conversation title (an empty term_rename resets the terminal to its folder).
    void invoke("set_session_name", {
      sessionId: session.session_id,
      name: "",
    }).catch(() => {});
    if (session.dock_terminal_id) {
      void invoke("term_rename", {
        id: session.dock_terminal_id,
        title: "",
      }).catch(() => {});
    }
  };

  // What the Plan review setting alone would say for this session. "dock" means
  // only terminals the dock started. Mirrors `plan::decide_review` in Rust —
  // keep the two in step.
  const planReviewInherited =
    scope === "all" ? true : scope === "off" ? false : session.dock_terminal_id != null;

  const planChoice: PlanChoice =
    session.plan_review == null ? "inherit" : session.plan_review ? "window" : "terminal";

  const setPlanReview = (choice: string) => {
    void invoke("set_session_plan_review", {
      sessionId: session.session_id,
      planReview: choice === "inherit" ? null : choice === "window",
    }).catch(() => {});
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

  const row = (
    <div
      role={clickable ? "button" : undefined}
      tabIndex={clickable ? 0 : undefined}
      onClick={clickable ? activate : undefined}
      onKeyDown={
        clickable
          ? (e) => {
              if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                activate();
              }
            }
          : undefined
      }
      title={tooltip}
      className={cn(
        "group flex items-center gap-3 rounded-lg border border-border/60 px-3 py-2.5 transition-colors",
        clickable
          ? "cursor-pointer hover:border-border hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          : "cursor-default",
        // Muted and ended rows read as dialed-down at a glance.
        (session.muted || ended) && "opacity-60",
      )}
    >
      {/* The row is `items-center`, which would float a lone icon between the
          title and the lines under it. `self-start` pins this column to the top
          instead, and `pt-0.5` centres the 16px icon on the 20px title line, so
          the host icon reads as belonging to the name. Anything stacked below it
          then lines up with the metadata line. */}
      <div className="flex shrink-0 flex-col items-center gap-1 self-start pt-0.5">
        <Icon className="h-4 w-4 text-muted-foreground" />
        {/* Only when this session carries its OWN answer, not when it happens to
            agree with the Plan review setting. The icon says which way it is set,
            so an override that switches plan review off doesn't read as "on". */}
        {session.plan_review != null && !ended && (
          <span
            title={
              session.plan_review
                ? "Plans open in a window for this session, overriding the Plan review setting — right-click to change"
                : "Plans are answered in this session's terminal, overriding the Plan review setting — right-click to change"
            }
            className="text-muted-foreground"
          >
            {session.plan_review ? (
              <FileText
                className="h-3.5 w-3.5"
                aria-label="Plan review overridden: opens in a window"
              />
            ) : (
              <FileX
                className="h-3.5 w-3.5"
                aria-label="Plan review overridden: answered in its terminal"
              />
            )}
          </span>
        )}
      </div>
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2">
          {editing ? (
            <input
              autoFocus
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onClick={(e) => e.stopPropagation()}
              onBlur={commitRename}
              onKeyDown={(e) => {
                e.stopPropagation(); // keep Space/Enter from activating the row
                if (e.key === "Enter") commitRename();
                if (e.key === "Escape") setEditing(false);
              }}
              aria-label="Session name"
              className="w-full min-w-0 border-b border-ring bg-transparent text-sm font-medium text-foreground outline-none"
            />
          ) : (
            <span
              // Double-click the name to rename (same gesture as a terminal row);
              // the context menu's "Rename" is the conflict-free path.
              onDoubleClick={(e) => {
                e.stopPropagation();
                if (!ended) startRename();
              }}
              title={ended ? displayName : `${displayName} — double-click to rename`}
              className="truncate text-sm font-medium text-foreground"
            >
              {displayName}
            </span>
          )}
          {clickable && !editing && (
            <ExternalLink className="h-3 w-3 shrink-0 text-muted-foreground opacity-0 transition-opacity group-hover:opacity-100" />
          )}
        </div>
        {/* overflow-hidden is the hard stop: the path truncates (it has min-w-0,
            so it can shrink to ellipsis), and anything still over budget clips
            at this box rather than painting across the status badge. */}
        <div className="mt-0.5 flex items-center gap-1.5 overflow-hidden text-xs text-muted-foreground">
          <span className="min-w-0 truncate">{shortPath(session.cwd)}</span>
          {/* The host icon already names the host; once the status line tells
              us the model, that's the more useful token in this slot. */}
          <span aria-hidden>·</span>
          <span className="shrink-0">{session.model ?? session.host}</span>
          {ctx != null && (
            <>
              <span aria-hidden>·</span>
              <span
                className={cn(
                  "shrink-0 tabular-nums",
                  ctxColor(ctx),
                  statusStale && "opacity-60",
                )}
              >
                ctx {ctx}%
              </span>
            </>
          )}
          {session.agents > 0 && !ended && (
            <>
              <span aria-hidden>·</span>
              <span className="shrink-0 text-emerald-300">
                {session.agents} agent{session.agents === 1 ? "" : "s"}
              </span>
            </>
          )}
        </div>
        {detail && (
          <div
            className={cn(
              "mt-0.5 truncate text-xs",
              !ended && session.activity === "waiting"
                ? "text-amber-200/90"
                : "text-muted-foreground",
            )}
          >
            {detail}
          </div>
        )}
      </div>
      {session.muted && !ended && (
        <span
          title="Notifications muted — right-click to unmute"
          className="shrink-0 text-muted-foreground"
        >
          <BellOff className="h-3.5 w-3.5" aria-label="Notifications muted" />
        </span>
      )}
      {ended ? (
        <span className="shrink-0 whitespace-nowrap text-xs text-muted-foreground">
          ended {relativeTime(session.ended_at ?? now, now)}
        </span>
      ) : (
        <StatusBadge activity={session.activity} detail={timeLabel} />
      )}
    </div>
  );

  // Tombstones can't be muted, but they can be dismissed from the list.
  if (ended) {
    return (
      <ContextMenu.Root>
        <ContextMenu.Trigger asChild>{row}</ContextMenu.Trigger>
        <ContextMenu.Portal>
          <ContextMenu.Content
            collisionPadding={MENU_COLLISION_PADDING}
            className={MENU_CONTENT}
          >
            <ContextMenu.Item onSelect={dismiss} className={MENU_ITEM}>
              <X className="h-3.5 w-3.5" />
              Remove from recently ended
            </ContextMenu.Item>
          </ContextMenu.Content>
        </ContextMenu.Portal>
      </ContextMenu.Root>
    );
  }

  return (
    <ContextMenu.Root>
      <ContextMenu.Trigger asChild>{row}</ContextMenu.Trigger>
      <ContextMenu.Portal>
        <ContextMenu.Content
          // Don't return focus to the row on close — it would blur (and instantly
          // commit) the rename input the "Rename" item just opened.
          onCloseAutoFocus={(e) => e.preventDefault()}
          collisionPadding={MENU_COLLISION_PADDING}
          className={MENU_CONTENT}
        >
          <ContextMenu.Item onSelect={startRename} className={MENU_ITEM}>
            <Pencil className="h-3.5 w-3.5" />
            Rename
          </ContextMenu.Item>
          {/* Only when there's a manual name to clear — otherwise it's already auto. */}
          {session.custom_name?.trim() && (
            <ContextMenu.Item onSelect={resetName} className={MENU_ITEM}>
              <RotateCcw className="h-3.5 w-3.5" />
              Reset to auto title
            </ContextMenu.Item>
          )}
          <ContextMenu.Item onSelect={toggleMute} className={MENU_ITEM}>
            <BellOff className="h-3.5 w-3.5" />
            {session.muted ? "Unmute notifications" : "Mute notifications"}
          </ContextMenu.Item>
          {/* The trigger states where plans go today; the submenu changes it.
              Three related answers on one line beat two top-level items whose
              wording had to flip depending on the current state. */}
          <ContextMenu.Sub>
            <ContextMenu.SubTrigger className={MENU_ITEM}>
              <FileText className="h-3.5 w-3.5 shrink-0" />
              <span className="flex-1 whitespace-nowrap">
                {planChoice === "window"
                  ? "Plans: a window"
                  : planChoice === "terminal"
                    ? "Plans: its terminal"
                    : "Plans: follow setting"}
              </span>
              <ChevronRight className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
            </ContextMenu.SubTrigger>
            <ContextMenu.Portal>
              <ContextMenu.SubContent
                sideOffset={2}
                collisionPadding={MENU_COLLISION_PADDING}
                className={MENU_SUBCONTENT}
              >
                <ContextMenu.RadioGroup value={planChoice} onValueChange={setPlanReview}>
                  <PlanRadio value="inherit" current={planChoice}>
                    Follow setting
                    <span className="text-muted-foreground">
                      {planReviewInherited ? " (window)" : " (terminal)"}
                    </span>
                  </PlanRadio>
                  <PlanRadio value="window" current={planChoice}>
                    A window
                  </PlanRadio>
                  <PlanRadio value="terminal" current={planChoice}>
                    Its terminal
                  </PlanRadio>
                </ContextMenu.RadioGroup>
              </ContextMenu.SubContent>
            </ContextMenu.Portal>
          </ContextMenu.Sub>
        </ContextMenu.Content>
      </ContextMenu.Portal>
    </ContextMenu.Root>
  );
}
