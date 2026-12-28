// What the panel says about jobs.

import { duration, relativeTime } from "@/lib/format";
import type { Job, RemotePcView, Session } from "@/types";

export function isFailed(job: Job): boolean {
  return job.state === "failed" || job.state === "interrupted";
}

/** Whether the job still waits or runs. The backend lists no finished ones. */
export function isUnfinished(job: Job): boolean {
  return !isFailed(job);
}

/** "running 12m", "failed 3m ago", "waiting". */
export function jobStatus(job: Job, now: number): string {
  if (isFailed(job)) return job.ended != null ? `${job.state} ${relativeTime(job.ended, now)}` : job.state;
  if (job.state === "running" && job.started != null) return `running ${duration(job.started, now)}`;
  return job.state;
}

/** How many jobs `jobsTooltip` names. */
const TOOLTIP_JOBS = 5;

const cut = (text: string, max: number) => (text.length > max ? `${text.slice(0, max - 1)}…` : text);

/** One line for each job with its name and status, and the reason under a failed
 *  one that has one. Running jobs come first, then the ones that failed last.
 *  After 5 jobs, a last line says how many more there are. Long texts are cut,
 *  because Windows shows only about the first 1000 characters of a tooltip. */
export function jobsTooltip(jobs: Job[], now: number): string {
  const running = (j: Job) => Number(j.state === "running");
  const failedAt = (j: Job) => (isFailed(j) ? (j.ended ?? 0) : 0);
  const lines = [...jobs]
    .sort((a, b) => running(b) - running(a) || failedAt(b) - failedAt(a))
    .slice(0, TOOLTIP_JOBS)
    .map((j) => `${cut(j.name, 60)}: ${jobStatus(j, now)}${isFailed(j) && j.reason ? `\n    ${cut(j.reason, 90)}` : ""}`);
  if (jobs.length > TOOLTIP_JOBS) lines.push(`and ${jobs.length - TOOLTIP_JOBS} more`);
  return lines.join("\n");
}

/** The unfinished jobs that a session has on one PC other than its own. */
export interface JobLine {
  pc: RemotePcView | null;
  jobs: Job[];
}

/** The jobs that `session` asked for on other PCs than the one it runs on. `own`
 *  are the jobs of this PC. A job names the session's id on the session's own
 *  PC. */
export function jobLines(session: Session, pcs: RemotePcView[], own: Job[]): JobLine[] {
  const id = session.remote?.id ?? session.session_id;
  const here = { pc: null, jobs: session.remote ? own : [] };
  return [here, ...pcs.filter((pc) => pc.id !== session.remote?.pc).map((pc) => ({ pc, jobs: pc.jobs }))]
    .map((l) => ({ ...l, jobs: l.jobs.filter((j) => j.session_id === id && isUnfinished(j)) }))
    .filter((l) => l.jobs.length > 0);
}
