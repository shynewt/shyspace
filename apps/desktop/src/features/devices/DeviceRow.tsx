import { Laptop, Monitor, Smartphone, Trash2 } from "lucide-react";
import type { DeviceInfo, Platform } from "../../lib/api";
import { IconButton, RelativeTime } from "../../ui";
import { isPhone } from "./names";

/** One device in a list: what it runs on, its name, how it stands, and Remove or why not. */
export function DeviceRow({ device, name, onRemove }: { device: DeviceInfo; name: string; onRemove: () => void }) {
  return (
    <li className="flex items-center gap-3 py-2">
      <PlatformIcon platform={device.platform} />
      <div className="min-w-0 flex-1">
        <div className="truncate text-sm">{name}</div>
        <div className="text-xs text-muted">
          <DeviceState device={device} />
        </div>
      </div>
      <RemoveControl device={device} name={name} onRemove={onRemove} />
    </li>
  );
}

function PlatformIcon({ platform }: { platform: Platform | null }) {
  const className = "shrink-0 text-decorative";
  if (platform === null) return <Monitor size={16} className={className} />;
  if (isPhone(platform)) return <Smartphone size={16} className={className} />;
  return <Laptop size={16} className={className} />;
}

/** Remove, or why not: the core says which, by the rules a removal checks. */
function RemoveControl({ device, name, onRemove }: { device: DeviceInfo; name: string; onRemove: () => void }) {
  if (device.may_remove) {
    return (
      <IconButton
        label={device.is_this_device ? "Remove this device" : `Remove ${name}`}
        icon={<Trash2 size={15} />}
        onClick={onRemove}
      />
    );
  }
  // This device's own reason (your only one, reading only) is plain from the rest of the screen.
  if (device.is_this_device || device.is_removing || !device.why_not_removable) return null;
  return <span className="max-w-48 text-right text-xs text-muted">{device.why_not_removable}</span>;
}

/** How a device stands, in one still line. */
function DeviceState({ device }: { device: DeviceInfo }) {
  if (device.is_linking) return <>Linking… It can send once your workspace adds it.</>;
  if (device.is_removing)
    return <>Removing… finishes when your workspace confirms. Until then it can still read and send.</>;
  if (device.is_this_device || device.is_active_now) return <>Active now</>;
  if (device.has_no_activity_seen || device.last_active_ms === null) return <>No activity seen yet</>;
  return (
    <>
      Last active <RelativeTime ms={device.last_active_ms} />
    </>
  );
}
