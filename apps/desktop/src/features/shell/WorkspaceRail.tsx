import { ArrowDown, ArrowUp, Bell, BellOff, CheckCheck, LogOut, Plus, TriangleAlert } from "lucide-react";
import { useState } from "react";
import { api, type WorkspaceBadge, type WorkspaceItem } from "../../lib/api";
import { useWorkspaceIcon } from "../../lib/files";
import { shortcutKeys } from "../../lib/shortcuts";
import { reportError } from "../../lib/toast";
import type { DeviceRemoval } from "../../lib/workspace";
import {
  Avatar,
  ConfirmDialog,
  ContextMenu,
  CountBadge,
  cx,
  IconButton,
  Kbd,
  type MenuAction,
  Tooltip,
} from "../../ui";
import { useWorkspaces } from "./Workspaces";

/**
 * Every workspace on this device, as a column of icons beside the sidebar,
 * shown once there are two or more. The shown one has an accent bar; others
 * show a dot for unread and a count for mentions, nothing while muted, and
 * a warning sign if one won't open.
 * Ctrl/⌘+1…9 picks one by place; a right-click mutes, reads, moves or leaves.
 */
export function WorkspaceRail({ shownRemoval }: { shownRemoval: DeviceRemoval | null }) {
  const { workspaces, badges, shownId, add } = useWorkspaces();
  const [leaving, setLeaving] = useState<WorkspaceItem | null>(null);
  return (
    <nav aria-label="Workspaces" className="flex w-rail shrink-0 flex-col items-center gap-2 border-r border-line py-3">
      {workspaces.map((workspace, index) => (
        <RailItem
          key={workspace.workspace_id}
          workspace={workspace}
          badge={badges.get(workspace.workspace_id)}
          position={index}
          count={workspaces.length}
          onLeave={() => setLeaving(workspace)}
        />
      ))}
      <IconButton label="Add a workspace" icon={<Plus size={16} />} onClick={add} className="mt-1" />
      <LeaveWorkspaceDialog
        workspace={leaving}
        reason={leaving?.workspace_id === shownId ? shownRemoval : null}
        onClose={() => setLeaving(null)}
      />
    </nav>
  );
}

