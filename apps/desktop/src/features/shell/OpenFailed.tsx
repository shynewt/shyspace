import { motion } from "motion/react";
import { type ReactNode, useCallback, useEffect, useRef, useState } from "react";
import { api, type Change, type StoreVersion } from "../../lib/api";
import { errorMessage, reportError } from "../../lib/toast";
import { restartToUpdate, useReadyUpdate, useRestartState } from "../../lib/updates";
import { useFocusOnMount } from "../../lib/useFocusOnMount";
import { useLive } from "../../lib/useLive";
import { Button, ConfirmDialog, FormError, Logo, tweens } from "../../ui";
import { WorkspaceRail } from "./WorkspaceRail";
import { useWorkspaces } from "./Workspaces";

const isWorkspacesChange = (change: Change) => change.kind === "workspaces";

/**
 * Shown when the workspaces on this device exist but none opens, so it never
 * looks as if they were gone: why the first won't, what can help, and a way
 * to set up a different workspace.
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
  const workspaces = useWorkspacesUnlessUnreadable(reason);
  const failures = useLive(api.openFailures, isWorkspacesChange);
  if (workspaces === undefined || !failures) return null;
  // Failures are kept from the last open that read the list, so without it they may be old.
  const failure = workspaces ? failures[0] : undefined;
  const workspace =
    failure && workspaces ? workspaces.find((candidate) => candidate.workspace_id === failure.workspace_id) : null;
  return (
    <WontOpen
      name={workspace?.name ?? null}
      reason={failure?.reason ?? reason}
      storeVersion={failure?.store_version ?? null}
      onRetry={onRetry}
      onRemove={
        workspace
          ? async () => {
              await api.leaveWorkspace(workspace.workspace_id);
              onRetry();
            }
          : null
      }
    >
      {/* Setting one up writes to the folder that can't be read. */}
      {workspaces && (
        <div className="flex flex-col items-center gap-1">
          <Button variant="ghost" onClick={onSetUpAnother}>
            Set up another workspace
          </Button>
          <p className="text-xs text-muted">
            Joining or restoring this same workspace won't work while it's still on this device.
          </p>
        </div>
      )}
    </WontOpen>
  );
}

/**
 * The list, or null when it can't be read. Opening fails with the same error
 * then, which the screen shows as `reason`; any other error is reported.
 */
function useWorkspacesUnlessUnreadable(reason: string) {
  const load = useCallback(
    () =>
      api.workspaces().catch((error: unknown): null => {
        if (errorMessage(error) !== reason) reportError(error);
        return null;
      }),
    [reason],
  );
  return useLive(load, isWorkspacesChange);
}

/**
 * A workspace that won't open, picked in the rail while another is open: the
 * rail stays, beside why it won't open, what can help, and the way back.
 */
export function UnopenedWorkspace({
  workspaceId,
  backTo,
  onBack,
}: {
  workspaceId: string;
  /** The name of the open workspace `onBack` returns to. */
  backTo: string;
  onBack: () => void;
}) {
  const { workspaces, failures, retryOpening, leave } = useWorkspaces();
  const [isRetrying, setRetrying] = useState(false);
  const [retryFailure, setRetryFailure] = useState<string | null>(null);
  const screen = useRef<HTMLDivElement>(null);
  useFocusOnMount(screen);
  const workspace = workspaces.find((candidate) => candidate.workspace_id === workspaceId);
  const failure = failures.get(workspaceId);
  const isGone = workspaces.length > 0 && !workspace;
  // Left from the rail's menu while shown here.
  useEffect(() => {
    if (isGone) onBack();
  }, [isGone, onBack]);

  const retry = async () => {
    setRetrying(true);
    try {
      await retryOpening(workspaceId);
    } catch (error) {
      setRetryFailure(errorMessage(error));
      setRetrying(false);
    }
  };

  return (
    <div className="flex h-full bg-bg">
      <WorkspaceRail shownRemoval={null} />
      <motion.div
        ref={screen}
        tabIndex={-1}
        className="min-w-0 flex-1 bg-surface outline-none"
        initial={{ opacity: 0 }}
        animate={{ opacity: 1 }}
        transition={tweens.base}
      >
        {workspace && failure && (
          <WontOpen
            name={workspace.name}
            reason={retryFailure ?? failure.reason}
            storeVersion={failure.store_version}
            onRetry={retry}
            isRetrying={isRetrying}
            onRemove={async () => {
              await leave(workspaceId);
              onBack();
            }}
          >
            <Button variant="ghost" onClick={onBack}>
              Back to {backTo}
            </Button>
          </WontOpen>
        )}
      </motion.div>
    </div>
  );
}

/**
 * Why a workspace won't open, and only what can help: trying again for a
 * reason that can pass, updating for a store a newer version opened, and
 * removing it from this device for one an older version made.
 */
function WontOpen({
  name,
  reason,
  storeVersion,
  onRetry,
  isRetrying = false,
  onRemove,
  children,
}: {
  /** Null when opening failed before any workspace was tried. */
  name: string | null;
  reason: string;
  storeVersion: StoreVersion | null;
  onRetry: () => void;
  isRetrying?: boolean;
  /** Null when there's no workspace to remove. */
  onRemove: (() => Promise<void>) | null;
  /** The way out: back to an open workspace, or setting up another. */
  children: ReactNode;
}) {
  const [isConfirmingRemove, setConfirmingRemove] = useState(false);
  const removal = name !== null && onRemove !== null && storeVersion !== "newer" ? onRemove : null;
  return (
    <main className="grid h-full place-items-center p-6">
      <div className="flex max-w-card flex-col items-center gap-4 text-center">
        <Logo size={44} />
        <h1 className="text-lg font-semibold">shyspace couldn't open {name ?? "your workspace"}</h1>
        <p className="text-sm text-muted">{reason}</p>
        {storeVersion === null && (
          <Button variant="primary" isLoading={isRetrying} onClick={onRetry}>
            Try again
          </Button>
        )}
        {(storeVersion === "newer" || storeVersion === "different") && <RestartToUpdate />}
        {removal && (
          <Button variant={storeVersion === "older" ? "primary" : "ghost"} onClick={() => setConfirmingRemove(true)}>
            Remove {name} from this device
          </Button>
        )}
        {children}
      </div>
      {removal && (
        <ConfirmDialog
          open={isConfirmingRemove}
          onOpenChange={setConfirmingRemove}
          title={`Remove ${name} from this device?`}
          description="Its messages, pages and files are deleted from this device only. Everyone else keeps it, and you can join it again with a new invite. If you're its admin, you'll need your recovery kit to get the admin role back."
          confirmLabel="Remove"
          onConfirm={removal}
        />
      )}
    </main>
  );
}

/** Restarts into the update that's downloaded, once one is. */
function RestartToUpdate() {
  const version = useReadyUpdate();
  const restart = useRestartState();
  if (!version) return null;
  if (restart.kind === "already") return <p className="text-sm text-muted">Already updating…</p>;
  return (
    <>
      <Button variant="primary" isLoading={restart.kind === "restarting"} onClick={restartToUpdate}>
        Restart to update to shyspace {version}
      </Button>
      {restart.kind === "after_huddle" && <p className="text-xs text-muted">Restart after your huddle.</p>}
      <FormError message={restart.kind === "failed" ? errorMessage(restart.error) : null} />
    </>
  );
}
