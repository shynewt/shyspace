import { TriangleAlert } from "lucide-react";
import { motion } from "motion/react";
import { createContext, type ReactNode, useContext, useMemo, useState } from "react";
import { api, type WorkspaceStatus } from "../../lib/api";
import { errorMessage } from "../../lib/toast";
import { removalOf } from "../../lib/workspace";
import { InlineNotice, rise, Tooltip, tweens } from "../../ui";

/** How long a run of failed passes must span, by the core's dates, to be more than a blip. As on Android. */
const LASTING_PROBLEM_MS = 2 * 60_000;

type SyncProblem = {
  reason: string;
  isTryingAgain: boolean;
  tryAgain: () => void;
};

/** What Try again came to, for the failed pass it was pressed after; the next pass to fail leaves it behind. */
type Attempt = { failedMs: number; refusal: string | null };

const SyncProblemContext = createContext<SyncProblem | null>(null);

/** Shares a sync problem that lasts, and one Try again, between the sidebar and the header. */
export function SyncProblemProvider({
  status,
  children,
}: {
  status: WorkspaceStatus | undefined;
  children: ReactNode;
}) {
  const [attempt, setAttempt] = useState<Attempt | null>(null);
  const error = status && removalOf(status) === null ? status.error : null;
  const sinceMs = status?.failing_since_ms ?? null;
  const failedMs = status?.last_failed_ms ?? null;

  const problem = useMemo(() => {
    if (error === null || sinceMs === null || failedMs === null || failedMs - sinceMs < LASTING_PROBLEM_MS) return null;
    const current = attempt?.failedMs === failedMs ? attempt : null;
    return {
      reason: current?.refusal ?? error,
      isTryingAgain: current !== null && current.refusal === null,
      tryAgain: () => {
        setAttempt({ failedMs, refusal: null });
        api.trySyncingAgain().catch((refusal) => setAttempt({ failedMs, refusal: errorMessage(refusal) }));
      },
    };
  }, [error, sinceMs, failedMs, attempt]);

  return <SyncProblemContext.Provider value={problem}>{children}</SyncProblemContext.Provider>;
}

/** The sync problem to show, or null while there is none or it may be a blip. */
export function useSyncProblem(): SyncProblem | null {
  return useContext(SyncProblemContext);
}

/** The problem in the sidebar, under the workspace's name, until a pass succeeds. */
export function SyncProblemCard({ problem }: { problem: SyncProblem }) {
  return (
    <motion.section aria-label="Sync problem" {...rise} className="px-3 pb-2">
      <InlineNotice
        tone="warning"
        action={{
          label: problem.isTryingAgain ? "Trying…" : "Try again",
          isBusy: problem.isTryingAgain,
          onClick: problem.tryAgain,
        }}
      >
        <div role="status">
          <p className="font-medium">New messages may not arrive until this is fixed.</p>
          <p className="mt-0.5 line-clamp-3 break-words text-muted">{problem.reason}</p>
        </div>
      </InlineNotice>
    </motion.section>
  );
}

/** The same, in the header while the sidebar (and so the card) is hidden. */
export function SyncProblemPill({ problem }: { problem: SyncProblem }) {
  return (
    <motion.div
      role="group"
      aria-label="Sync problem"
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      exit={{ opacity: 0, transition: tweens.exit }}
      className="flex h-7 shrink-0 items-center gap-1.5 rounded-full border border-line bg-surface pr-0.5 pl-2 text-sm"
    >
      <Tooltip label={`New messages may not arrive until this is fixed. ${problem.reason}`} side="bottom">
        <span className="flex items-center gap-1.5 text-warning-text">
          <TriangleAlert size={13} className="shrink-0" />
          <span className="@max-header-labels/header:hidden">Sync problem</span>
          <span className="sr-only">: {problem.reason}</span>
        </span>
      </Tooltip>
      <button
        type="button"
        disabled={problem.isTryingAgain}
        onClick={problem.tryAgain}
        className="flex h-6 items-center rounded-full px-2 transition-colors hover:bg-surface-2 disabled:opacity-60"
      >
        {problem.isTryingAgain ? "Trying…" : "Try again"}
      </button>
    </motion.div>
  );
}
