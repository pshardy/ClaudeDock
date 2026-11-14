// The promote and close actions of a dock terminal, shared by the terminal row
// in the Terminals section and the session row of the Claude session running
// inside that terminal. Both rows show the same two hover buttons.

import { invoke } from "@tauri-apps/api/core";
import { useSessions } from "@/store/sessions";

/** Terminal ids with a promote in flight or done. The set is shared because two
 *  rows can promote one terminal: its row in the Terminals section and the row
 *  of the session running inside it. Ids are never reused, so an id stays here
 *  after a successful promote. It is removed on failure, so a retry works. */
const promoting = new Set<string>();

/** Click handlers that close or promote the dock terminal `termId`.
 *  `sessionId` is the live Claude session inside it, or null for a bare shell.
 *  Both handlers stop propagation, so the row under the button does not also
 *  receive the click. */
export function useTerminalActions(termId: string, sessionId: string | null) {
  const close = (e: React.MouseEvent) => {
    e.stopPropagation();
    void invoke("term_close", { id: termId }).catch(() => {});
  };

  // "Promote to full terminal": hand the terminal off to a standalone window
  // that keeps running after Claude Dock closes, then drop the row. A live
  // ConPTY can't be migrated between processes, so the backend resumes the
  // running session (claude --resume) in the new window; a bare shell just
  // reopens in its folder.
  //
  // The `promoting` set guards against a double-click, or a click on each of the
  // two rows, firing two promotes. That would spawn two windows and resume the
  // same session twice, which puts two writers on one transcript.
  const promote = (e: React.MouseEvent) => {
    e.stopPropagation();
    if (promoting.has(termId)) return;
    promoting.add(termId);
    void invoke("term_promote", { id: termId, resumeSessionId: sessionId }).catch(
      (err: unknown) => {
        promoting.delete(termId);
        useSessions
          .getState()
          .setFocusError(
            typeof err === "string" ? err : "Couldn't promote that terminal.",
          );
      },
    );
  };

  return { promote, close };
}
