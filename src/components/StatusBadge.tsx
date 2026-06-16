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
}

const STYLES: Record<Activity, BadgeStyle> = {
  waiting: { label: "Waiting", dot: "bg-amber-400", text: "text-amber-300", pulse: true },
  busy: { label: "Working", dot: "bg-emerald-400", text: "text-emerald-300", pulse: true },
  // A background task is still running — sky-blue, gently pulsing: live (not done)
  // but typeable. Distinct from Working (green) and Idle (grey).
  background: { label: "Background", dot: "bg-sky-400", text: "text-sky-300", pulse: true },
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
   *  here is what keeps the row from saying "waiting 14m" *and* "Waiting". */
  detail?: string | null;
}) {
  const s = STYLES[activity];
  return (
    <span className="inline-flex shrink-0 items-center gap-1.5 whitespace-nowrap">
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
        <span className="text-xs tabular-nums text-muted-foreground">{detail}</span>
      )}
    </span>
  );
}
