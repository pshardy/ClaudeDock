// Full-size viewer for one transcript image, over the whole terminal window.
//
// Left and Right step through the terminal's images and Esc closes. The mouse
// wheel also steps, down or right for the next item, and hovering the media
// shows previous and next buttons at its left and right edges. Stepping stops
// at the first and last item instead of wrapping. Ctrl+wheel zooms an image
// toward the pointer, and dragging moves an image that is larger than the
// viewer. A Reset button appears at any zoom other than 100%, which is the size
// the image opens at. While the viewer is open, a capture-phase handler
// swallows every key, so nothing typed reaches xterm and through it the PTY.
//
// The viewer closes when the user selects another terminal, or clicks a session
// in the panel that runs outside the dock (see `useMediaSync`).

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { ChevronLeft, ChevronRight, ExternalLink, RotateCcw, X } from "lucide-react";
import { useMedia, useTerminalMedia } from "@/store/media";
import { useTerminals } from "@/store/terminals";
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

/** The smallest and largest zoom, where 1 is the size the image opens at. */
const ZOOM_MIN = 0.1;
const ZOOM_MAX = 10;

/** How fast the wheel zooms. Each pixel of wheel distance multiplies the zoom
 *  by `exp(ZOOM_PER_PX)`. Chromium reports a touchpad pinch as Ctrl+wheel at
 *  100 px per unit of the natural log of the pinch ratio, so at 0.01 the image
 *  follows the fingers. */
const ZOOM_PER_PX = 0.01;

/** The most wheel distance, in px, that one event can zoom by. A mouse notch is
 *  33 to 100 px, so this limits every notch to about 22%. */
const ZOOM_MAX_PX = 20;

/** A zoom this close to 1 becomes exactly 1, so a rounding error cannot leave
 *  the Reset button visible at 100%. It must stay smaller than the change from
 *  one slow pinch event, or a slow pinch could not leave 100%. */
const ZOOM_SNAP = 1e-6;

/** The image's zoom, its offset in px from the center of the viewer, and
 *  whether it is larger than the viewer, so that dragging can move it. */
interface View {
  scale: number;
  x: number;
  y: number;
  pannable: boolean;
}

const FIT: View = { scale: 1, x: 0, y: 0, pannable: false };

