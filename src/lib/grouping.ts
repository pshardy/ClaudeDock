// How the session list is grouped and ordered. Pure functions, `now`-injected,
// kept out of the component so the policy is readable on its own.
//
// GROUPING. Sessions group by the repo their folder is in — `repo_root`, which
// the backend resolves by walking up for a `.git` entry (see `crate::repo`). A
// linked worktree resolves to its main checkout, so a repo's worktree sessions
// sit under the same heading as its main checkout's, and each such row names its
// worktree's branch (`rowLocation` in `@/lib/format`). A folder with no repo
// above it forms a group of its own, so every session has a heading and the row
// itself no longer has to spell out where it is.
//
// OTHER PCS. A session on another PC joins the group of the local repo with the
// same project name (`Session.project`), because the folder differs from PC to
// PC. Without such a repo here, the project gets a group of its own. If two local
// repos have the name, neither is the right one, so the project also gets its
// own group. A folder of another PC outside a repo is a group for that PC only.
// Group keys are stored with the order, the names and the folds, and nothing
// about another PC's folders may be saved here, so those keys hold a hash.
//
// SUB-GROUPS. Inside a repo group, sub-worktrees nest under their parent
// worktree. The backend names a worktree's parent (`Worktree.parent`, see
// `crate::repo` for the naming rule), so `network-tests-chars` nests under
// `network-tests`. A sub-group forms when a parent worktree and its
// sub-worktrees hold two or more sessions in total, even if all of them run in
// the same worktree. A session that would be alone in its sub-group stays a
// plain row, as does every session in the main checkout. Sub-groups exist in
// the session list only; terminals stay flat.
// A sub-group's rows always sit together, at the slot of its first member
// (`clusterRows`), so it sits where its most urgent session would sit.
//
// ORDERING. Two rules, and they pull against each other, which is the whole
// design problem here:
//
//   1. The group that needs you must come first. A repo whose session starts
//      waiting rises to the top the moment it does. That is what the panel is
//      for, and delaying it would be worse than useless.
//   2. Rows must not move under your cursor. The list re-renders every ~2.5s,
//      and a whole group sliding away as you reach for a row is how you click
//      the wrong session.
//
// Rule 1 wins on the way UP and rule 2 wins on the way DOWN. A group's rank
// improves instantly; a rank that got worse is held at its old slot for
// `DEMOTE_SETTLE_MS` first (`effectiveRanks`). So answering a session doesn't
// yank its group out from under you, but a new one asking for you still jumps.
//
// On top of that, `applyFrozenOrder` pins the order outright while the pointer
// is over the list. Rows keep their order while you are aiming at one; the
// pending order lands when the pointer leaves. The freeze covers order only. A
// session that starts while you hover still appears, at the end of its
// sub-group if it belongs to one, or else at the end of its group. If it is the
// second session of its sub-group, the sub-group's heading appears with it and
// pushes the rows below down.

import { basename, parentPath } from "@/lib/format";
import type { Activity, Session, TermInfo } from "@/types";

/** Sort weight per activity: what needs you first, what is done last. */
export const PRIORITY: Record<Activity, number> = {
  waiting: 0,
  // A turn that finished while you weren't looking. It needs nothing from you,
  // so it sorts below a session that does, but above work still running, so a
  // repo with news still rises until you look at it.
  unseen: 1,
  busy: 2,
  // Still doing work (a background task), just not blocking on you — sorts below
  // active work but above idle/done.
  background: 3,
  idle: 4,
  unknown: 5,
};

/** How long a group holds its old slot after its rank gets worse. Long enough
 *  to cover the click you were already making, short enough that a finished
 *  repo doesn't squat at the top. */
export const DEMOTE_SETTLE_MS = 8000;

/** Row order inside a group: state first, then longest-waiting, then most
 *  recent, then a stable id tiebreak so equal rows never swap on a re-render. */
