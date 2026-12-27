// How a pane talks to its terminal: a terminal of this dock, or one of a dock
// on another PC. The pane itself doesn't know the difference, apart from the
// features that need local files, which `remote` turns off.

import { Channel, invoke } from "@tauri-apps/api/core";
import type { Terminal } from "@xterm/xterm";

export interface Grid {
  rows: number;
  cols: number;
}

export interface Wire {
  remote: boolean;
  /** Streams the output so far, then live output, into `term`. */
  attach: (term: Terminal, grid: Grid) => Promise<void>;
  write: (data: string) => Promise<void>;
  /** Pastes the image in the clipboard. */
  pasteImage: (term: Terminal) => Promise<void>;
  /** Reports how many rows and columns the pane has room for. */
  resize: (grid: Grid) => Promise<void>;
  /** The user works in this pane, so it decides the terminal's size. */
  takeSize: () => Promise<void>;
  /** Stops the stream when the pane goes away. */
  detach: () => void;
}

export function localWire(id: string): Wire {
  return {
    remote: false,
    attach: (term) => {
      // Raw PTY bytes arrive as ArrayBuffers; the ring-buffer backlog is the
      // first message, so a late first view (or a reload) redraws history.
      const channel = new Channel<ArrayBuffer>();
      channel.onmessage = (buf) => term.write(new Uint8Array(buf));
      return invoke("term_attach", { id, channel });
    },
    write: (data) => invoke("term_write", { id, data }),
    // Alt+V, Claude Code's own image-paste chord on Windows. Claude reads the
    // clipboard itself, by starting PowerShell, so no image bytes ever cross the
    // PTY. Not via term.paste, which would wrap the escape sequence in
    // bracketed-paste markers.
    pasteImage: () => invoke("term_write", { id, data: "\x1bv" }),
    resize: (grid) => invoke("term_resize", { id, ...grid }),
    takeSize: () => invoke("term_take_size", { id }),
    // The backend forgets a terminal's viewers when the terminal closes.
    detach: () => {},
  };
}

export function remoteWire(pc: string, id: string): Wire {
  return {
    remote: true,
    attach: (term, grid) => {
      ignoreQueries(term);
      // The backend sends the text "clear" before each replay. A terminal is
      // replayed again after the connection was down.
      const channel = new Channel<ArrayBuffer | string>();
      channel.onmessage = (msg) => {
        // A reset sequence instead of term.reset(), because it keeps its place
        // among the writes that xterm has not parsed yet.
        term.write(typeof msg === "string" ? "\x1bc\x1b[3J" : new Uint8Array(msg));
      };
      return invoke("remote_attach", { pc, id, ...grid, channel });
    },
    write: (data) => invoke("remote_write", { pc, id, data }),
    // Claude there would read the clipboard of its own PC. The dock there saves
    // the image, and Claude attaches an image whose path is pasted.
    pasteImage: async (term) => term.paste(await invoke<string>("remote_send_image", { pc })),
    resize: (grid) => invoke("remote_resize", { pc, id, ...grid }),
    takeSize: () => invoke("remote_take_size", { pc, id }),
    detach: () => void invoke("remote_detach", { pc, id }).catch(() => {}),
  };
}

/** Keeps xterm from answering what a program asks its terminal, such as the
 *  cursor's position or the colours. The dock on the other PC answers. A second
 *  answer from here would reach the program as typed text, and a replay would
 *  answer old questions again. */
function ignoreQueries(term: Terminal) {
  const ignore = () => true;
  const p = term.parser;
  // Cursor position and status, plain and private.
  p.registerCsiHandler({ final: "n" }, ignore);
  p.registerCsiHandler({ prefix: "?", final: "n" }, ignore);
  // What kind of terminal this is.
  p.registerCsiHandler({ final: "c" }, ignore);
  p.registerCsiHandler({ prefix: ">", final: "c" }, ignore);
  p.registerCsiHandler({ prefix: "=", final: "c" }, ignore);
  p.registerCsiHandler({ prefix: ">", final: "q" }, ignore);
  // Whether a mode is set.
  p.registerCsiHandler({ intermediates: "$", final: "p" }, ignore);
  p.registerCsiHandler({ prefix: "?", intermediates: "$", final: "p" }, ignore);
  // Current settings, such as the scroll region.
  p.registerDcsHandler({ intermediates: "$", final: "q" }, ignore);
  // Colours. The same codes also set colours, and only a "?" is a question.
  for (const code of [4, 10, 11, 12]) {
    p.registerOscHandler(code, (data) => data.split(";").includes("?"));
  }
}
