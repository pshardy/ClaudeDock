// Account-usage strip at the top of the panel: the subscription 5-hour and
// weekly windows (the same numbers `/usage` shows), pushed by the status-line
// helper through the watcher. Hidden entirely until a first report arrives —
// API-key setups never produce one, so they never see an empty shell.
//
// Each row reads `label | bar | pct | "Wed 1:00 AM" | "in 2h 14m"`. Day + time
// and countdown are shown together on purpose: a bare time can't say which day,
// a bare weekday collides with itself when the weekly reset sits ~7 days out,
// and the pair needs no mental math in either direction. The strip is one grid
// and each row a subgrid over its five tracks, so every column sizes to the
// widest row and stays flush across rows (independent flex rows can't share
// widths); the bar column absorbs all spare width. Right-aligned columns keep
// the digits and the panel edge in register. Hovering a row gives the exact
// long-form reset datetime and the unrounded percentage.
//
// Data only flows while some session is mid-turn (the status line ticks on
// assistant messages), so the strip dims with an "as of" tooltip once the last
// report is old, rather than pretending a frozen number is current. Countdowns
// and staleness re-derive from a 30s ticker; everything else re-renders only
// when the backend emits (readings changed, or its 60s heartbeat).

import { useEffect, useState } from "react";
import { cn } from "@/lib/utils";
import { countdown, relativeTime, resetDayTime } from "@/lib/format";
import { useUsage } from "@/store/usage";
import type { RateWindow } from "@/types";

/** After this long without a report, the strip reads as stale and dims. */
const STALE_MS = 15 * 60 * 1000;

/** Calm until it matters — mirrors the helper's status-line thresholds. */
function barColor(pct: number): string {
  if (pct >= 90) return "bg-red-400";
  if (pct >= 70) return "bg-amber-400";
  return "bg-emerald-400";
}

function WindowRow({
  label,
  name,
  window: w,
  now,
}: {
  label: string;
  /** Long form for the tooltip ("5-hour" / "Weekly"). */
  name: string;
  window: RateWindow;
  now: number;
}) {
  const pct = Math.min(100, Math.max(0, w.used_percentage));
  const resetMs = w.resets_at != null ? w.resets_at * 1000 : null;
  const left = resetMs != null ? countdown(resetMs, now) : null;

  const exact =
    resetMs != null
      ? new Date(resetMs).toLocaleString(undefined, {
          weekday: "long",
          month: "short",
          day: "numeric",
          hour: "numeric",
          minute: "2-digit",
        })
      : null;
  const title =
    `${name} window: ${w.used_percentage.toFixed(1)}% used` +
    (exact ? ` — resets ${exact} ${left ? `(in ${left})` : "(due now)"}` : "");

  return (
    <div title={title} className="col-span-5 grid grid-cols-subgrid items-center text-xs">
      <span className="text-muted-foreground">{label}</span>
      <span className="h-1 overflow-hidden rounded-full bg-muted">
        <span
          className={cn("block h-full rounded-full transition-[width]", barColor(pct))}
          style={{ width: `${pct}%` }}
        />
      </span>
      <span className="text-right font-medium tabular-nums text-foreground">
        {Math.round(pct)}%
      </span>
      <span className="whitespace-nowrap text-right tabular-nums text-muted-foreground">
        {w.resets_at != null ? resetDayTime(w.resets_at) : ""}
      </span>
      <span className="whitespace-nowrap text-right tabular-nums text-muted-foreground">
        {w.resets_at != null ? (left ? `in ${left}` : "now") : ""}
      </span>
    </div>
  );
}

export function UsageStrip() {
  const usage = useUsage((s) => s.usage);
  // Reset countdowns and staleness drift even when no new report arrives.
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const id = window.setInterval(() => setNow(Date.now()), 30_000);
    return () => window.clearInterval(id);
  }, []);

  if (!usage || (!usage.five_hour && !usage.seven_day)) return null;

  const stale = now - usage.ts > STALE_MS;
  const title = `Plan usage (as shown by /usage) — reported ${relativeTime(usage.ts, now)}${
    stale ? ". Updates while a session is active." : ""
  }`;

  return (
    <div
      title={title}
      className={cn(
        // Tracks: label | bar (all spare width, never below 1rem) | pct |
        // day+time | countdown. Rows are subgrids over these.
        "grid grid-cols-[auto_minmax(1rem,1fr)_auto_auto_auto] items-center gap-x-2 gap-y-1",
        "border-b border-border px-4 py-2 transition-opacity",
        stale && "opacity-60",
      )}
    >
      {usage.five_hour && (
        <WindowRow label="5h" name="5-hour" window={usage.five_hour} now={now} />
      )}
      {usage.seven_day && (
        <WindowRow label="Week" name="Weekly" window={usage.seven_day} now={now} />
      )}
    </div>
  );
}
