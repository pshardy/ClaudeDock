// Links between the terminal text and the media strip.
//
// Claude Code prints an image only as text. A pasted image appears as
// `[Image #N]` and a Read of an image as `Read(path)`. mediaLinks turns that
// text into an xterm link when an image in the strip matches it. Hovering the
// link highlights the thumbnail, and Ctrl+click opens the image in the viewer.
// The match uses the transcript, not the disk, so it still works after Claude
// deletes a scratchpad screenshot.
//
// findMediaLine does the reverse. It finds the terminal line that refers to a
// thumbnail, so the pane can highlight it while the thumbnail is hovered.
//
// Register mediaLinks before filePathLinks. xterm prefers the link from the
// earlier provider when 2 cover the same cell, so `Read(shot.png)` opens the
// viewer instead of the file. The viewer's Open button still opens the file.

import type { ILink, ILinkProvider, Terminal } from "@xterm/xterm";
import { basename } from "@/lib/format";
import type { MediaItem } from "@/types";
import { spansAt, type Span } from "./fileLinks";

const PASTE_REF = /\[Image #(\d+)\]/g;
/** `Read(` and its argument, up to the closing parenthesis on the same span. */
const READ_REF = /Read\(([^)]+)\)/g;

/** A path in a comparable form: backslashes, no `file:` prefix, lower case. */
function normalize(path: string): string {
  return path
    .trim()
    .replace(/^file:\/+/i, "")
    .replace(/\//g, "\\")
    .toLowerCase();
}

/** Whether `shown`, the path in a `Read(...)` line, names `filePath`, the path
 *  Claude passed to Read. Claude Code shows paths inside `cwd` relative to it,
 *  and may shorten a long path with an ellipsis, so an exact match is only
 *  one of the cases. */
export function readPathMatches(shown: string, filePath: string, cwd: string): boolean {
  const file = normalize(filePath);
  // Extra detail after the path, such as a line range, is not part of it.
  const text = normalize(shown.split(" · ")[0]);
  if (!text) return false;
  // A shortened path keeps its end, so only the part after the ellipsis can
  // be compared.
  const ellipsis = text.lastIndexOf("…");
  if (ellipsis >= 0) {
    const tail = text.slice(ellipsis + 1);
    return tail.length > 0 && file.endsWith(tail);
  }
  if (file === text) return true;
  if (/^[a-z]:\\|^\\\\/.test(text)) return false;
  const rel = text.replace(/^~\\/, "").replace(/^\.\\/, "");
  return file === normalize(`${cwd}\\${rel}`) || file.endsWith(`\\${rel}`);
}

/** The newest item that `[Image #n]` refers to. */
function pasteItem(items: MediaItem[], n: number): MediaItem | undefined {
  for (let i = items.length - 1; i >= 0; i--) {
    const s = items[i].source;
    if (s.kind === "paste" && s.n === n) return items[i];
  }
  return undefined;
}

/** The video or named image item whose file `shown`, a file link's text,
 *  names. A trailing `:line` suffix is ignored. */
export function namedItem(items: MediaItem[], shown: string, cwd: string): MediaItem | undefined {
  const path = shown.replace(/:\d+(?:[-:]\d+)?$/, "");
  return items.find(
    (i) =>
      (i.source.kind === "video" || i.source.kind === "file") &&
      readPathMatches(path, i.source.filePath, cwd),
  );
}

/** The newest Read item whose path matches `shown`. A named image file counts
 *  too, because the strip skips a Read of a file it already shows from a
 *  mention. */
export function readItem(items: MediaItem[], shown: string, cwd: string): MediaItem | undefined {
  for (let i = items.length - 1; i >= 0; i--) {
    const s = items[i].source;
    if ((s.kind === "read" || s.kind === "file") && readPathMatches(shown, s.filePath, cwd)) {
      return items[i];
    }
  }
  return undefined;
}

interface Found {
  item: MediaItem;
  text: string;
  start: { x: number; y: number };
  end: { x: number; y: number };
}

function findInSpan(span: Span, items: MediaItem[], cwd: string, y: number, out: Map<string, Found>) {
  const add = (item: MediaItem | undefined, index: number, text: string) => {
    if (!item) return;
    const start = span.at[index];
    const end = span.at[index + text.length - 1];
    if (!start || !end || start.y > y || end.y < y) return;
    out.set(`${start.y}:${start.x}`, { item, text, start, end });
  };
  for (const m of span.text.matchAll(PASTE_REF)) {
    add(pasteItem(items, Number(m[1])), m.index, m[0]);
  }
  for (const m of span.text.matchAll(READ_REF)) {
    add(readItem(items, m[1], cwd), m.index, m[0]);
  }
}

/** A link provider for `[Image #N]` and `Read(path)` text that matches an
 *  image in `items()`, the hovered terminal's strip. */
export function mediaLinks(
  term: Terminal,
  items: () => MediaItem[],
  cwd: string,
  handlers: {
    hover: (item: MediaItem) => void;
    leave: () => void;
    open: (item: MediaItem) => void;
  },
): ILinkProvider {
  return {
    provideLinks(y, callback) {
      const list = items();
      if (list.length === 0) {
        callback(undefined);
        return;
      }
      const found = new Map<string, Found>();
      for (const span of spansAt(term, y)) findInSpan(span, list, cwd, y, found);
      const links: ILink[] = [...found.values()].map((f) => ({
        text: f.text,
        range: { start: f.start, end: f.end },
        activate: (event) => {
          if (event.ctrlKey) handlers.open(f.item);
        },
        hover: () => handlers.hover(f.item),
        leave: () => handlers.leave(),
      }));
      callback(links.length > 0 ? links : undefined);
    },
  };
}

/** How many rows, from the bottom of the buffer, findMediaLine searches. */
const SEARCH_ROWS = 5000;
/** How many rows a wrapped `Read(` line may span before its file name. */
const READ_SPAN_ROWS = 4;

/** The rows (0-based buffer rows, first and last) of the newest terminal text
 *  that refers to `item`, or null if none is in the last SEARCH_ROWS rows.
 *  A pasted image matches `[Image #N]`. A Read matches a row with the file
 *  name that has `Read(` on it or on one of the rows just above it. A video
 *  or a named image file matches a row with its file name. A tool image has
 *  no reference text. */
export function findMediaLine(term: Terminal, item: MediaItem): { first: number; last: number } | null {
  const buf = term.buffer.active;
  const s = item.source;
  const stop = Math.max(0, buf.length - SEARCH_ROWS);
  const text = (y: number) => buf.getLine(y)?.translateToString(true) ?? "";

  if (s.kind === "paste") {
    if (s.n == null) return null;
    const needle = `[Image #${s.n}]`;
    for (let y = buf.length - 1; y >= stop; y--) {
      if (text(y).includes(needle)) return { first: y, last: y };
    }
    return null;
  }
  if (s.kind === "video" || s.kind === "file") {
    const name = basename(s.filePath).toLowerCase();
    for (let y = buf.length - 1; y >= stop; y--) {
      if (text(y).toLowerCase().includes(name)) return { first: y, last: y };
    }
    return null;
  }
  if (s.kind === "read") {
    const name = basename(s.filePath).toLowerCase();
    for (let y = buf.length - 1; y >= stop; y--) {
      if (!text(y).toLowerCase().includes(name)) continue;
      for (let up = y; up >= Math.max(stop, y - READ_SPAN_ROWS); up--) {
        if (text(up).includes("Read(")) return { first: up, last: y };
      }
    }
  }
  return null;
}
