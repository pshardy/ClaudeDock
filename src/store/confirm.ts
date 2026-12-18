// The one confirmation popover a window can show at a time. Code that needs a
// yes or no from the user calls `askConfirm`, which opens the popover and
// resolves when the user answers. ConfirmPopover renders the open request, so
// a window that calls `askConfirm` must mount it once. App and SettingsApp do.

import { create } from "zustand";

/** Where the popover opens, in CSS pixels from the top left of the window's
 *  viewport. */
export interface ConfirmAnchor {
  x: number;
  y: number;
  /** Whether a keyboard opened the popover. Focus then returns to the element
   *  that had it when the popover closes. After a mouse click it does not,
   *  because a refocused row button would keep its row's buttons shown. */
  fromKeyboard: boolean;
}

export interface ConfirmRequest {
  anchor: ConfirmAnchor;
  title: string;
  message: string;
  /** The label of the button that confirms. */
  confirmLabel: string;
  /** Whether confirming ends something. The confirm button then uses the
   *  destructive color. */
  destructive: boolean;
}

export interface OpenConfirm extends ConfirmRequest {
  /** Increases with each request, so a new request remounts the popover and
   *  measures and places it again. */
  id: number;
  resolve: (ok: boolean) => void;
}

interface ConfirmState {
  open: OpenConfirm | null;
  /** Closes the popover and resolves its request with `ok`. */
  answer: (ok: boolean) => void;
}

let nextId = 1;

export const useConfirm = create<ConfirmState>((set, get) => ({
  open: null,
  answer: (ok) => {
    const req = get().open;
    if (!req) return;
    set({ open: null });
    req.resolve(ok);
  },
}));

/** Opens the confirmation popover at `request.anchor`. Resolves to true if the
 *  user confirms. Resolves to false if the user cancels, presses Escape or
 *  clicks outside the popover, or if a newer request replaces this one. */
export function askConfirm(request: ConfirmRequest): Promise<boolean> {
  return new Promise((resolve) => {
    useConfirm.getState().open?.resolve(false);
    useConfirm.setState({ open: { ...request, id: nextId++, resolve } });
  });
}

/** The anchor for a popover opened by a click on `e.currentTarget`. A mouse
 *  click anchors at the pointer. A click from the keyboard has no pointer
 *  position, so it anchors at the centre of the element instead. Call it
 *  before the handler's first `await`, because React clears `currentTarget`
 *  once the handler returns. */
export function anchorOf(e: React.MouseEvent): ConfirmAnchor {
  if (e.detail > 0) return { x: e.clientX, y: e.clientY, fromKeyboard: false };
  const r = e.currentTarget.getBoundingClientRect();
  return { x: r.left + r.width / 2, y: r.top + r.height / 2, fromKeyboard: true };
}
