import { type ReactNode, type Ref, useRef, useState } from "react";
import {
  api,
  type OldKeyState,
  type OldStorageKey,
  type StorageKeyKind,
  type StoragePasses,
  type StorageRotation,
  type StorageSettings,
} from "../../lib/api";
import { showToast } from "../../lib/toast";
import { useFormAction } from "../../lib/useFormAction";
import { useLive } from "../../lib/useLive";
import { Button, FormError, Step } from "../../ui";
import { inASentence, type PersonMoving, stillToMove, useKeyMoves } from "./keyMoves";
import { type KeyTask, oldKeysTitle } from "./keyTask";
import { MoveList } from "./MoveList";
import { fetchNewKit, type NewKit, NewKitDialog } from "./NewKitDialog";
import { HowToDeleteOldKeys, HowToMakeKey, providerName } from "./providerKeys";
import { ReplaceKeyDialog } from "./ReplaceKeyDialog";
import { KeepOldKeyButton, StopKeyChangeButton } from "./StopKeyChange";
import { StorageCard } from "./StorageCard";

/**
 * What's left to do about a storage key someone removed had, or that was replaced. `DeviceAccess` shows what's done by
 * giving each device its own access. The dialog stays up here, as what it changes replaces the card that opened it.
 */
export function KeyRotation({
  task,
  rotation,
  passes,
  settings,
  sharedKeyTitleRef,
}: {
  task: KeyTask;
  rotation: StorageRotation;
  passes: StoragePasses;
  settings: StorageSettings;
  sharedKeyTitleRef: Ref<HTMLHeadingElement>;
}) {
  const [isReplacing, setReplacing] = useState(false);
  const hasKit = settings.recovery_snapshot_bytes !== null;
  return (
    <>
      {task.kind === "replace_main_key" && <ReplaceMainKey onReplace={() => setReplacing(true)} />}
      {task.kind === "delete_old_keys" && (
        <DeleteOldKeys keys={task.keys} rotation={rotation} passes={passes} hasKit={hasKit} />
      )}
      {task.kind === "change_shared_key" && (
        <ChangeSharedKey rotation={rotation} hasKit={hasKit} titleRef={sharedKeyTitleRef} />
      )}
      {isReplacing && <ReplaceKeyDialog kind="main" region={settings.region} onClose={() => setReplacing(false)} />}
    </>
  );
}

function ReplaceMainKey({ onReplace }: { onReplace: () => void }) {
  return (
    <StorageCard
      title="Replace the main key"
      description="The device you removed had the main key, so it could still change anything in the bucket. Make a new one, then delete the old one."
    >
      <div className="flex gap-2">
        <Button variant="primary" size="sm" onClick={onReplace}>
          Replace the main key…
        </Button>
        <StopKeyChangeButton />
      </div>
    </StorageCard>
  );
}

function describeOldKeys(kinds: Set<StorageKeyKind>, passes: StoragePasses): string {
  if (kinds.size > 1) {
    return "New keys are in use. Until you delete these, anyone who has one can still use it, such as a removed member or a lost device.";
  }
  if (kinds.has("shared")) {
    return "Each device has its own access now. Until you delete the key everyone shared, anyone who had it can still use it, removed members too.";
  }
  if (kinds.has("reading")) return "The new members' key is in use. The old one can only read, so there's no hurry.";
  const inUse = passes.main_key_id === null ? "It isn't used any more." : "The new main key is in use.";
  return `${inUse} Until you delete the old one, anyone who has it can still use it, such as a lost device.`;
}

/** The last step of a change where what replaces the old keys is already in place. */
function DeleteOldKeys({
  keys,
  rotation,
  passes,
  hasKit,
}: {
  keys: OldStorageKey[];
  rotation: StorageRotation;
  passes: StoragePasses;
  hasKit: boolean;
}) {
  const kinds = new Set(keys.map((old) => old.kind));
  // Only the admin's own devices had the main key: nobody waits for a new one, and the kit never held it.
  const wasShared = kinds.has("shared") || kinds.has("reading");
  // An invite's links are signed with a key that writes.
  const endsInvites = kinds.has("shared") || kinds.has("main");
  return (
    <StorageCard title={oldKeysTitle(keys)} description={describeOldKeys(kinds, passes)}>
      {wasShared && <MovesBeforeDeleting />}
      {wasShared && hasKit && (
        <div className="text-sm leading-relaxed text-muted">
          <KitReminder />
        </div>
      )}
      <div className="flex flex-col gap-2 text-sm leading-relaxed text-muted">
        {endsInvites && <InvitesWarning />}
        <HowToDeleteOldKeys provider={rotation.provider} count={keys.length} />
        <KeysToDelete keys={keys} />
        <OldKeyCheck rotation={rotation} otherAction={rotation.has_new_key && <KeepOldKeyButton />} />
      </div>
    </StorageCard>
  );
}

function MovesBeforeDeleting() {
  const moves = useKeyMoves();
  return (
    <>
      <MoveList label="Moved to the new key" {...moves} />
      <CutOffWarning people={moves.people} />
    </>
  );
}

/**
 * After a removal, the steps to a storage key the removed member never had:
 * make one, save it, wait for everyone to move to it, delete the old one.
 */
