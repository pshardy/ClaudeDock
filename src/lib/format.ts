// Small pure display helpers for the panel. Kept dependency-free and `now`-
// injected (rather than calling Date.now internally) so they stay trivially
// testable and deterministic.

/** Last path segment of a Windows or POSIX path — the project folder name. */
export function basename(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts.length ? parts[parts.length - 1] : path;
}

/** "parent/leaf" — a compact two-segment tail for secondary text. */
export function shortPath(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  if (parts.length === 0) return path;
  if (parts.length === 1) return parts[0];
  return `${parts[parts.length - 2]}/${parts[parts.length - 1]}`;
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
