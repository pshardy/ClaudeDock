// The row of conversation buttons between the terminal and the media strip.
//
// It is kept away from the window header so that a click meant for the
// conversation cannot hit the link or hide button. For the same reason its
// buttons are on the right, while the media strip's collapse button is on the
// left. Buttons that act on the selected terminal's conversation belong here.

import { ArrowDown, ArrowUp, RotateCcw } from "lucide-react";

const BUTTON =
  "flex h-6 w-8 shrink-0 items-center justify-center rounded text-muted-foreground transition-colors";
const BUTTON_HOVER = "hover:bg-accent hover:text-foreground";

export function ConversationBar({
  atLatest,
  onReturnToLatest,
  onStepMessage,
}: {
  /** Whether the terminal is scrolled to the bottom, which dims the button that
   *  goes there. */
  atLatest: boolean;
  onReturnToLatest: () => void;
  /** Goes to the user's previous ("up") or next ("down") message. */
  onStepMessage: (direction: "up" | "down") => void;
}) {
  return (
    <div
      // Keeps the keyboard focus in the terminal when a button is clicked.
      onMouseDown={(e) => e.preventDefault()}
      className="flex shrink-0 select-none items-center justify-end gap-1 border-t border-border px-2 py-1"
    >
      <span className="text-xs text-muted-foreground">Your messages</span>
      <button
        type="button"
        onClick={onReturnToLatest}
        // Not `disabled`, so that a click on the dimmed button still leaves the
        // keyboard focus in the terminal.
        aria-disabled={atLatest}
        title={atLatest ? "Already at the latest output" : "Return to the latest output"}
        aria-label="Return to the latest output"
        className={`${BUTTON} ${atLatest ? "opacity-30" : BUTTON_HOVER}`}
      >
        <RotateCcw size={14} />
      </button>
      <button
        type="button"
        onClick={() => onStepMessage("up")}
        title="Go to your previous message (loops to the newest)"
        aria-label="Go to your previous message"
        className={`${BUTTON} ${BUTTON_HOVER}`}
      >
        <ArrowUp size={14} />
      </button>
      <button
        type="button"
        onClick={() => onStepMessage("down")}
        title="Go to your next message (loops to the oldest)"
        aria-label="Go to your next message"
        className={`${BUTTON} ${BUTTON_HOVER}`}
      >
        <ArrowDown size={14} />
      </button>
    </div>
  );
}
