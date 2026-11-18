// The location text on a session row's meta line and on a terminal row, for a
// row under a repo heading. See `rowLocation` in `@/lib/format` for what the
// two parts hold.

import { GitBranch } from "lucide-react";
import { cn } from "@/lib/utils";

/** A row's location. A worktree row shows a branch icon and the branch, then
 *  the subfolder after a slash when there is one. Any other row shows only the
 *  subfolder, which is empty at the top folder. */
export function WhereLabel({
  worktree,
  path,
  className,
}: {
  worktree: string | null;
  path: string;
  className?: string;
}) {
  if (worktree == null) {
    return <span className={cn("min-w-0 truncate", className)}>{path}</span>;
  }
  return (
    <span className={cn("flex min-w-0 items-center gap-0.5", className)}>
      <GitBranch className="h-2.5 w-2.5 shrink-0" aria-label="Worktree" />
      <span className="min-w-0 truncate">
        {worktree}
        {path && `/${path}`}
      </span>
    </span>
  );
}
