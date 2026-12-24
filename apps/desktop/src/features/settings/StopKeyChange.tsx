import { useState } from "react";
import { api } from "../../lib/api";
import { Button, ConfirmDialog } from "../../ui";

/** Ends a key change a removal started, before there's a new key. */
export function StopKeyChangeButton() {
  return (
    <StopButton
      label="Don't change the key"
      title="Stop changing the storage key?"
      description="The key may still work for whoever you removed, so they could still reach the bucket. The app stops reminding you."
      confirmLabel="Stop"
    />
  );
}

/** Ends a key change with the old key still working at the provider, as far as shyspace knows. */
export function KeepOldKeyButton() {
  return (
    <StopButton
      label="Don't delete it"
      title="Keep the old key?"
      description="Anyone who has it can still use it with the bucket. The app stops reminding you to delete it."
      confirmLabel="Keep it"
    />
  );
}

function StopButton({
  label,
  title,
  description,
  confirmLabel,
}: {
  label: string;
  title: string;
  description: string;
  confirmLabel: string;
}) {
  const [isAsking, setAsking] = useState(false);
  return (
    <>
      <Button variant="ghost" size="sm" onClick={() => setAsking(true)}>
        {label}
      </Button>
      <ConfirmDialog
        open={isAsking}
        onOpenChange={setAsking}
        title={title}
        description={description}
        confirmLabel={confirmLabel}
        onConfirm={() => api.cancelStorageRotation()}
      />
    </>
  );
}
