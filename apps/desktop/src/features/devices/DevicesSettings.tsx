import { X } from "lucide-react";
import { useState } from "react";
import { api, type DeviceInfo } from "../../lib/api";
import { useLive } from "../../lib/useLive";
import { removedLine, useWorkspace } from "../../lib/workspace";
import { Button, Card, IconButton, StatusLine } from "../../ui";
import { Setting } from "../settings/layout";
import { DeviceRow } from "./DeviceRow";
import { LinkDeviceDialog } from "./LinkDeviceDialog";
import { deviceName } from "./names";
import { RemoveDeviceDialog } from "./RemoveDeviceDialog";
import { StopLinkingButton } from "./StopLinkingButton";

/** Settings › Devices: your devices, linking a new one, and removing one. */
export function DevicesSettings() {
  const { session } = useWorkspace();
  if (session.is_reading_only) return <WhileReading />;
  return <YourDevices />;
}

/** A device that only reads isn't one of the person's devices yet, so there's no list to show. */
function WhileReading() {
  return (
    <Setting title="Your devices">
      <div className="flex items-center gap-3">
        <StatusLine className="flex-1">Your devices appear here once this device is added.</StatusLine>
        <StopLinkingButton />
      </div>
    </Setting>
  );
}

function YourDevices() {
  const { writeBlock } = useWorkspace();
  const devices = useLive(api.myDevices, (change) => change.kind === "members");
  const [isLinking, setLinking] = useState(false);
  const [removing, setRemoving] = useState<DeviceInfo | null>(null);
  const [hasRemoved, setRemoved] = useState(false);
  if (!devices) return null;
  return (
    <>
      {hasRemoved && <AfterRemoving onDismiss={() => setRemoved(false)} />}
      <Setting
        title="Your devices"
        description="Each device has its own key. Remove one you lost, and it stops getting messages once your workspace confirms."
      >
        <ul className="flex flex-col divide-y divide-line">
          {devices.map((device) => (
            <DeviceRow key={device.id} device={device} name={deviceName(device)} onRemove={() => setRemoving(device)} />
          ))}
        </ul>
      </Setting>
      <Setting
        title="Link a device"
        description="Use shyspace as you on another computer or phone. You'll compare a number on both."
      >
        {writeBlock === "removed" || writeBlock === "likely_removed" ? (
          <StatusLine>{removedLine(writeBlock, "link devices")}</StatusLine>
        ) : (
          <div>
            <Button variant="primary" onClick={() => setLinking(true)}>
              Link a device
            </Button>
          </div>
        )}
      </Setting>
      {isLinking && <LinkDeviceDialog onClose={() => setLinking(false)} />}
      {removing && (
        <RemoveDeviceDialog
          owner={{ kind: "you" }}
          device={removing}
          devices={devices}
          onClose={() => setRemoving(null)}
          onRemoved={() => setRemoved(!removing.is_linking)}
        />
      )}
    </>
  );
}

/** What to do after removing a lost device, one tap each; it can be dismissed. */
function AfterRemoving({ onDismiss }: { onDismiss: () => void }) {
  const { openSettings, session } = useWorkspace();
  return (
    <div className="mb-4">
      <Card>
        <div className="flex items-start gap-2">
          <div className="flex-1">
            <p className="text-sm font-medium">If that device was lost</p>
            <p className="mt-0.5 text-xs leading-relaxed text-muted">
              Its last name, picture and status stay until you set them again.
              {session.is_admin && " It also knew the storage keys."}
            </p>
            <div className="mt-2 flex flex-wrap gap-2">
              <Button size="sm" variant="secondary" onClick={() => openSettings({ section: "profile" })}>
                Set your name, picture and status again
              </Button>
              {session.is_admin && (
                <Button size="sm" variant="secondary" onClick={() => openSettings({ section: "storage" })}>
                  Change the storage keys
                </Button>
              )}
            </div>
          </div>
          <IconButton label="Dismiss" size="sm" icon={<X size={14} />} onClick={onDismiss} />
        </div>
      </Card>
    </div>
  );
}