function ChangeSharedKey({
  rotation,
  hasKit,
  titleRef,
}: {
  rotation: StorageRotation;
  hasKit: boolean;
  titleRef: Ref<HTMLHeadingElement>;
}) {
  const moves = useKeyMoves();
  const hasNewKey = rotation.has_new_key;
  const hasEveryoneMoved = hasNewKey && moves.people !== undefined && stillToMove(moves.people).length === 0;
  return (
    <StorageCard
      titleRef={titleRef}
      title={hasNewKey ? "Finish changing the storage key" : "Change the storage key"}
      description={
        hasNewKey
          ? "The new key is in use. Let everyone move to it, then delete the old one: until then, anyone who has that one can still use it."
          : "A removed member still has the storage key, so they could still reach the bucket. Make a new key, let everyone move to it, then delete the old one."
      }
    >
      <ol className="flex flex-col gap-3.5">
        <Step number={1} isDone={hasNewKey} title={`Create a new key at ${providerName(rotation.provider)}`}>
          <HowToMakeKey provider={rotation.provider} />
        </Step>
        <Step number={2} isDone={hasNewKey} title="Save it below">
          {hasNewKey && hasKit ? (
            <KitReminder />
          ) : (
            "Paste the new access key ID and secret access key in the form below. Then save the new recovery kit it gives you: the old one stops working once you delete the old key."
          )}
        </Step>
        <Step
          number={3}
          isDone={hasEveryoneMoved}
          title={hasEveryoneMoved ? "Everyone has moved to the new key" : "Let everyone move to the new key"}
        >
          {hasNewKey && (
            <>
              <CutOffWarning people={moves.people} />
              <InvitesWarning />
              <div className="mt-1.5">
                <MoveList label="Moved to the new key" {...moves} />
              </div>
            </>
          )}
        </Step>
        <Step number={4} isDone={false} title="Delete the old key">
          <HowToDeleteOldKeys provider={rotation.provider} count={1} />
          <KeysToDelete keys={rotation.old_keys} />
          <OldKeyCheck rotation={rotation} />
        </Step>
      </ol>
      <div>{hasNewKey ? <KeepOldKeyButton /> : <StopKeyChangeButton />}</div>
    </StorageCard>
  );
}

const KEY_NAMES: Record<StorageKeyKind, string> = { shared: "Shared key", main: "Main key", reading: "Members' key" };

/** The old keys by the name their provider gives them, so the admin can tell them from the new ones. */
function KeysToDelete({ keys }: { keys: OldStorageKey[] }) {
  if (keys.length === 0) return null;
  return (
    <ul aria-label="Keys to delete" className="flex flex-col gap-1">
      {keys.map((old) => (
        <li key={old.access_key_id} className="flex min-w-0 items-baseline gap-2">
          <span className="shrink-0 text-ink">{KEY_NAMES[old.kind]}</span>
          <span className="selectable truncate font-mono text-2xs">{old.access_key_id}</span>
        </li>
      ))}
    </ul>
  );
}

function CutOffWarning({ people }: { people: PersonMoving[] | undefined }) {
  const waiting = stillToMove(people ?? []);
  if (waiting.length === 0) return null;
  return (
    <p className="text-sm leading-relaxed text-warning-text">
      Deleting the old key now cuts off {inASentence(waiting)}, until they and another member are online at the same
      time.
    </p>
  );
}

/** Invites' links are signed with the key in use when they were made. */
function InvitesWarning() {
  const invites = useLive(api.invites, (change) => change.kind === "invites");
  const hasPending = invites?.some((invite) => invite.state === "open" || invite.state === "requested") ?? false;
  if (!hasPending) return null;
  return (
    <p className="text-warning-text">
      Deleting the old key also stops invites made before the change working. Make new ones afterwards.
    </p>
  );
}

/** A way back to the kit a key change made, for someone who closed it too soon. */
function KitReminder() {
  const [newKit, setNewKit] = useState<NewKit | null>(null);
  const show = useFormAction(async () => setNewKit(await fetchNewKit()));
  // Disabled while the kit is made, the button has lost focus by the time the dialog opens.
  const opener = useRef<HTMLButtonElement>(null);
  return (
    <div className="flex flex-col items-start gap-1.5">
      <p>Your recovery kit changed with the key. The old one stops working once you delete the old key.</p>
      <Button
        size="sm"
        isLoading={show.isBusy}
        onClick={(event) => {
          opener.current = event.currentTarget;
          void show.run();
        }}
      >
        Show the new kit
      </Button>
      <NewKitDialog newKit={newKit} returnFocusTo={opener.current} onClose={() => setNewKit(null)} />
    </div>
  );
}

/** Proves the old keys deleted once the admin says so, which ends the change. */
function OldKeyCheck({ rotation, otherAction }: { rotation: StorageRotation; otherAction?: ReactNode }) {
  const count = rotation.old_keys.length;
  const check = useFormAction(async () => {
    const found = await api.checkOldKeyDeleted();
    if (found !== "dead") return;
    showToast(
      count > 1
        ? "The old keys are deleted. Nobody can use them any more."
        : "The old key is deleted. Nobody can use it any more.",
    );
  });
  return (
    <>
      <OldKeyFinding state={rotation.old_key} count={count} />
      <FormError message={check.error} />
      <div className="mt-2 flex gap-2">
        <Button size="sm" isLoading={check.isBusy} disabled={count === 0} onClick={() => check.run()}>
          {rotation.old_key !== "not_checked" ? "Check again" : count > 1 ? "I deleted them" : "I deleted the old key"}
        </Button>
        {otherAction}
      </div>
    </>
  );
}

/** What the last check of the old keys found, while any is left. */
function OldKeyFinding({ state, count }: { state: OldKeyState; count: number }) {
  if (state === "still_works") {
    return (
      <p role="alert" className="mt-1 text-danger-text">
        {count > 1
          ? "One of these still works. Delete them all at the provider, then check again."
          : "The old key still works. Delete it at the provider, then check again."}
      </p>
    );
  }
  if (state === "unknown") {
    return <p className="mt-1">Couldn't reach the bucket to check. The app tries again every 10 minutes.</p>;
  }
  return null;
}
