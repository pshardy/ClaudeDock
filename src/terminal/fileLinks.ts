// Detects file paths in terminal output so a Ctrl+click can open them.
//
// Claude Code prints file references as plain text: `src/main.rs:42`,
// `D:\Dev\x\README.md`, `file:///D:/Dev/x/a.ts`. None of them arrive as a link,
// so filePathLinks finds them in the buffer when the mouse enters a row. An
// absolute path may also contain spaces (see `spacedVariants`).
//
// A long path often spans 2 rows. Claude's renderer breaks it at the pane's
// width with a real line break and indents the next row, so xterm does not mark
// the second row as a soft wrap. The provider therefore joins a row with the
// rows that continue it (see `continues`) and matches paths in the joined text.
// It also matches the hovered row on its own, in case the join was wrong, and
// the backend's existence check picks the real path.

import type { ILink, ILinkProvider, Terminal } from "@xterm/xterm";

/** Text that may be a file path: an optional `file://` prefix and drive
 *  letter, the path, and an optional `:line`, `:line:col` or `:line-line`
 *  suffix. The lookbehind stops a match from starting partway through a URL or
 *  another path. The last character cannot be a period, so a path that ends a
 *  sentence leaves the period out. This only finds candidates: the backend
 *  decides which ones exist. */
export const PATH_CANDIDATE =
  /(?<![\w.~@+%\-\\/:])(?:file:\/\/\/?)?(?:[A-Za-z]:)?[\w.~@+%\-\\/]*[\w~@+%\-\\/](?::\d+(?:[-:]\d+)?)?/g;

/** A `:line`, `:line:col` or `:line-line` suffix at the end of a candidate. */
const LINE_SUFFIX = /:\d+(?:[-:]\d+)?$/;

/** Whether a candidate is worth asking the backend about: it contains a path
 *  separator, or its name has an extension. */
export function looksLikePath(text: string): boolean {
  const path = text.replace(LINE_SUFFIX, "");
  return /[\\/]/.test(path) || /\.[A-Za-z0-9]{1,10}$/.test(path);
}

/** A candidate that starts like an absolute path: a drive letter, `file:` or
 *  `~`. Only these are extended across spaces (see `spacedVariants`). */
const ABSOLUTE_START = /^(?:file:|[A-Za-z]:|~)/i;

/** One space-separated word of a path, matched at a fixed position. */
const PATH_WORD = /[\w.~@+%\-\\/]*[\w~@+%\-\\/](?::\d+(?:[-:]\d+)?)?/y;

/** How many space-separated words an absolute path may be extended across. */
const MAX_SPACED_WORDS = 4;

/** The match, plus the match extended across each of the next few
 *  space-separated words when it starts like an absolute path. A path such as
 *  `D:\Dev\My Projects\x.md` contains a space, and PATH_CANDIDATE stops at it.
 *  The existence check and the longest-match rule pick the real path. Relative
 *  paths are not extended, because a relative path followed by prose would
 *  produce many candidates for little gain. */
function spacedVariants(text: string, index: number, match: string): string[] {
  const variants = [match];
  if (!ABSOLUTE_START.test(match)) return variants;
  let current = match;
  let pos = index + match.length;
  for (let i = 0; i < MAX_SPACED_WORDS; i++) {
    if (LINE_SUFFIX.test(current) || text[pos] !== " ") break;
    PATH_WORD.lastIndex = pos + 1;
    const word = PATH_WORD.exec(text);
    if (!word) break;
    current += " " + word[0];
    pos += 1 + word[0].length;
    variants.push(current);
  }
  return variants;
}

/** How many rows above and below the hovered row a path may continue onto. */
const MAX_CONTINUATION_ROWS = 4;

/** One buffer row. `text` holds every cell, and `x` holds the cell column of
 *  each UTF-16 code unit in it: a wide character fills 2 cells and a surrogate
 *  pair is 2 code units, so a string index is not always a column. `end` is the
 *  index just past the last non-blank character. */
interface Row {
  text: string;
  x: number[];
  end: number;
  wrapped: boolean;
}

/** Read buffer row `y` (0-based), or null past the end of the buffer. */
function readRow(term: Terminal, y: number): Row | null {
  const line = term.buffer.active.getLine(y);
  if (!line) return null;
  let text = "";
  const x: number[] = [];
  for (let col = 0; col < line.length; col++) {
    const cell = line.getCell(col);
    if (!cell || cell.getWidth() === 0) continue; // second half of a wide char
    const chars = cell.getChars() || " ";
    text += chars;
    for (let i = 0; i < chars.length; i++) x.push(col);
  }
  return { text, x, end: text.trimEnd().length, wrapped: line.isWrapped };
}

/** Whether row `next` continues the text of row `prev`. xterm marks its own
 *  soft wraps with isWrapped. Claude's renderer breaks a long word at the
 *  pane's width instead, so a row whose text reaches the last 2 columns,
 *  followed by an indented row, also counts. The last column may stay blank,
 *  which is why 2 columns are allowed. */