export function compareSessions(a: Session, b: Session): number {
  const byState = PRIORITY[a.activity] - PRIORITY[b.activity];
  if (byState !== 0) return byState;
  if (a.activity === "waiting") {
    // Longest-waiting first — triage order.
    const as = a.activity_since ?? Number.MAX_SAFE_INTEGER;
    const bs = b.activity_since ?? Number.MAX_SAFE_INTEGER;
    if (as !== bs) return as - bs;
  }
  const at = a.updated_at ?? a.started_at ?? 0;
  const bt = b.updated_at ?? b.started_at ?? 0;
  if (bt !== at) return bt - at; // most-recent first
  return a.session_id.localeCompare(b.session_id);
}

/** What a repo heading shows, shared by the session groups and the terminal
 *  groups. Both key on the same lowercased path, so a name the user gives a
 *  repo applies to its heading in both sections. */
export interface GroupHeader {
  /** Lowercased path. The identity the fold state and the freeze both key on;
   *  Windows spells the same path in several cases. */
  key: string;
  /** The repo root, or the session's own folder when it is not in a repo. */
  path: string;
  /** The heading: the user's name for this group, or the folder's name. */
  label: string;
  /** The folder's own name, whatever the user called the group. The rename box
   *  shows it as its placeholder. */
  folderLabel: string;
  /** The user gave this group a name. */
  renamed: boolean;
  /** Shown beside the label only when another group shows the same name.
   *  Sibling checkouts collide often, such as two clones both named "app",
   *  and a rename can collide with a folder name too. */
  qualifier: string;
  /** False when this group is a loose folder, not a repo. */
  isRepo: boolean;
  /** How many members are blocked on you. */
  waiting: number;
}

/** A fresh heading for the group at `path`. `qualifier` stays empty until
 *  `qualifyLabels` runs over the whole set. */
function makeHeader(
  path: string,
  isRepo: boolean,
  names: Record<string, string>,
  key = path.toLowerCase(),
): GroupHeader {
  const folderLabel = basename(path);
  const name = names[key];
  return {
    key,
    path,
    label: name ?? folderLabel,
    folderLabel,
    renamed: name != null,
    qualifier: "",
    isRepo,
    waiting: 0,
  };
}

/** Disambiguate colliding headings with the parent path, the same way the
 *  recent-folders menu does. Counted on what the heading SHOWS, so a group the
 *  user renamed onto another group's folder name is caught too. Only the ones
 *  that actually collide get the extra text. */
function qualifyLabels(groups: GroupHeader[]) {
  const seen = new Map<string, number>();
  for (const g of groups) {
    const n = g.label.toLowerCase();
    seen.set(n, (seen.get(n) ?? 0) + 1);
  }
  for (const g of groups) {
    if ((seen.get(g.label.toLowerCase()) ?? 0) > 1) {
      g.qualifier = parentPath(g.path) || g.path;
    }
  }
}

/** One repo's worth of sessions, as the list renders it. */
export interface SessionGroup extends GroupHeader {
  /** Every member, sub-group members included, already in `compareSessions`
   *  order. The list keeps this flat so that ranking, the hover freeze, the
   *  manual order and dragging all work on one list of rows. */
  sessions: Session[];
  /** Best (lowest) member priority — the group's own rank before hysteresis. */
  rank: number;
  /** The sub-worktree headings inside this repo group, by key. */
  subs: Map<string, GroupHeader>;
  /** The sub-group key of each session that sits in a sub-group, by session
   *  id. A session missing here is a plain row of the repo group. */
  subOf: Map<string, string>;
}

/** One thing a repo group shows below its heading: a plain row, or a
 *  sub-group heading with its rows. */
export type GroupEntry =
  | { kind: "row"; session: Session }
  | { kind: "sub"; sub: GroupHeader; sessions: Session[] };

