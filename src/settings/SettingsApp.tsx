// The Settings window. Reads the shared settings store (seeded + kept live by
// `useSettingsSync`) and writes every change straight back through
// `updateSettings`, which persists in the backend and broadcasts to the other
// windows. No local form state — the store is the single source of truth, so a
// change made here or in the tray (autostart) or the header (pin) reflects
// everywhere immediately.

import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { ConfirmPopover } from "@/components/ConfirmPopover";
import { STATES } from "@/components/RowParts";
import { PIN_MODES } from "@/lib/pinModes";
import { anchorOf, askConfirm } from "@/store/confirm";
import { useSettings, useSettingsSync, updateSettings } from "@/store/settings";
import { useRemoteSync } from "@/store/remote";
import { OtherPcs } from "./OtherPcs";
import { cn } from "@/lib/utils";
import type { AppSettings, DefaultLayout, NamedState, PixelRect } from "@/types";

const NAMED_STATES: NamedState[] = ["waiting", "busy", "background", "unseen", "idle"];

const FONT_MIN = 9;
const FONT_MAX = 28;

const PLAN_REVIEW_SCOPES: { value: AppSettings["planReviewScope"]; label: string }[] = [
  { value: "dock", label: "Dock terminals" },
  { value: "all", label: "All sessions" },
  { value: "off", label: "Off" },
];

/** What each plan window option means, shown under the picker. Every option
 *  can be overridden for one session from its right-click menu, which the
 *  row's description says once. */
const PLAN_REVIEW_HINTS: Record<AppSettings["planReviewScope"], string> = {
  dock: "Sessions in VS Code or another terminal ask where they run.",
  all: "Also sessions in VS Code and terminals the dock didn't start.",
  off: "Plans are answered in the terminal, unless a session overrides it.",
};

const TERMINAL_FONTS: { value: AppSettings["terminalFont"]; label: string }[] = [
  { value: "geist-mono", label: "Geist" },
  { value: "jetbrains-mono", label: "JetBrains" },
  { value: "cascadia", label: "Cascadia" },
];

const TERMINAL_SPACINGS: { value: AppSettings["terminalSpacing"]; label: string }[] = [
  { value: "compact", label: "Compact" },
  { value: "normal", label: "Normal" },
  { value: "relaxed", label: "Relaxed" },
];

const TERMINAL_COLORS: { value: AppSettings["terminalColors"]; label: string }[] = [
  { value: "clear", label: "Clear" },
  { value: "console", label: "Windows console" },
];

const MEDIA_STRIP_MODES: { value: AppSettings["mediaStrip"]; label: string }[] = [
  { value: "expanded", label: "Thumbnails" },
  { value: "collapsed", label: "Collapsed" },
  { value: "off", label: "Off" },
];

/** Choices for `mediaGroupMinutes`, as strings because `Segmented` takes
 *  strings. "0" turns the time limit off. */
const MEDIA_GROUP_OPTIONS = [
  { value: "2", label: "2 min" },
  { value: "5", label: "5 min" },
  { value: "10", label: "10 min" },
  { value: "30", label: "30 min" },
  { value: "0", label: "Never" },
];

const NOTIFY_ON_OPTIONS: { value: AppSettings["notifyOn"]; label: string }[] = [
  { value: "needs-you", label: "Needs you" },
  { value: "all", label: "Needs you or done" },
];

/** What each "Notify when" option means. "Needs you" covers a question, a
 *  plan to approve and a permission prompt; "done" is a turn that finishes
 *  while you're looking at another window. */
const NOTIFY_ON_HINTS: Record<AppSettings["notifyOn"], string> = {
  "needs-you": "Questions, plans and permission prompts. A finished turn only brightens in the panel.",
  all: "Also when a turn finishes in a window you're not looking at.",
};

const SESSION_ORDERS: { value: AppSettings["sessionOrder"]; label: string }[] = [
  { value: "auto", label: "Automatic" },
  { value: "manual", label: "Manual" },
];

const SESSION_ORDER_HINTS: Record<AppSettings["sessionOrder"], string> = {
  auto: "Groups with a waiting session move up, but not while the pointer is over the list.",
  manual: "Drag sessions and groups, or press Alt+Up/Down. New ones go at the end.",
};

/** A labeled row: title and an optional description on the left, a control on
 *  the right. Right for a small control (a toggle, a number box) that leaves
 *  the text most of the width. A control with several labelled options crushes
 *  the description into a narrow column instead, so use `StackedRow` for
 *  those. Leave the description out when the title already says everything. */
