// The media strip under the terminal grid: a thumbnail for every image in the
// terminal's Claude session, oldest on the left.
//
// While expanded, the strip keeps its full height even with no images. The
// grid's size therefore never changes when the first image arrives, because a
// PTY resize makes Claude Code redraw its whole screen. Collapsing gives the
// rows back. That resize happens only when the user clicks, and the pane's
// ResizeObserver handles it like any other resize.
//
// Hover links the strip and the terminal text in both directions through the
// media store: `hoveredFromText` highlights a thumbnail here, and
// `hoveredThumb` tells the pane which terminal line to highlight.

import { useEffect, useRef } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { ChevronDown, ChevronUp } from "lucide-react";
import { useMedia, useTerminalMedia } from "@/store/media";
import { updateSettings } from "@/store/settings";
import type { AppSettings } from "@/types";
import { mediaLabel, mediaTitle } from "./mediaLabels";

/** Distance from the right end, in px, within which the strip counts as
 *  scrolled to the newest image and follows new ones. */
const FOLLOW_SLACK = 24;

export function MediaStrip({
  terminalId,
  mode,
}: {
  terminalId: string;
  mode: AppSettings["mediaStrip"];
}) {
  const items = useTerminalMedia(terminalId);
  const hoveredFromText = useMedia((s) => s.hoveredFromText);
  const setHoveredThumb = useMedia((s) => s.setHoveredThumb);
  const openViewer = useMedia((s) => s.openViewer);
  const scrollRef = useRef<HTMLDivElement>(null);
  const thumbRefs = useRef(new Map<string, HTMLButtonElement>());
  const following = useRef(true);
  const count = items.length;

  // Follow new images while the user is looking at the newest end.
  useEffect(() => {
    const el = scrollRef.current;
    if (el && following.current) el.scrollLeft = el.scrollWidth;
  }, [count, mode]);

  // Bring the thumbnail named by the hovered terminal text into view.
  useEffect(() => {
    if (!hoveredFromText) return;
    thumbRefs.current
      .get(hoveredFromText)
      ?.scrollIntoView({ block: "nearest", inline: "nearest", behavior: "smooth" });
  }, [hoveredFromText]);

  if (mode === "off") return null;

  if (mode === "collapsed") {
    return (
      <button
        type="button"
        onClick={() => void updateSettings({ mediaStrip: "expanded" })}
        title="Show the media strip"
        className="flex h-5 shrink-0 items-center justify-between border-t border-border bg-background px-3 text-[11px] text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
      >
        <span>
          {count === 0 ? "No images" : count === 1 ? "1 image" : `${count} images`}
        </span>
        <ChevronUp className="h-3.5 w-3.5" />
      </button>
    );
  }

  return (
    <div className="flex h-[76px] shrink-0 items-stretch border-t border-border bg-background">
      <div
        ref={scrollRef}
        onScroll={(e) => {
          const el = e.currentTarget;
          following.current = el.scrollWidth - el.scrollLeft - el.clientWidth <= FOLLOW_SLACK;
        }}
        onWheel={(e) => {
          // A vertical wheel scrolls the strip sideways. Ctrl+wheel stays zoom.
          if (e.ctrlKey || e.deltaY === 0) return;
          e.currentTarget.scrollLeft += e.deltaY;
        }}
        className="flex min-w-0 flex-1 items-center gap-1.5 overflow-x-auto overflow-y-hidden px-2 [scrollbar-width:thin]"
      >
        {count === 0 ? (
          <span className="select-none px-1 text-xs text-muted-foreground/70">
            Images from this session appear here.
          </span>
        ) : (
          items.map((item, index) => {
            const lit = item.id === hoveredFromText;
            return (
              <button
                key={item.id}
                ref={(el) => {
                  if (el) thumbRefs.current.set(item.id, el);
                  else thumbRefs.current.delete(item.id);
                }}
                type="button"
                title={mediaTitle(item)}
                onClick={() => openViewer(terminalId, index)}
                onMouseEnter={() => setHoveredThumb(item.id)}
                onMouseLeave={() => setHoveredThumb(null)}
                className={`relative h-16 shrink-0 overflow-hidden rounded border bg-black transition-shadow ${
                  lit
                    ? "border-primary ring-2 ring-primary"
                    : "border-border hover:border-muted-foreground"
                }`}
              >
                <img
                  src={convertFileSrc(item.path)}
                  alt={mediaTitle(item)}
                  loading="lazy"
                  draggable={false}
                  className="h-full w-auto min-w-10 max-w-28 object-cover"
                />
                <span className="absolute inset-x-0 bottom-0 truncate bg-black/70 px-1 text-left text-[10px] leading-4 text-white">
                  {mediaLabel(item)}
                </span>
              </button>
            );
          })
        )}
      </div>
      <button
        type="button"
        onClick={() => void updateSettings({ mediaStrip: "collapsed" })}
        title="Collapse the media strip (gives the rows back to the terminal)"
        aria-label="Collapse the media strip"
        className="flex w-6 shrink-0 items-center justify-center border-l border-border text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
      >
        <ChevronDown className="h-3.5 w-3.5" />
      </button>
    </div>
  );
}
