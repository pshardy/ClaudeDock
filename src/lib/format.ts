// Small pure display helpers for the panel. Kept dependency-free and `now`-
// injected (rather than calling Date.now internally) so they stay trivially
// testable and deterministic.

import type { Session, Worktree } from "@/types";

/** Last path segment of a Windows or POSIX path — the project folder name. */
export function basename(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts.length ? parts[parts.length - 1] : path;
}

/** The name shown for a session (and the dock terminal hosting it): a manual
 *  rename wins, then the conversation's auto title, then the session-file name,
 *  then the folder. Mirrors the backend precedence the toast uses. */
export function sessionName(
  s: Pick<Session, "custom_name" | "ai_title" | "name" | "cwd">,
): string {
  return (
    s.custom_name?.trim() ||
    s.ai_title?.trim() ||
    s.name?.trim() ||
    basename(s.cwd)
  );
}

/** Everything above the last segment — "C:\Projects" for "C:\Projects\ClaudeDock".
 *  Empty when the path has no parent. A bare drive keeps its separator, so it
 *  reads "D:\" rather than "D:". */
export function parentPath(path: string): string {
  const cut = path.search(/[\\/][^\\/]*$/);
  if (cut <= 0) return "";
  const parent = path.slice(0, cut);
  return /^[A-Za-z]:$/.test(parent) ? `${parent}\\` : parent;
}

/** "parent/leaf" — a compact two-segment tail for secondary text. */
export function shortPath(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  if (parts.length === 0) return path;
  if (parts.length === 1) return parts[0];
  return `${parts[parts.length - 2]}/${parts[parts.length - 1]}`;
}

/** The part of `cwd` that sits below `root` — "src-tauri" for
 *  "D:\Dev\App\src-tauri" under "D:\Dev\App". Empty when the two name the same
 *  folder, which is what a session started at the repo root gives. Falls back to
 *  `shortPath` when `cwd` is not under `root` at all. Separators and case are
 *  both ignored, the way Windows treats paths. */
export function relativePath(cwd: string, root: string): string {
  const tidy = (p: string) => p.replace(/\//g, "\\").replace(/\\+$/, "");
  const a = tidy(cwd);
  const b = tidy(root);
  if (a.toLowerCase() === b.toLowerCase()) return "";
  const prefix = `${b.toLowerCase()}\\`;
  if (a.toLowerCase().startsWith(prefix)) {
    return a.slice(prefix.length).replace(/\\/g, "/");
  }
  return shortPath(cwd);
}

/** Where a row under a repo heading runs, in two parts.
 *
 *  `worktree` is set when the row runs in a linked worktree. It is the
 *  worktree's branch, or its folder name when its HEAD is detached. The heading
 *  names only the main checkout, so this is what tells worktree rows apart.
 *
 *  `path` is the part of `cwd` below the worktree's top folder, or below
 *  `groupPath` for a row outside a worktree. It is empty for a row that runs in
 *  the top folder, which is the common case. */
export function rowLocation(
  cwd: string,
  worktree: Worktree | null,
  groupPath: string,
): { worktree: string | null; path: string } {
  if (worktree == null) {
    return { worktree: null, path: relativePath(cwd, groupPath) };
  }
  return {
    worktree: worktree.branch ?? basename(worktree.root),
    path: relativePath(cwd, worktree.root),
  };
}

/** "Wed 1:00 AM" — weekday + clock time of a reset instant (epoch SECONDS, as
 *  the backend relays it). Always both parts: a bare time can't say which day,
 *  and a bare weekday collides with itself when a weekly reset sits ~7 days out
 *  (next Wednesday reads as today). The companion `countdown` disambiguates the
 *  remaining 7-day wraparound. */
export function resetDayTime(resetsAtSecs: number): string {
  const d = new Date(resetsAtSecs * 1000);
  const day = d.toLocaleDateString(undefined, { weekday: "short" });
  const time = d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
  return `${day} ${time}`;
}

/** Time remaining until an epoch-ms instant. Under a day it's "3h 05m" —
 *  minutes always two digits (and a 0h hour kept), so stacked rows align
 *  digit-for-digit under tabular-nums ("3h 5m" over "8h 14m" shoved the units
 *  out of register). At a day or more, "6d 22h" (zero hours dropped: "6d"),
 *  where minute precision would be noise. `null` once the instant has passed —
 *  the caller decides how to say "now". Floors each unit, like `relativeTime`. */
export function countdown(toMs: number, now: number): string | null {
  const mins = Math.floor((toMs - now) / 60_000);
  if (mins <= 0) return null;
  const hours = Math.floor(mins / 60);
  if (hours < 24) {
    return `${hours}h ${String(mins % 60).padStart(2, "0")}m`;
  }
  const days = Math.floor(hours / 24);
  const h = hours % 24;
  return h ? `${days}d ${h}h` : `${days}d`;
}

/** Elapsed time since an epoch-ms instant, without the "ago" ("42s", "14m",
 *  "3h", "2d") — for duration labels like "waiting 14m". Same floors as
 *  `relativeTime` so the two never disagree about the same instant. */
export function duration(sinceMs: number, now: number): string {
  const secs = Math.max(0, Math.floor((now - sinceMs) / 1000));
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h`;
  return `${Math.floor(hours / 24)}d`;
}

/** Compact relative time from an epoch-ms instant to `now` ("3s", "5m", "2h").
 *  Floors each unit so a label never advances before the unit has fully elapsed
 *  (e.g. 59m30s reads "59m ago", not "1h ago"). */
export function relativeTime(epochMs: number, now: number): string {
  const secs = Math.max(0, Math.floor((now - epochMs) / 1000));
  if (secs < 60) return `${secs}s ago`;
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h ago`;
  return `${Math.floor(hours / 24)}d ago`;
}