/** `group.sessions` with each sub-group's members pulled together at the slot
 *  of its first member, and the same order split into entries for rendering.
 *  Members keep their relative order. Pure: the caller decides whether to
 *  store the clustered order back. */
export function clusterRows(group: SessionGroup): {
  sessions: Session[];
  entries: GroupEntry[];
} {
  const entries: GroupEntry[] = [];
  const open = new Map<string, Session[]>();
  for (const s of group.sessions) {
    const key = group.subOf.get(s.session_id);
    const sub = key != null ? group.subs.get(key) : undefined;
    if (key == null || !sub) {
      entries.push({ kind: "row", session: s });
      continue;
    }
    let members = open.get(key);
    if (!members) {
      members = [];
      open.set(key, members);
      entries.push({ kind: "sub", sub, sessions: members });
    }
    members.push(s);
  }
  const sessions = entries.flatMap((e) =>
    e.kind === "row" ? [e.session] : e.sessions,
  );
  return { sessions, entries };
}

/** A short text that stands for `text`, in any case, without showing it. */
function hash(text: string): string {
  let a = 0x811c9dc5;
  let b = 0x9e3779b9;
  for (const c of text.toLowerCase()) {
    const n = c.codePointAt(0)!;
    a = Math.imul(a ^ n, 0x01000193) >>> 0;
    b = Math.imul(b ^ n, 0x85ebca6b) >>> 0;
  }
  return a.toString(36) + b.toString(36);
}

/** The key of a project's group while no folder on this PC is known for it. */
export function projectKey(name: string): string {
  return `project/${hash(name)}`;
}

/** The key of a worktree's sub-group. The same folder can exist on two PCs. */
function nestKey(s: Session, path: string): string {
  return s.remote ? `pc/${s.remote.pc}/${hash(path)}` : path.toLowerCase();
}

/** The folder of each local project, by its lowercased name, or null when two
 *  repos here have that name. */
export function projectPaths(sessions: Session[]): Map<string, string | null> {
  const out = new Map<string, string | null>();
  for (const s of sessions) {
    if (s.remote || !s.project || !s.repo_root) continue;
    const name = s.project.toLowerCase();
    const seen = out.get(name);
    const same = seen === undefined || seen?.toLowerCase() === s.repo_root.toLowerCase();
    out.set(name, same ? s.repo_root : null);
  }
  return out;
}

/** The path that a session's group is keyed on, and whether it is a repo. */
function placeOf(
  s: Session,
  homes: Map<string, string | null>,
): { path: string; key: string; isRepo: boolean } {
  if (!s.remote) {
    const path = s.repo_root ?? s.cwd;
    return { path, key: path.toLowerCase(), isRepo: s.repo_root != null };
  }
  if (!s.project) {
    return { path: s.cwd, key: `pc/${s.remote.pc}/${hash(s.cwd)}`, isRepo: false };
  }
  const home = homes.get(s.project.toLowerCase());
  return home
    ? { path: home, key: home.toLowerCase(), isRepo: true }
    : { path: s.project, key: projectKey(s.project), isRepo: true };
}

/** Find the sub-groups of one repo group and fill `subs` and `subOf`. A
 *  session's nest key is its worktree's parent, or the worktree itself when it
 *  has no parent. A nest key becomes a sub-group when two or more sessions
 *  share it, whether or not they run in the same worktree. */
function findSubs(g: SessionGroup, names: Record<string, string>) {
  const countByNest = new Map<string, number>();
  const nestPath = new Map<string, string>();
  for (const s of g.sessions) {
    if (!s.worktree) continue;
    const path = s.worktree.parent ?? s.worktree.root;
    const key = nestKey(s, path);
    nestPath.set(key, path);
    countByNest.set(key, (countByNest.get(key) ?? 0) + 1);
  }
  for (const [key, count] of countByNest) {
    if (count < 2) continue;
    g.subs.set(key, makeHeader(nestPath.get(key)!, true, names, key));
  }
  for (const s of g.sessions) {
    if (!s.worktree) continue;
    const key = nestKey(s, s.worktree.parent ?? s.worktree.root);
    const sub = g.subs.get(key);
    if (!sub) continue;
    g.subOf.set(s.session_id, key);
    if (s.activity === "waiting") sub.waiting += 1;
  }
  qualifyLabels([...g.subs.values()]);
}

