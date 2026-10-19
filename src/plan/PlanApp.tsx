// The plan review window.
//
// A session is blocked while this is on screen. Claude Code asked "approve this
// plan?", its hook is parked on our pipe, and nothing in that session moves
// until we answer. That single fact drives the whole design here:
//
//   - Every exit sends a verdict. Accept, Reject and "answer in the terminal"
//     each invoke a command; closing the window is handled in lib.rs, which
//     passes everything pending back to the terminal first. There is no path
//     that just hides.
//   - Nothing is optimistic. The card disappears when the backend says the
//     session moved on, not when the button is clicked, so a failed invoke can
//     never leave the user thinking they answered when they did not.
//   - Errors are shown, not swallowed. If the decision did not land, the user
//     needs to know so they can go answer in the terminal instead.
//
// Layout follows ConsentDialog: a scrolling body above a fixed action bar.

import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Check, Terminal, X, AlertTriangle } from "lucide-react";
import { usePlans } from "@/store/plan";
import type { PlanInfo, PlanPayload } from "@/types";
import { PlanMarkdown } from "./PlanMarkdown";

export default function PlanApp() {
  const plans = usePlans((s) => s.plans);
  const ready = usePlans((s) => s.ready);
  const setPlans = usePlans((s) => s.setPlans);

  /** Which plan is on screen. Null means "the newest", which is what we want
   *  almost always; it only becomes a real id once the user picks another. */
  const [picked, setPicked] = useState<string | null>(null);
  const [notes, setNotes] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Subscribe first, then seed — and skip the seed if a live event already
  // landed. Same ordering as every other stream in the app.
  useEffect(() => {
    const pending = listen<PlanPayload>("plan-update", (e) => setPlans(e.payload.plans));
    void invoke<PlanPayload>("plan_get").then((p) => {
      if (!usePlans.getState().ready) setPlans(p.plans);
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, [setPlans]);

  const current: PlanInfo | undefined = useMemo(() => {
    if (plans.length === 0) return undefined;
    return plans.find((p) => p.toolUseId === picked) ?? plans[plans.length - 1];
  }, [plans, picked]);

  // A fresh plan gets a fresh notes box; carrying the previous plan's text over
  // would be a quiet way to send the wrong feedback to the wrong session.
  useEffect(() => {
    setNotes("");
    setError(null);
  }, [current?.toolUseId]);

  const decide = useCallback(
    async (command: string, extra?: Record<string, unknown>) => {
      if (!current || busy) return;
      setBusy(true);
      setError(null);
      try {
        await invoke(command, { toolUseId: current.toolUseId, ...extra });
      } catch (e) {
        setError(
          `${e instanceof Error ? e.message : String(e)} — answer in the terminal instead.`,
        );
      } finally {
        setBusy(false);
      }
    },
    [current, busy],
  );

  // Ctrl+Enter accepts — but not while a note is half-written. Accepting does
  // not carry the note anywhere, so firing the shortcut then would throw away
  // what the user typed without saying so. Reject is deliberately never bound:
  // it is the one that sends text to the model, so it stays a deliberate click.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Enter" && (e.ctrlKey || e.metaKey) && notes.trim() === "") {
        e.preventDefault();
        void decide("plan_accept");
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [decide, notes]);

  if (!current) {
    return (
      <main className="flex h-screen w-screen items-center justify-center p-8">
        <p className="text-center text-sm text-muted-foreground">
          {ready
            ? "No plan is waiting for review. This window opens by itself when a session asks you to approve one."
            : "Connecting…"}
        </p>
      </main>
    );
  }

  const waiting = !current.answeredElsewhere;

  return (
    <main className="flex h-screen w-screen flex-col">
      <header className="flex shrink-0 items-start gap-3 border-b border-border px-5 py-3">
        <div className="flex min-w-0 flex-1 flex-col">
          <h1 className="truncate text-sm font-semibold tracking-tight" title={current.title}>
            {current.title}
          </h1>
          <span className="truncate text-xs text-muted-foreground">
            {[current.sessionName, current.shortCwd].filter(Boolean).join(" · ") ||
              current.sessionId}
          </span>
        </div>
        {plans.length > 1 && (
          <div className="flex shrink-0 items-center gap-1">
            <span className="text-xs text-muted-foreground">{plans.length} waiting</span>
            {plans.map((p, i) => (
              <button
                key={p.toolUseId}
                type="button"
                onClick={() => setPicked(p.toolUseId)}
                title={p.title}
                aria-label={`Show plan ${i + 1}: ${p.title}`}
                className={`h-6 w-6 rounded text-xs transition-colors ${
                  p.toolUseId === current.toolUseId
                    ? "bg-accent text-accent-foreground"
                    : "text-muted-foreground hover:bg-accent hover:text-foreground"
                }`}
              >
                {i + 1}
              </button>
            ))}
          </div>
        )}
      </header>

      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto max-w-3xl px-6 py-6">
          <PlanMarkdown md={current.planMd} />
        </div>
      </div>

      <footer className="flex shrink-0 flex-col gap-2 border-t border-border px-5 py-3">
        {error && (
          <div className="flex items-start gap-2 rounded-md border border-destructive/30 bg-destructive/10 p-2 text-xs text-destructive">
            <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
            <span>{error}</span>
          </div>
        )}

        {waiting ? (
          <>
            <input
              type="text"
              value={notes}
              onChange={(e) => setNotes(e.target.value)}
              placeholder="What should change? (sent to Claude when you reject)"
              className="w-full rounded-md border border-border bg-input/40 px-2.5 py-1.5 text-xs outline-none placeholder:text-muted-foreground focus:border-ring"
            />
            <div className="flex items-center justify-end gap-2">
              <button
                type="button"
                disabled={busy}
                onClick={() => void decide("plan_reject", { notes })}
                title="Keep planning. Your note becomes the reason Claude sees."
                className="flex items-center gap-1.5 rounded-md border border-border px-3 py-1.5 text-xs transition-colors hover:bg-accent disabled:opacity-50"
              >
                <X className="h-3.5 w-3.5" />
                Reject
              </button>
              <button
                type="button"
                disabled={busy}
                onClick={() => void decide("plan_answer_in_terminal")}
                title="Let Claude ask in the terminal as usual, with all of its mode choices."
                className="flex items-center gap-1.5 rounded-md border border-border px-3 py-1.5 text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-50"
              >
                <Terminal className="h-3.5 w-3.5" />
                Answer in the terminal
              </button>
              <button
                type="button"
                disabled={busy}
                onClick={() => void decide("plan_accept")}
                title={
                  notes.trim()
                    ? "Approve the plan and switch to auto mode. Your note is only sent when you reject."
                    : "Approve the plan and switch to auto mode (Ctrl+Enter)"
                }
                className="flex items-center gap-1.5 rounded-md bg-primary px-3 py-1.5 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90 disabled:opacity-50"
              >
                <Check className="h-3.5 w-3.5" />
                Accept
              </button>
            </div>
          </>
        ) : (
          <div className="flex items-center justify-between gap-3">
            <span className="text-xs text-muted-foreground">
              Claude is asking in the terminal. This closes once you answer there.
            </span>
            <button
              type="button"
              onClick={() => void invoke("plan_dismiss", { toolUseId: current.toolUseId })}
              className="rounded-md border border-border px-3 py-1.5 text-xs transition-colors hover:bg-accent"
            >
              Close
            </button>
          </div>
        )}
      </footer>
    </main>
  );
}
