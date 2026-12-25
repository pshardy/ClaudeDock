// One xterm.js instance bound to one dock terminal's PTY.
//
// Lifecycle: the pane mounts for every terminal but initializes xterm lazily on
// FIRST selection — xterm can't measure a display:none host, and until someone
// looks at the terminal the backend ring buffer is the only consumer the output
// needs. First selection: open + fit + attach (the ring backlog arrives as the
// channel's first message, then live bytes). The fit comes before the attach,
// see `attach` in Handles. Later selections just refit and refocus; hidden panes
// keep their buffer/screen state so switching is instant.
//
// Keys: xterm forwards everything Claude Code needs (it's the same emulator VS
// Code's terminal uses). On top we add the conveniences stock xterm lacks:
//   - Shift+Enter → a raw LF (the byte Ctrl+J sends); Claude Code maps LF to
//     newline and CR (Enter) to submit, so we send LF — not via term.paste,
//     which rewrites \n to \r and would submit;
//   - Ctrl+V / Ctrl+Shift+V / Shift+Insert → paste, via term.paste so bracketed
//     paste wraps multi-line text as ONE editable prompt (without it Claude Code
//     submits each pasted line and Up/Down fall back to history-cycling);
//   - Ctrl+C copies a selection and only interrupts when nothing is selected,
//     Ctrl+Shift+C always copies, right-click copies-or-pastes;
//   - Ctrl+click opens a web link in the browser and a file link in its app
//     (see openLink).
//
// Resize: fit on show + ResizeObserver while visible, debounced — ConPTY
// repaints the whole screen on every resize, so we batch the storm.

import { useEffect, useImperativeHandle, useRef, type Ref } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { readText, writeText } from "@tauri-apps/plugin-clipboard-manager";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { WebLinksAddon } from "@xterm/addon-web-links";
import { WebglAddon } from "@xterm/addon-webgl";
import type { IDecoration, IMarker } from "@xterm/xterm";
import type { TermInfo } from "@/types";
import { useMedia } from "@/store/media";
import { filePathLinks } from "./fileLinks";
import { findMediaLine, mediaLinks, namedItem } from "./mediaLinks";
import { previewEnter, previewLeave } from "./MediaPreview";
import { stepUserMessage, type MessageRows } from "./userMessages";

/** Background of the terminal rows that refer to the hovered thumbnail. The
 *  decoration API takes only #RRGGBB, so this is a fixed dark blue that keeps
 *  Campbell's text readable. */
const MEDIA_LINE_BG = "#1E3550";

/** Background of a message for a moment after an arrow button goes to it. It is
 *  lighter than the grey that Claude Code prints behind a sent message. */
const MESSAGE_FLASH_BG = "#264F78";
const MESSAGE_FLASH_MS = 1200;

/** Cascadia Mono ships with Windows 11 and covers the braille spinner glyphs
 *  Claude Code animates with; Consolas is the everywhere-fallback. */
const FONT_STACK = '"Cascadia Mono", Consolas, monospace';

/** Campbell — Windows Terminal's default scheme, i.e. what a "typical
 *  PowerShell console" looks like. Chosen deliberately over the app's UI
 *  palette: the app foreground (#fafafa) read glaringly bright for walls of
 *  terminal text, and xterm's built-in ANSI colors are neon next to these.
 *  Background is Campbell's #0C0C0C, visually identical to the app's #0a0a0a. */
const THEME = {
  background: "#0C0C0C",
  foreground: "#CCCCCC",
  cursor: "#CCCCCC",
  selectionBackground: "#404040",
  black: "#0C0C0C",
  red: "#C50F1F",
  green: "#13A10E",
  yellow: "#C19C00",
  blue: "#0037DA",
  magenta: "#881798",
  cyan: "#3A96DD",
  white: "#CCCCCC",
  brightBlack: "#767676",
  brightRed: "#E74856",
  brightGreen: "#16C60C",
  brightYellow: "#F9F1A5",
  brightBlue: "#3B78FF",
  brightMagenta: "#B4009E",
  brightCyan: "#61D6D6",
  brightWhite: "#F2F2F2",
};

const RESIZE_DEBOUNCE_MS = 50;