export function MediaViewer() {
  const viewer = useMedia((s) => s.viewer);
  const openViewer = useMedia((s) => s.openViewer);
  const closeViewer = useMedia((s) => s.closeViewer);
  const selected = useTerminals((s) => s.selected);
  const items = useTerminalMedia(viewer?.terminalId ?? null);
  const index = viewer ? Math.min(viewer.index, items.length - 1) : -1;
  const item = index >= 0 ? items[index] : null;
  // Wheel distance added up in the current gesture, the time of the last wheel
  // event, and the direction the gesture already stepped in (0 if it has not).
  const wheelDelta = useRef(0);
  const lastWheelEvent = useRef(0);
  const wheelSteppedDir = useRef(0);
  const [view, setView] = useState<View>(FIT);
  const areaRef = useRef<HTMLDivElement>(null);
  const imgRef = useRef<HTMLImageElement>(null);
  // The pointer that is dragging the image and its last position, or null when
  // not dragging.
  const dragFrom = useRef<{ pointerId: number; x: number; y: number } | null>(null);
  const itemId = item?.id ?? null;

  /** Limits the offset so an image larger than the viewer always covers it.
   *  An axis on which the image fits stays centered. */
  const clampView = useCallback((v: View): View => {
    const area = areaRef.current;
    const img = imgRef.current;
    if (!area || !img) return v;
    // The computed size ignores the transform, so it is the size at 100%.
    // offsetWidth would be rounded, and a zoom of 10 would show that rounding
    // as a gap of a few px at the image's edge.
    const style = getComputedStyle(img);
    const width = parseFloat(style.width) || img.offsetWidth;
    const height = parseFloat(style.height) || img.offsetHeight;
    const maxX = Math.max(0, (width * v.scale - area.clientWidth) / 2);
    const maxY = Math.max(0, (height * v.scale - area.clientHeight) / 2);
    return {
      scale: v.scale,
      x: Math.min(maxX, Math.max(-maxX, v.x)),
      y: Math.min(maxY, Math.max(-maxY, v.y)),
      pannable: maxX > 0 || maxY > 0,
    };
  }, []);

  // Reset the zoom when the item changes or the viewer closes. A layout effect
  // runs before paint, so the next image never appears at the old zoom.
  useLayoutEffect(() => {
    setView(FIT);
    dragFrom.current = null;
  }, [itemId]);

  useEffect(() => {
    const onResize = () => setView(clampView);
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, [clampView]);

  const zoomAtPointer = (e: React.WheelEvent) => {
    const area = areaRef.current;
    if (!area || !imgRef.current || !area.contains(e.target as Node)) return;
    const rect = area.getBoundingClientRect();
    const px = e.clientX - (rect.left + rect.width / 2);
    const py = e.clientY - (rect.top + rect.height / 2);
    const distance = e.deltaY * (e.deltaMode === 1 ? WHEEL_LINE_PX : 1);
    const delta = Math.min(ZOOM_MAX_PX, Math.max(-ZOOM_MAX_PX, distance));
    setView((v) => {
      let scale = v.scale * Math.exp(-delta * ZOOM_PER_PX);
      scale = Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, scale));
      // Stop at 100% when a step passes it, so it is easy to land on.
      const crossed = (v.scale - 1) * (scale - 1) < 0;
      if (crossed || Math.abs(scale - 1) < ZOOM_SNAP) scale = 1;
      // Keep the point of the image under the pointer in place.
      const ratio = scale / v.scale;
      return clampView({
        ...v,
        scale,
        x: px - (px - v.x) * ratio,
        y: py - (py - v.y) * ratio,
      });
    });
  };

  const canPrev = index > 0;
  const canNext = index < items.length - 1;
  const step = (delta: number) => {
    if (!viewer) return;
    const next = index + delta;
    if (next >= 0 && next < items.length) openViewer(viewer.terminalId, next);
  };

  const onWheel = (e: React.WheelEvent) => {
    // TerminalApp cancels the browser's own Ctrl+wheel page zoom.
    if (e.ctrlKey) {
      zoomAtPointer(e);
      // Count this as a gesture that already stepped. Otherwise inertia that
      // continues after Ctrl is released would step to another item.
      if (e.deltaY !== 0) {
        lastWheelEvent.current = performance.now();
        wheelSteppedDir.current = Math.sign(e.deltaY);
        wheelDelta.current = 0;
      }
      return;
    }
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

  // Close the viewer when another terminal is selected. A layout effect runs
  // before paint, so the old item never appears over the new terminal. Hiding
  // the window deselects the terminal, and showing it again keeps the viewer.
  useLayoutEffect(() => {
    if (viewer && selected !== null && selected !== viewer.terminalId) closeViewer();
  }, [viewer, selected, closeViewer]);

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
        {!isVideo(item) && view.scale !== 1 && (
          <button
            type="button"
            onClick={() => setView(FIT)}
            title="Reset zoom to 100%"
            className="flex h-7 shrink-0 items-center gap-1 rounded px-2 text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
          >
            <RotateCcw className="h-3.5 w-3.5" />
            Reset
          </button>
        )}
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
        ref={areaRef}
        className="group relative flex min-h-0 flex-1 items-center justify-center overflow-hidden p-3"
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
            ref={imgRef}
            src={convertFileSrc(item.path)}
            alt={mediaTitle(item)}
            draggable={false}
            className={`max-h-full max-w-full object-contain ${
              view.pannable ? "cursor-grab active:cursor-grabbing" : ""
            }`}
            style={{ transform: `translate(${view.x}px, ${view.y}px) scale(${view.scale})` }}
            onPointerDown={(e) => {
              if (e.button !== 0) return;
              // Capture also sends the click that ends the press to the image,
              // so releasing over the background does not close the viewer.
              e.currentTarget.setPointerCapture(e.pointerId);
              if (view.pannable) {
                dragFrom.current = { pointerId: e.pointerId, x: e.clientX, y: e.clientY };
              }
            }}
            onPointerMove={(e) => {
              const from = dragFrom.current;
              if (!from || e.pointerId !== from.pointerId) return;
              const dx = e.clientX - from.x;
              const dy = e.clientY - from.y;
              dragFrom.current = { ...from, x: e.clientX, y: e.clientY };
              setView((v) => clampView({ ...v, x: v.x + dx, y: v.y + dy }));
            }}
            onLostPointerCapture={(e) => {
              if (dragFrom.current?.pointerId === e.pointerId) dragFrom.current = null;
            }}
            // The limits depend on the image's size, which changes on load.
            onLoad={() => setView(clampView)}
          />
        )}
      </div>
    </div>
  );
}
