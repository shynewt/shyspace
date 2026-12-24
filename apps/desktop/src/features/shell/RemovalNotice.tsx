import type { RemovalNote } from "../../lib/api";
import { Button, Dialog, DialogActions } from "../../ui";

/**
 * Says a workspace was deleted from this device because its person, or this device alone, was removed. It comes
 * unasked, so a key meant for what was on screen or a click beside it doesn't dismiss it: only its button and Escape do.
 */
export function RemovalNotice({ note, onDismiss }: { note: RemovalNote; onDismiss: () => void }) {
  return (
    <Dialog
      open
      onOpenChange={(isOpen) => !isOpen && onDismiss()}
      title={
        note.is_only_this_device ? `This device was removed from ${note.name}` : `You were removed from ${note.name}`
      }
      description={
        note.is_only_this_device
          ? "shyspace deleted the workspace from this device. Your other devices still have it."
          : "shyspace deleted the workspace from this device."
      }
      width={400}
      initialFocus="dialog"
      isKeptOnOutsideClick
    >
      <DialogActions>
        <Button variant="primary" onClick={onDismiss}>
          OK
        </Button>
      </DialogActions>
    </Dialog>
  );
}
