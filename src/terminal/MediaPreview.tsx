// Hover preview for image and video paths in terminal output.
//
// filePathLinks calls `previewEnter` when the pointer rests on a file link and
// `previewLeave` when it moves off. After PREVIEW_DELAY_MS, the backend checks
// that the path is an image or video and allows that one file in the asset
// protocol scope. The popover then shows it near the pointer. It stays open
// while the pointer is inside it, so the video controls can be used.

import { create } from "zustand";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";

/** How long the pointer must rest on a link before the preview opens. */
const PREVIEW_DELAY_MS = 300;
/** How long the preview stays after the pointer leaves the link and popover. */
const CLOSE_DELAY_MS = 150;
/** The popover's largest content size, in px. */
const MAX_W = 320;
const MAX_H = 240;
/** Space between the pointer and the popover, and the popover's padding. */
const GAP = 14;
const PAD = 4;

const IMAGE_EXT = /\.(png|jpe?g|gif|webp|bmp|svg|ico|avif)$/i;
const VIDEO_EXT = /\.(mp4|webm|m4v|mov)$/i;
/** A `:line`, `:line:col` or `:line-line` suffix after the file name. */
const LINE_SUFFIX = /:\d+(?:[-:]\d+)?$/;

interface Preview {
  /** The link text the preview was opened for. */
  text: string;
  src: string;
  kind: "image" | "video";
  x: number;
  y: number;
}

const usePreview = create<{ preview: Preview | null }>(() => ({ preview: null }));

let openTimer = 0;
let closeTimer = 0;
/** Counts hovers, so a slow backend reply for an earlier link is ignored. */
let generation = 0;

function scheduleClose() {
  window.clearTimeout(closeTimer);
  closeTimer = window.setTimeout(() => usePreview.setState({ preview: null }), CLOSE_DELAY_MS);
}

/** The pointer entered file link `text` in a terminal started in `cwd`. */
export function previewEnter(event: MouseEvent, text: string, cwd: string) {
  const path = text.replace(LINE_SUFFIX, "");
  const kind = IMAGE_EXT.test(path) ? "image" : VIDEO_EXT.test(path) ? "video" : null;
  if (!kind) return;
  window.clearTimeout(closeTimer);
  // When Claude Code redraws the rows that hold the link, xterm sends a leave
  // and then a new hover for the same link. Keep the open preview instead of
  // closing and reopening it, which would restart the video.
  if (usePreview.getState().preview?.text === text) return;
  window.clearTimeout(openTimer);
  const mine = ++generation;
  const { clientX: x, clientY: y } = event;
  openTimer = window.setTimeout(() => {
    void invoke<string | null>("media_preview_src", { cwd, target: text })
      .then((abs) => {
        if (abs && mine === generation) {
          usePreview.setState({ preview: { text, src: convertFileSrc(abs), kind, x, y } });
        }
      })
      .catch(() => {});
  }, PREVIEW_DELAY_MS);
}

/** The pointer left the file link. */
export function previewLeave() {
  window.clearTimeout(openTimer);
  generation++;
  scheduleClose();
}

/** The popover. Mount once, in the terminal window. */
export function MediaPreview() {
  const preview = usePreview((s) => s.preview);
  if (!preview) return null;

  // Below and right of the pointer, flipped above or left when the popover
  // would leave the window.
  const w = MAX_W + PAD * 2;
  const h = MAX_H + PAD * 2;
  const left =
    preview.x + GAP + w <= window.innerWidth ? preview.x + GAP : Math.max(4, preview.x - GAP - w);
  const top =
    preview.y + GAP + h <= window.innerHeight ? preview.y + GAP : Math.max(4, preview.y - GAP - h);
  const size = { maxWidth: MAX_W, maxHeight: MAX_H };

  return (
    <div
      className="fixed z-50 rounded-md border border-border bg-popover p-1 shadow-md"
      style={{ left, top }}
      onMouseEnter={() => window.clearTimeout(closeTimer)}
      onMouseLeave={scheduleClose}
    >
      {preview.kind === "image" ? (
        <img src={preview.src} alt="" draggable={false} className="block" style={size} />
      ) : (
        <video
          src={preview.src}
          autoPlay
          muted
          loop
          controls
          className="block"
          style={size}
        />
      )}
    </div>
  );
}
