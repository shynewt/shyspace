import { type ReactNode, useState } from "react";
import { useFormAction } from "../../lib/useFormAction";
import { Button, Dialog, DialogActions, FormError } from "../../ui";
import { AFTER_NEW_KEYS, fetchNewKit, type NewKit, NewKitContent } from "./NewKitDialog";

/**
 * A change of storage keys, start to end in one dialog: `children` ask for what it needs, and once it's saved the new
 * recovery kit takes their place, if the change is one the kit holds and the admin has a kit.
 */
export function KeysDialog({
  title,
  saveLabel,
  isComplete,
  isEmpty,
  save,
  changesKit = false,
  onClose,
  children,
}: {
  title: string;
  saveLabel: string;
  isComplete: boolean;
  /** Nothing is typed yet, so Escape loses nothing. */
  isEmpty: boolean;
  save: () => Promise<void>;
  /** The recovery kit holds what this changes. */
  changesKit?: boolean;
  onClose: () => void;
  children: ReactNode;
}) {
  const [newKit, setNewKit] = useState<NewKit | null>(null);
  const saving = useFormAction(async () => {
    await save();
    const kit = changesKit ? await fetchNewKit() : null;
    if (kit) setNewKit(kit);
    else onClose();
  });
  const closeOnEscape = () => {
    if (isEmpty && !saving.isBusy && !newKit) onClose();
  };
  return (
    <Dialog
      open
      onOpenChange={closeOnEscape}
      {...(newKit ? AFTER_NEW_KEYS : { title })}
      width={500}
      isKeptOnOutsideClick
    >
      {newKit ? (
        <NewKitContent first={newKit} onDone={onClose} />
      ) : (
        <form onSubmit={saving.run} className="flex flex-col gap-4">
          {children}
          <FormError message={saving.error} />
          <DialogActions>
            <Button variant="ghost" disabled={saving.isBusy} onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" isLoading={saving.isBusy} disabled={!isComplete}>
              {saveLabel}
            </Button>
          </DialogActions>
        </form>
      )}
    </Dialog>
  );
}