/** How much history a pane keeps, in TERMINAL ROWS — not in lines of output.
 *  A wrapped line costs one row per screen width it spans, so in a pane this
 *  narrow a long block of prose burns rows several times faster than it reads.
 *  The old 5000 ran out mid-block: 2000 wrapped lines of ~250 chars fill 6000
 *  rows, so the top third was already evicted by the time you scrolled up to
 *  it. A full 20000-row buffer measures ~18 MB, and a pane only pays for the
 *  rows it has actually filled. */
const SCROLLBACK_ROWS = 20000;

/** Paste the clipboard into a pane.
 *
 *  Text goes through xterm so bracketed-paste mode (which Claude Code enables)
 *  wraps it — a multi-line paste arrives as one editable prompt rather than
 *  being submitted line-by-line.
 *
 *  An image is delivered as Alt+V (ESC v), Claude Code's own image-paste chord
 *  on Windows. Claude reads the Windows clipboard itself (it shells out to
 *  PowerShell), so no image bytes ever cross the PTY and we only have to send
 *  the keystroke. Written straight to the PTY rather than via term.paste, which
 *  would wrap the escape sequence in bracketed-paste markers. */
function pasteFromClipboard(term: Terminal, id: string) {
  void invoke<boolean>("clipboard_has_image")
    .then((hasImage) => {
      if (hasImage) return invoke("term_write", { id, data: "\x1bv" });
      return readText().then((text) => {
        if (text) term.paste(text);
      });
    })
    .catch(() => {});
}

/** Open a link from the terminal: a web URL in the default browser, and a file
 *  or folder through the backend's `file_link_open`.
 *
 *  Links reach us three ways. WebLinksAddon detects plain-text http(s) URLs.
 *  xterm's linkHandler receives OSC 8 hyperlinks, which Claude Code emits for
 *  markdown links; a link to a file carries the path as written, usually
 *  relative to the session's folder and with no scheme. filePathLinks detects
 *  plain-text paths such as `src/main.rs:42`. xterm's default handlers call
 *  window.open, which the Tauri webview does not route to the system browser.
 *
 *  A relative path resolves against `cwd`, the folder the terminal started in.
 *  A URI with any other scheme (mailto:, vscode:, ...) is ignored. A single
 *  letter before the colon is a drive letter, not a scheme.
 *
 *  Only Ctrl+click opens, as in VS Code and Windows Terminal, so a plain click
 *  to focus the pane or start a selection never launches anything. */
function openLink(event: MouseEvent, uri: string, cwd: string) {
  if (!event.ctrlKey) return;
  if (/^https?:\/\//i.test(uri)) {
    void openUrl(uri).catch(() => {});
    return;
  }
  if (/^[a-z][a-z0-9+.-]+:/i.test(uri) && !/^file:/i.test(uri)) return;
  void invoke("file_link_open", { cwd, target: uri }).catch(() => {});
}

/** Copy the current selection to the clipboard; returns whether there was a
 *  selection to copy. */
function copySelection(term: Terminal): boolean {
  const sel = term.getSelection();
  if (!sel) return false;
  void writeText(sel).catch(() => {});
  return true;
}

interface Handles {
  term: Terminal;
  fit: FitAddon;
  /** Connects the terminal to its PTY, which replays the output so far. Only
   *  the first call does anything.
   *
   *  Call it after the first fit. Claude Code redraws its last rows by moving
   *  the cursor up a number of rows that depends on the terminal's size. In a
   *  grid of another size, such as xterm's initial 80x24, the redraw lands on
   *  the wrong rows, and old copies of the text stay in the scrollback. */
  attach: () => void;
}

/** Highlights `rows` for MESSAGE_FLASH_MS. Returns a function that removes the
 *  highlight early, which is safe to call more than once.
 *
 *  Each row gets its own decoration, because xterm applies a decoration's
 *  background colour only to the row of its marker, whatever its height. */
