// The confirmation popover, opened by `askConfirm` in @/store/confirm. It uses
// the dock's theme, and it opens where the user clicked, so the answer is a
// short mouse move away. The panel and the Settings window each mount one. The
// panel asks before it closes or promotes a dock terminal, and the Settings
// window asks before it removes the hooks.
//
// Placement: the popover's title line covers the click point, which sits
// CLICK_INSET_X in from the popover's right edge, because the buttons that open
// it are at the right end of their row. The confirm button is then a little
// below and to the left of the pointer, but never under it. The second click
// of a double-click lands on the title, which does nothing. If the popover
// would run past the bottom of the window, it opens above the click point
// instead. It always stays MARGIN inside the window's edges.
//
// Escape, Cancel, or a click outside the popover cancels. A click outside in
// the first DISMISS_GRACE_MS is ignored, so the second click of a double-click
// cannot dismiss the popover the first click opened. Focus moves to Cancel when
// the popover opens, so a repeated Enter cannot confirm by accident, and Tab
// stays on the two buttons.

import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { useConfirm, type OpenConfirm } from "@/store/confirm";

/** Smallest distance between the popover and the window's edges, in px. */
const MARGIN = 8;
/** How far the click point sits in from the popover's right edge, in px. */
const CLICK_INSET_X = 20;
/** How far the click point sits below the popover's top edge, in px. This puts
 *  it on the title line. */
const CLICK_INSET_Y = 14;
/** Gap between the click point and the popover's bottom edge when the popover
 *  opens above the click, in px. */
const ABOVE_GAP = 6;
/** How long after opening a click outside the popover is ignored, in ms. */
const DISMISS_GRACE_MS = 300;

export function ConfirmPopover() {
  const req = useConfirm((s) => s.open);
  if (!req) return null;
  return <Popover key={req.id} req={req} />;
}

function Popover({ req }: { req: OpenConfirm }) {
  const answer = useConfirm((s) => s.answer);
  const box = useRef<HTMLDivElement>(null);
  const cancel = useRef<HTMLButtonElement>(null);
  const confirm = useRef<HTMLButtonElement>(null);
  const openedAt = useRef(performance.now());
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  const titleId = useId();
  const messageId = useId();

  // The first render is hidden, so it can be measured before it is placed.
  useLayoutEffect(() => {
    const el = box.current;
    if (!el) return;
    const { width, height } = el.getBoundingClientRect();
    const { x, y } = req.anchor;
    const maxLeft = window.innerWidth - MARGIN - width;
    const maxTop = window.innerHeight - MARGIN - height;
    let top = y - CLICK_INSET_Y;
    if (top > maxTop) top = y - ABOVE_GAP - height;
    setPos({
      left: Math.max(MARGIN, Math.min(x + CLICK_INSET_X - width, maxLeft)),
      top: Math.max(MARGIN, Math.min(top, maxTop)),
    });
  }, [req.anchor]);

  // Escape cancels from anywhere in the window. The listener is on the window,
  // so it works even if focus has left the popover.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      answer(false);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [answer]);

  // Focus Cancel on open. After a keyboard-opened popover closes, return focus
  // to the element that opened it, if that element is still in the page.
  useEffect(() => {
    const previous = document.activeElement;
    cancel.current?.focus();
    return () => {
      if (req.anchor.fromKeyboard && previous instanceof HTMLElement && previous.isConnected) {
        previous.focus();
      }
    };
  }, [req.anchor.fromKeyboard]);

  // Keep Tab on the two buttons.
  const trapTab = (e: React.KeyboardEvent) => {
    if (e.key !== "Tab") return;
    e.preventDefault();
    const next = document.activeElement === cancel.current ? confirm.current : cancel.current;
    next?.focus();
  };

  return (
    <div
      className="fixed inset-0 z-50"
      onClick={() => {
        if (performance.now() - openedAt.current >= DISMISS_GRACE_MS) answer(false);
      }}
      onContextMenu={(e) => e.preventDefault()}
    >
      <div
        ref={box}
        role="alertdialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={messageId}
        onClick={(e) => e.stopPropagation()}
        onKeyDown={trapTab}
        style={
          pos
            ? { left: pos.left, top: pos.top }
            : { left: req.anchor.x, top: req.anchor.y, visibility: "hidden" }
        }
        className="fixed w-68 max-w-[calc(100vw-16px)] rounded-md border border-border bg-popover p-3 text-popover-foreground shadow-lg"
      >
        <h2 id={titleId} className="break-words text-xs font-semibold">
          {req.title}
        </h2>
        <p id={messageId} className="mt-1 text-xs leading-relaxed text-muted-foreground">
          {req.message}
        </p>
        <div className="mt-3 flex justify-end gap-2">
          <Button ref={cancel} variant="ghost" size="xs" onClick={() => answer(false)}>
            Cancel
          </Button>
          <Button
            ref={confirm}
            variant={req.destructive ? "destructive" : "default"}
            size="xs"
            onClick={() => answer(true)}
          >
            {req.confirmLabel}
          </Button>
        </div>
      </div>
    </div>
  );
}