/** Build the groups for one render. Members are sorted; the groups are not
 *  (see `effectiveRanks` and the caller's comparator).
 *
 *  `names` is the user's own name per group key (`@/store/groups`). It belongs
 *  here rather than in the heading, because the name is what decides whether two
 *  headings read alike, and that is what `qualifier` answers.
 *
 *  `remembered` has the folders of projects whose last local session has ended.
 *  A project's group then keeps its key, and with it its name and fold. */
export function buildGroups(
  sessions: Session[],
  names: Record<string, string> = {},
  remembered: Record<string, string> = {},
): SessionGroup[] {
  const homes = new Map<string, string | null>(Object.entries(remembered));
  for (const [name, path] of projectPaths(sessions)) homes.set(name, path);
  const by = new Map<string, SessionGroup>();
  for (const s of sessions) {
    const { path, key, isRepo } = placeOf(s, homes);
    let g = by.get(key);
    if (!g) {
      g = {
        ...makeHeader(path, isRepo, names, key),
        sessions: [],
        rank: PRIORITY.unknown,
        subs: new Map(),
        subOf: new Map(),
      };
      by.set(key, g);
    }
    g.sessions.push(s);
  }

  const groups = [...by.values()];
  for (const g of groups) {
    g.sessions.sort(compareSessions);
    g.waiting = g.sessions.filter((s) => s.activity === "waiting").length;
    g.rank = Math.min(...g.sessions.map((s) => PRIORITY[s.activity]));
    findSubs(g, names);
  }
  qualifyLabels(groups);
  return groups;
}

/** One repo's worth of dock terminals, as the Terminals section renders it. */
export interface TermGroup extends GroupHeader {
  /** Members, in the user's manual order. */
  terms: TermInfo[];
}

/** Group the dock terminals by repo. Unlike sessions, terminals follow the
 *  user's manual order, which Rust owns: a group sits where its first terminal
 *  sits in `terms`, and members keep their relative order. Nothing here
 *  reorders by urgency.
 *
 *  `waitingIds` holds the ids of terminals whose hosted Claude session is
 *  waiting, so a folded heading can still show that count. */
export function buildTermGroups(
  terms: TermInfo[],
  names: Record<string, string>,
  waitingIds: ReadonlySet<string>,
): TermGroup[] {
  const by = new Map<string, TermGroup>();
  for (const t of terms) {
    const path = t.repo_root ?? t.cwd;
    const key = path.toLowerCase();
    let g = by.get(key);
    if (!g) {
      g = { ...makeHeader(path, t.repo_root != null, names), terms: [] };
      by.set(key, g);
    }
    g.terms.push(t);
    if (waitingIds.has(t.id)) g.waiting += 1;
  }
  // A Map iterates in insertion order, which is first-member order here.
  const groups = [...by.values()];
  qualifyLabels(groups);
  return groups;
}

/** The flat terminal order that `term_set_order` takes: each group's members
 *  in turn. This also makes the order contiguous when Rust's order had a
 *  group's terminals spread out, such as A1, B1, A2. */
export function flattenGroups(groups: TermGroup[]): string[] {
  return groups.flatMap((g) => g.terms.map((t) => t.id));
}

/** `items` with the element at `from` moved to index `to`. */
export function moveItem<T>(items: T[], from: number, to: number): T[] {
  if (from === to || from < 0 || from >= items.length) return items;
  const next = items.slice();
  const [moved] = next.splice(from, 1);
  next.splice(Math.max(0, Math.min(to, next.length)), 0, moved);
  return next;
}