function Row({
  title,
  description,
  children,
}: {
  title: string;
  description?: string;
  children: React.ReactNode;
}) {
  return (
    <div className="flex items-center justify-between gap-4 py-2.5">
      <div className="flex min-w-0 flex-col">
        <span className="text-sm font-medium text-foreground">{title}</span>
        {description && <span className="text-xs text-muted-foreground">{description}</span>}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

/** A labeled row that gives the control its own line. The description then
 *  runs the full width of the window instead of wrapping inside a narrow
 *  column, and the control can spread to match. `hint` sits under the control
 *  and explains the option that is chosen. Keep each of them to about one line
 *  at the window's default width. */
function StackedRow({
  title,
  description,
  hint,
  children,
}: {
  title: string;
  description?: string;
  hint?: string;
  children: React.ReactNode;
}) {
  return (
    <div className="flex flex-col gap-2 py-3">
      <div className="flex flex-col gap-0.5">
        <span className="text-sm font-medium text-foreground">{title}</span>
        {description && (
          <span className="text-xs leading-relaxed text-muted-foreground">{description}</span>
        )}
      </div>
      {children}
      {hint && <span className="text-xs leading-relaxed text-muted-foreground">{hint}</span>}
    </div>
  );
}

/** A full-width segmented picker: one button per option, sharing the width
 *  evenly. Equal widths keep the option labels readable at this window size —
 *  content-sized buttons made the longest label the widest target and left the
 *  row ragged. */
function Segmented<T extends string>({
  options,
  value,
  onChange,
  label,
}: {
  options: { value: T; label: string }[];
  value: T;
  onChange: (v: T) => void;
  label: string;
}) {
  return (
    <div
      role="radiogroup"
      aria-label={label}
      className="flex w-full overflow-hidden rounded-md border border-border"
    >
      {options.map((o) => (
        <button
          key={o.value}
          type="button"
          role="radio"
          aria-checked={value === o.value}
          onClick={() => onChange(o.value)}
          className={`flex-1 border-l border-border px-2 py-1.5 text-xs transition-colors first:border-l-0 ${
            value === o.value
              ? "bg-primary font-medium text-primary-foreground"
              : "bg-transparent text-muted-foreground hover:bg-accent hover:text-foreground"
          }`}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}

/** One button for each state, which shows or hides its name on the session
 *  rows. Each has the state's dot, so they also explain the colors. A button
 *  has the same width in both states, so that a click moves nothing. */
function StateNames({ shown }: { shown: NamedState[] }) {
  return (
    <div role="group" aria-label="Status names" className="flex flex-wrap gap-1">
      {NAMED_STATES.map((state) => {
        const { label, dot, text, hint } = STATES[state];
        const on = shown.includes(state);
        return (
          <button
            key={state}
            type="button"
            aria-pressed={on}
            title={`${hint}\nClick to ${on ? "hide" : "show"} the name`}
            onClick={() =>
              void updateSettings({
                namedStates: on ? shown.filter((s) => s !== state) : [...shown, state],
              })
            }
            className={cn(
              "flex items-center gap-1.5 whitespace-nowrap rounded-md border px-1 py-1 text-xs outline-none transition-[color,background-color,border-color,opacity] focus-visible:ring-2 focus-visible:ring-ring",
              on
                ? cn("border-foreground/40 bg-accent", text)
                : "border-border text-muted-foreground opacity-60 hover:opacity-100",
            )}
          >
            <span className={cn("h-2 w-2 shrink-0 rounded-full", dot)} />
            <span>{label}</span>
          </button>
        );
      })}
    </div>
  );
}

function Section({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className="flex flex-col">
      <h2 className="px-1 pb-1 pt-4 text-xs font-semibold uppercase tracking-wide text-muted-foreground">
        {title}
      </h2>
      <div className="divide-y divide-border rounded-lg border border-border bg-card px-3">
        {children}
      </div>
    </section>
  );
}

/** A token-styled on/off switch (no extra dependency). */
function Toggle({
  checked,
  onChange,
  label,
}: {
  checked: boolean;
  onChange: (v: boolean) => void;
  label: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      onClick={() => onChange(!checked)}
      className={`relative inline-flex h-5 w-9 shrink-0 items-center rounded-full outline-none transition-colors focus-visible:ring-2 focus-visible:ring-ring ${
        checked ? "bg-primary" : "bg-input"
      }`}
    >
      <span
        className={`inline-block h-4 w-4 transform rounded-full bg-background shadow transition-transform ${
          checked ? "translate-x-4" : "translate-x-0.5"
        }`}
      />
    </button>
  );
}

/** "1230 × 695 px at (545, 1043)". The numbers are physical pixels, the same
 *  ones the backend saved. */
function describeRect(r: PixelRect): string {
  return `${r.w} × ${r.h} px at (${r.x}, ${r.y})`;
}

/** Which side of the panel the terminal sits on, from the centres of the two
 *  rects along the axis on which they are further apart. */
function terminalSide(l: DefaultLayout): string {
  const p = l.panel;
  const t = l.terminal;
  const dx = t.x + t.w / 2 - (p.x + p.w / 2);
  const dy = t.y + t.h / 2 - (p.y + p.h / 2);
  if (Math.abs(dx) >= Math.abs(dy)) return dx >= 0 ? "right of the dock" : "left of the dock";
  return dy >= 0 ? "below the dock" : "above the dock";
}

/** The "Default layout" row: the "Save", "Restore" and "Save for all" buttons,
 *  with what is saved and the last error under them. Each button's tooltip
 *  says what it does in full. */
function DefaultLayoutControls({ layout }: { layout: DefaultLayout | null }) {
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const run = async (command: "save_default_layout" | "reset_layout", args?: Record<string, unknown>) => {
    setBusy(true);
    setError(null);
    try {
      const result = await invoke<AppSettings | null>(command, args);
      // The save returns the new settings. The backend also broadcasts them,
      // but adopting them here shows the saved layout without waiting.
      if (result) useSettings.getState().setSettings(result);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const button =
    "rounded-md border border-border px-2 py-1.5 text-xs text-foreground transition-colors hover:bg-accent disabled:opacity-40 disabled:hover:bg-transparent";

  return (
    <StackedRow
      title="Default layout"
      description="Where the dock and its terminal open."
      hint={
        layout
          ? `Dock: ${describeRect(layout.panel)}. Terminal: ${describeRect(layout.terminal)}, ${terminalSide(layout)}.`
          : "No default saved yet."
      }
    >
      <div className="flex w-full gap-2">
        <button
          type="button"
          disabled={busy}
          onClick={() => void run("save_default_layout", { applyToAll: false })}
          className={`${button} flex-1`}
          title="Save the current position and size of the dock and the open terminal as the default. New terminals open there."
        >
          Save
        </button>
        <button
          type="button"
          disabled={busy || !layout}
          title="Move the dock and the terminal back to the default. Every terminal uses it and is linked to the dock again."
          onClick={() => void run("reset_layout")}
          className={`${button} flex-1`}
        >
          Restore
        </button>
        <button
          type="button"
          disabled={busy}
          onClick={() => void run("save_default_layout", { applyToAll: true })}
          className={`${button} flex-1`}
          title="Save the current position and size as the default, and give it to every open terminal. Every terminal is linked to the dock again."
        >
          Save for all
        </button>
      </div>
      {error && <span className="text-xs text-destructive">{error}</span>}
    </StackedRow>
  );
}

/** The "Hooks and status line" row: a button that removes the dock's entries
 *  from Claude Code's settings.json, after a confirmation. The window is only
 *  hidden when it closes, and the hooks can change outside it, so the row
 *  checks settings.json again each time the window gets focus. */
function ClaudeHooksControls() {
  /** Null until the first check finishes, or when the check failed. */
  const [installed, setInstalled] = useState<boolean | null>(null);
  const [checkError, setCheckError] = useState<string | null>(null);
  /** Why the last removal failed. A later check does not clear it, so it is
   *  still there after the user switches to another window and back. */
  const [removeError, setRemoveError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const check = async () => {
    try {
      setInstalled(await invoke<boolean>("hooks_installed"));
      setCheckError(null);
    } catch (e) {
      setInstalled(null);
      setCheckError(String(e));
    }
  };

  useEffect(() => {
    void check();
    const pending = getCurrentWindow().onFocusChanged(({ payload: focused }) => {
      if (focused) void check();
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, []);

  const remove = async (e: React.MouseEvent) => {
    const ok = await askConfirm({
      anchor: anchorOf(e),
      title: "Remove the hooks?",
      message:
        "The dock will stop showing plans and updating plan usage, models and context. It won't notify you when a turn finishes, and session states will be less accurate. Hooks from other tools stay.",
      confirmLabel: "Remove",
      destructive: true,
    });
    if (!ok) return;
    setBusy(true);
    setRemoveError(null);
    try {
      await invoke("remove_hooks");
    } catch (err) {
      setRemoveError(String(err));
    }
    await check();
    setBusy(false);
  };

  const error = removeError ?? checkError;

  return (
    <div>
      <Row
        title="Hooks and status line"
        description={
          installed === false
            ? "Not installed. To install them, right-click the tray icon."
            : "The dock's entries in Claude Code's settings.json."
        }
      >
        <button
          type="button"
          disabled={busy || !installed}
          onClick={(e) => void remove(e)}
          className="rounded-md border border-border px-2 py-1.5 text-xs text-foreground transition-colors hover:bg-accent disabled:opacity-40 disabled:hover:bg-transparent"
        >
          Remove
        </button>
      </Row>
      {error && <p className="break-words pb-2.5 text-xs text-destructive">{error}</p>}
    </div>
  );
}

export default function SettingsApp() {
  useSettingsSync();
  useRemoteSync();
  const settings = useSettings((s) => s.settings);

  if (!settings) {
    return (
      <main className="flex h-screen w-screen items-center justify-center bg-background text-foreground">
        <p className="text-sm text-muted-foreground">Loading settings…</p>
      </main>
    );
  }

  const s = settings;

  return (
    <main className="h-screen w-screen overflow-y-auto bg-background text-foreground">
      <div className="mx-auto flex max-w-md flex-col gap-1 px-5 pb-8 pt-3">
        <h1 className="text-base font-semibold tracking-tight">Settings</h1>

        <Section title="Sessions">
          <Row title="Hide SDK sessions" description="Headless agents run by IDEs and scripts.">
            <Toggle
              label="Hide SDK sessions"
              checked={s.hideSdkSessions}
              onChange={(v) => void updateSettings({ hideSdkSessions: v })}
            />
          </Row>
          <Row title="Show model and context" description="Context at 90% or more always shows.">
            <Toggle
              label="Show model and context"
              checked={s.showSessionModel}
              onChange={(v) => void updateSettings({ showSessionModel: v })}
            />
          </Row>
          <StackedRow
            title="Status names"
            description="The names to show on sessions. The colored dot always shows."
          >
            <StateNames shown={s.namedStates} />
          </StackedRow>
          <StackedRow title="Order" hint={SESSION_ORDER_HINTS[s.sessionOrder]}>
            <Segmented
              label="Session order"
              options={SESSION_ORDERS}
              value={s.sessionOrder}
              onChange={(v) => void updateSettings({ sessionOrder: v })}
            />
          </StackedRow>
          <StackedRow
            title="Plan window"
            description="Which sessions show plans in a window. Right-click a session to override."
            hint={PLAN_REVIEW_HINTS[s.planReviewScope]}
          >
            <Segmented
              label="Which sessions show plans in a window"
              options={PLAN_REVIEW_SCOPES}
              value={s.planReviewScope}
              onChange={(v) => void updateSettings({ planReviewScope: v })}
            />
          </StackedRow>
        </Section>

        <Section title="Notifications">
          <Row title="Notifications" description="Muted sessions stay silent.">
            <Toggle
              label="Notifications"
              checked={s.notificationsEnabled}
              onChange={(v) => void updateSettings({ notificationsEnabled: v })}
            />
          </Row>
          {s.notificationsEnabled && (
            <>
              <StackedRow title="Notify when" hint={NOTIFY_ON_HINTS[s.notifyOn]}>
                <Segmented
                  label="Notify when"
                  options={NOTIFY_ON_OPTIONS}
                  value={s.notifyOn}
                  onChange={(v) => void updateSettings({ notifyOn: v })}
                />
              </StackedRow>
              <Row
                title="Quiet while streaming"
                description="While this PC hosts a Steam Remote Play stream."
              >
                <Toggle
                  label="Quiet while streaming"
                  checked={s.silenceWhileStreaming}
                  onChange={(v) => void updateSettings({ silenceWhileStreaming: v })}
                />
              </Row>
            </>
          )}
        </Section>

        <Section title="Window">
          <StackedRow
            title="Pin"
            hint={PIN_MODES.find((m) => m.value === s.pinMode)?.hint}
          >
            <Segmented
              label="Pin"
              options={PIN_MODES}
              value={s.pinMode}
              onChange={(v) => void updateSettings({ pinMode: v })}
            />
          </StackedRow>
          <Row title="Start at login">
            <Toggle
              label="Start at login"
              checked={s.autostart}
              onChange={(v) => void updateSettings({ autostart: v })}
            />
          </Row>
          <Row
            title="Start in the tray"
            description="Claude Dock starts without showing the panel. Click its tray icon to open it."
          >
            <Toggle
              label="Start in the tray"
              checked={s.startHidden}
              onChange={(v) => void updateSettings({ startHidden: v })}
            />
          </Row>
          <DefaultLayoutControls layout={s.defaultLayout} />
        </Section>

        <Section title="Terminal">
          <Row title="Auto-run claude" description="Start Claude in each new terminal.">
            <Toggle
              label="Auto-run claude"
              checked={s.autoRunClaude}
              onChange={(v) => void updateSettings({ autoRunClaude: v })}
            />
          </Row>
          <Row title="Font size">
            <div className="flex items-center gap-2">
              <button
                type="button"
                aria-label="Decrease font size"
                disabled={s.terminalFontSize <= FONT_MIN}
                onClick={() =>
                  void updateSettings({
                    terminalFontSize: Math.max(FONT_MIN, s.terminalFontSize - 1),
                  })
                }
                className="flex h-6 w-6 items-center justify-center rounded border border-border text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-40"
              >
                −
              </button>
              <span className="w-7 text-center text-sm tabular-nums text-foreground">
                {s.terminalFontSize}
              </span>
              <button
                type="button"
                aria-label="Increase font size"
                disabled={s.terminalFontSize >= FONT_MAX}
                onClick={() =>
                  void updateSettings({
                    terminalFontSize: Math.min(FONT_MAX, s.terminalFontSize + 1),
                  })
                }
                className="flex h-6 w-6 items-center justify-center rounded border border-border text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-40"
              >
                +
              </button>
            </div>
          </Row>
          <StackedRow title="Font">
            <Segmented
              label="Font"
              options={TERMINAL_FONTS}
              value={s.terminalFont}
              onChange={(v) => void updateSettings({ terminalFont: v })}
            />
          </StackedRow>
          <StackedRow title="Spacing" description="More space shows fewer lines.">
            <Segmented
              label="Spacing"
              options={TERMINAL_SPACINGS}
              value={s.terminalSpacing}
              onChange={(v) => void updateSettings({ terminalSpacing: v })}
            />
          </StackedRow>
          <StackedRow
            title="Colors"
            description="Claude picks many of its own colors, and those stay the same."
          >
            <Segmented
              label="Colors"
              options={TERMINAL_COLORS}
              value={s.terminalColors}
              onChange={(v) => void updateSettings({ terminalColors: v })}
            />
          </StackedRow>
          <Row
            title="Limit line length"
            description="Centers the text at 120 characters. Tables and diffs get less room."
          >
            <Toggle
              label="Limit line length"
              checked={s.terminalLimitWidth}
              onChange={(v) => void updateSettings({ terminalLimitWidth: v })}
            />
          </Row>
          <StackedRow
            title="Media strip"
            description="Images from this terminal's Claude session, under the terminal."
            hint={
              s.mediaStrip === "expanded"
                ? "Keeps its height when empty, so a new image doesn't resize the terminal."
                : undefined
            }
          >
            <Segmented
              label="Media strip"
              options={MEDIA_STRIP_MODES}
              value={s.mediaStrip}
              onChange={(v) => void updateSettings({ mediaStrip: v })}
            />
          </StackedRow>
          {s.mediaStrip !== "off" && (
            <StackedRow
              title="Media groups"
              description="Start a new group of images after a gap this long."
              hint={
                s.mediaGroupMinutes === 0
                  ? "Only a message from you starts a new group."
                  : "A message from you always starts a new group too."
              }
            >
              <Segmented
                label="Media groups"
                options={MEDIA_GROUP_OPTIONS}
                value={String(s.mediaGroupMinutes)}
                onChange={(v) => void updateSettings({ mediaGroupMinutes: Number(v) })}
              />
            </StackedRow>
          )}
        </Section>

        <Section title="Other PCs">
          <Row
            title="Let other PCs connect"
            description="Whoever can sign in here over SSH can then use this dock's terminals."
          >
            <Toggle
              label="Let other PCs connect"
              checked={s.remoteAccess}
              onChange={(v) => void updateSettings({ remoteAccess: v })}
            />
          </Row>
          <OtherPcs pcs={s.remotePcs} />
        </Section>

        <Section title="Claude Code">
          <ClaudeHooksControls />
        </Section>
      </div>

      <ConfirmPopover />
    </main>
  );
}
