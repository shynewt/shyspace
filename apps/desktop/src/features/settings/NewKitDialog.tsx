import { useRef, useState } from "react";
import { api } from "../../lib/api";
import { errorMessage } from "../../lib/toast";
import { useFocusOnMount } from "../../lib/useFocusOnMount";
import { Button, CopyField, Dialog, DialogActions, FormError } from "../../ui";

/** The recovery kit made after the storage keys it holds changed, or why it couldn't be made yet. */
export type NewKit = { kit: string } | { failure: string };

type Words = { title: string; description: string };

export const AFTER_NEW_KEYS: Words = {
  title: "Save your updated recovery kit",
  description:
    "Your recovery kit holds the storage keys. Replace it in your password manager: the old one stops working once the old key is gone.",
};

export const AFTER_GOING_BACK: Words = {
  title: "Save your updated recovery kit",
  description:
    "You're back to one shared key. Replace the kit in your password manager: the one from during the change stops working once you delete the two new keys. Keep the shared key.",
};

/** The admin's kit as it is now; null if they never made one. The keys changed already, so a failure is an answer. */
export async function fetchNewKit(): Promise<NewKit | null> {
  try {
    const kit = await api.updatedRecoveryKit();
    return kit === null ? null : { kit };
  } catch (error) {
    console.error(error);
    return { failure: errorMessage(error) };
  }
}

/** The new kit, to keep in place of the old one; closed while null. */
export function NewKitDialog({
  newKit,
  words = AFTER_NEW_KEYS,
  returnFocusTo,
  onClose,
}: {
  newKit: NewKit | null;
  words?: Words;
  returnFocusTo?: HTMLElement | null;
  onClose: () => void;
}) {
  return (
    // Only its buttons close it: the kit is easy to lose to a stray key.
    <Dialog
      open={newKit !== null}
      onOpenChange={() => {}}
      returnFocusTo={returnFocusTo}
      isKeptOnOutsideClick
      {...words}
    >
      {newKit && <NewKitContent first={newKit} onDone={onClose} />}
    </Dialog>
  );
}

export function NewKitContent({ first, onDone }: { first: NewKit; onDone: () => void }) {
  const [newKit, setNewKit] = useState(first);
  const [isTrying, setTrying] = useState(false);
  const content = useRef<HTMLDivElement>(null);
  // Not its button: an Enter meant for the form before it would close it unread.
  useFocusOnMount(content);
  const tryAgain = async () => {
    setTrying(true);
    const next = await fetchNewKit();
    setTrying(false);
    if (next) setNewKit(next);
    else onDone();
  };
  return (
    <div ref={content} tabIndex={-1} className="flex flex-col gap-4 outline-none">
      {"kit" in newKit ? (
        <>
          <CopyField value={newKit.kit} label="Copy recovery kit" />
          <DialogActions>
            <Button variant="primary" onClick={onDone}>
              I saved it
            </Button>
          </DialogActions>
        </>
      ) : (
        <>
          <p className="text-sm leading-relaxed">
            The change is saved, but the new kit couldn't be made yet. It's also in Settings › Recovery later.
          </p>
          <FormError message={newKit.failure} />
          <DialogActions>
            <Button variant="ghost" onClick={onDone}>
              Later
            </Button>
            <Button variant="primary" isLoading={isTrying} onClick={tryAgain}>
              Try again
            </Button>
          </DialogActions>
        </>
      )}
    </div>
  );
}
