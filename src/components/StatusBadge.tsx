// The per-session status pill: a colored dot (pulsing for live states) plus a
// label. Maps the backend `Activity` to user-facing wording — "Working" reads
// better than "busy", and "Unknown" is the honest label for IDE-hosted sessions
// we can see but have no activity signal for yet.

import { cn } from "@/lib/utils";
import type { Activity } from "@/types";

interface BadgeStyle {
  label: string;
  dot: string;
  text: string;
  /** Animate the dot for states that are actively changing / need attention. */
  pulse: boolean;
  /** Tooltip, for a state whose look needs explaining. */
  hint?: string;
}

const STYLES: Record<Activity, BadgeStyle> = {
  // Blocked on the user: a question, a permission prompt or a plan to approve.
  // Work that runs on its own shows as "background" instead.
  waiting: { label: "Needs you", dot: "bg-amber-400", text: "text-amber-300", pulse: true },
  busy: { label: "Working", dot: "bg-emerald-400", text: "text-emerald-300", pulse: true },
  // A background task is still running — sky-blue, gently pulsing: live (not done)
  // but typeable. Distinct from Working (green) and Idle (grey).
  background: { label: "Background", dot: "bg-sky-400", text: "text-sky-300", pulse: true },
  // A turn that finished while you weren't looking: Idle, drawn brighter until
  // you look at the session. It needs nothing from you, so it doesn't pulse.
  unseen: {
    label: "Idle",
    dot: "bg-foreground",
    text: "text-foreground",
    pulse: false,
    hint: "Finished while you were away. It dims once you look at the session.",
  },
  idle: { label: "Idle", dot: "bg-slate-400", text: "text-muted-foreground", pulse: false },
  unknown: { label: "Unknown", dot: "bg-slate-600", text: "text-muted-foreground", pulse: false },
};

export function StatusBadge({
  activity,
  detail,
}: {
  activity: Activity;
  /** Optional time shown after the label ("14m", "2m ago"). The label already
   *  names the state, so this carries only the duration/recency — putting both
   *  here is what keeps the row from saying "waiting 14m" *and* "Needs you". */
  detail?: string | null;
}) {
  const s = STYLES[activity];
  return (
    <span className="inline-flex shrink-0 items-center gap-1.5 whitespace-nowrap" title={s.hint}>
      <span className="relative flex h-2 w-2">
        {s.pulse && (
          <span
            className={cn(
              "absolute inline-flex h-full w-full animate-ping rounded-full opacity-75",
              s.dot,
            )}
          />
        )}
        <span className={cn("relative inline-flex h-2 w-2 rounded-full", s.dot)} />
      </span>
      <span className={cn("text-xs font-medium", s.text)}>{s.label}</span>
      {detail && (
        <span className="text-xs tabular-nums text-muted-foreground">
          <PaddedTime label={detail} />
        </span>
      )}
    </span>
  );
}

/** The units `duration` and `relativeTime` can produce. */
const UNITS = ["s", "m", "h", "d"];

/** A time label from `duration` or `relativeTime` ("5m", "32s ago"), laid out
 *  so that every label of the same shape has the same width. The number sits
 *  in a right-aligned box at least 2 digits wide. The unit letter sits in a box
 *  as wide as the widest unit, because in a proportional font "m" is wider than
 *  "s". Rows that show "2m ago" and "32s ago" then line up, both at the state
 *  word before the number and at "ago" after it. A number of 3 or more digits
 *  widens its row. A label of any other shape renders unchanged.
 *
 *  The padded boxes are hidden from screen readers, and a visually hidden copy
 *  of the label is read instead, so the boxes cannot split it into "5 m ago". */
export function PaddedTime({ label }: { label: string }) {
  const m = /^(\d+)([smhd])(.*)$/.exec(label);
  if (!m) return <>{label}</>;
  return (
    <span className="tabular-nums">
      <span className="sr-only">{label}</span>
      <span aria-hidden className="inline-block min-w-[2ch] text-right">
        {m[1]}
      </span>
      {/* All units stack in one grid cell, and only the real one is visible.
          The cell takes the width of the widest one. */}
      <span aria-hidden className="inline-grid">
        {UNITS.map((u) => (
          <span
            key={u}
            className={cn("col-start-1 row-start-1", u !== m[2] && "invisible")}
          >
            {u}
          </span>
        ))}
      </span>
      <span aria-hidden>{m[3]}</span>
    </span>
  );
}
