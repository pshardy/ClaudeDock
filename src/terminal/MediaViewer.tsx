// Full-size viewer for one transcript image, over the whole terminal window.
//
// Left and Right step through the terminal's images and Esc closes. The mouse
// wheel also steps, down or right for the next item, and hovering the media
// shows previous and next buttons at its left and right edges. Stepping stops
// at the first and last item instead of wrapping. While the viewer is open, a
// capture-phase handler swallows every key, so nothing typed reaches xterm and
// through it the PTY.

import { useEffect, useRef } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { ChevronLeft, ChevronRight, ExternalLink, X } from "lucide-react";
import { useMedia, useTerminalMedia } from "@/store/media";
import { isVideo, mediaTitle, openMedia } from "./mediaLabels";

/** Wheel distance, in px, that a gesture must cover before it steps. One mouse
 *  wheel notch is 33 to 100 px depending on the Windows "lines per notch"
 *  setting, so any single notch steps. A touchpad's first few small deltas add
 *  up to this. */
const WHEEL_STEP_PX = 15;

/** Quiet time, in ms, that ends a wheel gesture. Each gesture steps at most
 *  once. A touchpad keeps sending inertia deltas for up to about 1.5 seconds
 *  after the finger lifts, at intervals well under this gap, so one swipe
 *  steps one item. The cost is that mouse notches spun faster than one per
 *  gap count as one gesture and step once. */
const WHEEL_GESTURE_GAP_MS = 120;

/** Pixels per line for a wheel event that reports its delta in lines. */
const WHEEL_LINE_PX = 40;

export function MediaViewer() {
  const viewer = useMedia((s) => s.viewer);
  const openViewer = useMedia((s) => s.openViewer);
  const closeViewer = useMedia((s) => s.closeViewer);
  const items = useTerminalMedia(viewer?.terminalId ?? null);
  const index = viewer ? Math.min(viewer.index, items.length - 1) : -1;
  const item = index >= 0 ? items[index] : null;
  // Wheel distance added up in the current gesture, the time of the last wheel
  // event, and the direction the gesture already stepped in (0 if it has not).
  const wheelDelta = useRef(0);
  const lastWheelEvent = useRef(0);
  const wheelSteppedDir = useRef(0);

  const canPrev = index > 0;
  const canNext = index < items.length - 1;
  const step = (delta: number) => {
    if (!viewer) return;
    const next = index + delta;
    if (next >= 0 && next < items.length) openViewer(viewer.terminalId, next);
  };

  const onWheel = (e: React.WheelEvent) => {
    // Ctrl+wheel is the terminal font zoom, which TerminalApp handles.
    if (e.ctrlKey) return;
    // A step remounts the <video>, which would drop it out of fullscreen.
    if (document.fullscreenElement) return;
    const scale = e.deltaMode === 1 ? WHEEL_LINE_PX : 1;
    // Use whichever axis moved more, so a sideways touchpad swipe also steps.
    const delta =
      (Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY) * scale;
    if (delta === 0) return;
    const dir = Math.sign(delta);
    const now = performance.now();
    // A new gesture starts after a quiet gap or when the direction reverses.
    // Starting fresh also drops distance left over from an old gesture.
    const reversed =
      dir !== (wheelSteppedDir.current || Math.sign(wheelDelta.current) || dir);
    if (now - lastWheelEvent.current > WHEEL_GESTURE_GAP_MS || reversed) {
      wheelDelta.current = 0;
      wheelSteppedDir.current = 0;
    }
    lastWheelEvent.current = now;
    if (wheelSteppedDir.current !== 0) return;
    wheelDelta.current += delta;
    if (Math.abs(wheelDelta.current) < WHEEL_STEP_PX) return;
    step(dir);
    wheelSteppedDir.current = dir;
  };

  // Close the viewer when its list empties, for example after a session
  // reset. Otherwise the viewer renders nothing but its key handler still
  // swallows every key, so the terminal ignores typing.
  useEffect(() => {
    if (viewer && items.length === 0) closeViewer();
  }, [viewer, items.length, closeViewer]);

  useEffect(() => {
    if (!viewer) return;
    const step = (delta: number) => {
      const next = index + delta;
      if (next >= 0 && next < items.length) openViewer(viewer.terminalId, next);
    };
    const onKey = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      if (e.key === "Escape") closeViewer();
      else if (e.key === "ArrowLeft") step(-1);
      else if (e.key === "ArrowRight") step(1);
    };
    document.addEventListener("keydown", onKey, true);
    return () => document.removeEventListener("keydown", onKey, true);
  }, [viewer, index, items.length, openViewer, closeViewer]);

  if (!viewer || !item) return null;

  const navButton =
    "flex h-7 w-7 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-30 disabled:hover:bg-transparent";
  // The large previous and next buttons over the media's left and right
  // edges. They appear while the pointer is over the media area.
  const sideButton =
    "absolute top-1/2 z-10 flex h-12 w-12 -translate-y-1/2 items-center justify-center rounded-full bg-black/50 text-white opacity-0 transition-opacity hover:bg-black/75 group-hover:opacity-100";

  return (
    <div
      className="fixed inset-0 z-50 flex flex-col bg-black/90"
      onWheel={onWheel}
      onClick={(e) => {
        if (e.target === e.currentTarget) closeViewer();
      }}
    >
      <div className="flex shrink-0 items-center gap-2 border-b border-border bg-background px-2 py-1">
        <button
          type="button"
          className={navButton}
          disabled={!canPrev}
          onClick={() => step(-1)}
          aria-label="Previous item"
        >
          <ChevronLeft className="h-4 w-4" />
        </button>
        <span className="shrink-0 text-xs tabular-nums text-muted-foreground">
          {index + 1} / {items.length}
        </span>
        <button
          type="button"
          className={navButton}
          disabled={!canNext}
          onClick={() => step(1)}
          aria-label="Next item"
        >
          <ChevronRight className="h-4 w-4" />
        </button>
        <span className="min-w-0 flex-1 truncate text-xs text-foreground" title={mediaTitle(item)}>
          {mediaTitle(item)}
        </span>
        <button
          type="button"
          onClick={() => openMedia(item)}
          title="Open in the default app"
          className="flex h-7 shrink-0 items-center gap-1 rounded px-2 text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
        >
          <ExternalLink className="h-3.5 w-3.5" />
          Open
        </button>
        <button type="button" className={navButton} onClick={closeViewer} aria-label="Close viewer">
          <X className="h-4 w-4" />
        </button>
      </div>
      <div
        className="group relative flex min-h-0 flex-1 items-center justify-center p-3"
        onClick={(e) => {
          if (e.target === e.currentTarget) closeViewer();
        }}
      >
        {canPrev && (
          <button
            type="button"
            className={`left-3 ${sideButton}`}
            onClick={() => step(-1)}
            aria-label="Previous item"
          >
            <ChevronLeft className="h-6 w-6" />
          </button>
        )}
        {canNext && (
          <button
            type="button"
            className={`right-3 ${sideButton}`}
            onClick={() => step(1)}
            aria-label="Next item"
          >
            <ChevronRight className="h-6 w-6" />
          </button>
        )}
        {isVideo(item) ? (
          <video
            key={item.id}
            src={convertFileSrc(item.path)}
            autoPlay
            controls
            loop
            aria-label={mediaTitle(item)}
            className="max-h-full max-w-full object-contain"
          />
        ) : (
          <img
            src={convertFileSrc(item.path)}
            alt={mediaTitle(item)}
            draggable={false}
            className="max-h-full max-w-full object-contain"
          />
        )}
      </div>
    </div>
  );
}
