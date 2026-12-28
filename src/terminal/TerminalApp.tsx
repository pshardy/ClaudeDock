// The terminal viewport: one slim header, one xterm pane per dock terminal with
// only the selected pane visible, a row of conversation buttons and the media
// strip. Panes stay mounted across switches so scrollback and screen state
// survive; switching is a display flip + refit.
//
// Selection lives in Rust (TermManager) and arrives via the same
// `terminals-update` stream the panel consumes — this window never owns state,
// it renders it. The ✕ here is "hide" (term_select null), not close: shells
// keep running; closing happens on the panel rows.
//
// WebView2 ships browser accelerators (Ctrl+F find bar, Ctrl+R/F5 reload,
// Ctrl+P print…) that would shadow Claude Code's own keys. A capture-phase
// keydown handler preventDefault()s them WITHOUT stopping propagation, so
// xterm still sees the key and forwards the real escape sequence to the PTY.
// The zoom chords are the exception: Ctrl+= / Ctrl+- / Ctrl+0 (and Ctrl+wheel)
// are swallowed entirely and repurposed as terminal font-size zoom — browser
// page zoom would blur the canvas renderer, while a font-size change reflows
// the PTY properly. The size is shared by all panes and persisted. While the
// media viewer is open, Ctrl+wheel zooms the image or video there instead.

import { useEffect, useMemo, useRef, useState, type Ref } from "react";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { Link2, Link2Off } from "lucide-react";
import { XtermPane, type PaneTerminal, type XtermPaneHandle } from "./XtermPane";
import { localWire, remoteWire } from "./wire";
import { useTerminalLook, type TerminalLook } from "./look";
import { ConversationBar } from "./ConversationBar";
import { MediaStrip } from "./MediaStrip";
import { MediaViewer } from "./MediaViewer";
import { MediaPreview } from "./MediaPreview";
import { useTerminals } from "@/store/terminals";
import { useRemote, useRemoteSync } from "@/store/remote";
import { seedWithRetry } from "@/lib/seed";
import { useMouseNav } from "@/lib/useMouseNav";
import { markOf } from "@/lib/remoteSessions";
import { PcLabel } from "@/components/PcLabel";
import { useMedia, useMediaSync } from "@/store/media";
import { useSettings, useSettingsSync, updateSettings } from "@/store/settings";
import { shortPath } from "@/lib/format";
import type { TerminalsPayload } from "@/types";

const FONT_DEFAULT = 14;
const FONT_MIN = 9;
const FONT_MAX = 28;

/** Browser shortcuts WebView2 would act on before the terminal can. Kept as
 *  one predicate so a newly discovered accelerator has exactly one home. */
function isBrowserAccelerator(e: KeyboardEvent): boolean {
  if (e.key === "F5" || e.key === "F3" || e.key === "F7") return true; // reload / find-next / caret browsing
  if (e.ctrlKey && !e.altKey) {
    const k = e.key.toLowerCase();
    if (["r", "f", "p", "j", "g", "u"].includes(k)) return true; // reload, find, print, downloads, find-again, view-source
  }
  if (e.altKey && (e.key === "ArrowLeft" || e.key === "ArrowRight")) return true; // history nav
  return false;
}

/** One terminal's pane, with the connection to its terminal. `pc` is the other
 *  PC's id, or null for a terminal of this dock. */
function TerminalPane({
  pc,
  remoteId,
  term,
  ...rest
}: {
  pc: string | null;
  remoteId?: string;
  term: PaneTerminal;
  selected: boolean;
  fontSize: number;
  look: TerminalLook;
  onAtLatestChange: (atLatest: boolean) => void;
  ref?: Ref<XtermPaneHandle>;
}) {
  const wire = useMemo(
    () => (pc !== null && remoteId ? remoteWire(pc, remoteId) : localWire(term.id)),
    [pc, remoteId, term.id],
  );
  return <XtermPane term={term} wire={wire} {...rest} />;
}

