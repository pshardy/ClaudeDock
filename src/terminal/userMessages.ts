// Finds the messages the user sent to Claude Code in a terminal's buffer, and
// steps between them for the arrow buttons below the terminal.
//
// The rows are searched again on every step instead of being remembered,
// because Claude Code clears and reprints its whole history when the terminal
// is resized.

import type { IMarker, Terminal } from "@xterm/xterm";

/** The buffer rows (0-based, first and last) of one message. */
export interface MessageRows {
  first: number;
  last: number;
}

/** The first character of a sent message: `❯` for a prompt or a slash command,
 *  `>` where the font has no `❯`, and `!` for a shell command. */
const MESSAGE_START = /^[❯>!]$/;

/** Every message the user sent that is still in the buffer, oldest first.
 *
 *  Claude Code prints a sent message on a coloured background, and its first
 *  row starts with one of the MESSAGE_START characters. The input box and the
 *  selected entry of a menu start with `❯` too, but they have no background.
 *  Diff rows have a background but start with a space or a line number. */
export function findUserMessages(term: Terminal): MessageRows[] {
  const buf = term.buffer.active;
  const cell = buf.getNullCell();
  const messages: MessageRows[] = [];
  // The message whose rows are being read. It ends at the first row that has
  // no background.
  let open: MessageRows | null = null;
  for (let y = 0; y < buf.length; y++) {
    const line = buf.getLine(y);
    if (!line?.getCell(0, cell) || cell.isBgDefault()) {
      open = null;
    } else if (!line.isWrapped && MESSAGE_START.test(cell.getChars())) {
      open = { first: y, last: y };
      messages.push(open);
    } else if (open) {
      open.last = y;
    }
  }
  return messages;
}

/** The message to go to from the current scroll position, or null if the buffer
 *  has no messages. A step up from the oldest message goes to the newest one,
 *  and a step down from the newest goes to the oldest.
 *
 *  `current` marks the message of the previous step. While it is on screen, the
 *  step starts from it. This matters near the end of the buffer, where several
 *  messages can be on screen and the terminal cannot scroll any further.
 *
 *  Without such a message, a step from the bottom starts after the newest
 *  message: up goes to the newest one, even if it is already on screen, and
 *  down goes to the oldest. From any other position, the step starts at the top row
 *  of the screen. */
export function stepUserMessage(
  term: Terminal,
  direction: "up" | "down",
  current: IMarker | null,
): MessageRows | null {
  const buf = term.buffer.active;
  const top = buf.viewportY;
  const onScreen =
    current && !current.isDisposed && current.line >= top && current.line < top + term.rows;
  const messages = findUserMessages(term);
  const from = onScreen ? current.line : top === buf.baseY ? buf.length : top;
  return direction === "down"
    ? (messages.find((m) => m.first > from) ?? messages[0] ?? null)
    : (messages.filter((m) => m.first < from).pop() ?? messages[messages.length - 1] ?? null);
}
