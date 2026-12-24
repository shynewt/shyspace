import { ShieldCheck } from "lucide-react";
import { useState } from "react";
import { api, type StoragePasses } from "../../lib/api";
import { showToast } from "../../lib/toast";
import { Button, ConfirmDialog, Step } from "../../ui";
import { EMPTY_KEY, isKeyComplete, isKeyEmpty, KeyPairFields, MAIN_KEY, MEMBERS_KEY } from "./KeyPairFields";
import { KeysDialog } from "./KeysDialog";
import { inASentence, stillToMove, useKeyMoves } from "./keyMoves";
import type { KeyTask } from "./keyTask";
import { MoveList } from "./MoveList";
import { AFTER_GOING_BACK, fetchNewKit, type NewKit, NewKitDialog } from "./NewKitDialog";
import { HowToMakeBothKeys } from "./providerKeys";
import { StopKeyChangeButton } from "./StopKeyChange";
import { StorageCard } from "./StorageCard";

/**
 * Giving each device its own access to the bucket instead of one shared key, where the provider can: offered, under
 * way, or a line saying it's so, unless `task` comes first. The dialogs stay up here, as what they change replaces the
 * card that opened them.
 */
export function DeviceAccess({
  passes,
  task,
  isSharedKeyAtRisk,
  bucket,
}: {
  passes: StoragePasses;
  task: KeyTask | null;
  /** Someone removed still has the key everyone shares. */
  isSharedKeyAtRisk: boolean;
  bucket: string;
}) {
  const [isSettingUp, setSettingUp] = useState(false);
  const [kitAfterGoingBack, setKitAfterGoingBack] = useState<NewKit | null>(null);
  const isOffered = passes.stage === "off" && passes.is_possible && (!task || task.kind === "give_own_access");
  return (
    <>
      {isOffered && <SetUpAccess isKeyChangeDue={task !== null} onSetUp={() => setSettingUp(true)} />}
      {passes.stage === "moving_over" && (
        <MovingOver isSharedKeyAtRisk={isSharedKeyAtRisk} onStopped={setKitAfterGoingBack} />
      )}
      {passes.stage === "on" && !task && <AccessIsOn />}
      {isSettingUp && <SetUpDialog bucket={bucket} onClose={() => setSettingUp(false)} />}
      <NewKitDialog newKit={kitAfterGoingBack} words={AFTER_GOING_BACK} onClose={() => setKitAfterGoingBack(null)} />
    </>
  );
}

function AccessIsOn() {
  return (
    <p className="flex gap-2 text-sm">
      <ShieldCheck size={16} className="mt-0.5 shrink-0 text-success" />
      <span>
        <span className="font-medium text-success-text">Each device has its own access.</span> Someone you remove loses
        theirs within seven days, and you don't need to change any key.
      </span>
    </p>
  );
}

/** `isKeyChangeDue` after a removal, when the shared key has to go anyway: this replaces it for good. */
function SetUpAccess({ isKeyChangeDue, onSetUp }: { isKeyChangeDue: boolean; onSetUp: () => void }) {
  return (
    <StorageCard
      title={isKeyChangeDue ? "Change the storage key" : "Give each device its own access"}
      description={
        isKeyChangeDue
          ? "A removed member still has the storage key, so they could still reach the bucket. Give each device its own access instead, and removing someone won't mean changing keys again."
          : "Everyone here shares one storage key, so someone you remove can still delete files until you change it. With its own access, a device can only write its own files, and loses that within seven days of being removed."
      }
    >
      <div className="flex gap-2">
        <Button variant="primary" size="sm" onClick={onSetUp}>
          Set up
        </Button>
        {isKeyChangeDue && <StopKeyChangeButton />}
      </div>
    </StorageCard>
  );
}

function SetUpDialog({ bucket, onClose }: { bucket: string; onClose: () => void }) {
  const [main, setMain] = useState(EMPTY_KEY);
  const [reading, setReading] = useState(EMPTY_KEY);
  return (
    <KeysDialog
      title="Give each device its own access"
      saveLabel="Check keys and start"
      isComplete={isKeyComplete(main) && isKeyComplete(reading)}
      isEmpty={isKeyEmpty(main) && isKeyEmpty(reading)}
      save={async () => {
        await api.startUsingPasses(main, reading);
        showToast("Both keys work. Everyone moves over the next time their app is online.");
      }}
      changesKit
      onClose={onClose}
    >
      <ol className="flex flex-col gap-4">
        <Step number={1} isDone={false} title="Make two keys at Cloudflare">
          <HowToMakeBothKeys bucket={bucket} />
        </Step>
        <Step number={2} isDone={false} title="Paste them here">
          <div className="mt-2 flex flex-col gap-4">
            <KeyPairFields {...MAIN_KEY} value={main} onChange={setMain} />
            <KeyPairFields {...MEMBERS_KEY} value={reading} onChange={setReading} />
          </div>
        </Step>
      </ol>
    </KeysDialog>
  );
}

function MovingOver({
  isSharedKeyAtRisk,
  onStopped,
}: {
  isSharedKeyAtRisk: boolean;
  onStopped: (newKit: NewKit | null) => void;
}) {
  const moves = useKeyMoves();
  const [asking, setAsking] = useState<"finish" | "stop" | null>(null);
  const waiting = stillToMove(moves.people ?? []);
  const hasEveryoneMoved = moves.people !== undefined && waiting.length === 0;
  return (
    <StorageCard
      title={hasEveryoneMoved ? "Everyone has moved over" : "Moving everyone over"}
      description={
        hasEveryoneMoved
          ? "shyspace is finishing the change now."
          : `Each device gets its own access the next time its app is open and up to date. This finishes by itself, and nobody loses anything meanwhile.${
              isSharedKeyAtRisk ? " Until then, someone you removed could still delete files." : ""
            }`
      }
    >
      <MoveList label="Moved over" {...moves} />
      <div className="flex gap-2">
        {waiting.length > 0 && (
          <Button size="sm" onClick={() => setAsking("finish")}>
            Finish without them…
          </Button>
        )}
        <Button variant="ghost" size="sm" onClick={() => setAsking("stop")}>
          Go back to one key…
        </Button>
      </div>
      <ConfirmDialog
        open={asking === "finish"}
        onOpenChange={() => setAsking(null)}
        title={`Finish without ${inASentence(waiting)}?`}
        description="They can still read everything. Until their app is open and up to date, what they write reaches only people who are online at the same time."
        confirmLabel="Finish now"
        onConfirm={() => api.finishMovingToPasses()}
      />
      <ConfirmDialog
        open={asking === "stop"}
        onOpenChange={() => setAsking(null)}
        title="Go back to one shared key?"
        description="Everyone keeps using the key they have now. You can delete the two new keys at Cloudflare afterwards."
        confirmLabel="Go back"
        cancelLabel="Keep going"
        onConfirm={async () => {
          await api.stopMovingToPasses();
          onStopped(await fetchNewKit());
        }}
      />
    </StorageCard>
  );
}
