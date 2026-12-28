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
import { invoke } from "@tauri-apps/api/core";
import { emitTo } from "@tauri-apps/api/event";
import { readText, writeText } from "@tauri-apps/plugin-clipboard-manager";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { WebLinksAddon } from "@xterm/addon-web-links";
import { WebglAddon } from "@xterm/addon-webgl";
import type { IDecoration, IMarker } from "@xterm/xterm";
import type { MediaItem } from "@/types";
import { useMedia } from "@/store/media";
import { filePathLinks } from "./fileLinks";
import { findMediaLine, mediaLinks, namedItem, readItem } from "./mediaLinks";
import { previewEnter, previewLeave } from "./MediaPreview";
import type { TerminalLook } from "./look";
import { stepUserMessage, type MessageRows } from "./userMessages";
import type { Grid, Wire } from "./wire";

/** Background of the terminal rows that refer to the hovered thumbnail. The
 *  decoration API takes only #RRGGBB, so this is a fixed dark blue on which
 *  the text of both color schemes is readable. */
const MEDIA_LINE_BG = "#1E3550";

/** Background of a message for a moment after an arrow button goes to it. It is
 *  lighter than the grey that Claude Code prints behind a sent message. */
const MESSAGE_FLASH_BG = "#264F78";
const MESSAGE_FLASH_MS = 1200;

const RESIZE_DEBOUNCE_MS = 50;

/** How long a notch of the mouse wheel takes to scroll. xterm still scrolls by
 *  whole rows, but it passes through the rows between instead of jumping. */
const SMOOTH_SCROLL_MS = 100;

/** The wheel jumps, without the smooth scroll, for this long after the output
 *  added a row. See `smoothWheel`. */
const OUTPUT_QUIET_MS = 500;

/** The terminal a pane shows, from this PC or another one. */
export interface PaneTerminal {
  /** Unique among all panes. */
  id: string;
  cwd: string;
  alive: boolean;
  exit_code: number | null;
  imposed_size?: [number, number] | null;
}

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
 *  An image goes to Claude Code in the way that the terminal's PC needs (see
 *  `Wire.pasteImage`). */
