// The location text of a row under a repo heading. See `rowLocation` in
// `@/lib/format` for what the two parts hold.

import { GitBranch } from "lucide-react";

/** A row's location. A worktree row shows a branch icon and the branch, then
 *  the subfolder after a slash when there is one. Any other row shows only the
 *  subfolder, which is empty at the top folder. Claude Code starts the branch of
 *  every worktree it makes with "worktree-", which the icon already says. */
export function WhereLabel({
  worktree,
  path,
}: {
  worktree: string | null;
  path: string;
}) {
  if (worktree == null) {
    return <span className="min-w-0 truncate">{path}</span>;
  }
  return (
    <span className="flex min-w-0 items-center gap-0.5">
      <GitBranch className="h-2.5 w-2.5 shrink-0" aria-label="Worktree" />
      <span className="min-w-0 truncate">
        {worktree.replace(/^worktree-/, "")}
        {path && `/${path}`}
      </span>
    </span>
  );
}
