// Full-size viewer for one transcript image, over the whole terminal window.
//
// Left and Right step through the terminal's images and Esc closes. While the
// viewer is open, a capture-phase handler swallows every key, so nothing typed
// reaches xterm and through it the PTY.

import { useEffect } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { ChevronLeft, ChevronRight, ExternalLink, X } from "lucide-react";
import { useMedia, useTerminalMedia } from "@/store/media";
import { isVideo, mediaTitle, openMedia } from "./mediaLabels";

export function MediaViewer() {
  const viewer = useMedia((s) => s.viewer);
  const openViewer = useMedia((s) => s.openViewer);
  const closeViewer = useMedia((s) => s.closeViewer);
  const items = useTerminalMedia(viewer?.terminalId ?? null);
  const index = viewer ? Math.min(viewer.index, items.length - 1) : -1;
  const item = index >= 0 ? items[index] : null;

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

  return (
    <div
      className="fixed inset-0 z-50 flex flex-col bg-black/90"
      onClick={(e) => {
        if (e.target === e.currentTarget) closeViewer();
      }}
    >
      <div className="flex shrink-0 items-center gap-2 border-b border-border bg-background px-2 py-1">
        <button
          type="button"
          className={navButton}
          disabled={index <= 0}
          onClick={() => openViewer(viewer.terminalId, index - 1)}
          aria-label="Previous image"
        >
          <ChevronLeft className="h-4 w-4" />
        </button>
        <span className="shrink-0 text-xs tabular-nums text-muted-foreground">
          {index + 1} / {items.length}
        </span>
        <button
          type="button"
          className={navButton}
          disabled={index >= items.length - 1}
          onClick={() => openViewer(viewer.terminalId, index + 1)}
          aria-label="Next image"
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
        className="flex min-h-0 flex-1 items-center justify-center p-3"
        onClick={(e) => {
          if (e.target === e.currentTarget) closeViewer();
        }}
      >
        {isVideo(item) ? (
          <video
            key={item.id}
            src={convertFileSrc(item.path)}
            autoPlay
            controls
            loop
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
