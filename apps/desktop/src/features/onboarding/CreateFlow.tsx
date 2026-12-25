import { motion } from "motion/react";
import { type ReactNode, useState } from "react";
import type { CloudflarePlace, Session } from "../../lib/api";
import { rise } from "../../ui";
import { CloudflareCode } from "./CloudflareCode";
import { CloudflareProgress } from "./CloudflareProgress";
import { CreateForm, type useCreateDraft } from "./CreateForm";
import { CreateStart } from "./CreateStart";
import { LeftCodeNotice } from "./LeftCodeNotice";
import { SetupHeader } from "./SetupHeader";

type Stage =
  | { kind: "start" }
  | { kind: "by_hand" }
  | { kind: "code" }
  | { kind: "working"; code: string; place: CloudflarePlace };

/** Creating a workspace: the names, then storage made with a code from Cloudflare or by hand. */
export function CreateFlow({
  draft,
  header,
  onReady,
}: {
  draft: ReturnType<typeof useCreateDraft>;
  /** What stands above the first screen. */
  header: ReactNode;
  onReady: (session: Session) => void;
}) {
  const [stage, setStage] = useState<Stage>({ kind: "start" });
  const { mayHaveLeftCode, setMayHaveLeftCode } = draft;
  return (
    <motion.div key={stage.kind} className="px-4 pt-4 pb-4" {...rise}>
      {stage.kind === "start" && (
        <>
          {header}
          <div className="pt-5">
            <CreateStart
              draft={draft}
              onCloudflare={() => setStage({ kind: "code" })}
              onByHand={() => setStage({ kind: "by_hand" })}
            />
          </div>
        </>
      )}
      {stage.kind === "by_hand" && (
        <div className="flex flex-col gap-5">
          <SetupHeader
            title="Set up storage yourself"
            subtitle="We recommend Cloudflare R2, where each device gets its own access. Any other S3-compatible bucket works too."
            backLabel="Back to the names"
            onBack={() => setStage({ kind: "start" })}
          />
          {mayHaveLeftCode && <LeftCodeNotice />}
          <CreateForm draft={draft} onReady={onReady} />
        </div>
      )}
      {stage.kind === "code" && (
        <CloudflareCode
          hasOpened={mayHaveLeftCode}
          onOpened={() => setMayHaveLeftCode(true)}
          onBack={() => setStage({ kind: "start" })}
          onByHand={() => setStage({ kind: "by_hand" })}
          onCode={(code, place) => setStage({ kind: "working", code, place })}
        />
      )}
      {stage.kind === "working" && (
        <CloudflareProgress
          code={stage.code}
          place={stage.place}
          workspaceName={draft.workspaceName.trim()}
          name={draft.name.trim()}
          onReady={onReady}
          onCancelled={(isCodeDeleted) => {
            setMayHaveLeftCode(!isCodeDeleted);
            setStage({ kind: "start" });
          }}
        />
      )}
    </motion.div>
  );
}