function flashRows(term: Terminal, rows: MessageRows, markRow: (y: number) => IMarker) {
  const flashes: { marker: IMarker; decoration: IDecoration | undefined }[] = [];
  for (let y = rows.first; y <= rows.last && y < rows.first + term.rows; y++) {
    const marker = markRow(y);
    const decoration = term.registerDecoration({
      marker,
      width: term.cols,
      backgroundColor: MESSAGE_FLASH_BG,
      layer: "bottom",
    });
    flashes.push({ marker, decoration });
  }
  const remove = () => {
    window.clearTimeout(timer);
    // The decoration goes first. xterm looks it up by its marker's row, which
    // is lost once the marker is disposed.
    for (const { marker, decoration } of flashes.splice(0)) {
      decoration?.dispose();
      marker.dispose();
    }
  };
  const timer = window.setTimeout(remove, MESSAGE_FLASH_MS);
  return remove;
}

/** What the terminal window can ask of a pane. */
export interface XtermPaneHandle {
  /** Scrolls to the previous or next message the user sent to Claude Code, and
   *  highlights it briefly. It loops from the oldest message to the newest and
   *  back. */
  stepMessage: (direction: "up" | "down") => void;
  /** Scrolls to the bottom, where new output appears. */
  scrollToLatest: () => void;
}

