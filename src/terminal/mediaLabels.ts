// Short and long labels for a transcript image, shared by the strip and the
// viewer.

import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { basename } from "@/lib/format";
import type { MediaItem } from "@/types";

/** A readable tool name: `mcp__blender__look` becomes `blender look`. */
function toolName(name: string): string {
  return name.replace(/^mcp__/, "").split("__").join(" ");
}

/** The badge on a thumbnail: `#2` for a pasted image, the file name for a
 *  Read result or a named file, or the tool name. */
export function mediaLabel(item: MediaItem): string {
  const s = item.source;
  switch (s.kind) {
    case "paste":
      return s.n != null ? `#${s.n}` : "Pasted";
    case "read":
      return basename(s.filePath);
    case "tool":
      return toolName(s.name);
    case "video":
    case "file":
      return basename(s.filePath);
  }
}

/** Whether `item` is a video file rather than an image. */
export function isVideo(item: MediaItem): boolean {
  return item.source.kind === "video";
}

/** The full description, for a tooltip or the viewer header. */
export function mediaTitle(item: MediaItem): string {
  const s = item.source;
  switch (s.kind) {
    case "paste":
      return s.n != null ? `Pasted image [Image #${s.n}]` : "Pasted image";
    case "read":
      return `Read(${s.filePath})`;
    case "tool":
      return `Result of ${toolName(s.name)}`;
    case "video":
      return `Video: ${s.filePath}`;
    case "file":
      return `Image: ${s.filePath}`;
  }
}

/** Whether the item is on another PC. Its `path` is then an address that the
 *  backend serves (`remote::media`), and there is no file here to open. */
export function isRemoteMedia(item: MediaItem): boolean {
  return item.path.startsWith("http://remote-media.localhost/");
}

/** What an `img` or a `video` loads. */
export function mediaSrc(item: MediaItem): string {
  return isRemoteMedia(item) ? item.path : convertFileSrc(item.path);
}

/** Opens `item` in its Windows default program, or with `reveal`, selects it
 *  in Explorer. For a Read result this is the file Claude looked at, if it
 *  still exists; otherwise it is the copy cached from the transcript. A video
 *  or a named file is always the original. */
export function openMedia(item: MediaItem, reveal = false): void {
  const s = item.source;
  const original = s.kind === "read" || s.kind === "video" || s.kind === "file" ? s.filePath : null;
  void invoke("media_open", { cached: item.path, original, reveal }).catch(() => {});
}
