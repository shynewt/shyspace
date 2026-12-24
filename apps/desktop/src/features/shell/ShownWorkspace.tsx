import { useCallback, useEffect, useRef, useState } from "react";
import { api, type Change, onChange, type Session, type WorkspaceStatus } from "../../lib/api";
import { dismissActionToasts } from "../../lib/toast";
import { useLive } from "../../lib/useLive";
import { Spinner } from "../../ui";
import { LockedWorkspace } from "./LockedWorkspace";
import { RailScreen } from "./RailScreen";
import { Shell } from "./Shell";

/**
 * The shown workspace: its shell, unless this device was removed from it (it's being deleted) or may have been (it's
 * hidden). The whole shell goes then, so no shortcut, search, link or notification reaches what's in it.
 */
export function ShownWorkspace({ session }: { session: Session }) {
  const status = useWorkspaceStatus(session.workspace_id);
  const wasJustRemoved = useWasJustRemoved();
  const isBeingDeleted = wasJustRemoved || Boolean(status?.is_to_be_erased);
  const isLocked = status ? status.locked : session.is_locked;
  const isHidden = isBeingDeleted || isLocked;
  useEffect(() => {
    if (isHidden) dismissActionToasts();
  }, [isHidden]);

  if (isBeingDeleted) return <DeletingWorkspace name={session.workspace_name} />;
  if (isLocked) return <LockedWorkspace session={session} status={status} />;
  return <Shell session={session} status={status} />;
}

const isStatusChange = (change: Change) => ["sync", "removed", "workspaces"].includes(change.kind);

/** The workspace's status, kept as it last was while the workspace isn't open. */
function useWorkspaceStatus(workspaceId: string): WorkspaceStatus | undefined {
  const lastKnown = useRef<WorkspaceStatus>(undefined);
  const load = useCallback(async () => {
    lastKnown.current = (await api.status(workspaceId)) ?? lastKnown.current;
    return lastKnown.current;
  }, [workspaceId]);
  return useLive(load, isStatusChange);
}

/** Known from the change itself: the workspace may close before its status is asked for. */
function useWasJustRemoved(): boolean {
  const [isRemoved, setRemoved] = useState(false);
  useEffect(() => onChange((change) => change.kind === "removed" && setRemoved(true)), []);
  return isRemoved;
}

function DeletingWorkspace({ name }: { name: string }) {
  return (
    <RailScreen>
      <main className="grid h-full place-items-center p-6">
        <p className="flex items-center gap-2 text-sm text-muted">
          <Spinner size={14} />
          Deleting {name} from this device…
        </p>
      </main>
    </RailScreen>
  );
}
