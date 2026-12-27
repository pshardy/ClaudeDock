// The repo heading shared by the session list and the Terminals section: fold
// arrow, repo or folder icon, label, member count, and the folded "N need you"
// count. Double-clicking it opens an inline box that renames the heading.
//
// The name is stored in `@/store/groups` under the group key, which is the
// lowercased repo path in both sections, so a rename shows in both. Whatever
// differs between the sections arrives as props: the Sessions heading adds a
// native context menu and the rename request that menu sends. A heading whose
// group can be dragged gets `dragKey`, which `@/lib/useReorder` looks for. The
// Terminals heading always has one; the Sessions heading has one only when the
// "Session order" setting is "manual".
//
// The same heading also names a sub-worktree group inside a repo group in the
// session list (`nested`). Its key is the parent worktree's lowercased path, so
// renaming and folding it work the same way and never touch the repo heading.

import { useEffect, useState } from "react";
import {
  BellOff,
  ChevronDown,
  ChevronRight,
  Folder,
  GitBranch,
  GitFork,
  MonitorSmartphone,
} from "lucide-react";
import { PcLabel } from "./PcLabel";
import { cn } from "@/lib/utils";
import { useGroups } from "@/store/groups";
import type { GroupHeader } from "@/lib/grouping";
import type { PcMark } from "@/lib/remoteSessions";

/** Layout the heading keeps whether it is showing a name or an input box.
 *  The heading sticks at `top-0`, which is the inside edge of the scroll
 *  container's padding. A scroll container that holds these headings must
 *  therefore have no padding of its own, or rows show above a stuck heading. */
const HEADER_CLASS =
  "sticky top-0 z-10 -mx-0.5 flex items-center gap-1.5 rounded bg-background px-0.5 py-1 text-xs";

/** What a nested heading changes. It does not stick, because it would stick
 *  at the same `top-0` as its repo heading and cover it. */
const NESTED_CLASS = "static z-auto py-0.5";

