// The PC line, below the plan usage: one label for each PC, this one first, and
// the [+] button. The labels wrap onto more lines when they don't fit. A label
// has the PC's name, how many sessions run on it, and what needs attention
// there. Where a tool reports jobs, it also has an icon with the number of
// running ones. The icon stays when no job runs and then shows 0, so a job that
// starts or ends moves nothing. A click on the name shows only the sessions on
// that PC.
// The arrow in the label opens that PC's details below the line: its jobs and
// how busy it is. Those of one PC show at a time, so they don't repeat its name:
// the open label is filled like the box with the details. With no other PC set up
// there is nothing to filter, so the whole label opens the details.

import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ChevronDown, Cog } from "lucide-react";
import { NewTerminal } from "./NewTerminal";
import { PcDetails } from "./PcDetails";
import { cn } from "@/lib/utils";
import { relativeTime } from "@/lib/format";
import { isFailed, isUnfinished, jobsTooltip } from "@/lib/jobs";
import { markOf } from "@/lib/remoteSessions";
import { THIS_PC, useRemote } from "@/store/remote";
import { useSessions } from "@/store/sessions";
import { useSettings } from "@/store/settings";
import type { Job, RemotePcView } from "@/types";

/** What the line knows about one PC. `pc` is left out for this one. */
interface Entry {
  id: string;
  /** Its own name, also for this PC. */
  name: string;
  pc?: RemotePcView;
  color?: string;
  jobs: Job[];
  /** A tool reports jobs there, maybe none right now. */
  hasJobTool: boolean;
  live: number;
}

export function PcStrip() {
  const pcs = useRemote((s) => s.pcs);
  const thisPc = useRemote((s) => s.thisPc);
  const local = useSessions((s) => s.sessions);
  const jobs = useRemote((s) => s.jobs);
  const hasJobTool = useRemote((s) => s.hasJobTool);
  const open = useRemote((s) => s.open);
  const hideSdk = useSettings((s) => s.settings?.hideSdkSessions ?? true);
  /** What a drag that is running will do. */
  const [hint, setHint] = useState<string | null>(null);

  // Draws the line again now and then, because the details show how long ago a
  // job started or failed.
  const [, setTick] = useState(0);
  const timed = jobs.length > 0 || pcs.some((pc) => pc.jobs.length > 0);
  useEffect(() => {
    if (!timed) return;
    const timer = window.setInterval(() => setTick((n) => n + 1), 30_000);
    return () => window.clearInterval(timer);
  }, [timed]);

  const live = (list: { host: string; ended_at: number | null }[]) =>
    list.filter((s) => s.ended_at == null && !(hideSdk && s.host === "SDK")).length;
  const entries: Entry[] = [
    { id: THIS_PC, name: thisPc, jobs, hasJobTool, live: live(local) },
    ...pcs.map((pc) => ({
      id: pc.id,
      name: pc.name,
      pc,
      color: markOf(pc).color,
      jobs: pc.jobs,
      hasJobTool: pc.has_job_tool,
      live: live(pc.sessions),
    })),
  ];
  const opened = entries.find((e) => e.id === open);
  return (
    <div className="shrink-0 border-b border-border text-xs">
      <div className={cn("flex items-start gap-1.5 py-1 pl-3 pr-2 transition-colors", hint && "bg-accent/60")}>
        {hint ? (
          <span className="min-w-0 flex-1 truncate leading-6">{hint}</span>
        ) : (
          // Very many PCs scroll in here instead of pushing the sessions away.
          <div className="-m-2 flex max-h-[20vh] min-w-0 flex-1 flex-wrap items-center gap-1 overflow-y-auto p-2">
            {entries.map((e) => (
              <PcChip key={e.id} entry={e} alone={pcs.length === 0} />
            ))}
          </div>
        )}
        <NewTerminal pcs={pcs} onHint={setHint} />
      </div>
      {opened && (
        <PcDetails
          // Starts over for another PC, instead of showing the last one's numbers.
          key={opened.id}
          pc={opened.id}
          jobs={opened.jobs}
          away={opened.pc != null && opened.pc.status !== "connected"}
          error={opened.pc?.status === "unreachable" ? (opened.pc.error ?? "Not reachable") : null}
        />
      )}
    </div>
  );
}