function RailItem({
  workspace,
  badge,
  position,
  count,
  onLeave,
}: {
  workspace: WorkspaceItem;
  badge: WorkspaceBadge | undefined;
  position: number;
  count: number;
  onLeave: () => void;
}) {
  const { shownId, select, failures } = useWorkspaces();
  const id = workspace.workspace_id;
  const wontOpen = failures.has(id);
  const iconUrl = useWorkspaceIcon(id, workspace.icon);
  const isShown = id === shownId;
  const mentions = workspace.is_muted || isShown ? 0 : (badge?.mentions ?? 0);
  const hasUnread = !workspace.is_muted && !isShown && Boolean(badge?.unread);
  const keys = position < 9 ? [shortcutKeys("workspace")[0], String(position + 1)] : null;
  const items: MenuAction[] = [
    workspace.is_muted
      ? {
          label: "Unmute notifications",
          icon: <Bell size={14} />,
          onSelect: () => api.setWorkspaceMuted(id, false).catch(reportError),
        }
      : {
          label: "Mute notifications",
          icon: <BellOff size={14} />,
          onSelect: () => api.setWorkspaceMuted(id, true).catch(reportError),
        },
    ...(wontOpen
      ? []
      : [
          {
            label: "Mark all as read",
            icon: <CheckCheck size={14} />,
            onSelect: () => api.markWorkspaceRead(id).catch(reportError),
          },
        ]),
    ...(position > 0 && !workspace.is_reading
      ? [
          {
            label: "Move up",
            icon: <ArrowUp size={14} />,
            onSelect: () => api.moveWorkspace(id, position - 1).catch(reportError),
          },
        ]
      : []),
    ...(position < count - 1 && !workspace.is_reading
      ? [
          {
            label: "Move down",
            icon: <ArrowDown size={14} />,
            onSelect: () => api.moveWorkspace(id, position + 1).catch(reportError),
          },
        ]
      : []),
    ...(workspace.is_reading
      ? []
      : [{ label: "Leave workspace…", icon: <LogOut size={14} />, isDestructive: true, onSelect: onLeave }]),
  ];
  const state = [
    wontOpen && "won't open",
    workspace.is_muted && "muted",
    mentions > 0 && `${mentions} ${mentions === 1 ? "mention" : "mentions"}`,
    hasUnread && mentions === 0 && "unread",
  ].filter(Boolean);
  return (
    <ContextMenu items={items}>
      <div className="relative flex w-full justify-center">
        {/* The edge says where you are (a bar) or that something's unread there (a dot). */}
        {isShown && <span aria-hidden className="absolute top-1.5 left-0 h-5 w-1 rounded-r-full bg-accent" />}
        {hasUnread && <span aria-hidden className="absolute top-3.5 left-0 h-1.5 w-1 rounded-r-full bg-ink" />}
        <Tooltip
          side="right"
          label={
            <span className="flex items-center gap-2">
              {workspace.name}
              {wontOpen && <span className="text-muted">Won't open</span>}
              {keys && <Kbd>{keys.join(" ")}</Kbd>}
            </span>
          }
        >
          <button
            type="button"
            aria-label={[workspace.name, ...state].join(", ")}
            aria-current={isShown ? "page" : undefined}
            onClick={() => select(id)}
            className={cx(
              "relative rounded-[34%] transition-opacity",
              isShown
                ? "opacity-100"
                : workspace.is_muted
                  ? "opacity-40 hover:opacity-70"
                  : "opacity-80 hover:opacity-100",
            )}
          >
            <Avatar id={id} name={workspace.name} size={32} pictureUrl={iconUrl} />
            {wontOpen && (
              <span className="absolute -right-1 -bottom-1 grid size-4 place-items-center rounded-full bg-bg">
                <TriangleAlert size={11} className="text-danger" />
              </span>
            )}
            {mentions > 0 && (
              <CountBadge tone="danger" className="absolute -top-1.5 -right-2 ring-2 ring-bg">
                {mentions > 99 ? "99+" : mentions}
              </CountBadge>
            )}
          </button>
        </Tooltip>
      </div>
    </ContextMenu>
  );
}

/** Why a workspace is being deleted here, where that changes what to say: a removal, or a likely one that hides it. */
type LeaveReason = DeviceRemoval | "may_be_removed";

/** Asks before deleting a workspace from this device, saying what goes and the way back. */
export function LeaveWorkspaceDialog({
  workspace,
  reason,
  onClose,
}: {
  workspace: WorkspaceItem | null;
  reason: LeaveReason | null;
  onClose: () => void;
}) {
  const { leave } = useWorkspaces();
  const { title, description, confirmLabel } = leaveTexts(workspace?.name ?? "this workspace", reason);
  return (
    <ConfirmDialog
      open={workspace !== null}
      onOpenChange={(open) => !open && onClose()}
      title={title}
      description={description}
      confirmLabel={confirmLabel}
      onConfirm={async () => {
        if (workspace) await leave(workspace.workspace_id);
      }}
    />
  );
}

function leaveTexts(name: string, reason: LeaveReason | null) {
  if (reason === "may_be_removed") {
    return {
      title: `Delete ${name} from this device?`,
      description:
        "Its messages, pages and files are deleted here, with your drafts and saved items. To use it here again, you'll need a new invite, or to link this device from another of yours.",
      confirmLabel: "Delete",
    };
  }
  const wayBack =
    reason === "device_removed"
      ? "To use it here again, link this device again from your other device."
      : "To come back, you'll need a new invite.";
  return {
    title: `Leave ${name}?`,
    description: `This device stops syncing it, and its messages, pages and files are removed from this device. ${wayBack}`,
    confirmLabel: "Leave workspace",
  };
}
