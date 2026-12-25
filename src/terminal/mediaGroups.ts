// Splits the media strip's items into groups that arrived together, and makes
// the labels for the dividers between the groups.

import type { MediaItem } from "@/types";

/** Items that arrived together. */
export interface MediaGroup {
  /** The id of the group's first item, which stays the same as the group grows. */
  key: string;
  /** Each item with its index in the terminal's full list, which is the index
   *  that the viewer opens. */
  entries: { item: MediaItem; index: number }[];
}

/** Splits `items`, oldest first, into groups. A new group starts when the user
 *  sent a message since the previous item, or when more than `gapMinutes`
 *  passed since then. With `gapMinutes` 0, only messages start a group. The
 *  time limit is also ignored between two items if either has no timestamp. */
export function groupMedia(items: MediaItem[], gapMinutes: number): MediaGroup[] {
  const groups: MediaGroup[] = [];
  items.forEach((item, index) => {
    const prev = items[index - 1];
    // NaN when a timestamp is missing, and NaN is never larger than the limit.
    const gapMs = prev ? Date.parse(item.timestamp) - Date.parse(prev.timestamp) : 0;
    const starts =
      !prev || prev.turn !== item.turn || (gapMinutes > 0 && gapMs > gapMinutes * 60_000);
    if (starts) groups.push({ key: item.id, entries: [] });
    groups[groups.length - 1].entries.push({ item, index });
  });
  return groups;
}

const clock = (d: Date) => d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
const day = (d: Date) => d.toLocaleDateString(undefined, { month: "short", day: "numeric" });

/** The date of `item`, or null if it has no timestamp. */
function dateOf(item: MediaItem): Date | null {
  const d = new Date(item.timestamp);
  return Number.isNaN(d.getTime()) ? null : d;
}

/** The short label on a group's divider: the time of its first item if that was
 *  today, otherwise the day. Empty if the item has no timestamp. */
export function groupLabel(group: MediaGroup, now: Date): string {
  const start = dateOf(group.entries[0].item);
  if (!start) return "";
  return start.toDateString() === now.toDateString() ? clock(start) : day(start);
}

/** The divider's tooltip, such as "3 items, Dec 24, 10:42 AM to 10:44 AM". */
export function groupTitle(group: MediaGroup): string {
  const { entries } = group;
  const count = entries.length === 1 ? "1 item" : `${entries.length} items`;
  const start = dateOf(entries[0].item);
  const end = dateOf(entries[entries.length - 1].item);
  if (!start || !end) return count;
  const from = `${day(start)}, ${clock(start)}`;
  const sameDay = start.toDateString() === end.toDateString();
  const to = sameDay ? clock(end) : `${day(end)}, ${clock(end)}`;
  return sameDay && clock(start) === to ? `${count}, ${from}` : `${count}, ${from} to ${to}`;
}
