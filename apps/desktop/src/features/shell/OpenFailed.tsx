import { useState } from "react";
import { api, type WorkspaceItem } from "../../lib/api";
import { useLive } from "../../lib/useLive";
import { Button, ConfirmDialog, Logo } from "../../ui";

/**
 * Shown when the workspaces on this device exist but wouldn't open, so it
 * never looks as if they were gone: the reason, a way to try again, and,
 * for a failure that stays, ways to remove one from this device or set up
 * a different workspace.
 */
export function OpenFailed({
  reason,
  onRetry,
  onSetUpAnother,
}: {
  reason: string;
  onRetry: () => void;
  onSetUpAnother: () => void;
}) {
  const workspaces = useLive(api.workspaces, (change) => change.kind === "workspaces");
  const [removing, setRemoving] = useState<WorkspaceItem | null>(null);
  return (
    <main className="grid h-full place-items-center p-6">
      <div className="flex max-w-card flex-col items-center gap-4 text-center">
        <Logo size={44} />
        <h1 className="text-lg font-semibold">shyspace couldn't open your workspace</h1>
        <p className="text-sm text-muted">{reason}</p>
        <Button variant="primary" onClick={onRetry}>
          Try again
        </Button>
        <div className="flex flex-col items-center gap-1">
          <Button variant="ghost" onClick={onSetUpAnother}>
            Set up another workspace
          </Button>
          <p className="text-xs text-muted">
            Joining or restoring this same workspace won't work while it's still on this device.
          </p>
        </div>
        {workspaces?.map((workspace) => (
          <Button key={workspace.workspace_id} variant="ghost" onClick={() => setRemoving(workspace)}>
            {workspaces.length === 1 ? "Remove from this device" : `Remove ${workspace.name} from this device`}
          </Button>
        ))}
      </div>
      <ConfirmDialog
        open={removing !== null}
        onOpenChange={(open) => !open && setRemoving(null)}
        title={`Remove ${removing?.name ?? "this workspace"} from this device?`}
        description="Its messages, pages and files are deleted from this device only. Everyone else keeps it, and you can join it again with a new invite. If you're its admin, you'll need your recovery kit to get the admin role back."
        confirmLabel="Remove"
        onConfirm={async () => {
          if (!removing) return;
          await api.leaveWorkspace(removing.workspace_id);
          onRetry();
        }}
      />
    </main>
  );
}
