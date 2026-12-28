// One line for each PC, below the plan usage: its name, how many sessions run on
// it, its jobs, and a button that filters the session list by it. A click on the
// name shows the jobs and how busy the PC is. This PC comes first.
// Another PC also gets a [+] button for a new terminal there, and a "Reconnect"
// button while it isn't reachable. The strip is absent while no other PC is set
// up in Settings.

import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ChevronDown, ChevronRight, Filter, Monitor } from "lucide-react";
import { PcDetails } from "./PcDetails";
import { NewRemoteTerminal } from "./NewRemoteTerminal";
import { cn } from "@/lib/utils";
import { relativeTime } from "@/lib/format";
import { isFailed, isUnfinished, jobsTooltip } from "@/lib/jobs";
import { markOf, type PcMark } from "@/lib/remoteSessions";
import { THIS_PC, useRemote } from "@/store/remote";
import { useSessions } from "@/store/sessions";
import { useSettings } from "@/store/settings";
import type { Job, RemotePcView } from "@/types";

export function PcStrip() {
  const pcs = useRemote((s) => s.pcs);
  const thisPc = useRemote((s) => s.thisPc);
  const hideSdk = useSettings((s) => s.settings?.hideSdkSessions ?? true);
  const counts = (list: { host: string; ended_at: number | null; activity: string }[]) => {
    const live = list.filter((s) => s.ended_at == null && !(hideSdk && s.host === "SDK"));
    return { live: live.length, waiting: live.filter((s) => s.activity === "waiting").length };
  };
  const local = useSessions((s) => s.sessions);
  const jobs = useRemote((s) => s.jobs);

  // Draws the lines again now and then, because they show how long ago a job
  // started or failed.
  const [, setTick] = useState(0);
  const timed = pcs.length > 0 && (jobs.length > 0 || pcs.some((pc) => pc.jobs.length > 0));
  useEffect(() => {
    if (!timed) return;
    const timer = window.setInterval(() => setTick((n) => n + 1), 30_000);
    return () => window.clearInterval(timer);
  }, [timed]);

  if (pcs.length === 0) return null;
  return (
    // Many PCs scroll in here instead of pushing the sessions away.
    <div className="max-h-[40vh] shrink-0 overflow-y-auto border-b border-border">
      <PcLine id={THIS_PC} name={thisPc} jobs={jobs} {...counts(local)} />
      {pcs.map((pc) => (
        <PcLine key={pc.id} id={pc.id} name={pc.name} mark={markOf(pc)} pc={pc} jobs={pc.jobs} {...counts(pc.sessions)} />
      ))}
    </div>
  );
}

function PcLine({
  id,
  name,
  mark,
  pc,
  jobs,
  live,
  waiting,
}: {
  id: string;
  name: string;
  /** Left out for this PC, with `pc`. */
  mark?: PcMark;
  pc?: RemotePcView;
  jobs: Job[];
  live: number;
  waiting: number;
}) {
  const filtering = useRemote((s) => s.filter === id);
  const toggleFilter = useRemote((s) => s.toggleFilter);
  const open = useRemote((s) => s.open[id] === true);
  const setOpen = useRemote((s) => s.setOpen);
  const running = jobs.filter((j) => j.state === "running").length;
  const unfinished = jobs.filter(isUnfinished);
  const waitingJobs = unfinished.length - running;
  const failed = jobs.filter(isFailed);
  const Chevron = open ? ChevronDown : ChevronRight;
  const away = pc != null && pc.status !== "connected";
  const lost = pc?.status === "unreachable";

  return (
    <div className="border-t border-border py-1 pl-2 pr-2 text-xs first:border-t-0">
      <div className="flex min-h-5 items-center gap-1.5">
        <button
          type="button"
          onClick={() => setOpen(id, !open)}
          aria-expanded={open}
          className={cn(
            "flex min-w-0 items-center gap-1.5 rounded text-left focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring",
            away && "opacity-60",
          )}
          style={mark && { color: mark.color }}
          title={pc && away && pc.last_contact != null ? `Last contact ${relativeTime(pc.last_contact, Date.now())}` : `${open ? "Hide" : "Show"} the jobs on ${name} and how busy it is`}
        >
          <Chevron className="h-3 w-3 shrink-0 text-muted-foreground" aria-hidden />
          <Monitor className={cn("h-3.5 w-3.5 shrink-0", !mark && "text-muted-foreground")} aria-hidden />
          <span className="truncate font-medium">{name}</span>
          {!pc && <span className="shrink-0 text-muted-foreground">(This PC)</span>}
        </button>
        <span
          className="min-w-0 truncate text-muted-foreground"
          title={!away && unfinished.length > 0 ? jobsTooltip(unfinished, Date.now()) : undefined}
        >
          {lost
            ? "not reachable"
            : away
              ? "connecting…"
              : [
                  `${live} session${live === 1 ? "" : "s"}`,
                  running > 0 && `${running} job${running === 1 ? "" : "s"}`,
                  waitingJobs > 0 && `${waitingJobs} in line`,
                ]
                  .filter(Boolean)
                  .join(" · ")}
        </span>
        <span className="ml-auto flex shrink-0 items-center gap-0.5">
          {failed.length > 0 && (
            <button
              type="button"
              onClick={() => setOpen(id, !open)}
              aria-expanded={open}
              aria-label={`${failed.length} failed on ${name}`}
              title={`${jobsTooltip(failed, Date.now())}\n\n${open ? "Clear a failed job with the x in the list below." : "Click to show the jobs, where you can clear a failed one."} Otherwise it goes away 24 hours after it failed${away ? ", once this PC is connected again" : ""}.`}
              className="mr-1 whitespace-nowrap rounded font-medium text-red-400 hover:underline focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring"
            >
              {failed.length} failed
            </button>
          )}
          {!away && waiting > 0 && (
            <span className="mr-1 font-medium text-amber-300">
              {waiting} need{waiting === 1 ? "s" : ""} you
            </span>
          )}
          {pc && lost && (
            <button
              type="button"
              onClick={() => void invoke("remote_reconnect", { pc: pc.id }).catch(() => {})}
              title="Try to connect now. The dock also tries by itself."
              className="mr-0.5 rounded border border-border px-1.5 text-[11px] font-medium text-foreground transition-colors hover:bg-accent focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring"
            >
              Reconnect
            </button>
          )}
          {pc && !away && <NewRemoteTerminal pc={pc} />}
          <button
            type="button"
            onClick={() => toggleFilter(id)}
            aria-pressed={filtering}
            aria-label={`Show only sessions on ${name}`}
            title={filtering ? "Show all sessions again" : `Show only the sessions on ${name}`}
            className={cn(
              "flex h-5 w-5 shrink-0 items-center justify-center rounded transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring",
              filtering
                ? "bg-foreground text-background"
                : "text-muted-foreground hover:bg-accent hover:text-foreground",
            )}
          >
            <Filter className="h-3 w-3" />
          </button>
        </span>
      </div>
      {lost && pc.error && (
        // The reason can come from ssh, and is what helps to fix a new setup.
        <p className="truncate pl-5 text-[11px] text-muted-foreground" title={pc.error}>
          {pc.error}
        </p>
      )}
      {open && <PcDetails pc={id} jobs={jobs} away={away} />}
    </div>
  );
}