function PcChip({ entry, alone }: { entry: Entry; alone: boolean }) {
  const { id, name, pc, color, jobs, hasJobTool, live } = entry;
  const filtering = useRemote((s) => s.filter === id);
  /** The list shows only the sessions of another PC than this one. */
  const filteredOut = useRemote((s) => s.filter !== null && s.filter !== id);
  const toggleFilter = useRemote((s) => s.toggleFilter);
  const open = useRemote((s) => s.open === id);
  const setOpen = useRemote((s) => s.setOpen);
  const toggleOpen = () => setOpen(open ? null : id);
  const unfinished = jobs.filter(isUnfinished);
  const running = jobs.filter((j) => j.state === "running").length;
  const waiting = unfinished.length - running;
  const failed = jobs.filter(isFailed);
  const away = pc != null && pc.status !== "connected";
  const lost = pc?.status === "unreachable";

  const glow = color ?? "var(--foreground)";
  const details = `Click to ${open ? "hide" : "show"} its jobs and how busy it is`;
  const title = [
    pc ? name : `${name} (this PC)`,
    away
      ? `${lost ? "Not reachable" : "Connecting"}${pc.last_contact != null ? `, last contact ${relativeTime(pc.last_contact, Date.now())}` : ""}`
      : `${live} session${live === 1 ? "" : "s"}`,
    !away && hasJobTool && `${running} job${running === 1 ? "" : "s"} running, ${waiting} waiting`,
    !away && unfinished.length > 0 && jobsTooltip(unfinished, Date.now()),
    alone
      ? details
      : filtering
        ? "Click to show all sessions again"
        : "Click to show only its sessions",
  ]
    .filter(Boolean)
    .join("\n");
  const action =
    "shrink-0 whitespace-nowrap rounded font-medium hover:underline focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring";

  return (
    <span
      className={cn(
        "inline-flex h-5 min-w-0 max-w-full items-center gap-1.5 rounded-full border border-border pl-2 transition",
        open && "bg-accent",
        filteredOut && "opacity-50 hover:opacity-100",
      )}
      // A filter that was turned on by accident must be hard to miss.
      style={
        filtering
          ? {
              borderColor: glow,
              backgroundColor: `color-mix(in srgb, ${glow} 22%, transparent)`,
              boxShadow: `0 0 10px color-mix(in srgb, ${glow} 45%, transparent)`,
            }
          : undefined
      }
    >
      <button
        type="button"
        onClick={() => (alone ? toggleOpen() : toggleFilter(id))}
        aria-pressed={alone ? undefined : filtering}
        aria-expanded={alone ? open : undefined}
        title={title}
        className={cn(
          "flex min-w-0 items-center gap-1.5 rounded hover:brightness-125 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring",
          away && "opacity-60",
        )}
      >
        <span className="truncate font-medium" style={{ color }}>
          {pc ? name : "This PC"}
        </span>
        <span className="shrink-0 whitespace-nowrap tabular-nums text-muted-foreground">
          {lost
            ? "not reachable"
            : away
              ? "connecting…"
              : live}
        </span>
        {hasJobTool && !away && (
          <span
            className={cn(
              "flex shrink-0 items-center gap-0.5 tabular-nums",
              running > 0 ? "text-foreground" : "text-muted-foreground opacity-50",
            )}
          >
            <Cog aria-hidden className="h-3 w-3" />
            {running}
            <span className="sr-only">{running === 1 ? "job running" : "jobs running"}</span>
          </span>
        )}
      </button>
      {failed.length > 0 && (
        <button
          type="button"
          onClick={toggleOpen}
          aria-expanded={open}
          aria-label={`${failed.length} failed on ${name}`}
          title={`${jobsTooltip(failed, Date.now())}\n\n${open ? "You can clear a failed job in the list below." : "Click to show the jobs, where you can clear a failed one."} Otherwise it goes away 24 hours after it failed${away ? ", once this PC is connected again" : ""}.`}
          className={cn(action, "text-red-400")}
        >
          {failed.length} failed
        </button>
      )}
      {pc && lost && (
        <button
          type="button"
          onClick={() => void invoke("remote_reconnect", { pc: pc.id }).catch(() => {})}
          title={`${pc.error ? `${pc.error}\n\n` : ""}Try to connect now. The dock also tries by itself.`}
          className={cn(action, "text-foreground")}
        >
          Reconnect
        </button>
      )}
      <button
        type="button"
        onClick={toggleOpen}
        aria-expanded={open}
        aria-label={`Details of ${name}`}
        title={details}
        className="-ml-1 flex h-full shrink-0 items-center rounded-r-full pl-0.5 pr-1.5 text-muted-foreground transition-colors hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring"
      >
        <ChevronDown className={cn("h-3 w-3 transition-transform", open && "rotate-180")} />
      </button>
    </span>
  );
}