export default function TerminalApp() {
  const terminals = useTerminals((s) => s.terminals);
  const selected = useTerminals((s) => s.selected);
  const setPayload = useTerminals((s) => s.setPayload);
  // Font size is a shared setting (so the Settings window can change it too).
  useSettingsSync();
  const fontSize = useSettings((s) => s.settings?.terminalFontSize ?? FONT_DEFAULT);
  const look = useTerminalLook();
  // Until settings load, assume the default so the strip's height is already
  // reserved on the first fit. Otherwise the grid would resize once on load.
  const mediaStrip = useSettings((s) => s.settings?.mediaStrip ?? "expanded");
  useMediaSync();
  useRemoteSync();
  useMouseNav();

  useEffect(() => {
    // Subscribe first, then seed — same ordering discipline as the panel.
    const pending = listen<TerminalsPayload>("terminals-update", (e) => {
      setPayload(e.payload);
    });
    // Retried, because after a restart or an upgrade the backend may still
    // be picking up running terminals when this page loads (see seedWithRetry).
    const stopSeed = seedWithRetry<TerminalsPayload>("term_list", (p) => {
      if (!useTerminals.getState().ready) setPayload(p);
    });
    return () => {
      stopSeed();
      void pending.then((unlisten) => unlisten());
    };
  }, [setPayload]);

  useEffect(() => {
    const zoom = (delta: number) => {
      // Read the freshest value from the store (this effect runs once, so a
      // captured `fontSize` would go stale) and persist the change for all panes.
      const cur = useSettings.getState().settings?.terminalFontSize ?? FONT_DEFAULT;
      const next =
        delta === 0 ? FONT_DEFAULT : Math.min(FONT_MAX, Math.max(FONT_MIN, cur + delta));
      if (next !== cur) void updateSettings({ terminalFontSize: next });
    };
    // Capture phase: beat WebView2 to the key. Zoom chords are consumed here
    // (preventDefault + stopPropagation — the PTY must not see them); the rest
    // get preventDefault only, so xterm still receives and forwards them
    // (Claude Code uses Ctrl+R itself).
    const onKey = (e: KeyboardEvent) => {
      if (e.ctrlKey && !e.altKey && ["+", "-", "=", "0"].includes(e.key)) {
        e.preventDefault();
        e.stopPropagation();
        zoom(e.key === "0" ? 0 : e.key === "-" ? -1 : 1);
        return;
      }
      if (isBrowserAccelerator(e)) e.preventDefault();
    };
    // Ctrl+wheel would otherwise browser-zoom the page (blurry canvas).
    const onWheel = (e: WheelEvent) => {
      if (!e.ctrlKey) return;
      e.preventDefault();
      // The open media viewer uses Ctrl+wheel to zoom its image or video.
      if (useMedia.getState().viewer) return;
      zoom(e.deltaY < 0 ? 1 : -1);
    };
    document.addEventListener("keydown", onKey, true);
    document.addEventListener("wheel", onWheel, { passive: false, capture: true });
    return () => {
      document.removeEventListener("keydown", onKey, true);
      document.removeEventListener("wheel", onWheel, true);
    };
  }, []);

  const pcs = useRemote((s) => s.pcs);
  const remoteLinked = useTerminals((s) => s.remoteLinked);
  const local = terminals.find((t) => t.id === selected) ?? null;
  const remotePc = pcs.find((p) => p.terminals.some((t) => t.key === selected)) ?? null;
  const remoteTerm = remotePc?.terminals.find((t) => t.key === selected) ?? null;
  /** The selected terminal, from this PC or another one. */
  const current = local
    ? { id: local.id, title: local.title, place: shortPath(local.cwd), linked: local.linked }
    : remotePc && remoteTerm
      ? {
          id: remoteTerm.key,
          title: remoteTerm.title,
          place: shortPath(remoteTerm.cwd),
          linked: remoteLinked,
        }
      : null;
  /** The other PC's name and color, while one of its terminals is shown. */
  const mark = !local && remotePc ? markOf(remotePc) : null;
  /** The pane of the selected terminal. */
  const paneRef = useRef<XtermPaneHandle>(null);
  /** Whether the selected terminal is scrolled to the bottom. */
  const [atLatest, setAtLatest] = useState(true);

  const hide = () => {
    void invoke("term_select", { id: null }).catch(() => {});
  };

  const toggleLink = () => {
    if (!current) return;
    void invoke("term_set_linked", { id: current.id, linked: !current.linked }).catch(() => {});
  };

  const headerButton =
    "flex h-6 w-6 shrink-0 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-foreground";

  return (
    <main
      className="flex h-screen w-screen flex-col bg-background text-foreground"
      // A click below the header makes this terminal the current entry of the
      // back/forward history (see `nav_visit_terminal`). The header is left
      // out because hiding or dragging the window is not a visit. Buttons 3
      // and 4 are the mouse's own back and forward.
      onPointerDownCapture={(e) => {
        if (current && e.button < 3 && !(e.target as Element).closest("header")) {
          void invoke("nav_visit_terminal", { id: current.id }).catch(() => {});
        }
      }}
    >
      {/* "deep" makes the whole header, title text included, a drag handle.
          A bare attribute only drags when the header element itself is
          clicked. Buttons inside still click, because Tauri skips them. */}
      <header
        data-tauri-drag-region="deep"
        className="flex select-none items-center justify-between border-b border-border px-3 py-1.5"
        // A line in the PC's color on top marks a terminal on another PC. A
        // shadow, so it takes no room and the terminal keeps its size.
        style={mark ? { boxShadow: `inset 0 2px 0 ${mark.color}` } : undefined}
      >
        <div className="flex min-w-0 items-baseline gap-2">
          <h1 className="truncate text-sm font-semibold tracking-tight">
            {current?.title ?? "Terminal"}
          </h1>
          {mark && <PcLabel mark={mark} className="shrink-0 self-center text-xs" />}
          {current && (
            <span className="min-w-0 truncate text-xs text-muted-foreground">
              {current.place}
            </span>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1">
          {current && (
            <button
              type="button"
              onClick={toggleLink}
              aria-pressed={current.linked}
              title={
                current.linked
                  ? "Linked to the dock: dragging either window moves both. Click to unlink."
                  : "Unlinked: the terminal and the dock drag separately. Click to link."
              }
              aria-label={current.linked ? "Unlink from the dock" : "Link to the dock"}
              className={headerButton}
            >
              {current.linked ? <Link2 size={14} /> : <Link2Off size={14} />}
            </button>
          )}
          <button
            type="button"
            onClick={hide}
            title="Hide (the terminal keeps running — reopen it from the dock)"
            aria-label="Hide terminal window"
            className={headerButton}
          >
            ✕
          </button>
        </div>
      </header>
      <div className="relative flex min-h-0 flex-1 flex-col">
        {look && terminals.map((t) => (
          <TerminalPane
            key={t.id}
            pc={null}
            ref={t.id === selected ? paneRef : undefined}
            term={t}
            selected={t.id === selected}
            fontSize={fontSize}
            look={look}
            onAtLatestChange={setAtLatest}
          />
        ))}
        {look && pcs.flatMap((pc) =>
          pc.terminals.map((t) => (
            <TerminalPane
              key={t.key}
              pc={pc.id}
              remoteId={t.id}
              ref={t.key === selected ? paneRef : undefined}
              term={{ ...t, id: t.key }}
              selected={t.key === selected}
              fontSize={fontSize}
              look={look}
              onAtLatestChange={setAtLatest}
            />
          )),
        )}
        {remotePc && remotePc.status !== "connected" && (
          // Over the terminal, so it doesn't change the terminal's size.
          <>
            <div className="pointer-events-none absolute inset-0 bg-background/50" />
            <div className="absolute inset-x-0 top-3 flex justify-center px-3">
              <div className="flex items-center gap-3 rounded-lg border border-border bg-popover px-3 py-2 text-xs shadow-md">
                <span>
                  {remotePc.name} isn't reachable. Typing works again once the connection is back.
                </span>
                <button
                  type="button"
                  onClick={() => void invoke("remote_reconnect", { pc: remotePc.id }).catch(() => {})}
                  title="Try to connect now. The dock also tries by itself."
                  className="shrink-0 rounded border border-border px-2 py-0.5 font-medium transition-colors hover:bg-accent"
                >
                  Reconnect
                </button>
              </div>
            </div>
          </>
        )}
      </div>
      {current && (
        <ConversationBar
          atLatest={atLatest}
          onReturnToLatest={() => paneRef.current?.scrollToLatest()}
          onStepMessage={(direction) => paneRef.current?.stepMessage(direction)}
        />
      )}
      {current && <MediaStrip terminalId={current.id} mode={mediaStrip} />}
      {current && <MediaViewer />}
      <MediaPreview />
    </main>
  );
}
