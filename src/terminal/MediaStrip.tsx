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
import { ChevronDown, ChevronUp, ExternalLink, FolderOpen, Maximize2, Play } from "lucide-react";
import { ContextMenu } from "radix-ui";
import { useMedia, useTerminalMedia } from "@/store/media";
import { updateSettings } from "@/store/settings";
import type { AppSettings } from "@/types";
import { isVideo, mediaLabel, mediaTitle, openMedia } from "./mediaLabels";

const MENU_ITEM =
  "flex cursor-pointer select-none items-center gap-2 rounded-sm px-2 py-1.5 text-xs text-foreground outline-none transition-colors data-[highlighted]:bg-accent";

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
            Images and videos from this session appear here.
          </span>
        ) : (
          items.map((item, index) => {
            const lit = item.id === hoveredFromText;
            return (
              <ContextMenu.Root key={item.id}>
                <ContextMenu.Trigger asChild>
                  <button
                    ref={(el) => {
                      if (el) thumbRefs.current.set(item.id, el);
                      else thumbRefs.current.delete(item.id);
                    }}
                    type="button"
                    title={mediaTitle(item)}
                    onClick={() => openViewer(terminalId, index)}
                    onMouseEnter={(e) => {
                      setHoveredThumb(item.id);
                      void e.currentTarget.querySelector("video")?.play().catch(() => {});
                    }}
                    onMouseLeave={(e) => {
                      setHoveredThumb(null);
                      e.currentTarget.querySelector("video")?.pause();
                    }}
                    className={`relative h-16 shrink-0 overflow-hidden rounded border bg-black transition-shadow ${
                      lit
                        ? "border-primary ring-2 ring-primary"
                        : "border-border hover:border-muted-foreground"
                    }`}
                  >
                    {isVideo(item) ? (
                      // The first frame is the thumbnail. It plays, muted,
                      // only while the pointer is on it.
                      <video
                        src={convertFileSrc(item.path)}
                        muted
                        loop
                        playsInline
                        preload="metadata"
                        className="h-full w-auto min-w-10 max-w-28 object-cover"
                      />
                    ) : (
                      <img
                        src={convertFileSrc(item.path)}
                        alt={mediaTitle(item)}
                        loading="lazy"
                        draggable={false}
                        className="h-full w-auto min-w-10 max-w-28 object-cover"
                      />
                    )}
                    {isVideo(item) && (
                      <span className="absolute right-1 top-1 rounded-full bg-black/70 p-0.5">
                        <Play className="h-2.5 w-2.5 fill-white text-white" />
                      </span>
                    )}
                    <span className="absolute inset-x-0 bottom-0 truncate bg-black/70 px-1 text-left text-[10px] leading-4 text-white">
                      {mediaLabel(item)}
                    </span>
                  </button>
                </ContextMenu.Trigger>
                <ContextMenu.Portal>
                  <ContextMenu.Content className="z-50 min-w-[12rem] rounded-md border border-border bg-popover p-1 text-popover-foreground shadow-md">
                    <ContextMenu.Item className={MENU_ITEM} onSelect={() => openMedia(item)}>
                      <ExternalLink className="h-3.5 w-3.5 text-muted-foreground" />
                      Open with default app
                    </ContextMenu.Item>
                    <ContextMenu.Item className={MENU_ITEM} onSelect={() => openMedia(item, true)}>
                      <FolderOpen className="h-3.5 w-3.5 text-muted-foreground" />
                      Show in folder
                    </ContextMenu.Item>
                    <ContextMenu.Item className={MENU_ITEM} onSelect={() => openViewer(terminalId, index)}>
                      <Maximize2 className="h-3.5 w-3.5 text-muted-foreground" />
                      View
                    </ContextMenu.Item>
                  </ContextMenu.Content>
                </ContextMenu.Portal>
              </ContextMenu.Root>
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