function continues(prev: Row, next: Row, cols: number): boolean {
  if (next.wrapped) return true;
  if (prev.end === 0) return false;
  return prev.x[prev.end - 1] >= cols - 2 && /^\s+\S/.test(next.text);
}

/** Text assembled from one or more rows, with the 1-based cell of each code
 *  unit, the form xterm's link ranges use. */
export interface Span {
  text: string;
  at: { x: number; y: number }[];
}

/** Rows `top` to `bottom` (0-based) joined into one span. A continuation row
 *  loses its indentation, and a row loses its trailing blanks unless xterm
 *  soft-wrapped the next row, because then the blanks are real text. */
function joinRows(rows: Row[], top: number): Span {
  const span: Span = { text: "", at: [] };
  rows.forEach((row, i) => {
    const next = rows[i + 1];
    const from = i === 0 || row.wrapped ? 0 : row.text.search(/\S/);
    const to = next?.wrapped ? row.text.length : row.end;
    for (let k = Math.max(from, 0); k < to; k++) {
      span.text += row.text[k];
      span.at.push({ x: row.x[k] + 1, y: top + i + 1 });
    }
  });
  return span;
}

/** A path candidate and the cells it covers, 1-based and inclusive. */
export interface Candidate {
  text: string;
  start: { x: number; y: number };
  end: { x: number; y: number };
}

/** The text around row `y` (1-based, as provideLinks gives it): first the
 *  hovered row joined with the rows that continue it, when there are any,
 *  then the hovered row alone. */
export function spansAt(term: Terminal, y: number): Span[] {
  const cache = new Map<number, Row | null>();
  const row = (i: number) => {
    if (!cache.has(i)) cache.set(i, i < 0 ? null : readRow(term, i));
    return cache.get(i) ?? null;
  };
  const y0 = y - 1;
  if (!row(y0)) return [];

  let top = y0;
  while (y0 - top < MAX_CONTINUATION_ROWS) {
    const above = row(top - 1);
    if (!above || !continues(above, row(top)!, term.cols)) break;
    top--;
  }
  let bottom = y0;
  while (bottom - y0 < MAX_CONTINUATION_ROWS) {
    const below = row(bottom + 1);
    if (!below || !continues(row(bottom)!, below, term.cols)) break;
    bottom++;
  }

  const spans = [joinRows([row(y0)!], y0)];
  if (top !== bottom) {
    const rows: Row[] = [];
    for (let i = top; i <= bottom; i++) rows.push(row(i)!);
    spans.unshift(joinRows(rows, top));
  }
  return spans;
}

/** The path candidates that cover row `y` (1-based, as provideLinks gives
 *  it): those in the hovered row joined with the rows that continue it, and
 *  those in the hovered row alone. */
export function candidatesAt(term: Terminal, y: number): Candidate[] {
  const spans = spansAt(term, y);
  const found = new Map<string, Candidate>();
  for (const span of spans) {
    for (const m of span.text.matchAll(PATH_CANDIDATE)) {
      if (!looksLikePath(m[0])) continue;
      for (const text of spacedVariants(span.text, m.index, m[0])) {
        const start = span.at[m.index];
        const end = span.at[m.index + text.length - 1];
        if (start.y > y || end.y < y) continue;
        const key = `${start.y}:${start.x}-${end.y}:${end.x}`;
        found.set(key, { text, start, end });
      }
    }
  }
  return [...found.values()];
}

/** Whether 2 candidates share a cell. */
function overlaps(a: Candidate, b: Candidate): boolean {
  const pos = (p: { x: number; y: number }) => p.y * 1_000_000 + p.x;
  return pos(a.start) <= pos(b.end) && pos(b.start) <= pos(a.end);
}

/** A link provider for plain-text file paths. `exists` reports which
 *  candidates name a real file or folder; only those become links. When 2
 *  real candidates overlap, the longer one wins, so a path joined across rows
 *  beats the fragment on the hovered row. */
export function filePathLinks(
  term: Terminal,
  exists: (candidates: string[]) => Promise<boolean[]>,
  activate: (event: MouseEvent, text: string) => void,
  hover?: {
    enter: (event: MouseEvent, text: string) => void;
    leave: () => void;
  },
): ILinkProvider {
  return {
    provideLinks(y, callback) {
      const candidates = candidatesAt(term, y);
      if (candidates.length === 0) {
        callback(undefined);
        return;
      }
      exists(candidates.map((c) => c.text))
        .then((ok) => {
          const real = candidates
            .filter((_, i) => ok[i])
            .sort((a, b) => b.text.length - a.text.length);
          const kept: Candidate[] = [];
          for (const c of real) {
            if (!kept.some((k) => overlaps(k, c))) kept.push(c);
          }
          const links: ILink[] = kept.map((c) => ({
            text: c.text,
            range: { start: c.start, end: c.end },
            activate,
            hover: hover && ((event: MouseEvent, text: string) => hover.enter(event, text)),
            leave: hover && (() => hover.leave()),
          }));
          callback(links.length > 0 ? links : undefined);
        })
        .catch(() => callback(undefined));
    },
  };
}
