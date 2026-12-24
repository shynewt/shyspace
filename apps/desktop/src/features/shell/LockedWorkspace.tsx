import { Lock } from "lucide-react";
import { useState } from "react";
import type { Session, WorkspaceStatus } from "../../lib/api";
import { errorMessage } from "../../lib/toast";
import { Button, EmptyState, FormError, StatusLine } from "../../ui";
import { RailScreen } from "./RailScreen";
import { LeaveWorkspaceDialog } from "./WorkspaceRail";
import { useWorkspaces } from "./Workspaces";

/**
 * A workspace this device may have been removed from: nothing in it shows, and nothing is deleted, until a check
 * finds the device still in or the admin's removal arrives. Checking again and deleting it here are both offered.
 */
export function LockedWorkspace({ session, status }: { session: Session; status: WorkspaceStatus | undefined }) {
  const { workspaces, checkAgain } = useWorkspaces();
  const [isReopening, setReopening] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  /** The status when "Check again" was last pressed, which stays the same object until the check brings another. */
  const [statusBefore, setStatusBefore] = useState<WorkspaceStatus>();
  const [isDeleting, setDeleting] = useState(false);
  const workspace = workspaces.find((candidate) => candidate.workspace_id === session.workspace_id) ?? null;

  const isWaitingForAnswer = !status || status === statusBefore || !hasCheckEnded(status);
  const isChecking = isReopening || (failure === null && isWaitingForAnswer);

  const check = async () => {
    setReopening(true);
    setFailure(null);
    setStatusBefore(status);
    try {
      await checkAgain(session.workspace_id);
    } catch (error) {
      setFailure(errorMessage(error));
    } finally {
      setReopening(false);
    }
  };

  return (
    <RailScreen>
      <main className="h-full">
        <EmptyState
          icon={<Lock size={20} />}
          title={`This device may have been removed from ${session.workspace_name}`}
          action={
            <div className="flex flex-col items-center gap-2">
              <Button variant="primary" isLoading={isChecking} onClick={check}>
                Check again
              </Button>
              {/* As tall as a line even when empty, so an answer doesn't move what's around it. */}
              <div className="min-h-4 text-left">
                <FormError message={failure} />
                {!isChecking && failure === null && status && (
                  <CheckResult status={status} hasPressed={statusBefore !== undefined} />
                )}
              </div>
              <Button variant="ghost" onClick={() => setDeleting(true)}>
                Delete from this device…
              </Button>
            </div>
          }
        >
          Its content is hidden until that's clear. If this is a mistake, or the storage key just changed, ask the
          workspace admin.
        </EmptyState>
      </main>
      <LeaveWorkspaceDialog
        workspace={isDeleting ? workspace : null}
        reason="may_be_removed"
        onClose={() => setDeleting(false)}
      />
    </RailScreen>
  );
}

function hasCheckEnded(status: WorkspaceStatus): boolean {
  return status.likely_removed || status.last_failed_ms !== null;
}

function CheckResult({ status, hasPressed }: { status: WorkspaceStatus; hasPressed: boolean }) {
  if (!status.likely_removed) {
    return <StatusLine>shyspace couldn't check yet. It keeps trying while it's open.</StatusLine>;
  }
  return hasPressed ? <StatusLine>This device still isn't accepted.</StatusLine> : null;
}
