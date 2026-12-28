// Dock terminals without a live Claude session, in the shape that the session
// list works on. `Session.bare` is set on them, and their row is `TerminalRow`.
//
// Claude Code needs a few seconds to start, and the dock needs a moment to find
// out which terminal a session runs in, so a terminal is not reported at once.

import { markOf } from "@/lib/remoteSessions";
import type { RemotePcView, RemoteSessionView, RemoteTerm, Session, TermInfo } from "@/types";

/** How long a new terminal counts as starting. */
const START_MS = 15_000;
/** How long a terminal that is not new must be without a session before it is
 *  listed. After a restart of the dock, and between two sessions in one
 *  terminal, it looks as if it had none for a moment. */
const SETTLE_MS = 4_000;

/** What is remembered of a terminal without a session, by its row's id. */
interface Seen {
  /** Since when it has none (epoch ms), or null while it has one. */
  since: number | null;
  /** It had a session before. */
  hosted: boolean;
  /** When it was opened (epoch ms), or null if that was long ago. */
  opened: number | null;
}

/** Owned by the component across renders. */
export interface BareStore {
  seen: Map<string, Seen>;
  /** The PCs whose terminals were listed before, by their id. */
  pcs: Set<string>;
}

export const newBareStore = (): BareStore => ({ seen: new Map(), pcs: new Set() });

/** The rows, the ids that the rows of all terminals have or would have, and when
 *  to call this again because a row will change (epoch ms), or null. Updates `store`. A second call with the same input
 *  changes nothing. */
export function bareTerminals(
  {
    terminals,
    sessions,
    pcs,
  }: {
    terminals: TermInfo[];
    /** The sessions on this PC, or null until the backend knows them. */
    sessions: Session[] | null;
    pcs: RemotePcView[];
  },
  store: BareStore,
  now: number,
): { rows: Session[]; ids: Set<string>; nextAt: number | null } {
  const rows: Session[] = [];
  const ids = new Set<string>();
  let nextAt: number | null = null;
  const later = (at: number) => {
    nextAt = Math.min(nextAt ?? at, at);
  };

  /** What to show for one terminal, or null for no row. `created` is when it was
   *  opened, or null if that was long ago. */
  const stateOf = (
    id: string,
    hosted: boolean,
    alive: boolean,
    created: number | null,
    expected: boolean,
  ): NonNullable<Session["bare"]>["state"] | null => {
    ids.add(id);
    const seen = store.seen.get(id) ?? { since: null, hosted: false, opened: created };
    store.seen.set(id, seen);
    if (hosted) {
      seen.since = null;
      seen.hosted = true;
      return null;
    }
    seen.since ??= now;
    if (!alive) return "exited";
    if (!seen.hosted && created != null && now < created + START_MS) {
      later(created + START_MS);
      return expected ? "starting" : "plain";
    }
    const settled = seen.since + SETTLE_MS;
    if (now < settled) {
      later(settled);
      return null;
    }
    return expected ? "none" : "plain";
  };

  if (sessions) {
    const hosting = new Set(sessions.filter((s) => s.ended_at == null).map((s) => s.dock_terminal_id));
    for (const t of terminals) {
      const id = `term/${t.id}`;
      const state = stateOf(id, hosting.has(t.id), t.alive, t.created_at, t.for_claude);
      if (state) {
        rows.push({
          ...toSession(id, t, state),
          repo_root: t.repo_root,
          worktree: t.worktree,
          dock_terminal_id: t.id,
        });
      }
    }
  }
  for (const pc of pcs) {
    if (!pc.sessions_known) continue;
    const hosting = new Set(pc.sessions.filter((s) => s.ended_at == null).map((s) => s.terminal));
    // That PC's clock can be wrong, so its `created_at` is no help. A terminal
    // that joins the list later is new, and the first ones are not.
    const isListed = store.pcs.has(pc.id);
    for (const t of pc.terminals) {
      const id = `pc/${pc.id}/term/${t.id}`;
      const opened = store.seen.has(id) ? store.seen.get(id)!.opened : isListed ? now : null;
      const state = stateOf(id, hosting.has(t.id), t.alive, opened, t.for_claude);
      if (!state) continue;
      const at = placeOf(t.cwd, pc.sessions);
      rows.push({
        ...toSession(id, t, state),
        ...at,
        remote: {
          pc: pc.id,
          mark: markOf(pc),
          reachable: pc.status === "connected",
          lastContact: pc.last_contact,
          id: "",
          terminalId: t.id,
          terminalKey: t.key,
        },
      });
    }
  }
  store.pcs = new Set(pcs.filter((pc) => pc.sessions_known).map((pc) => pc.id));
  for (const id of [...store.seen.keys()]) {
    if (!ids.has(id)) store.seen.delete(id);
  }
  return { rows, ids, nextAt };
}

/** The repository that a folder on another PC is in. Its dock doesn't say, but a
 *  session in the same place does. A worktree can be inside the main checkout,
 *  so the deepest folder counts. */
function placeOf(
  cwd: string,
  sessions: RemoteSessionView[],
): Pick<Session, "repo_root" | "project" | "worktree"> {
  let best: Pick<Session, "repo_root" | "project" | "worktree"> = { repo_root: null, project: null, worktree: null };
  let depth = 0;
  for (const { repo_root, project, worktree } of sessions) {
    if (repo_root == null) continue;
    for (const place of [{ root: repo_root, worktree: null }, worktree && { root: worktree.root, worktree }]) {
      if (!place || place.root.length <= depth || !isWithin(cwd, place.root)) continue;
      best = { repo_root, project, worktree: place.worktree };
      depth = place.root.length;
    }
  }
  return best;
}

function isWithin(path: string, root: string): boolean {
  const tidy = (p: string) => `${p.replace(/\//g, "\\").replace(/\\+$/, "").toLowerCase()}\\`;
  return tidy(path).startsWith(tidy(root));
}

function toSession(
  id: string,
  t: TermInfo | RemoteTerm,
  state: NonNullable<Session["bare"]>["state"],
): Session {
  return {
    session_id: id,
    bare: { state, alive: t.alive, exitCode: t.exit_code },
    cwd: t.cwd,
    name: t.title,
    started_at: t.created_at,
    host: "Dock",
    activity: "unknown",
    repo_root: null,
    project: null,
    worktree: null,
    dock_terminal_id: null,
    pid: 0,
    ai_title: null,
    custom_name: null,
    status_raw: null,
    updated_at: null,
    version: null,
    kind: null,
    ide: null,
    muted: false,
    plan_review: null,
    current_task: null,
    waiting_message: null,
    last_reply: null,
    activity_since: null,
    model: null,
    context_pct: null,
    status_ts: null,
    agents: 0,
    ended_at: null,
    end_reason: null,
  };
}
