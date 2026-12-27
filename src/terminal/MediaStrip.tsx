// The media strip under the terminal grid: a thumbnail for every image in the
// terminal's Claude session, oldest on the left.
//
// A divider with a time starts each group of items that arrived together (see
// mediaGroups.ts). An item the user has not seen yet has a blue ring, which
// fades a few seconds after the strip shows it. The ring waits until then,
// because an image often arrives while another terminal is selected.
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

import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import { ChevronDown, ChevronUp, ExternalLink, FolderOpen, Maximize2, Play } from "lucide-react";
import { ContextMenu } from "radix-ui";
import { useMedia, useTerminalMedia, useUnseenMedia } from "@/store/media";
import { updateSettings, useSettings } from "@/store/settings";
import type { AppSettings, MediaItem } from "@/types";
import { groupLabel, groupMedia, groupTitle } from "./mediaGroups";
import { isRemoteMedia, isVideo, mediaLabel, mediaSrc, mediaTitle, openMedia } from "./mediaLabels";

const MENU_ITEM =
  "flex cursor-pointer select-none items-center gap-2 rounded-sm px-2 py-1.5 text-xs text-foreground outline-none transition-colors data-[highlighted]:bg-accent";

/** Distance from the right end, in px, within which the strip counts as
 *  scrolled to the newest image and follows new ones. */
const FOLLOW_SLACK = 24;

/** How long, in ms, the strip shows its newest end before the rings of new items
 *  fade. Another new item restarts the wait, so the rings of images that keep
 *  arriving fade together after the last one. */
const NEW_RING_MS = 4000;

/** A video's thumbnail: its first frame. One on another PC loads only once it
 *  comes into view, because it comes over the network. */
