// What the rows of the session list have in common: a session's row
// (`SessionRow`) and the row of a terminal without a session (`TerminalRow`).

import { SquareArrowOutUpRight, X } from "lucide-react";
import { PulseRing } from "@/components/PulseRing";
import { cn } from "@/lib/utils";
import type { Activity } from "@/types";

interface State {
  label: string;
  /** The color of the label. */
  text: string;
  dot: string;
  /** Animates the dot of a state that is changing or needs attention. */
  pulse: boolean;
  /** Tooltip of the dot. By default, a row names only "Needs you". */
  hint: string;
}

/** How each `Activity` is shown. */
export const STATES: Record<Activity, State> = {
  // A question, a permission prompt or a plan to approve.
  waiting: { label: "Needs you", text: "text-amber-300", dot: "bg-amber-400", pulse: true, hint: "Needs you" },
  busy: { label: "Working", text: "text-emerald-300", dot: "bg-emerald-400", pulse: true, hint: "Working" },
  background: {
    label: "Background",
    text: "text-sky-300",
    dot: "bg-sky-400",
    pulse: true,
    hint: "Running a background task. You can already type.",
  },
  // Idle, but you have not looked at the session since it finished. It needs
  // nothing from you, so it doesn't pulse.
  unseen: {
    label: "Finished",
    text: "text-foreground",
    dot: "bg-foreground",
    pulse: false,
    hint: "Finished while you were away. It dims once you look at the session.",
  },
  idle: { label: "Idle", text: "text-muted-foreground", dot: "bg-slate-500", pulse: false, hint: "Idle" },
  unknown: { label: "Unknown", text: "text-muted-foreground", dot: "bg-slate-700", pulse: false, hint: "State unknown" },
};

/** The dot at the left of a row, level with the row's first line. `hint` is its
 *  tooltip and what a screen reader says. */
export function StatusDot({ color, pulse, hint }: { color: string; pulse: boolean; hint: string }) {
  return (
    <span className="flex h-4 w-2 shrink-0 items-center" title={hint} role="img" aria-label={hint}>
      <span className="relative flex h-2 w-2">
        {pulse && <PulseRing className={color} />}
        <span className={cn("relative inline-flex h-2 w-2 rounded-full", color)} />
      </span>
    </span>
  );
}

/** The classes of a row's outer element. */
export function rowClass({
  clickable,
  focusable,
  selected,
  dimmed,
  remote,
  movable,
  dragging,
}: {
  clickable: boolean;
  focusable: boolean;
  /** Its terminal is the one on screen. */
  selected: boolean;
  dimmed: boolean;
  /** It has a `PcEdge`. */
  remote: boolean;
  movable: boolean;
  dragging: boolean;
}) {
  return cn(
    "group flex gap-2.5 rounded-md border border-transparent px-2.5 py-1.5 transition-colors",
    clickable ? "cursor-pointer hover:bg-accent" : "cursor-default",
    focusable && "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
    movable && "touch-none select-none",
    dimmed && "opacity-60",
    selected && "border-border bg-accent",
    remote && "relative overflow-hidden",
    dragging && "border-ring bg-accent opacity-80 shadow-lg",
  );
}

/** For what a row shows only while the pointer is on it, or while the row or a
 *  button in it has keyboard focus. Focus that a mouse click left on the row is
 *  not keyboard focus, so it does not count. */
export const ON_HOVER = "hidden group-hover:flex group-focus-visible:flex group-has-[:focus-visible]:flex";
/** For what makes room for it. */
export const OFF_HOVER = "group-hover:hidden group-focus-visible:hidden group-has-[:focus-visible]:hidden";

const BUTTON =
  "h-5 w-5 shrink-0 items-center justify-center rounded text-muted-foreground hover:bg-background hover:text-foreground";

/** The buttons of a dock terminal, for the right end of a row's first line:
 *  promote it to a standalone window, and close it. They show on hover, and
 *  with `closeAlways` the close button shows all the time. A terminal on
 *  another PC has no `promote`, because the window would open there, and
 *  neither has one whose shell has exited.
 *
 *  They are 20px tall and the line is 16px. The -2px margins let them overlap
 *  the row's padding, so showing them does not change the row's height. */
export function TerminalButtons({
  alive,
  promote,
  close,
  closeAlways = false,
}: {
  alive: boolean;
  promote?: (e: React.MouseEvent) => void;
  close: (e: React.MouseEvent) => void;
  closeAlways?: boolean;
}) {
  const closeTitle = alive ? "Close terminal (ends anything running in it)" : "Remove from the list";
  return (
    <>
      {alive && promote && (
        <button
          type="button"
          onClick={promote}
          title="Promote to full terminal — reopens it in a standalone window that keeps running after Claude Dock closes (a running Claude session is resumed)"
          aria-label="Promote to full terminal"
          className={cn("-my-0.5", BUTTON, ON_HOVER)}
        >
          <SquareArrowOutUpRight className="h-3 w-3" />
        </button>
      )}
      <button
        type="button"
        onClick={close}
        title={closeTitle}
        aria-label={closeTitle}
        className={cn("-my-0.5 -mr-1", BUTTON, closeAlways ? "flex" : ON_HOVER)}
      >
        <X className="h-3 w-3" />
      </button>
    </>
  );
}