export function GroupHeading({
  group,
  count,
  total,
  pc = null,
  collapsed,
  onToggle,
  title,
  allMuted = false,
  renameRequested = false,
  onRenameRequestTaken,
  onContextMenu,
  dragKey,
  dragging = false,
  onKeyDown,
  nested = false,
}: {
  group: GroupHeader;
  /** How many members the group shows. */
  count: number;
  /** How many it has, when a filter hides some of them. */
  total?: number;
  /** The other PC that all members run on, or "mixed" for several PCs. */
  pc?: PcMark | "mixed" | null;
  collapsed: boolean;
  onToggle: () => void;
  /** Tooltip for the heading button. */
  title: string;
  /** Every member is muted, so the heading shows the muted bell. */
  allMuted?: boolean;
  /** Something outside the heading asked it to open its rename box. */
  renameRequested?: boolean;
  /** Called when the heading takes that request, so the caller can clear it. */
  onRenameRequestTaken?: () => void;
  /** Right-click handler. Left unset, the webview's default menu is not
   *  replaced. Not called while the rename box is open. */
  onContextMenu?: (e: React.MouseEvent) => void;
  /** Set on the heading as `data-reorder-group`, or as `data-reorder-sub` when
   *  `nested`, so the drag gesture in `@/lib/useReorder` can tell that a press
   *  landed on this heading. Leave it unset when the group cannot be dragged. */
  dragKey?: string;
  /** This heading's group is the one being dragged. */
  dragging?: boolean;
  onKeyDown?: (e: React.KeyboardEvent<HTMLButtonElement>) => void;
  /** This heading names a sub-worktree group inside a repo group: it does not
   *  stick, and it shows a fork icon instead of the repo's branch icon. */
  nested?: boolean;
}) {
  const rename = useGroups((s) => s.rename);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState("");

  // `buildGroups` and `buildTermGroups` already resolved the user's name
  // against the folder's, so the heading never has to decide that twice.
  const label = group.label;
  const Chevron = collapsed ? ChevronRight : ChevronDown;
  // A repo and a loose folder are different things to be working in, and the
  // icon is the cheapest way to say which this is.
  const Icon = nested ? GitFork : group.isRepo ? GitBranch : Folder;

  useEffect(() => {
    if (!renameRequested) return;
    onRenameRequestTaken?.();
    setDraft(label);
    setEditing(true);
  }, [renameRequested, onRenameRequestTaken, label]);

  const commit = () => {
    setEditing(false);
    // Opening the box and clicking away must change nothing. Without this, a
    // blur would store the name already on show — pinning a heading that was
    // tracking its folder, and offering "Reset to folder name" for a group
    // nobody renamed. Clearing the box still resets: "" never equals the label.
    if (draft.trim() === label) return;
    rename(group.key, draft);
  };

  if (editing) {
    return (
      <div className={cn(HEADER_CLASS, nested && NESTED_CLASS)}>
        <Chevron className="h-3 w-3 shrink-0 text-muted-foreground" />
        <Icon className="h-3 w-3 shrink-0 text-muted-foreground" />
        <input
          autoFocus
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          onBlur={commit}
          onKeyDown={(e) => {
            e.stopPropagation();
            if (e.key === "Enter") commit();
            if (e.key === "Escape") setEditing(false);
          }}
          aria-label="Group name"
          placeholder={group.folderLabel}
          className="w-full min-w-0 border-b border-ring bg-transparent text-xs font-medium text-foreground outline-none"
        />
      </div>
    );
  }

  return (
    <button
      type="button"
      data-reorder-group={nested ? undefined : dragKey}
      data-reorder-sub={nested ? dragKey : undefined}
      onClick={onToggle}
      onDoubleClick={() => {
        setDraft(label);
        setEditing(true);
      }}
      onContextMenu={onContextMenu}
      onKeyDown={onKeyDown}
      title={title}
      aria-expanded={!collapsed}
      className={cn(
        HEADER_CLASS,
        nested && NESTED_CLASS,
        "group/heading text-left text-muted-foreground transition-colors hover:text-foreground",
        dragKey != null && "touch-none select-none",
        dragging && "bg-accent text-foreground",
      )}
    >
      <Chevron className="h-3 w-3 shrink-0" />
      <Icon className="h-3 w-3 shrink-0" />
      {/* Small uppercase letters set the name apart from the session and
          terminal names in the rows, which are mixed case. Color stays
          neutral, because every accent color in the panel means a status. */}
      <span
        className={cn(
          "truncate text-[11px] font-semibold uppercase tracking-wide text-foreground/75 transition-colors group-hover/heading:text-foreground",
          dragging && "text-foreground",
        )}
      >
        {label}
      </span>
      {/* Only when another heading shows the same name. */}
      {group.qualifier && (
        <span className="min-w-0 truncate opacity-70">{group.qualifier}</span>
      )}
      <span className="shrink-0 tabular-nums">
        {total != null && total !== count ? `${count} of ${total}` : count}
      </span>
      {pc === "mixed" ? (
        <span title="Its sessions run on several PCs" className="shrink-0">
          <MonitorSmartphone className="h-3 w-3" aria-label="Sessions on several PCs" />
        </span>
      ) : (
        pc && <PcLabel mark={pc} className="text-[11px]" />
      )}
      {allMuted && (
        <BellOff className="h-3 w-3 shrink-0" aria-label="Every session here is muted" />
      )}
      {/* Folded, the rows can't show their own amber badges, so the heading
          carries the count instead. Open, the rows say it already. */}
      {collapsed && group.waiting > 0 && (
        <span className="shrink-0 font-medium text-amber-300">
          {group.waiting} need{group.waiting === 1 ? "s" : ""} you
        </span>
      )}
      {/* A thin line fills the rest of the width, so the heading reads as a
          divider between groups instead of as another row. */}
      <span aria-hidden className="ml-1 h-px min-w-3 flex-1 bg-border" />
    </button>
  );
}
