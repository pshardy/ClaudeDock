// Sessions of docks on other PCs, in the shape that the session list works on.
//
// They get the same groups, order, filter and "needs you" count as local ones.
// `Session.remote` is set on them, and everything that acts on a session looks
// at it first, because window handles, process ids and folders of another PC
// mean nothing here.

import { PRIORITY } from "@/lib/grouping";
import { pcColor } from "@/lib/pcColor";
import type { Activity, RemotePcView, RemoteSessionView, Session } from "@/types";

/** How a PC is shown: its name and its color. */
export interface PcMark {
  name: string;
  color: string;
}

export function markOf(pc: RemotePcView): PcMark {
  return { name: pc.name, color: pcColor(pc.name, pc.color) };
}

function toSession(pc: RemotePcView, s: RemoteSessionView): Session {
  const reachable = pc.status === "connected";
  // An unreachable session's state is not known, so it also asks for nothing.
  const known = reachable && Object.keys(PRIORITY).includes(s.activity);
  return {
    session_id: s.key,
    cwd: s.cwd,
    repo_root: s.repo_root,
    project: s.project,
    worktree: s.worktree,
    host: s.host,
    name: s.name,
    ai_title: s.ai_title,
    custom_name: s.custom_name,
    activity: known ? (s.activity as Activity) : "unknown",
    activity_since: s.activity_since,
    updated_at: s.updated_at,
    started_at: s.started_at,
    current_task: s.current_task,
    waiting_message: s.waiting_message,
    last_reply: s.last_reply,
    model: s.model,
    context_pct: s.context_pct,
    status_ts: s.status_ts,
    agents: s.agents,
    muted: s.muted,
    ended_at: s.ended_at,
    end_reason: s.end_reason,
    pid: 0,
    status_raw: null,
    version: null,
    kind: null,
    ide: null,
    dock_terminal_id: null,
    plan_review: null,
    remote: {
      pc: pc.id,
      mark: markOf(pc),
      reachable,
      lastContact: pc.last_contact,
      id: s.id,
      terminalId: s.terminal,
      terminalKey: s.terminal_key,
    },
  };
}

export function remoteSessions(pcs: RemotePcView[]): Session[] {
  return pcs.flatMap((pc) => pc.sessions.map((s) => toSession(pc, s)));
}

/** The PC that a group heading names. `null` when all its sessions run on this
 *  PC, and "mixed" when they run on several. */
export function pcOfGroup(sessions: Session[]): PcMark | "mixed" | null {
  const first = sessions[0]?.remote;
  if (sessions.some((s) => s.remote?.pc !== first?.pc)) return "mixed";
  return first?.mark ?? null;
}

/** Whether a stored session id belongs to a PC that is set up but has not sent
 *  its sessions since the dock started. The manual order must not forget them. */
export function isPending(sessionId: string, pcs: RemotePcView[]): boolean {
  return pcs.some((pc) => !pc.sessions_known && sessionId.startsWith(`pc/${pc.id}/`));
}
