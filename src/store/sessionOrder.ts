// The manual session order, used when the "Session order" setting is "manual".
// It holds two lists: the repo group keys from top to bottom, and the session
// ids from top to bottom. A session's place inside its group is its place in
// the session list, so one flat list serves every group.
//
// This is view state, like the group folds in `@/store/groups`, so it lives in
// the panel's localStorage and never reaches the backend. The setting that
// switches it on is app state and lives in the backend (`sessionOrder`).
//
// SessionList calls `adopt` after each render in manual mode. Anything on
// screen that the lists do not know yet is appended, in the order it was
// rendered, so a new session or group lands at the end and stays there. When
// the user switches from auto to manual, SessionList calls `apply` with the
// order on screen, so the list keeps that order instead of returning to one
// saved before.
//
// Group keys are never pruned. A repo whose sessions all ended keeps its place,
// so the next session started there appears where the user put the group. The
// list grows by one key per repo ever seen, which stays small. Session ids are
// pruned once the session is gone from the backend's list, including the
// "Recently ended" entries. A session reopened from that list therefore keeps
// its place.

import { create } from "zustand";
import { reorderWithin } from "@/lib/grouping";

const GROUPS_KEY = "claudedock.sessionGroupOrder";
const ROWS_KEY = "claudedock.sessionRowOrder";

function loadList(key: string): string[] {
  try {
    const raw = window.localStorage.getItem(key);
    const parsed: unknown = raw ? JSON.parse(raw) : null;
    if (!Array.isArray(parsed)) return [];
    const out: string[] = [];
    for (const k of parsed as unknown[]) {
      if (typeof k === "string" && !out.includes(k)) out.push(k);
    }
    return out;
  } catch {
    // A private-mode or wiped store reads as "nothing saved".
    return [];
  }
}

function writeList(key: string, value: string[]) {
  try {
    window.localStorage.setItem(key, JSON.stringify(value));
  } catch {
    // Failing to persist view state must not break the panel.
  }
}

interface SessionOrderState {
  /** Group keys, top to bottom. */
  groups: string[];
  /** Session ids, top to bottom. */
  rows: string[];
  /** Append the rendered group keys and session ids that the lists lack, and
   *  drop session ids that `knownIds` no longer holds. A null `knownIds`
   *  prunes nothing, for the time before the session list can be trusted.
   *  Does nothing, and causes no render, when both lists are up to date. */
  adopt: (
    groupKeys: string[],
    rowIds: string[],
    knownIds: ReadonlySet<string> | null,
  ) => void;
  /** Give a group's place to its new key, unless that one has a place. */
  moveGroupKey: (from: string, to: string) => void;
  /** Store a new on-screen order after a move. `groupKeys` and `rowIds` hold
   *  only what is on screen; keys that are not on screen keep their places. */
  apply: (groupKeys: string[], rowIds: string[]) => void;
}

export const useSessionOrder = create<SessionOrderState>((set, get) => ({
  groups: loadList(GROUPS_KEY),
  rows: loadList(ROWS_KEY),
  adopt: (groupKeys, rowIds, knownIds) => {
    const { groups, rows } = get();
    const knownGroups = new Set(groups);
    const freshGroups = groupKeys.filter((k) => !knownGroups.has(k));
    const keptRows = knownIds ? rows.filter((id) => knownIds.has(id)) : rows;
    const keptSet = new Set(keptRows);
    const freshRows = rowIds.filter((id) => !keptSet.has(id));
    const next: Partial<SessionOrderState> = {};
    if (freshGroups.length > 0) {
      next.groups = [...groups, ...freshGroups];
      writeList(GROUPS_KEY, next.groups);
    }
    if (freshRows.length > 0 || keptRows.length !== rows.length) {
      next.rows = [...keptRows, ...freshRows];
      writeList(ROWS_KEY, next.rows);
    }
    if (next.groups || next.rows) set(next);
  },
  moveGroupKey: (from, to) => {
    const { groups } = get();
    if (!groups.includes(from) || groups.includes(to)) return;
    const next = groups.map((k) => (k === from ? to : k));
    writeList(GROUPS_KEY, next);
    set({ groups: next });
  },
  apply: (groupKeys, rowIds) => {
    const { groups, rows } = get();
    const nextGroups = reorderWithin(groups, groupKeys);
    const nextRows = reorderWithin(rows, rowIds);
    writeList(GROUPS_KEY, nextGroups);
    writeList(ROWS_KEY, nextRows);
    set({ groups: nextGroups, rows: nextRows });
  },
}));
