// A PC's name in its color, with a monitor in front. It marks a session, a group
// or a terminal that is on another PC.

import { Monitor } from "lucide-react";
import { cn } from "@/lib/utils";
import type { PcMark } from "@/lib/remoteSessions";

/** The edge in a PC's color at the left of a row. The row needs `relative` and
 *  `overflow-hidden`, so that its round corners cut the edge. */
export function PcEdge({ color }: { color: string }) {
  return (
    <span
      aria-hidden
      className="absolute inset-y-0 left-0 w-[3px]"
      style={{ backgroundColor: color }}
    />
  );
}

export function PcLabel({
  mark,
  className,
}: {
  mark: PcMark;
  className?: string;
}) {
  return (
    <span
      className={cn("inline-flex min-w-0 items-center gap-1 font-medium", className)}
      style={{ color: mark.color }}
    >
      <Monitor className="h-3 w-3 shrink-0" aria-hidden />
      <span className="truncate">{mark.name}</span>
    </span>
  );
}
