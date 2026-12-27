// The ring that spreads from the dot of a working session. Put it before the dot
// in a `relative` element of the dot's size.

import type { AnimationEvent } from "react";
import { cn } from "@/lib/utils";

/** Puts every ring on the same clock. The rings then change in the same frames,
 *  so many of them make the window draw no more often than one does. */
function alignToClock(e: AnimationEvent<HTMLSpanElement>) {
  for (const animation of e.currentTarget.getAnimations()) animation.startTime = 0;
}

/** `className` gives the color. */
export function PulseRing({ className }: { className: string }) {
  return (
    <span
      onAnimationStart={alignToClock}
      className={cn("pulse-ring absolute inline-flex h-full w-full rounded-full", className)}
    />
  );
}
