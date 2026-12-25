import { ArrowRight, Check } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import {
  api,
  type CloudflarePlace,
  type CloudflareResult,
  type CloudflareStep,
  onCloudflareStep,
  type Session,
} from "../../lib/api";
import { errorMessage } from "../../lib/toast";
import { useFocusOnMount } from "../../lib/useFocusOnMount";
import { Button, cx, FormError, Notice, TaskList, type TaskState } from "../../ui";
import { ExternalLink } from "../settings/providerKeys";
import { CLOUDFLARE_CODES_URL, TURN_ON_R2_URL } from "./cloudflarePages";

const STEPS: CloudflareStep[] = [
  "limit_code",
  "make_storage",
  "make_keys",
  "protect_messages",
  "create_workspace",
  "delete_code",
];

function stepNames(place: CloudflarePlace, workspaceName: string): Record<CloudflareStep, string> {
  return {
    limit_code: "Make the code expire in an hour",
    make_storage: place === "eu" ? "Create the storage in the EU" : "Create the storage",
    make_keys: "Make the keys",
    protect_messages: "Protect messages from being deleted",
    create_workspace: `Create ${workspaceName}`,
    delete_code: "Delete the code",
  };
}

/** Making the storage and the workspace, with a way on or back when a step fails. */
export function CloudflareProgress({
  code,
  place,
  workspaceName,
  name,
  onReady,
  onCancelled,
}: {
  code: string;
  place: CloudflarePlace;
  workspaceName: string;
  name: string;
  onReady: (session: Session) => void;
  onCancelled: (isCodeDeleted: boolean) => void;
}) {
  const [step, setStep] = useState<CloudflareStep>("limit_code");
  const [problem, setProblem] = useState<string | null>(null);
  const [cancelProblem, setCancelProblem] = useState<string | null>(null);
  const [isCancelling, setCancelling] = useState(false);
  const [result, setResult] = useState<CloudflareResult | null>(null);
  const hasStarted = useRef(false);
  useEffect(() => onCloudflareStep(setStep), []);

  const follow = useCallback(async (running: Promise<CloudflareResult>) => {
    setProblem(null);
    setCancelProblem(null);
    try {
      setResult(await running);
    } catch (error) {
      setProblem(errorMessage(error));
    }
  }, []);

  useEffect(() => {
    if (hasStarted.current) return;
    hasStarted.current = true;
    void follow(api.startCloudflareSetup(code, place, workspaceName, name));
  }, [follow, code, place, workspaceName, name]);

  const cancel = async () => {
    setCancelling(true);
    setCancelProblem(null);
    try {
      onCancelled(await api.cancelCloudflareSetup());
    } catch (error) {
      setCancelProblem(errorMessage(error));
      setCancelling(false);
    }
  };

  if (result) {
    return (
      <div className="flex flex-col gap-5">
        <div className="flex flex-col items-center pt-3 text-center">
          <span className="grid size-12 place-items-center rounded-2xl bg-success/12 text-success-text">
            <Check size={24} />
          </span>
          <Heading className="mt-3 text-xl">{`${workspaceName} is ready`}</Heading>
          <p className="mt-1 text-sm text-muted">
            {result.is_code_deleted
              ? "The code is deleted. You can start inviting people."
              : "You can start inviting people."}
          </p>
        </div>
        {!result.is_code_deleted && (
          <Notice tone="warning" title="The code isn't deleted yet">
            <p>
              shyspace couldn't delete it. It stops working within an hour, or you can delete “shyspace setup” yourself.{" "}
              <ExternalLink url={CLOUDFLARE_CODES_URL}>Open Cloudflare</ExternalLink>
            </p>
          </Notice>
        )}
        <Button variant="primary" size="lg" onClick={() => onReady(result.session)} className="group">
          Open {workspaceName}
          <ArrowRight size={15} className="transition-transform group-hover:translate-x-0.5" />
        </Button>
      </div>
    );
  }

  const names = stepNames(place, workspaceName);
  const current = STEPS.indexOf(step);
  const stateOf = (index: number): TaskState => {
    if (index < current) return "done";
    if (index > current) return "waiting";
    return problem === null ? "doing" : "failed";
  };
  return (
    <div className="flex flex-col gap-5">
      <div>
        <Heading key={problem === null ? "working" : "failed"} className="text-lg leading-7">
          {problem === null ? `Setting up ${workspaceName}` : "Something went wrong"}
        </Heading>
        {problem === null ? (
          <p className="text-sm leading-relaxed text-muted">This takes a few seconds. Don't close the window yet.</p>
        ) : (
          <p role="alert" className="selectable text-sm leading-relaxed text-muted">
            {problem}
          </p>
        )}
        {problem !== null && step === "make_storage" && (
          <p className="mt-1 text-sm">
            <ExternalLink url={TURN_ON_R2_URL}>Open R2 in Cloudflare</ExternalLink>
          </p>
        )}
      </div>
      <TaskList
        label="Setup steps"
        tasks={STEPS.map((task, index) => ({ name: names[task], state: stateOf(index) }))}
      />
      {problem !== null && (
        <>
          <p className="text-sm leading-relaxed text-muted">If you cancel, shyspace removes what it has made so far.</p>
          <FormError message={cancelProblem} />
          <div className="flex justify-end gap-2">
            <Button variant="ghost" isLoading={isCancelling} onClick={() => void cancel()}>
              Cancel
            </Button>
            <Button
              variant="primary"
              disabled={isCancelling}
              onClick={() => void follow(api.continueCloudflareSetup())}
            >
              Try again
            </Button>
          </div>
        </>
      )}
    </div>
  );
}

/** Takes the focus as it appears, so a screen reader says how it goes. */
function Heading({ className, children }: { className: string; children: string }) {
  const heading = useRef<HTMLHeadingElement>(null);
  useFocusOnMount(heading);
  return (
    <h1 ref={heading} tabIndex={-1} className={cx("font-semibold tracking-tight outline-none", className)}>
      {children}
    </h1>
  );
}