function pasteFromClipboard(term: Terminal, wire: Wire) {
  const pasteText = async () => {
    const text = await readText().catch(() => "");
    if (text) term.paste(text);
    return !!text;
  };
  void invoke<boolean>("clipboard_has_image")
    .then(async (hasImage) => {
      if (!hasImage) return void (await pasteText());
      try {
        await wire.pasteImage(term);
      } catch (err) {
        // An image for another PC can fail on the way. Some programs copy both
        // an image and a text, such as cells of a table, and then the text is
        // better than nothing. The panel has the place for messages.
        if (!wire.remote || (await pasteText())) return;
        await emitTo("main", "nav-error", String(err));
      }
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
  attach: (grid: Grid) => void;
  /** Matches the grid to the pane, or to the size that a dock on another PC
   *  decides, and reports the pane's own size to the backend either way. */
  sizeToPane: () => void;
}

/** Makes the mouse wheel scroll smoothly while no new rows arrive.
 *
 *  xterm's `smoothScrollDuration` applies to every kind of scrolling, so it is
 *  set only while xterm handles a wheel event. The message buttons, the
 *  keyboard and a selection that is dragged past the edge read the scroll
 *  position right after they change it, and need it to change at once.
 *
 *  A new row can cancel a smooth scroll, or arrive below the row where it ends
 *  and leave the terminal just above the bottom. A full scrollback moves with
 *  every new row and its length no longer shows that, so there the wheel always
 *  jumps. */
function smoothWheel(term: Terminal, host: HTMLElement) {
  let rows = term.buffer.active.baseY;
  let lastNewRow = 0;
  term.onWriteParsed(() => {
    const now = term.buffer.active.baseY;
    if (now !== rows) lastNewRow = performance.now();
    rows = now;
  });
  host.addEventListener(
    "wheel",
    () => {
      if (rows >= SCROLLBACK_ROWS || performance.now() - lastNewRow < OUTPUT_QUIET_MS) return;
      term.options.smoothScrollDuration = SMOOTH_SCROLL_MS;
      // A scroll that has started keeps its duration.
      window.setTimeout(() => {
        term.options.smoothScrollDuration = 0;
      }, 0);
    },
    { capture: true, passive: true },
  );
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
  wire,
  selected,
  fontSize,
  look,
  onAtLatestChange,
  ref,
}: {
  term: PaneTerminal;
  /** Must stay the same object for as long as the pane exists. */
  wire: Wire;
  selected: boolean;
  /** Shared, user-zoomable size (Ctrl+=/−/0 in TerminalApp); changing it
   *  reflows the PTY via the same fit→resize path a window resize takes. */
  fontSize: number;
  /** The font, spacing and colors from the settings. */
  look: TerminalLook;
  /** Receives whether the terminal is scrolled to the bottom, while it is
   *  selected. It is called often, usually with an unchanged value. */
  onAtLatestChange: (atLatest: boolean) => void;
  ref?: Ref<XtermPaneHandle>;
}) {
  const hostRef = useRef<HTMLDivElement>(null);
  const handlesRef = useRef<Handles | null>(null);
  const debounceRef = useRef<number>(0);
  const imposed = info.imposed_size;
  const imposedRef = useRef(imposed);
  imposedRef.current = imposed;
  const maxColsRef = useRef(look.maxCols);
  maxColsRef.current = look.maxCols;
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
      // A path in another PC's terminal belongs to that PC, so only web links
      // open here, and no path is looked up on this PC.
      const open = (event: MouseEvent, uri: string) => {
        if (!wire.remote || /^https?:\/\//i.test(uri)) openLink(event, uri, info.cwd);
      };
      const term = new Terminal({
        ...look.options,
        fontSize,
        scrollback: SCROLLBACK_ROWS,
        // registerDecoration is still a proposed API in xterm 6. The media
        // strip uses it to highlight the row that refers to a thumbnail.
        allowProposedApi: true,
        // OSC 8 hyperlinks. allowNonHttpProtocols is required for file links:
        // without it xterm drops any URI that `new URL()` rejects or that is
        // not http(s), which includes a bare relative path. openLink filters
        // the schemes itself.
        linkHandler: {
          activate: (event, uri) => open(event, uri),
          allowNonHttpProtocols: true,
        },
      });
      const fit = new FitAddon();
      term.loadAddon(fit);
      term.loadAddon(new WebLinksAddon(open));
      const items = () => useMedia.getState().byTerminal[info.id]?.items ?? [];
      const highlight = (item?: MediaItem) => useMedia.getState().setHoveredFromText(item?.id ?? null);
      const view = (item?: MediaItem) => {
        const index = items().findIndex((i) => i.id === item?.id);
        if (index >= 0) useMedia.getState().openViewer(info.id, index);
      };
      // Before filePathLinks: xterm prefers the earlier provider's link, so
      // `Read(shot.png)` opens the viewer rather than the file.
      term.registerLinkProvider(
        mediaLinks(term, items, info.cwd, { hover: highlight, leave: () => highlight(), open: view }),
      );
      const named = (text: string) =>
        namedItem(items(), text, info.cwd) ??
        (wire.remote ? readItem(items(), text, info.cwd) : undefined);
      term.registerLinkProvider(
        wire.remote
          ? // A file on another PC can't be opened here. The name of an image or
            // a video that the strip has opens the viewer.
            filePathLinks(
              term,
              (candidates) => Promise.resolve(candidates.map((c) => named(c) !== undefined)),
              (event, text) => {
                if (event.ctrlKey) view(named(text));
              },
              { enter: (_event, text) => highlight(named(text)), leave: () => highlight() },
            )
          : filePathLinks(
              term,
              (candidates) => invoke<boolean[]>("file_links_exist", { cwd: info.cwd, candidates }),
              (event, text) => openLink(event, text, info.cwd),
              {
                enter: (event, text) => {
                  previewEnter(event, text, info.cwd);
                  // A video or image path also highlights its thumbnail in the strip.
                  const item = named(text);
                  if (item) highlight(item);
                },
                leave: () => {
                  previewLeave();
                  highlight();
                },
              },
            ),
      );
      term.open(host);
      smoothWheel(term, host);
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
        // helper decides which. Alt+V is not caught in a local terminal: xterm
        // already forwards it as ESC v, and that is Claude Code's own
        // image-paste chord. On another PC, it would paste the clipboard there.
        if (
          (wire.remote && e.altKey && !e.ctrlKey && k === "v") ||
          (e.ctrlKey && !e.altKey && k === "v") ||
          (e.shiftKey && !e.ctrlKey && !e.altKey && e.key === "Insert")
        ) {
          pasteFromClipboard(term, wire);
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
          void wire.write("\n").catch(() => {});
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
          pasteFromClipboard(term, wire);
        }
      });

      term.onData((data) => {
        // After typing or pasting, the next step up starts at the newest
        // message again. Other escape sequences are ignored, because xterm also
        // sends focus reports and replies to queries through onData.
        if (!data.startsWith("\x1b") || data.startsWith("\x1b[200~")) clearStep();
        void wire.write(data).catch(() => {});
      });

      let attached = false;
      const attach = (grid: Grid) => {
        if (attached) return;
        attached = true;
        void wire.attach(term, grid).catch(() => {});
      };

      let lastOwn: Grid | undefined;
      const sizeToPane = () => {
        const el = hostRef.current;
        const imposed = imposedRef.current;
        if (!el || el.clientWidth === 0 || el.clientHeight === 0) {
          // A hidden host has no size to fit to, and the next show refits. But
          // the pane still receives output, so its grid must follow a size that
          // another window decides, and go back when this one decides again.
          if (attached && imposed) term.resize(imposed[1], imposed[0]);
          else if (attached && lastOwn) term.resize(lastOwn.cols, lastOwn.rows);
          return;
        }
        let own: Grid | undefined;
        try {
          const fitting = fit.proposeDimensions();
          const maxCols = maxColsRef.current;
          const limited =
            fitting && maxCols && fitting.cols > maxCols ? { ...fitting, cols: maxCols } : null;
          // Not a React class, because only the fit knows whether the limit
          // applies. In a narrower window, the text stays where it is.
          term.element?.classList.toggle("terminal-centered", limited !== null);
          if (imposed) {
            own = limited ?? fitting;
            term.resize(imposed[1], imposed[0]);
            // If the grid is higher than the pane, show its bottom, because
            // Claude's input is there. The row heights are known after a frame.
            requestAnimationFrame(() => {
              el.scrollTop = el.scrollHeight;
            });
          } else if (limited) {
            own = limited;
            term.resize(own.cols, own.rows);
          } else {
            fit.fit();
            own = { rows: term.rows, cols: term.cols };
          }
        } catch {
          // Output in a grid of the wrong size is better than a blank pane.
        }
        lastOwn = own ?? lastOwn;
        attach(own ?? { rows: term.rows, cols: term.cols });
        if (own) void wire.resize({ rows: own.rows, cols: own.cols }).catch(() => {});
      };

      handlesRef.current = { term, fit, attach, sizeToPane };
    }

    const handles = handlesRef.current;
    // Changes of the size and the look arrive as props. A hidden pane picks
    // them up on its next show, because this effect only runs while selected.
    // xterm ignores an option that already has the same value.
    Object.assign(handles.term.options, look.options, {
      fontSize,
      // xterm measures an Alt+click from the edge of the pane instead of the
      // text, so it would move the cursor to the wrong column of centered text.
      altClickMovesCursor: !look.maxCols,
    });
    const scheduleFit = () => {
      window.clearTimeout(debounceRef.current);
      debounceRef.current = window.setTimeout(
        () => handlesRef.current?.sizeToPane(),
        RESIZE_DEBOUNCE_MS,
      );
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
  }, [selected, info.id, wire, fontSize, look]);

  // Another PC's dock took over the size, changed it, or gave it back.
  const imposedKey = imposed?.join("x");
  const knownImposed = useRef(imposedKey);
  useEffect(() => {
    if (knownImposed.current === imposedKey) return;
    knownImposed.current = imposedKey;
    handlesRef.current?.sizeToPane();
  }, [imposedKey]);

  /** The user works here, so this window decides the size again. */
  const takeSize = () => {
    if (imposedRef.current) void wire.takeSize().catch(() => {});
  };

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
      if (handlesRef.current) wire.detach();
      handlesRef.current?.term.dispose();
      handlesRef.current = null;
    };
  }, []);

  return (
    <div
      // Clipped, because a new terminal has 80x24 characters until the first fit.
      // In a smaller window, that would give the whole page scrollbars for a moment.
      className={selected ? `relative min-h-0 flex-1 overflow-clip ${look.padding}` : "hidden"}
      onPointerDownCapture={takeSize}
      onKeyDownCapture={takeSize}
    >
      <div ref={hostRef} className={imposed ? "h-full w-full overflow-auto" : "h-full w-full"} />
      {imposed && (
        <div className="absolute right-3 top-2 rounded border border-border bg-background/90 px-2 py-1 text-xs text-muted-foreground">
          Sized for another window. Click here to fit it to this one.
        </div>
      )}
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
