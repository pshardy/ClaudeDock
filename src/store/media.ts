// Zustand store for the media strip: the images in each dock terminal's Claude
// session, plus the hover and viewer state the strip and the xterm panes share.
//
// The backend owns the lists. `useMediaSync` subscribes to `term-media` and
// seeds each terminal once with `term_media_list`. An event appends new items,
// or replaces the list when the terminal switched to a new session.

import { useEffect } from "react";
import { create } from "zustand";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useTerminals } from "@/store/terminals";
import type { MediaItem, TermMedia, TermMediaEvent } from "@/types";

interface MediaState {
  /** Each terminal's current session and its images, oldest first. */
  byTerminal: Record<string, TermMedia>;
  /** The item whose reference in the terminal text is under the pointer.
   *  The strip highlights this thumbnail. */
  hoveredFromText: string | null;
  /** The thumbnail under the pointer. The pane highlights the terminal line
   *  that refers to it. */
  hoveredThumb: string | null;
  /** The open full-size viewer: a terminal and an index into its items. */
  viewer: { terminalId: string; index: number } | null;

  apply: (e: TermMediaEvent) => void;
  seed: (terminalId: string, media: TermMedia) => void;
  setHoveredFromText: (id: string | null) => void;
  setHoveredThumb: (id: string | null) => void;
  openViewer: (terminalId: string, index: number) => void;
  closeViewer: () => void;
}

/** Appends `items` to `existing`, skipping ids already present. The seed and
 *  an event can both carry the same image when they race. */
function merge(existing: MediaItem[], items: MediaItem[]): MediaItem[] {
  const seen = new Set(existing.map((i) => i.id));
  const added = items.filter((i) => !seen.has(i.id));
  return added.length ? [...existing, ...added] : existing;
}

export const useMedia = create<MediaState>((set) => ({
  byTerminal: {},
  hoveredFromText: null,
  hoveredThumb: null,
  viewer: null,

  apply: (e) =>
    set((s) => {
      const cur = s.byTerminal[e.terminalId];
      const items =
        e.reset || !cur || cur.sessionId !== e.sessionId ? e.items : merge(cur.items, e.items);
      return {
        byTerminal: { ...s.byTerminal, [e.terminalId]: { sessionId: e.sessionId, items } },
      };
    }),
  seed: (terminalId, media) =>
    set((s) => {
      const cur = s.byTerminal[terminalId];
      // An event that arrived first already belongs to the current session.
      // Keep it and add whatever the seed knows on top.
      if (cur && cur.sessionId === media.sessionId) {
        return {
          byTerminal: {
            ...s.byTerminal,
            [terminalId]: { sessionId: cur.sessionId, items: merge(media.items, cur.items) },
          },
        };
      }
      if (cur) return s;
      return { byTerminal: { ...s.byTerminal, [terminalId]: media } };
    }),
  setHoveredFromText: (id) => set({ hoveredFromText: id }),
  setHoveredThumb: (id) => set({ hoveredThumb: id }),
  openViewer: (terminalId, index) => set({ viewer: { terminalId, index } }),
  closeViewer: () => set({ viewer: null }),
}));

const EMPTY: MediaItem[] = [];

/** The images of terminal `id`, oldest first. */
export function useTerminalMedia(id: string | null): MediaItem[] {
  return useMedia((s) => (id ? s.byTerminal[id]?.items ?? EMPTY : EMPTY));
}

/** Subscribes to `term-media` and `media-viewer-close`, and seeds every terminal
 *  the window knows about.
 *  Mount once, in the terminal window. */
export function useMediaSync(): void {
  const terminalIds = useTerminals((s) => s.terminals.map((t) => t.id).join("\n"));

  useEffect(() => {
    listening ??= listen<TermMediaEvent>("term-media", (e) => {
      useMedia.getState().apply(e.payload);
    });
  }, []);

  // The panel sends this event when the user clicks a session outside the dock,
  // which does not change the selected terminal. The listener is here and not
  // in MediaViewer, because MediaViewer unmounts while no terminal is selected
  // and the viewer state outlives it.
  useEffect(() => {
    const pending = listen("media-viewer-close", () => {
      useMedia.getState().closeViewer();
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, []);

  useEffect(() => {
    if (!terminalIds || !listening) return;
    // Seed only after the listener is registered. Otherwise an image that
    // arrives between the seed's read and the registration would be lost.
    void listening.then(() => {
      for (const id of terminalIds.split("\n")) {
        if (useMedia.getState().byTerminal[id] || seeding.has(id)) continue;
        seeding.add(id);
        void invoke<TermMedia>("term_media_list", { id })
          .then((media) => useMedia.getState().seed(id, media))
          .catch(() => {})
          .finally(() => seeding.delete(id));
      }
    });
  }, [terminalIds]);
}

/** The `term-media` listener. It lives as long as the window, so it is never
 *  removed. Module scope keeps it to one registration. */
let listening: Promise<() => void> | null = null;
/** Terminals with a `term_media_list` call in flight. */
const seeding = new Set<string>();
