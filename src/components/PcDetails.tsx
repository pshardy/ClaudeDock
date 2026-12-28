// The details of a PC, in a box below the PC line: how busy it is, with one meter
// for each graphics card, the processor and the memory, and then its jobs. The
// numbers are asked for every few seconds while they are shown. The dock on that
// PC measures only when it is asked, so closed details cost nothing.

import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { isFailed, jobStatus } from "@/lib/jobs";
import { cn } from "@/lib/utils";
import type { Job, MemoryUse, PcLoad } from "@/types";

const EVERY_MS = 3000;
/** While nobody can see the panel. Then nothing is measured, so this only decides
 *  how soon the numbers are back. */
const PAUSED_MS = 1000;

/** `pc` is empty for this PC. While it is away, `jobs` are the last known ones.
 *  `error` tells why it can't be reached. */
export function PcDetails({
  pc,
  jobs,
  away,
  error,
}: {
  pc: string;
  jobs: Job[];
  away: boolean;
  error: string | null;
}) {
  const failed = jobs.filter(isFailed);
  return (
    <div className="mx-2 mb-2 mt-0.5 flex max-h-[40vh] flex-col gap-3 overflow-y-auto rounded-md bg-accent/60 p-3 text-[11px] leading-4">
      {/* The reason can come from ssh, and is what helps to fix a new setup. */}
      {error && <p className="break-words text-muted-foreground">{error}</p>}
      {!away && <Load pc={pc} />}
      {jobs.length > 0 && (
        <div className="flex flex-col gap-2.5">
          {[...failed, ...jobs.filter((j) => !isFailed(j))].map((j) => (
            <JobRow key={j.id} pc={pc} job={j} away={away} />
          ))}
          {failed.length > 1 && (
            <button
              type="button"
              onClick={() => clear(pc, failed)}
              title="Remove the failed jobs from this list. The jobs themselves stay as they are."
              className={cn(CLEAR, "self-end")}
            >
              Clear all failed
            </button>
          )}
        </div>
      )}
      {away && !error && jobs.length === 0 && <p className="text-muted-foreground">Connecting…</p>}
    </div>
  );
}

const CLEAR =
  "shrink-0 rounded text-muted-foreground transition-colors hover:text-foreground hover:underline focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring";

function clear(pc: string, jobs: Job[]) {
  void invoke("job_clear", { pc, ids: jobs.map((j) => j.id) }).catch(() => {});
}

function JobRow({ pc, job, away }: { pc: string; job: Job; away: boolean }) {
  const failed = isFailed(job);
  const about = [job.by, job.card && `on ${job.card}`, job.timing && "measures time"].filter(Boolean).join(" · ");
  return (
    <div
      className={cn("flex gap-2.5", away && "opacity-60")}
      title={[job.name, about, job.reason].filter(Boolean).join("\n")}
    >
      <span className="flex h-4 shrink-0 items-center">
        <span
          className={cn(
            "h-2 w-2 rounded-full",
            failed ? "bg-red-400" : job.state === "running" ? "bg-emerald-400" : "bg-slate-500",
          )}
        />
      </span>
      <div className="min-w-0 flex-1">
        <div className="flex items-baseline gap-2">
          <span className="min-w-0 flex-1 truncate text-xs font-medium">{job.name}</span>
          <span className="max-w-[50%] shrink-0 truncate tabular-nums text-muted-foreground">
            {away && !failed ? `last seen ${job.state}` : jobStatus(job, Date.now())}
          </span>
        </div>
        {(about || failed) && (
          <div className="flex items-baseline gap-2 text-muted-foreground">
            <span className="min-w-0 flex-1 truncate">{about}</span>
            {failed && (
              <button
                type="button"
                onClick={() => clear(pc, [job])}
                title="Remove this failed job from the list"
                aria-label={`Clear ${job.name}`}
                className={CLEAR}
              >
                Clear
              </button>
            )}
          </div>
        )}
        {failed && job.reason && <div className="line-clamp-2 break-words text-red-300">{job.reason}</div>}
      </div>
    </div>
  );
}

function Load({ pc }: { pc: string }) {
  const [load, setLoad] = useState<PcLoad | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [paused, setPaused] = useState(false);

  useEffect(() => {
    let over = false;
    let timer: number | undefined;
    const ask = async () => {
      let wait = EVERY_MS;
      try {
        // Null while nobody is there to see the numbers.
        const next = await invoke<PcLoad | null>("pc_load", { pc });
        if (over) return;
        setPaused(next === null);
        if (next === null) wait = PAUSED_MS;
        if (next) setLoad(next);
        setError(null);
      } catch (e) {
        if (over) return;
        setError(typeof e === "string" ? e : "Couldn't read it.");
      }
      if (!over) timer = window.setTimeout(ask, wait);
    };
    void ask();
    return () => {
      over = true;
      window.clearTimeout(timer);
    };
  }, [pc]);

  if (error) return <p className="text-muted-foreground">{error}</p>;
  if (!load) return <p className="text-muted-foreground">Reading…</p>;
  return (
    <div
      className={cn(
        // As many meters side by side as fit, all of the same width.
        "grid grid-cols-[repeat(auto-fit,minmax(5.75rem,1fr))] gap-x-4 gap-y-3",
        paused && "opacity-50",
      )}
    >
      {load.cards.map((c, i) => (
        <Meter key={i} label={cardName(c.name)} title={c.name} percent={c.load} memory={c.memory} />
      ))}
      <Meter label="Processor" percent={load.cpu} />
      <Meter label="Memory" percent={load.memory && share(load.memory)} memory={load.memory} />
    </div>
  );
}

/** A graphics card's name without the maker, which every card of one PC shares
 *  and which would leave no room for the model. */
function cardName(name: string): string {
  return name.replace(/^(NVIDIA|AMD|Intel(\(R\))?)\s+/i, "").replace(/^(GeForce|Radeon)\s+(?=\S)/i, "");
}

/** A percentage with a bar, and the memory in use below it. For a graphics card,
 *  the percentage is how busy it is. */
function Meter({
  label,
  title = label,
  percent,
  memory = null,
}: {
  label: string;
  title?: string;
  percent: number | null;
  memory?: MemoryUse | null;
}) {
  if (percent == null && memory == null) return null;
  return (
    <div className="flex min-w-0 flex-col gap-1">
      <div className="flex items-baseline gap-2">
        <span className="min-w-0 flex-1 truncate text-muted-foreground" title={title}>
          {label}
        </span>
        <span className="shrink-0 font-medium tabular-nums">{percent != null && `${Math.round(percent)}%`}</span>
      </div>
      <span className="h-1 overflow-hidden rounded-full bg-foreground/10">
        <span
          className="block h-full rounded-full bg-emerald-400"
          style={{ width: `${Math.min(100, Math.max(0, percent ?? 0))}%` }}
        />
      </span>
      {memory && <span className="whitespace-nowrap tabular-nums text-muted-foreground">{memoryText(memory)}</span>}
    </div>
  );
}

function share({ used_mb, total_mb }: MemoryUse): number {
  return (used_mb / Math.max(1, total_mb)) * 100;
}

function memoryText({ used_mb, total_mb }: MemoryUse): string {
  return `${(used_mb / 1024).toFixed(1)} of ${Math.round(total_mb / 1024)} GB`;
}
