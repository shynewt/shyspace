import { useState } from "react";
import { api, type DeviceInfo } from "../../lib/api";
import { reportError, showToast } from "../../lib/toast";
import { Button, Dialog, DialogActions } from "../../ui";
import { deviceName, memberDeviceName } from "./names";

/** Whose device it is: yours, which your workspace removes later, or a member's, which the admin removes at once. */
export type DeviceOwner = { kind: "you" } | { kind: "member"; name: string };

/**
 * Asks before removing a device. If it linked others, it names them:
 * removing only this one stays the main button, removing those too the
 * quieter one.
 */
export function RemoveDeviceDialog({
  owner,
  device,
  devices,
  onClose,
  onRemoved,
}: {
  owner: DeviceOwner;
  device: DeviceInfo;
  devices: DeviceInfo[];
  onClose: () => void;
  onRemoved?: () => void;
}) {
  const [isBusy, setBusy] = useState(false);
  const nameOf = owner.kind === "you" ? deviceName : memberDeviceName;
  const name = nameOf(device);
  const linked = devices.filter((candidate) => device.linked_devices.includes(candidate.id));
  // Removing it with all the rest would leave nothing, which a removal never does.
  const mayAlsoRemoveLinked = linked.length > 0 && linked.length + 1 < devices.length;
  const remove = async (withLinked: boolean) => {
    setBusy(true);
    try {
      await removeDevice(owner, device.id, withLinked);
      showToast(removedToast(owner, device));
      onRemoved?.();
      onClose();
    } catch (error) {
      reportError(error);
    } finally {
      setBusy(false);
    }
  };
  const title = device.is_this_device ? "Remove this device?" : `Remove "${name}"?`;
  return (
    <Dialog
      open
      onOpenChange={(open) => !open && onClose()}
      title={title}
      description={removalDescription(owner, device)}
      width={420}
    >
      {device.has_no_activity_seen && <p className="text-sm text-muted">It hasn't been seen yet.</p>}
      {linked.length > 0 && <p className="text-sm">It linked: {linked.map(nameOf).join(", ")}</p>}
      {linked.length > 0 && owner.kind === "member" && device.is_first_device && (
        <p className="text-sm text-muted">The devices it linked keep working unless you remove them too.</p>
      )}
      <DialogActions>
        <Button variant="ghost" onClick={onClose}>
          Cancel
        </Button>
        {mayAlsoRemoveLinked && (
          <Button variant="secondary" disabled={isBusy} onClick={() => remove(true)}>
            Also remove the devices it linked
          </Button>
        )}
        <Button variant="danger" isLoading={isBusy} onClick={() => remove(false)}>
          {linked.length > 0 ? "Remove this one" : "Remove"}
        </Button>
      </DialogActions>
    </Dialog>
  );
}

function removeDevice(owner: DeviceOwner, id: string, withLinked: boolean): Promise<void> {
  if (owner.kind === "member") {
    return withLinked ? api.removeMemberDeviceAndItsLinks(id) : api.removeMemberDevice(id);
  }
  return withLinked ? api.removeMyDeviceAndItsLinks(id) : api.removeMyDevice(id);
}

const DELETES_ITS_COPY =
  "The next time it's online, it deletes its copy of the workspace. If it never comes online, it keeps what it had.";

function removalDescription(owner: DeviceOwner, device: DeviceInfo): string {
  if (owner.kind === "member") {
    return `It stops getting messages and can't send as ${owner.name}. ${DELETES_ITS_COPY}`;
  }
  if (device.is_linking) return "It isn't added yet. Removing it stops the link.";
  if (device.is_this_device) {
    return "Once your workspace confirms, shyspace deletes the workspace from this device. Your other devices keep it.";
  }
  return `Once your workspace confirms, it stops getting messages and can't send as you. ${DELETES_ITS_COPY}`;
}

function removedToast(owner: DeviceOwner, device: DeviceInfo): string {
  if (owner.kind === "member") return "Removed.";
  return device.is_linking ? "The link was stopped." : "Removing… finishes when your workspace confirms.";
}
