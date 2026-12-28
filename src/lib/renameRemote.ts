import { invoke } from "@tauri-apps/api/core";
import { useSessions } from "@/store/sessions";

/** Gives a session on another PC and the terminal it runs in a new name. */
export function renameRemote(pc: string, session: string | null, terminal: string | null, name: string) {
  void invoke("remote_rename", { pc, session, terminal, name }).catch((err: unknown) => {
    useSessions.getState().setFocusError(typeof err === "string" ? err : "Couldn't rename it.");
  });
}