/** `stored` with the keys that `next` names put into `next`'s order. Each of
 *  those keys gives up its slot in `stored`, and the slots are filled again in
 *  `next`'s order, so a key that `next` leaves out keeps its exact index. Keys
 *  in `next` that `stored` lacks go at the end.
 *
 *  The manual session order uses this because it remembers groups that are not
 *  on screen. A drag only knows the on-screen groups, and moving those must not
 *  shift where a hidden group will reappear. */
export function reorderWithin(stored: string[], next: string[]): string[] {
  const moving = new Set(next);
  const queue = next.filter((k) => stored.includes(k));
  const out = stored.map((k) => (moving.has(k) ? queue.shift()! : k));
  const placed = new Set(out);
  for (const k of next) {
    if (!placed.has(k)) out.push(k);
  }
  return out;
}

/** One group's remembered rank. `shown` is what the list sorts on, `actual` is
 *  what the sessions currently say, and `changedAt` is when `actual` first
 *  became worse than `shown`.
 *
 *  That last part is the whole point. Timing the hold from any rank change
 *  instead would restart the clock on every step down, so a group that goes
 *  waiting → busy → idle would hold its slot for 8s per step. Worse, a group
 *  whose rank flaps faster than the hold — two sessions taking turns being busy
 *  — would restart the clock forever and never leave the top. */
interface RankSlot {
  shown: number;
  actual: number;
  changedAt: number;
}

/** Per-group rank memory, owned by the component across renders. */
export type RankStore = Map<string, RankSlot>;

/** The rank each group sorts on: improvements land at once, a worse rank waits
 *  out `DEMOTE_SETTLE_MS` first. Mutates `store` (the caller's ref) and prunes
 *  groups that are gone. Calling it twice with the same input is a no-op the
 *  second time, so React's double-render in StrictMode changes nothing. */
export function effectiveRanks(
  groups: SessionGroup[],
  store: RankStore,
  now: number,
): Map<string, number> {
  const out = new Map<string, number>();
  for (const g of groups) {
    const prev = store.get(g.key);
    if (!prev) {
      store.set(g.key, { shown: g.rank, actual: g.rank, changedAt: now });
      out.set(g.key, g.rank);
      continue;
    }
    if (g.rank <= prev.shown) {
      // As good as the slot it holds, or better. Take it now, and put the slot
      // back in sync so the next demotion starts a fresh clock.
      prev.shown = g.rank;
      prev.actual = g.rank;
      prev.changedAt = now;
    } else {
      // Worse than the slot it holds. Start the clock only on the way in — a
      // second, even worse rank rides the clock that is already running.
      if (prev.actual <= prev.shown) prev.changedAt = now;
      prev.actual = g.rank;
      if (now - prev.changedAt >= DEMOTE_SETTLE_MS) {
        prev.shown = g.rank;
        prev.changedAt = now;
      }
    }
    out.set(g.key, prev.shown);
  }
  for (const key of [...store.keys()]) {
    if (!out.has(key)) store.delete(key);
  }
  return out;
}

/** Reorder `items` to match `frozen`, a list of keys captured earlier. Keys not
 *  in `frozen` (things that appeared since) keep their computed order and go at
 *  the end; keys in `frozen` that are gone are simply skipped. `null` means not
 *  frozen — the items pass through untouched. */
export function applyFrozenOrder<T>(
  items: T[],
  keyOf: (item: T) => string,
  frozen: string[] | null,
): T[] {
  if (!frozen) return items;
  const rank = new Map(frozen.map((k, i) => [k, i]));
  const known: T[] = [];
  const fresh: T[] = [];
  for (const item of items) {
    (rank.has(keyOf(item)) ? known : fresh).push(item);
  }
  known.sort((a, b) => rank.get(keyOf(a))! - rank.get(keyOf(b))!);
  return [...known, ...fresh];
}
