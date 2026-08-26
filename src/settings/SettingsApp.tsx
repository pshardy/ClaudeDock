// The Settings window. Reads the shared settings store (seeded + kept live by
// `useSettingsSync`) and writes every change straight back through
// `updateSettings`, which persists in the backend and broadcasts to the other
// windows. No local form state — the store is the single source of truth, so a
// change made here or in the tray (autostart) or the header (pin) reflects
// everywhere immediately.

import { useSettings, useSettingsSync, updateSettings } from "@/store/settings";
import type { AppSettings } from "@/types";

const FONT_MIN = 9;
const FONT_MAX = 28;

const PIN_MODES: { value: AppSettings["pinMode"]; label: string }[] = [
  { value: "always", label: "Always on top" },
  { value: "smart", label: "Smart" },
  { value: "off", label: "Unpinned" },
];

/** A labeled row: title + description on the left, a control on the right. */
function Row({
  title,
  description,
  children,
}: {
  title: string;
  description: string;
  children: React.ReactNode;
}) {
  return (
    <div className="flex items-start justify-between gap-4 py-2.5">
      <div className="flex min-w-0 flex-col">
        <span className="text-sm font-medium text-foreground">{title}</span>
        <span className="text-xs text-muted-foreground">{description}</span>
      </div>
      <div className="shrink-0 pt-0.5">{children}</div>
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

export default function SettingsApp() {
  useSettingsSync();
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
          <Row
            title="Hide agent (SDK) sessions"
            description="Headless Claude agents launched by IDEs (e.g. Rider's AI Assistant) and SDK scripts — not terminals you opened."
          >
            <Toggle
              label="Hide agent sessions"
              checked={s.hideSdkSessions}
              onChange={(v) => void updateSettings({ hideSdkSessions: v })}
            />
          </Row>
        </Section>

        <Section title="Notifications">
          <Row
            title="Enable notifications"
            description="Native toast when a session needs your input. Per-session mute still applies."
          >
            <Toggle
              label="Enable notifications"
              checked={s.notificationsEnabled}
              onChange={(v) => void updateSettings({ notificationsEnabled: v })}
            />
          </Row>
        </Section>

        <Section title="Window">
          <Row
            title="Pin behavior"
            description="How the dock stacks against other windows."
          >
            <div className="flex overflow-hidden rounded-md border border-border">
              {PIN_MODES.map((m) => (
                <button
                  key={m.value}
                  type="button"
                  onClick={() => void updateSettings({ pinMode: m.value })}
                  className={`px-2.5 py-1 text-xs transition-colors ${
                    s.pinMode === m.value
                      ? "bg-primary text-primary-foreground"
                      : "bg-transparent text-muted-foreground hover:bg-accent hover:text-foreground"
                  }`}
                >
                  {m.label}
                </button>
              ))}
            </div>
          </Row>
          <Row
            title="Launch at startup"
            description="Start Claude Dock automatically when you log in."
          >
            <Toggle
              label="Launch at startup"
              checked={s.autostart}
              onChange={(v) => void updateSettings({ autostart: v })}
            />
          </Row>
        </Section>

        <Section title="Terminal">
          <Row
            title="Auto-run claude"
            description="Type `claude` into newly created dock terminals."
          >
            <Toggle
              label="Auto-run claude"
              checked={s.autoRunClaude}
              onChange={(v) => void updateSettings({ autoRunClaude: v })}
            />
          </Row>
          <Row title="Font size" description={`${FONT_MIN}–${FONT_MAX} px.`}>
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
        </Section>
      </div>
    </main>
  );
}