function VideoThumb({ item, onLoadedMetadata }: { item: MediaItem; onLoadedMetadata: () => void }) {
  const ref = useRef<HTMLVideoElement>(null);
  const [load, setLoad] = useState(!isRemoteMedia(item));
  useEffect(() => {
    if (load || !ref.current) return;
    const observer = new IntersectionObserver((entries) => {
      if (entries.some((e) => e.isIntersecting)) setLoad(true);
    });
    observer.observe(ref.current);
    return () => observer.disconnect();
  }, [load]);
  return (
    <video
      ref={ref}
      src={load ? mediaSrc(item) : undefined}
      muted
      loop
      playsInline
      preload="metadata"
      onLoadedMetadata={onLoadedMetadata}
      className="h-full w-auto min-w-10 max-w-28 object-cover"
    />
  );
}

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
  /** Whether the strip stays at its newest end when it gets wider. */
  const following = useRef(true);
  /** The same value as `following`, as state, so a change runs the effect that
   *  fades the rings. */
  const [atNewest, setAtNewest] = useState(true);
  /** The strip's last known scroll position, in px. */
  const lastLeft = useRef(0);
  const count = items.length;
  const unseen = useUnseenMedia(terminalId);
  const markSeen = useMedia((s) => s.markSeen);
  const gapMinutes = useSettings((s) => s.settings?.mediaGroupMinutes ?? 5);
  const groups = useMemo(() => groupMedia(items, gapMinutes), [items, gapMinutes]);

  /** Scrolls to the newest item, unless the user scrolled away from it. */
  const follow = () => {
    const el = scrollRef.current;
    if (!el || !following.current) return;
    el.scrollLeft = el.scrollWidth;
    lastLeft.current = el.scrollLeft;
  };

  // The strip opens at its newest item for another terminal, and when it is
  // expanded.
  useEffect(() => {
    following.current = true;
    setAtNewest(true);
  }, [terminalId, mode]);

  // Follow new images while the user is looking at the newest end.
  useEffect(follow, [terminalId, count, mode, gapMinutes]);

  // Count the new items as seen once the strip has shown them for a while. They
  // are at the newest end, so wait while the user is looking at older ones.
  useEffect(() => {
    if (mode !== "expanded" || !atNewest || unseen.size === 0) return;
    const timer = setTimeout(() => markSeen(terminalId, unseen), NEW_RING_MS);
    return () => clearTimeout(timer);
  }, [terminalId, mode, atNewest, unseen, markSeen]);

  // Bring the thumbnail named by the hovered terminal text into view.
  useEffect(() => {
    if (!hoveredFromText) return;
    thumbRefs.current
      .get(hoveredFromText)
      ?.scrollIntoView({ block: "nearest", inline: "nearest", behavior: "smooth" });
  }, [hoveredFromText]);

  if (mode === "off") return null;

  const now = new Date();

  if (mode === "collapsed") {
    return (
      <button
        type="button"
        onClick={() => void updateSettings({ mediaStrip: "expanded" })}
        title="Show the media strip"
        className="flex h-5 shrink-0 items-center gap-2 border-t border-border bg-background px-1.5 text-[11px] text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
      >
        <ChevronUp className="h-3.5 w-3.5" />
        <span>
          {count === 0 ? "No images" : count === 1 ? "1 image" : `${count} images`}
        </span>
        {unseen.size > 0 && <span className="text-sky-300">{unseen.size} new</span>}
      </button>
    );
  }

  return (
    <div className="flex h-[76px] shrink-0 items-stretch border-t border-border bg-background">
      <button
        type="button"
        onClick={() => void updateSettings({ mediaStrip: "collapsed" })}
        title="Collapse the media strip (gives the rows back to the terminal)"
        aria-label="Collapse the media strip"
        className="flex w-6 shrink-0 items-center justify-center border-r border-border text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
      >
        <ChevronDown className="h-3.5 w-3.5" />
      </button>
      <div
        ref={scrollRef}
        onScroll={(e) => {
          const el = e.currentTarget;
          // Only a scroll to the left stops following. Thumbnails widen as they
          // load, so after a scroll to the newest image this event can find the
          // strip away from its right end although the user did not move it.
          if (el.scrollWidth - el.scrollLeft - el.clientWidth <= FOLLOW_SLACK) {
            following.current = true;
          } else if (el.scrollLeft < lastLeft.current) {
            following.current = false;
          }
          lastLeft.current = el.scrollLeft;
          setAtNewest(following.current);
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
          groups.map((group, g) => {
            const newest = g === groups.length - 1;
            const label = groupLabel(group, now);
            return (
              <Fragment key={group.key}>
                <div
                  title={groupTitle(group)}
                  className={`flex h-16 shrink-0 select-none items-center border-l pl-0.5 text-[10px] leading-none ${
                    newest
                      ? "border-foreground/70 text-foreground"
                      : "border-muted-foreground/40 text-muted-foreground"
                  }`}
                >
                  {/* The label reads bottom to top, so it takes little width. */}
                  <span className="rotate-180 whitespace-nowrap [writing-mode:vertical-rl]">
                    {label}
                  </span>
                </div>
                {group.entries.map(({ item, index }) => {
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
                          className={`relative h-16 shrink-0 overflow-hidden rounded border bg-black transition-[box-shadow,border-color] ${
                            lit
                              ? "border-primary ring-2 ring-primary"
                              : unseen.has(item.id)
                              ? "border-sky-400 ring-2 ring-sky-400"
                              : "border-border duration-500 hover:border-muted-foreground hover:duration-150"
                          }`}
                        >
                          {isVideo(item) ? (
                            // It plays, muted, only while the pointer is on it.
                            <VideoThumb item={item} onLoadedMetadata={follow} />
                          ) : (
                            <img
                              src={mediaSrc(item)}
                              alt={mediaTitle(item)}
                              loading="lazy"
                              draggable={false}
                              onLoad={follow}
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
                          {!isRemoteMedia(item) && (
                            <>
                              <ContextMenu.Item className={MENU_ITEM} onSelect={() => openMedia(item)}>
                                <ExternalLink className="h-3.5 w-3.5 text-muted-foreground" />
                                Open with default app
                              </ContextMenu.Item>
                              <ContextMenu.Item className={MENU_ITEM} onSelect={() => openMedia(item, true)}>
                                <FolderOpen className="h-3.5 w-3.5 text-muted-foreground" />
                                Show in folder
                              </ContextMenu.Item>
                            </>
                          )}
                          <ContextMenu.Item className={MENU_ITEM} onSelect={() => openViewer(terminalId, index)}>
                            <Maximize2 className="h-3.5 w-3.5 text-muted-foreground" />
                            View
                          </ContextMenu.Item>
                        </ContextMenu.Content>
                      </ContextMenu.Portal>
                    </ContextMenu.Root>
                  );
                })}
              </Fragment>
            );
          })
        )}
      </div>
    </div>
  );
}
