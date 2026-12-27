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
