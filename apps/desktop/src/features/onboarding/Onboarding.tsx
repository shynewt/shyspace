import { ArrowLeft, Plus } from "lucide-react";
import { motion } from "motion/react";
import { useEffect, useState } from "react";
import { api, type CheckAfterRestart, onLinkEnded, type Session } from "../../lib/api";
import { reportError } from "../../lib/toast";
import { Button, ChoiceButton, fade, Logo, rise, SegmentedControl, tweens } from "../../ui";
import { CreateFlow } from "./CreateFlow";
import { useCreateDraft } from "./CreateForm";
import { JoinForm, useJoinDraft } from "./JoinForm";
import { LinkJoinForm } from "./LinkJoinForm";
import { RestoreForm } from "./RestoreForm";
import { SetupHeader } from "./SetupHeader";

type JoinMode = "invite" | "device";
type SetupMode = "create" | "restore";
type Mode = JoinMode | SetupMode;

const JOIN_MODES: Array<{ value: JoinMode; label: string }> = [
  { value: "invite", label: "Join with an invite" },
  { value: "device", label: "New device" },
];

const SETUP_MODES: Array<{ value: SetupMode; label: string }> = [
  { value: "create", label: "Create" },
  { value: "restore", label: "Restore admin" },
];

const SETUP_HEADERS: Record<SetupMode, { title: string; subtitle: string }> = {
  create: { title: "Create a workspace", subtitle: "You'll be its admin. You can invite people when it's ready." },
  restore: { title: "Restore admin", subtitle: "Get your workspace back with its recovery kit." },
};

/** Joining a workspace, or creating or restoring one behind a button; with `onCancel`, from inside the app, to add another. */
export function Onboarding({
  onReady,
  onCancel,
  cancelLabel,
}: {
  onReady: (session: Session) => void;
  onCancel?: () => void;
  cancelLabel?: string;
}) {
  const [mode, setMode] = useState<Mode>("invite");
  const createDraft = useCreateDraft();
  const joinDraft = useJoinDraft();
  const [linkCode, setLinkCode] = useState("");
  const [resumedLink, setResumedLink] = useState<CheckAfterRestart | undefined>();
  const [endedLink, setEndedLink] = useState<string | undefined>();
  useEffect(() => {
    api.waitingDeviceLink().then((waiting) => {
      if (!waiting) return;
      setResumedLink(waiting);
      setMode("device");
    }, reportError);
  }, []);
  // A link that ended (at startup too, before any screen listened) says why here.
  useEffect(() => {
    const showEnded = () =>
      api.takeEndedDeviceLink().then((ended) => {
        if (ended === null) return;
        setEndedLink(ended);
        setResumedLink(undefined);
        setMode("device");
      }, reportError);
    void showEnded();
    return onLinkEnded(() => void showEnded());
  }, []);
  const isSettingUp = mode === "create" || mode === "restore";
  const setupHeader = (shown: SetupMode) => (
    <div className="flex flex-col gap-4">
      <SetupHeader {...SETUP_HEADERS[shown]} backLabel="Back to joining" onBack={() => setMode("invite")} />
      <SegmentedControl label="Create or restore" options={SETUP_MODES} value={shown} onChange={setMode} width="full" />
    </div>
  );
  return (
    <motion.main
      className="relative grid h-full place-items-center overflow-auto px-6 py-10"
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      exit={{ opacity: 0, transition: tweens.base }}
    >
      <Backdrop />
      <div className="relative w-full max-w-[460px]">
        {!isSettingUp && (
          <motion.div className="mb-7 flex flex-col items-center text-center" {...rise}>
            <Logo size={48} />
            <h1 className="mt-4 text-2xl font-semibold tracking-tight">
              {onCancel ? "Add a workspace" : "Welcome to shyspace"}
            </h1>
            <p className="mt-1.5 text-muted">
              {onCancel ? "Join one, or create your own." : "Private chat and pages for your team."}
            </p>
          </motion.div>
        )}

        <motion.div
          key={isSettingUp ? "setup" : "join"}
          className="rounded-2xl border border-line bg-surface p-2 shadow-float"
          {...rise}
        >
          {mode === "create" && <CreateFlow draft={createDraft} header={setupHeader(mode)} onReady={onReady} />}
          {mode === "restore" && (
            <div className="flex flex-col gap-5 p-4">
              {setupHeader(mode)}
              <RestoreForm onReady={onReady} />
            </div>
          )}
          {!isSettingUp && (
            <>
              <SegmentedControl label="How to join" options={JOIN_MODES} value={mode} onChange={setMode} width="full" />
              <motion.div key={mode} className="flex min-h-[296px] flex-col px-4 pt-5 pb-4" {...fade}>
                {mode === "invite" ? (
                  <JoinForm
                    draft={joinDraft}
                    onLinkCode={(code) => {
                      setLinkCode(code);
                      setMode("device");
                    }}
                    onReady={onReady}
                  />
                ) : (
                  <LinkJoinForm
                    key={endedLink}
                    code={linkCode}
                    onCodeChange={setLinkCode}
                    onInvite={(invite) => {
                      setLinkCode("");
                      joinDraft.setInvite(invite);
                      setMode("invite");
                    }}
                    onReady={onReady}
                    resumed={resumedLink}
                    ended={endedLink}
                  />
                )}
              </motion.div>
            </>
          )}
        </motion.div>
        {!isSettingUp && (
          <div className="mt-3">
            <ChoiceButton icon={<Plus size={16} />} onClick={() => setMode("create")}>
              Create or restore a workspace
            </ChoiceButton>
          </div>
        )}
        {onCancel && (
          <Button variant="ghost" icon={<ArrowLeft size={14} />} onClick={onCancel} className="mx-auto mt-4 flex">
            {cancelLabel ?? "Back"}
          </Button>
        )}
      </div>
    </motion.main>
  );
}

function Backdrop() {
  return (
    <div className="pointer-events-none absolute inset-0 overflow-hidden" aria-hidden="true">
      <motion.div
        className="absolute -top-40 left-1/2 h-[520px] w-[820px] -translate-x-1/2 rounded-full opacity-60"
        style={{ background: "radial-gradient(closest-side, var(--accent-soft), transparent)" }}
        animate={{ scale: [1, 1.08, 1] }}
        transition={{ duration: 9, repeat: Number.POSITIVE_INFINITY, ease: "easeInOut" }}
      />
    </div>
  );
}