export function XtermPane({
  term: info,
  selected,
  fontSize,
  onAtLatestChange,
  ref,
}: {
  term: TermInfo;
  selected: boolean;
  /** Shared, user-zoomable size (Ctrl+=/−/0 in TerminalApp); changing it
   *  reflows the PTY via the same fit→resize path a window resize takes. */
  fontSize: number;
  /** Receives whether the terminal is scrolled to the bottom, while it is
   *  selected. It is called often, usually with an unchanged value. */
  onAtLatestChange: (atLatest: boolean) => void;
  ref?: Ref<XtermPaneHandle>;
}) {
  const hostRef = useRef<HTMLDivElement>(null);
  const handlesRef = useRef<Handles | null>(null);
  const debounceRef = useRef<number>(0);
  /** The message that stepMessage last went to, and its highlight. */
  const stepRef = useRef<{ marker: IMarker; removeFlash: () => void } | null>(null);
  const clearStep = () => {
    stepRef.current?.removeFlash();
    stepRef.current?.marker.dispose();
    stepRef.current = null;
  };

  useEffect(() => {
    if (!selected) return;
    const host = hostRef.current;
    if (!host) return;

    if (!handlesRef.current) {
      // First time this terminal is shown: build the emulator and wire the PTY.
      const term = new Terminal({
        fontFamily: FONT_STACK,
        fontSize,
        scrollback: SCROLLBACK_ROWS,
        theme: THEME,
        // registerDecoration is still a proposed API in xterm 6. The media
        // strip uses it to highlight the row that refers to a thumbnail.
        allowProposedApi: true,
        // OSC 8 hyperlinks. allowNonHttpProtocols is required for file links:
        // without it xterm drops any URI that `new URL()` rejects or that is
        // not http(s), which includes a bare relative path. openLink filters
        // the schemes itself.
        linkHandler: {
          activate: (event, uri) => openLink(event, uri, info.cwd),
          allowNonHttpProtocols: true,
        },
      });
      const fit = new FitAddon();
      term.loadAddon(fit);
      term.loadAddon(new WebLinksAddon((event, uri) => openLink(event, uri, info.cwd)));
      // Before filePathLinks: xterm prefers the earlier provider's link, so
      // `Read(shot.png)` opens the viewer rather than the file.
      term.registerLinkProvider(
        mediaLinks(
          term,
          () => useMedia.getState().byTerminal[info.id]?.items ?? [],
          info.cwd,
          {
            hover: (item) => useMedia.getState().setHoveredFromText(item.id),
            leave: () => useMedia.getState().setHoveredFromText(null),
            open: (item) => {
              const items = useMedia.getState().byTerminal[info.id]?.items ?? [];
              const index = items.findIndex((i) => i.id === item.id);
              if (index >= 0) useMedia.getState().openViewer(info.id, index);
            },
          },
        ),
      );
      term.registerLinkProvider(
        filePathLinks(
          term,
          (candidates) => invoke<boolean[]>("file_links_exist", { cwd: info.cwd, candidates }),
          (event, text) => openLink(event, text, info.cwd),
          {
            enter: (event, text) => {
              previewEnter(event, text, info.cwd);
              // A video or image path also highlights its thumbnail in the strip.
              const items = useMedia.getState().byTerminal[info.id]?.items ?? [];
              const named = namedItem(items, text, info.cwd);
              if (named) useMedia.getState().setHoveredFromText(named.id);
            },
            leave: () => {
              previewLeave();
              useMedia.getState().setHoveredFromText(null);
            },
          },
        ),
      );
      term.open(host);
      try {
        term.loadAddon(new WebglAddon());
      } catch {
        // WebGL unavailable (driver/context limits) — the default canvas
        // renderer is correct, just slower.
      }

      term.attachCustomKeyEventHandler((e) => {
        if (e.type !== "keydown") return true;
        const k = e.key.toLowerCase();

        // For a chord we service ourselves: stop xterm AND preventDefault, so
        // the hidden textarea doesn't also act on the key. Returning false alone
        // skips xterm's handler but leaves the browser default — e.g. Shift+Enter
        // would still insert a newline in the textarea that xterm forwards as a
        // stray CR, submitting the line. preventDefault kills that second event.
        const handled = () => {
          e.preventDefault();
          return false;
        };

        // Paste — Ctrl+V / Ctrl+Shift+V / Shift+Insert. Text or an image; the
        // helper decides which. Alt+V is deliberately NOT caught here: xterm
        // already forwards it as ESC v, and that is Claude Code's own
        // image-paste chord, so it works whether or not we intervene.
        if (
          (e.ctrlKey && !e.altKey && k === "v") ||
          (e.shiftKey && !e.ctrlKey && !e.altKey && e.key === "Insert")
        ) {
          pasteFromClipboard(term, info.id);
          return handled();
        }

        // Copy — Ctrl+Shift+C always; plain Ctrl+C only when text is selected,
        // else it must pass through as the interrupt Claude Code/shells expect.
        if (e.ctrlKey && !e.altKey && k === "c") {
          if (e.shiftKey) {
            copySelection(term);
            return handled();
          }
          if (term.hasSelection()) {
            copySelection(term);
            term.clearSelection();
            return handled();
          }
          return true; // no selection → ^C interrupt
        }

        // Shift+Enter → a raw LF (0x0A) — the exact byte Ctrl+J sends. Claude
        // Code maps LF to "insert newline" and CR (what Enter sends) to submit,
        // so we write LF straight to the PTY. NOT via term.paste, which rewrites
        // \n to \r and would therefore submit.
        if (e.key === "Enter" && e.shiftKey && !e.ctrlKey && !e.altKey) {
          void invoke("term_write", { id: info.id, data: "\n" });
          return handled();
        }

        return true;
      });

      // Right-click: copy a selection if there is one, otherwise paste — the
      // Windows Terminal convention, and the only mouse-driven copy path since
      // xterm doesn't copy-on-select.
      host.addEventListener("contextmenu", (e) => {
        e.preventDefault();
        if (term.hasSelection()) {
          copySelection(term);
          term.clearSelection();
        } else {
          pasteFromClipboard(term, info.id);
        }
      });

      term.onData((data) => {
        // After typing or pasting, the next step up starts at the newest
        // message again. Other escape sequences are ignored, because xterm also
        // sends focus reports and replies to queries through onData.
        if (!data.startsWith("\x1b") || data.startsWith("\x1b[200~")) clearStep();
        void invoke("term_write", { id: info.id, data }).catch(() => {});
      });

      // Raw PTY bytes arrive as ArrayBuffers; the ring-buffer backlog is the
      // first message, so a late first view (or a reload) redraws history.
      let attached = false;
      const attach = () => {
        if (attached) return;
        attached = true;
        const channel = new Channel<ArrayBuffer>();
        channel.onmessage = (buf) => {
          term.write(new Uint8Array(buf));
        };
        void invoke("term_attach", { id: info.id, channel }).catch(() => {});
      };

      handlesRef.current = { term, fit, attach };
    }

    const handles = handlesRef.current;
    // Zoom changes arrive as a prop; hidden panes pick the new size up on
    // their next show (this effect only runs while selected).
    if (handles.term.options.fontSize !== fontSize) {
      handles.term.options.fontSize = fontSize;
    }
    const scheduleFit = () => {
      window.clearTimeout(debounceRef.current);
      debounceRef.current = window.setTimeout(() => {
        const h = handlesRef.current;
        const el = hostRef.current;
        // A hidden host has no size to fit to. The next show refits.
        if (!h || !el || el.clientWidth === 0 || el.clientHeight === 0) return;
        try {
          h.fit.fit();
        } catch {
          // Output in a grid of the wrong size is better than a blank pane.
          h.attach();
          return;
        }
        h.attach();
        void invoke("term_resize", {
          id: info.id,
          rows: h.term.rows,
          cols: h.term.cols,
        }).catch(() => {});
      }, RESIZE_DEBOUNCE_MS);
    };

    // Fit once the flex layout has settled, then track window resizes.
    const raf = requestAnimationFrame(scheduleFit);
    const ro = new ResizeObserver(scheduleFit);
    ro.observe(host);
    handles.term.focus();

    return () => {
      cancelAnimationFrame(raf);
      ro.disconnect();
      window.clearTimeout(debounceRef.current);
    };
  }, [selected, info.id, fontSize]);

  useImperativeHandle(ref, () => ({
    stepMessage: (direction) => {
      const term = handlesRef.current?.term;
      if (!term) return;
      term.focus();
      const target = stepUserMessage(term, direction, stepRef.current?.marker ?? null);
      if (!target) return;
      clearStep();
      const markRow = (y: number) =>
        term.registerMarker(y - (term.buffer.active.baseY + term.buffer.active.cursorY));
      stepRef.current = {
        marker: markRow(target.first),
        removeFlash: flashRows(term, target, markRow),
      };
      term.scrollToLine(target.first);
    },
    scrollToLatest: () => {
      const term = handlesRef.current?.term;
      if (!term) return;
      clearStep();
      term.scrollToBottom();
      term.focus();
    },
  }), []);

  // Reports whether the selected pane is scrolled to the bottom. onRender covers
  // scrolling and resizes. onWriteParsed covers output that arrives below the
  // visible rows, which moves the bottom without causing a render.
  useEffect(() => {
    const term = handlesRef.current?.term;
    if (!selected || !term) return;
    const report = () => onAtLatestChange(term.buffer.active.viewportY >= term.buffer.active.baseY);
    report();
    const subs = [term.onRender(report), term.onWriteParsed(report)];
    return () => subs.forEach((s) => s.dispose());
  }, [selected, onAtLatestChange]);

  // A hovered thumbnail highlights the newest terminal row that refers to it.
  // The pane does not scroll to the row, because that would move the user's
  // scroll position on every hover.
  const hoveredThumb = useMedia((s) => s.hoveredThumb);
  useEffect(() => {
    const h = handlesRef.current;
    if (!selected || !hoveredThumb || !h) return;
    const item = useMedia.getState().byTerminal[info.id]?.items.find((i) => i.id === hoveredThumb);
    if (!item) return;
    const found = findMediaLine(h.term, item);
    if (!found) return;
    const buf = h.term.buffer.active;
    const marker: IMarker = h.term.registerMarker(found.first - (buf.baseY + buf.cursorY));
    const decoration: IDecoration | undefined = h.term.registerDecoration({
      marker,
      x: 0,
      width: h.term.cols,
      height: found.last - found.first + 1,
      backgroundColor: MEDIA_LINE_BG,
      layer: "bottom",
    });
    return () => {
      decoration?.dispose();
      marker.dispose();
    };
  }, [selected, hoveredThumb, info.id]);

  // Terminal removed from the list (closed): release the emulator.
  useEffect(() => {
    return () => {
      handlesRef.current?.term.dispose();
      handlesRef.current = null;
    };
  }, []);

  return (
    <div className={selected ? "relative min-h-0 flex-1 p-1.5" : "hidden"}>
      <div ref={hostRef} className="h-full w-full" />
      {!info.alive && (
        <div className="absolute inset-x-0 bottom-0 border-t border-border bg-background/95 px-3 py-1.5 text-xs text-muted-foreground">
          Process exited
          {info.exit_code != null ? ` (code ${info.exit_code})` : ""} — scrollback
          preserved; close the terminal from the dock to remove it.
        </div>
      )}
    </div>
  );
}
