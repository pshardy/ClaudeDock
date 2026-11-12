// Short and long labels for a transcript image, shared by the strip and the
// viewer.

import { basename } from "@/lib/format";
import type { MediaItem } from "@/types";

/** A readable tool name: `mcp__blender__look` becomes `blender look`. */
function toolName(name: string): string {
  return name.replace(/^mcp__/, "").split("__").join(" ");
}

/** The badge on a thumbnail: `#2` for a pasted image, the file name for a
 *  Read result, or the tool name. */
export function mediaLabel(item: MediaItem): string {
  const s = item.source;
  switch (s.kind) {
    case "paste":
      return s.n != null ? `#${s.n}` : "Pasted";
    case "read":
      return basename(s.filePath);
    case "tool":
      return toolName(s.name);
  }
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
  }
}

/** The file "Open" hands to the default app: the original file for a Read
 *  result, which is the file Claude looked at, and the cached copy otherwise. */
export function mediaOpenTarget(item: MediaItem): string {
  return item.source.kind === "read" ? item.source.filePath : item.path;
}
