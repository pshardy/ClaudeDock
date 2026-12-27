// The details of a PC: its jobs, and how busy it is, with one bar for each
// graphics card, the processor and the memory. The numbers are asked for every
// few seconds while they are shown. The dock on that PC measures only when it is
// asked, so closed details cost nothing.

import { invoke } from "@tauri-apps/api/core";
import { X } from "lucide-react";
import { useEffect, useState } from "react";
import { isFailed, jobStatus } from "@/lib/jobs";
import { cn } from "@/lib/utils";
import type { Job, MemoryUse, PcLoad } from "@/types";

const EVERY_MS = 3000;
/** While nobody can see the panel. Then nothing is measured, so this only decides
 *  how soon the numbers are back. */
const PAUSED_MS = 1000;

/** `pc` is empty for this PC. While it is away, `jobs` are the last known ones. */
export function PcDetails({ pc, jobs, away }: { pc: string; jobs: Job[]; away: boolean }) {
  const failed = jobs.filter(isFailed);
  return (
    <div className="flex flex-col gap-0.5 py-1 pl-5 pr-1 text-[11px]">
      {failed.length > 1 && (
        <button
          type="button"
          onClick={() => clear(pc, failed)}
          title="Remove the failed jobs from this list. The jobs themselves stay as they are."
          className="self-end rounded px-1 text-muted-foreground transition-colors hover:text-foreground focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring"
        >
          Clear all failed
        </button>
      )}
      {[...failed, ...jobs.filter((j) => !isFailed(j))].map((j) => (
        <JobRow key={j.id} pc={pc} job={j} away={away} />
      ))}
      {!away && <Load pc={pc} />}
    </div>
  );
}

function clear(pc: string, jobs: Job[]) {
  void invoke("job_clear", { pc, ids: jobs.map((j) => j.id) }).catch(() => {});
}

function JobRow({ pc, job, away }: { pc: string; job: Job; away: boolean }) {
  const failed = isFailed(job);
  const about = [job.by, job.card && `on ${job.card}`, job.timing && "measures time"].filter(Boolean).join(" · ");
  return (
    <div className={cn("flex items-start gap-2 py-0.5", away && "opacity-60")} title={[job.name, about, job.reason].filter(Boolean).join("\n")}>
      <span
        className={cn(
          "mt-1 h-[7px] w-[7px] shrink-0 rounded-full",
          failed ? "bg-red-400" : job.state === "running" ? "bg-emerald-400" : "bg-slate-400",
        )}
      />
      <div className="min-w-0 flex-1">
        <div className="truncate font-medium">{job.name}</div>
        {about && <div className="truncate text-muted-foreground">{about}</div>}
        {failed && job.reason && <div className="line-clamp-2 break-words text-red-300">{job.reason}</div>}
      </div>
      <span className="max-w-[45%] shrink-0 truncate tabular-nums text-muted-foreground">
        {away && !failed ? `last seen ${job.state}` : jobStatus(job, Date.now())}
      </span>
      {failed && (
        <button
          type="button"
          onClick={() => clear(pc, [job])}
          title="Remove this failed job from the list"
          aria-label={`Clear ${job.name}`}
          className="flex h-4 w-4 shrink-0 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring"
        >
          <X className="h-3 w-3" />
        </button>
      )}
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

  if (error) return <p className="py-0.5 text-muted-foreground">{error}</p>;
  if (!load) return <p className="py-0.5 text-muted-foreground">Reading…</p>;
  return (
    <div
      className={cn(
        "grid grid-cols-[minmax(0,auto)_minmax(2rem,1fr)_auto_auto] items-center gap-x-2 gap-y-1 py-0.5 text-muted-foreground",
        paused && "opacity-50",
      )}
    >
      {load.cards.map((c, i) => (
        <Row key={i} label={c.name} load={c.load} memory={c.memory} />
      ))}
      <Row label="Processor" load={load.cpu} memory={null} />
      <Row label="Memory" load={null} memory={load.memory} />
    </div>
  );
}

/** The bar shows the memory in use, or the load for something without memory. */
function Row({ label, load, memory }: { label: string; load: number | null; memory: MemoryUse | null }) {
  if (load == null && memory == null) return null;
  const filled = memory ? (memory.used_mb / Math.max(1, memory.total_mb)) * 100 : (load ?? 0);
  return (
    <div className="col-span-4 grid grid-cols-subgrid items-center">
      <span className="truncate" title={label}>
        {label}
      </span>
      <span className="h-1 overflow-hidden rounded-full bg-muted">
        <span
          className="block h-full rounded-full bg-emerald-400"
          style={{ width: `${Math.min(100, Math.max(0, filled))}%` }}
        />
      </span>
      <span className="whitespace-nowrap text-right tabular-nums">{memory && memoryText(memory)}</span>
      <span className="min-w-8 whitespace-nowrap text-right tabular-nums">
        {load != null && `${Math.round(load)}%`}
      </span>
    </div>
  );
}

function memoryText({ used_mb, total_mb }: MemoryUse): string {
  return `${(used_mb / 1024).toFixed(1)} of ${Math.round(total_mb / 1024)} GB`;
}
