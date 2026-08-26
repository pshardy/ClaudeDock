// First-run consent for installing the Claude hooks (Phase 4).
//
// Shown only when the backend reports `needs_consent` (hooks absent/stale and
// not previously skipped). It lays out the exact commands we'd register, offers
// the raw settings.json snippet behind a disclosure, and lets the user install
// or skip. It's a full-panel overlay rather than a portal modal — simpler and
// more reliable inside the small frameless tray window.
//
// All it does is present + emit intents; App owns the invoke calls and state.

import { useState } from "react";
import { AlertTriangle, ChevronDown, ChevronRight, ShieldCheck, KeyRound } from "lucide-react";
import { Button } from "@/components/ui/button";
import type { ConsentState } from "@/types";

const code = "rounded bg-muted px-1 py-0.5 font-mono text-[0.95em]";

export function ConsentDialog({
  consent,
  installing,
  error,
  onInstall,
  onSkip,
}: {
  consent: ConsentState;
  installing: boolean;
  error: string | null;
  onInstall: () => void;
  onSkip: () => void;
}) {
  const [showJson, setShowJson] = useState(false);

  // What we'd merge into settings.json, for display only. The real install is
  // idempotent and preserves every other key — this is just the shape of what
  // gets added. "statusLine" is not a hook (it's a root-level entry feeding the
  // usage display), so it renders as its own key; the backend omits it entirely
  // when another tool already owns the status line.
  const hookEntries = consent.entries.filter((e) => e.event !== "statusLine");
  const statusLine = consent.entries.find((e) => e.event === "statusLine");
  const json = JSON.stringify(
    {
      hooks: Object.fromEntries(
        hookEntries.map((e) => [
          e.event,
          [{ hooks: [{ type: "command", command: e.command }] }],
        ]),
      ),
      ...(statusLine
        ? { statusLine: { type: "command", command: statusLine.command } }
        : {}),
    },
    null,
    2,
  );

  return (
    <div className="absolute inset-0 z-50 flex flex-col bg-background/97 backdrop-blur-sm">
      <div className="flex flex-1 flex-col gap-3 overflow-y-auto p-4">
        <div className="flex items-center gap-2">
          <ShieldCheck className="h-5 w-5 shrink-0 text-primary" />
          <h2 className="text-sm font-semibold tracking-tight">
            Let Claude Dock watch your sessions
          </h2>
        </div>

        <p className="text-xs leading-relaxed text-muted-foreground">
          To know the moment a Claude session needs you — and how much of your plan
          it&rsquo;s using — Claude Dock adds hooks and a status line entry to your
          Claude settings. They run a small bundled helper that reports session
          events and plan usage locally — no network, no AI calls. Remove them any
          time by editing <code className={code}>settings.json</code>.
        </p>

        <div className="flex items-start gap-2 rounded-md border border-amber-400/30 bg-amber-400/10 p-2 text-xs leading-relaxed text-amber-200">
          <KeyRound className="mt-0.5 h-3.5 w-3.5 shrink-0" />
          <span>
            One of these does more than watch. The{" "}
            <code className={code}>PermissionRequest</code> hook lets Claude Dock
            answer &ldquo;approve this plan?&rdquo; for you, so you can read the
            plan in a proper window and accept or reject it there. It runs only on
            plan approvals, never on any other permission prompt. If Claude Dock
            isn&rsquo;t running, or you close the window, Claude asks you in the
            terminal exactly as it does now.
          </span>
        </div>

        {!consent.helper_present && (
          <div className="flex items-start gap-2 rounded-md border border-destructive/30 bg-destructive/10 p-2 text-xs text-destructive">
            <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
            <span>
              The bundled helper isn&rsquo;t present, so install is unavailable.
              (Dev build: build the <code className={code}>claude-dock-hook</code> binary first.)
            </span>
          </div>
        )}

        <div className="overflow-hidden rounded-md border border-border">
          {consent.entries.map((e) => (
            <div
              key={e.event}
              className="flex items-baseline gap-2 border-b border-border/50 px-2.5 py-1.5 text-xs last:border-b-0"
            >
              <span className="flex w-40 shrink-0 items-baseline gap-1 font-medium text-foreground">
                {e.event}
                {e.decides_permissions && (
                  <KeyRound
                    className="h-3 w-3 shrink-0 self-center text-amber-300"
                    aria-label="can answer a permission prompt"
                  />
                )}
              </span>
              <code className="truncate text-muted-foreground" title={e.command}>
                {e.command}
              </code>
            </div>
          ))}
        </div>

        <button
          type="button"
          onClick={() => setShowJson((v) => !v)}
          className="flex items-center gap-1 self-start text-xs text-muted-foreground transition-colors hover:text-foreground"
        >
          {showJson ? (
            <ChevronDown className="h-3 w-3" />
          ) : (
            <ChevronRight className="h-3 w-3" />
          )}
          {showJson ? "Hide" : "Show"} the exact JSON
        </button>
        {showJson && (
          <pre className="max-h-40 overflow-auto rounded-md bg-muted p-2.5 text-[11px] leading-relaxed text-muted-foreground">
            {json}
          </pre>
        )}

        <p className="text-[11px] leading-relaxed text-muted-foreground">
          Writes to <code className={code}>{consent.settings_path}</code>; a{" "}
          <code className={code}>.bak</code> of the current file is kept first.
        </p>

        {error && <p className="text-xs text-destructive">{error}</p>}
      </div>

      <div className="flex items-center justify-end gap-2 border-t border-border p-3">
        <Button variant="ghost" size="sm" onClick={onSkip} disabled={installing}>
          Skip — I&rsquo;ll install manually
        </Button>
        <Button
          size="sm"
          onClick={onInstall}
          disabled={installing || !consent.helper_present}
        >
          {installing ? "Installing…" : "Install hooks"}
        </Button>
      </div>
    </div>
  );
}
