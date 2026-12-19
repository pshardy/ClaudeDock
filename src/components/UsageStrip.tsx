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
// long-form reset datetime, and the percentage with one decimal if it has one.
//
// The Fable row shows the weekly limit that applies only to Fable models. It
// appears only while some of that limit is used. It sits directly below the
// 5-hour row, or below the weekly row when there is no 5-hour window. The status
// line does not report this limit, so the backend requests it separately (see
// src-tauri/src/refresh/fable.rs) and the row has its own reading time.
//
// Data only flows while some session is mid-turn (the status line ticks on
// assistant messages), and only CLI/terminal sessions tick it — the VS Code
// extension never does. So the strip dims with an "as of" tooltip once the last
// report is old, rather than pretending a frozen number is current, and a
// refresh button forces an update by driving a hidden `claude` session that runs
// the `/usage` slash command (see src-tauri/src/refresh) when you can't spare a
// terminal for it. That costs no quota — no turn is ever requested. Countdowns
// and staleness re-derive from a 30s ticker; everything else re-renders only
// when the backend emits (readings changed, or its 60s heartbeat).

import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { RefreshCw } from "lucide-react";
import { cn } from "@/lib/utils";
import { countdown, relativeTime, resetDayTime } from "@/lib/format";
import { useUsage } from "@/store/usage";
import type { FableUsage, RateWindow } from "@/types";

/** After this long without a report, the strip reads as stale and dims. */
const STALE_MS = 15 * 60 * 1000;

/** Calm until it matters — mirrors the helper's status-line thresholds. `calm`
 *  is the bar's color below the first threshold. */
function barColor(pct: number, calm: string): string {
  if (pct >= 90) return "bg-red-400";
  if (pct >= 70) return "bg-amber-400";
  return calm;
}

function WindowRow({
  label,
  name,
  window: w,
  now,
  staleSince,
  calmColor = "bg-emerald-400",
}: {
  label: string;
  /** Long form for the tooltip ("5-hour" / "Weekly" / "Fable weekly"). */
  name: string;
  window: RateWindow;
  now: number;
  /** Set when this row alone is out of date: its reading time, epoch ms. Dims
   *  the row and adds the time to the tooltip. */
  staleSince?: number;
  /** Bar color while usage is below the amber threshold. */
  calmColor?: string;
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
    `${name} window: ${Number(w.used_percentage.toFixed(1))}% used` +
    (exact ? ` — resets ${exact} ${left ? `(in ${left})` : "(due now)"}` : "") +
    (staleSince != null ? `. Last read ${relativeTime(staleSince, now)}.` : "");

  return (
    <div
      title={title}
      className={cn(
        "col-span-5 grid grid-cols-subgrid items-center text-xs",
        staleSince != null && "opacity-60",
      )}
    >
      <span className="text-muted-foreground">{label}</span>
      <span className="h-1 overflow-hidden rounded-full bg-muted">
        <span
          className={cn("block h-full rounded-full transition-[width]", barColor(pct, calmColor))}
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

/** Whether the Fable row has anything to show: some of the limit is used, and
 *  its window has not reset since the reading. */
function fableInUse({ window: w }: FableUsage, now: number): boolean {
  return w.used_percentage > 0 && (w.resets_at == null || w.resets_at * 1000 > now);
}

export function UsageStrip() {
  const usage = useUsage((s) => s.usage);
  // Reset countdowns and staleness drift even when no new report arrives.
  const [now, setNow] = useState(() => Date.now());
  // Non-null while a manual refresh is in flight: the usage `ts` at click time.
  // Cleared when a newer report lands (usage.ts advances past it) or a cap
  // elapses — the reading arrives async via `usage-update` a few seconds after
  // the `/usage` cycle we kick off. Also the re-press guard (ignored while set).
  const [pendingSince, setPendingSince] = useState<number | null>(null);
  const refreshing = pendingSince !== null;

  useEffect(() => {
    const id = window.setInterval(() => setNow(Date.now()), 30_000);
    return () => window.clearInterval(id);
  }, []);

  useEffect(() => {
    if (pendingSince === null) return;
    // A newer report than when we clicked → the refresh landed; stop spinning.
    if (usage && usage.ts > pendingSince) {
      setPendingSince(null);
      return;
    }
    // Fallback: stop after a cap even if nothing arrived — usage may already be
    // current, so the backend's same-readings emit gate suppresses a new report.
    // Sized for a cold start (boot the hidden session, open /usage, close it,
    // let the reading travel), which is far slower than reusing a warm one.
    const cap = window.setTimeout(() => setPendingSince(null), 40_000);
    return () => window.clearTimeout(cap);
  }, [pendingSince, usage]);

  const handleRefresh = () => {
    if (refreshing) return;
    setPendingSince(usage?.ts ?? 0);
    // The backend cold-starts / reuses the hidden session and runs `/usage` on
    // it; the numbers arrive on the usual usage-update event. A failed invoke
    // just clears the spinner.
    void invoke("refresh_usage").catch(() => setPendingSince(null));
  };

  if (!usage || (!usage.five_hour && !usage.seven_day)) return null;

  const stale = now - usage.ts > STALE_MS;
  const title = `Plan usage (as shown by /usage) — reported ${relativeTime(usage.ts, now)}${
    stale ? ". Only CLI/terminal sessions report it — press refresh to force an update." : ""
  }`;

  const fable = usage.fable;
  const fableRow = fable && fableInUse(fable, now) && (
    <WindowRow
      label="Fable"
      name="Fable weekly"
      window={fable.window}
      now={now}
      // Blue tells it apart from the limits that cover every model.
      calmColor="bg-blue-400"
      // A stale strip already dims every row.
      staleSince={!stale && now - fable.ts > STALE_MS ? fable.ts : undefined}
    />
  );

  return (
    <div className="flex items-center gap-2 border-b border-border px-4 py-2">
      <div
        title={title}
        className={cn(
          // Tracks: label | bar (all spare width, never below 1rem) | pct |
          // day+time | countdown. Rows are subgrids over these.
          "grid flex-1 grid-cols-[auto_minmax(1rem,1fr)_auto_auto_auto] items-center gap-x-2 gap-y-1",
          "transition-opacity",
          stale && "opacity-60",
        )}
      >
        {usage.five_hour && (
          <WindowRow label="5h" name="5-hour" window={usage.five_hour} now={now} />
        )}
        {usage.five_hour && fableRow}
        {usage.seven_day && (
          <WindowRow label="Week" name="Weekly" window={usage.seven_day} now={now} />
        )}
        {!usage.five_hour && fableRow}
      </div>
      {/* Stays full-opacity even when the strip is dimmed — the refresh button is
          most wanted exactly when the reading is stale. */}
      <button
        type="button"
        onClick={handleRefresh}
        disabled={refreshing}
        title="Refresh plan usage now — costs no quota (VS Code extension sessions can't report it on their own)"
        aria-label="Refresh plan usage"
        className="flex h-6 w-6 shrink-0 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-50"
      >
        <RefreshCw className={cn("h-3.5 w-3.5", refreshing && "animate-spin")} />
      </button>
    </div>
  );
}
