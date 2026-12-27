// The promote and close actions of a dock terminal, shared by the terminal row
// in the Terminals section and the session row of the Claude session running
// inside that terminal. Both rows show the same two hover buttons.
//
// Both actions end the shell and anything running in it, so each one first
// asks for confirmation in the panel's popover (see ConfirmPopover), which
// opens where the user clicked. Closing an exited terminal only removes its
// row, so that close does not ask.

import { invoke } from "@tauri-apps/api/core";
import { anchorOf, askConfirm } from "@/store/confirm";
import { useSessions } from "@/store/sessions";

/** Terminal ids with a promote in flight or done. The set is shared because two
 *  rows can promote one terminal: its row in the Terminals section and the row
 *  of the session running inside it. Ids are never reused, so an id stays here
 *  after a successful promote. It is removed on failure, so a retry works. */
const promoting = new Set<string>();

/** Click handlers that close or promote the dock terminal `termId`, each after a
 *  confirmation. `sessionId` is the live Claude session inside it, or null for
 *  a bare shell. `name` is the name the row shows, which the confirmation
 *  quotes. `alive` is false for a terminal whose shell has exited. `pc` is set
 *  for a terminal on another PC, which can be closed but not promoted. Both
 *  handlers stop propagation, so the row under the button does not also
 *  receive the click. */
export function useTerminalActions(
  termId: string,
  sessionId: string | null,
  name: string,
  alive: boolean,
  pc?: { id: string; name: string },
) {
  const end = () =>
    pc
      ? invoke("remote_close", { pc: pc.id, id: termId }).catch((err: unknown) => {
          useSessions
            .getState()
            .setFocusError(typeof err === "string" ? err : "Couldn't close that terminal.");
        })
      : invoke("term_close", { id: termId }).catch(() => {});

  const close = (e: React.MouseEvent) => {
    e.stopPropagation();
    if (!alive) {
      void end();
      return;
    }
    const anchor = anchorOf(e);
    void (async () => {
      const ok = await askConfirm({
        anchor,
        title: pc ? `Close “${name}” on ${pc.name}?` : `Close “${name}”?`,
        message: sessionId
          ? "The shell and the Claude session in it end."
          : "The shell and anything running in it end.",
        confirmLabel: "Close terminal",
        destructive: true,
      });
      if (ok) await end();
    })();
  };

  // "Promote to full terminal": hand the terminal off to a standalone window
  // that keeps running after Claude Dock closes, then drop the row. A live
  // ConPTY can't be migrated between processes, so the backend resumes the
  // running session (claude --resume) in the new window; a bare shell just
  // reopens in its folder.
  //
  // The `promoting` set guards against a double-click, or a click on each of the
  // two rows, firing two promotes. That would spawn two windows and resume the
  // same session twice, which puts two writers on one transcript. The set is
  // checked again after the confirmation, because the other row may have
  // promoted the terminal while it was open.
  const promote = (e: React.MouseEvent) => {
    e.stopPropagation();
    if (promoting.has(termId)) return;
    const anchor = anchorOf(e);
    void (async () => {
      const ok = await askConfirm({
        anchor,
        title: `Promote “${name}” to a full terminal?`,
        message: "It moves to a standalone window that keeps running after Claude Dock closes.",
        confirmLabel: "Promote",
        destructive: false,
      });
      if (!ok || promoting.has(termId)) return;
      promoting.add(termId);
      await invoke("term_promote", { id: termId, resumeSessionId: sessionId }).catch(
        (err: unknown) => {
          promoting.delete(termId);
          useSessions
            .getState()
            .setFocusError(
              typeof err === "string" ? err : "Couldn't promote that terminal.",
            );
        },
      );
    })();
  };

  return { promote, close };
}
