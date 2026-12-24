import { AnimatePresence, motion } from "motion/react";
import { lazy, Suspense, useCallback, useEffect, useState } from "react";
import { Onboarding } from "./features/onboarding/Onboarding";
import { OpenFailed, UnopenedWorkspace } from "./features/shell/OpenFailed";
import { RemovalNotice } from "./features/shell/RemovalNotice";
import { ShownWorkspace } from "./features/shell/ShownWorkspace";
import { useRemovalNotes } from "./features/shell/useRemovalNotes";
import { WorkspacesProvider } from "./features/shell/Workspaces";
import { api, type Session, type WorkspaceLook } from "./lib/api";
import { useLook, useTheme } from "./lib/preferences";
import { errorMessage, reportError } from "./lib/toast";
import { useUpdateChecks } from "./lib/updates";
import { useNoBrowserMenu } from "./lib/useContextMenu";
import { useInputModality } from "./lib/useInputModality";
import { Logo, Toasts, tweens } from "./ui";

/** The component gallery, only in development builds (open with #gallery). */
const Gallery = import.meta.env.DEV ? lazy(() => import("./dev/Gallery")) : null;

type Phase =
  | { kind: "loading" }
  | { kind: "onboarding" }
  /** Workspaces are on this device but wouldn't open. */
  | { kind: "failed"; reason: string }
  /** Creating, joining or restoring a workspace from the failed screen, with a way back to it. */
  | { kind: "replacing"; reason: string }
  | { kind: "ready"; session: Session }
  /** Joining, creating or restoring another workspace, with a way back to `session`. */
  | { kind: "adding"; session: Session }
  /** Why a workspace picked in the rail won't open, with a way back to `session`. */
  | { kind: "unopened"; session: Session; workspaceId: string };

export function App() {
  const [phase, setPhase] = useState<Phase>({ kind: "loading" });
  useNoBrowserMenu();
  useInputModality();
  const [workspaceLook, setWorkspaceLook] = useState<WorkspaceLook | null>(null);
  useTheme();
  useLook(workspaceLook);
  useUpdateChecks();

  const open = useCallback(() => {
    setPhase({ kind: "loading" });
    api.session().then(
      (session) => setPhase(session ? { kind: "ready", session } : { kind: "onboarding" }),
      (error: unknown) => setPhase({ kind: "failed", reason: errorMessage(error) }),
    );
  }, []);
  useEffect(open, [open]);

  const showSession = useCallback(
    (session: Session | null) => setPhase(session ? { kind: "ready", session } : { kind: "onboarding" }),
    [],
  );
  const backTo = useCallback(
    (session: Session) => {
      // It may have been hidden meanwhile, and nothing in it may show then, not even at first.
      api.status(session.workspace_id).then((status) => {
        showSession(status ? { ...session, is_locked: status.locked } : session);
      }, reportError);
    },
    [showSession],
  );

  const { notes, unread, dismiss } = useRemovalNotes(phase.kind !== "loading" && phase.kind !== "failed");
  const heldSessionId = "session" in phase ? phase.session.workspace_id : null;
  const deletedId = notes.find((note) => note.workspace_id === heldSessionId)?.workspace_id ?? null;
  // The workspace behind this screen was deleted: go on with the next one, or start over once none is left.
  useEffect(() => {
    if (deletedId === null) return;
    let isCurrent = true;
    api.session().then(
      (next) => {
        if (!isCurrent) return;
        setPhase((current) => {
          if (!next) return { kind: "onboarding" };
          return "session" in current ? { ...current, session: next } : current;
        });
      },
      (error: unknown) => isCurrent && setPhase({ kind: "failed", reason: errorMessage(error) }),
    );
    return () => {
      isCurrent = false;
    };
  }, [deletedId]);

  const shown = phase.kind === "ready" || phase.kind === "unopened" ? phase.session : null;
  const addWorkspace = useCallback(() => {
    if (shown) setPhase({ kind: "adding", session: shown });
  }, [shown]);
  const showUnopened = useCallback(
    (workspaceId: string) => {
      if (shown) setPhase({ kind: "unopened", session: shown, workspaceId });
    },
    [shown],
  );

  if (Gallery && window.location.hash === "#gallery") {
    return (
      <Suspense>
        <Gallery />
      </Suspense>
    );
  }

  return (
    <>
      <AnimatePresence mode="wait">
        {phase.kind === "loading" && (
          <motion.div
            key="loading"
            className="grid h-full place-items-center"
            exit={{ opacity: 0, transition: tweens.exit }}
          >
            <motion.div
              animate={{ scale: [1, 1.06, 1], opacity: [0.7, 1, 0.7] }}
              transition={{ duration: 1.6, repeat: Number.POSITIVE_INFINITY, ease: "easeInOut" }}
            >
              <Logo size={44} />
            </motion.div>
          </motion.div>
        )}
        {phase.kind === "failed" && (
          <OpenFailed
            key="failed"
            reason={phase.reason}
            onRetry={open}
            onSetUpAnother={() => setPhase({ kind: "replacing", reason: phase.reason })}
          />
        )}
        {phase.kind === "replacing" && (
          <Onboarding
            key="replacing"
            onReady={(session) => setPhase({ kind: "ready", session })}
            onCancel={() => setPhase({ kind: "failed", reason: phase.reason })}
          />
        )}
        {phase.kind === "onboarding" && (
          <Onboarding key="onboarding" onReady={(session) => setPhase({ kind: "ready", session })} />
        )}
        {(phase.kind === "ready" || phase.kind === "adding" || phase.kind === "unopened") && (
          <WorkspacesProvider
            key="workspaces"
            session={phase.session}
            unopenedId={phase.kind === "unopened" ? phase.workspaceId : null}
            onSession={showSession}
            onAdd={addWorkspace}
            onShowUnopened={showUnopened}
            onLook={setWorkspaceLook}
          >
            {phase.kind === "adding" && (
              <Onboarding
                onReady={showSession}
                onCancel={() => backTo(phase.session)}
                cancelLabel={`Back to ${phase.session.workspace_name}`}
              />
            )}
            {phase.kind === "unopened" && (
              <UnopenedWorkspace
                key={phase.workspaceId}
                workspaceId={phase.workspaceId}
                backTo={phase.session.workspace_name}
                onBack={() => backTo(phase.session)}
              />
            )}
            {phase.kind === "ready" && <ShownWorkspace key={phase.session.workspace_id} session={phase.session} />}
          </WorkspacesProvider>
        )}
      </AnimatePresence>
      {unread.length > 0 && (
        <RemovalNotice
          key={unread[0].workspace_id}
          note={unread[0]}
          onDismiss={() => dismiss(unread[0].workspace_id)}
        />
      )}
      <Toasts />
    </>
  );
}
