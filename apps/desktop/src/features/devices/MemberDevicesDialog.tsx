import { Laptop } from "lucide-react";
import { useCallback, useState } from "react";
import { api, type DeviceInfo, type Member } from "../../lib/api";
import { useMembers } from "../../lib/members";
import { distinctName } from "../../lib/people";
import { useLive } from "../../lib/useLive";
import { useWorkspace } from "../../lib/workspace";
import { Button, Dialog, IconButton, StatusLine } from "../../ui";
import { DeviceRow } from "./DeviceRow";
import { memberDeviceName } from "./names";
import { RemoveDeviceDialog } from "./RemoveDeviceDialog";

/** The admin's button for a member's devices, where a lost or stolen one is removed. */
export function MemberDevicesButton({ member }: { member: Member }) {
  const [isOpen, setOpen] = useState(false);
  const name = distinctName(member, useMembers() ?? []);
  return (
    <>
      <IconButton label={`${name}'s devices`} icon={<Laptop size={15} />} onClick={() => setOpen(true)} />
      {isOpen && <MemberDevicesDialog member={member} name={name} onClose={() => setOpen(false)} />}
    </>
  );
}

function MemberDevicesDialog({ member, name, onClose }: { member: Member; name: string; onClose: () => void }) {
  const load = useCallback(() => api.memberDevices(member.id), [member.id]);
  const devices = useLive(load, (change) => change.kind === "members");
  const [removing, setRemoving] = useState<DeviceInfo | null>(null);
  const [hasRemoved, setRemoved] = useState(false);
  const { openSettings } = useWorkspace();
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()} title={`${name}'s devices`} width={460}>
      {devices && (
        <ul className="flex flex-col divide-y divide-line">
          {devices.map((device) => (
            <DeviceRow
              key={device.id}
              device={device}
              name={memberDeviceName(device)}
              onRemove={() => setRemoving(device)}
            />
          ))}
        </ul>
      )}
      {hasRemoved && (
        <div className="mt-3 flex items-center gap-3">
          <StatusLine className="flex-1">It knew the storage keys.</StatusLine>
          <Button
            size="sm"
            variant="secondary"
            onClick={() => {
              onClose();
              openSettings({ section: "storage" });
            }}
          >
            Change the storage keys
          </Button>
        </div>
      )}
      {removing && devices && (
        <RemoveDeviceDialog
          owner={{ kind: "member", name }}
          device={removing}
          devices={devices}
          onClose={() => setRemoving(null)}
          onRemoved={() => setRemoved(true)}
        />
      )}
    </Dialog>
  );
}
