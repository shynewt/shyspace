import type { InvokeArgs } from "@tauri-apps/api/core";
import type { DeviceInfo } from "../../../src/lib/api";
import { randomHex, requireString } from "./helpers";

export const NOT_MEMBER_DEVICES = Symbol("not a member devices command");

/** The core's words for each refusal. */
const ADMIN_ONLY = "only the workspace admin can manage members";
const OWN_DEVICES = "Those are your own devices: remove them from your own device list.";
const KEEP_ONE = "To remove their last device, remove them from the workspace.";
const NOT_A_MEMBER = "not a member";

type Context = {
  me: () => string;
  isAdmin: () => boolean;
  /** Whether `id` names a current member. */
  isMember: (id: string) => boolean;
  /** Devices were removed: as in the core, a new storage key is due. */
  onRemoved: () => void;
};

/** The admin's app never knows what a member's device runs on: only the device that confirmed its link does. */
type StoredDevice = {
  id: string;
  /** `null` for the member's first device. */
  linked_ms: number | null;
  /** The device that linked it; `null` for the first device. */
  voucher: string | null;
};

/**
 * Other members' devices, as the admin lists and removes them. A member's
 * first device has the member's id; tests give them more with `link`.
 */
export class FakeMemberDevices {
  private byMember = new Map<string, StoredDevice[]>();
  readonly context: Context;

  constructor(context: Context) {
    this.context = context;
  }

  // ---- Test controls ----

  /** Links a new device to `member` at `linkedMs`, from their first device unless `linkedBy` names another; returns its id. */
  link(member: string, { linkedMs, linkedBy }: { linkedMs: number; linkedBy?: string }): string {
    const id = randomHex(32);
    this.devicesOf(member).push({ id, linked_ms: linkedMs, voucher: linkedBy ?? member });
    return id;
  }

  /** The ids of `member`'s devices still in the workspace. */
  idsOf(member: string): string[] {
    return this.devicesOf(member).map((device) => device.id);
  }

  // ---- Commands ----

  answer(command: string, args: InvokeArgs | undefined): unknown {
    switch (command) {
      case "member_devices":
        return this.listed(this.memberToManage(requireString(args, "memberId")));
      case "remove_member_device": {
        const id = requireString(args, "id");
        return this.remove(this.ownerOf(id), [id]);
      }
      case "remove_member_device_and_its_links": {
        const id = requireString(args, "id");
        const member = this.ownerOf(id);
        return this.remove(member, [id, ...this.linkedThrough(member, id)]);
      }
      default:
        return NOT_MEMBER_DEVICES;
    }
  }

  private devicesOf(member: string): StoredDevice[] {
    let devices = this.byMember.get(member);
    if (!devices) {
      devices = [{ id: member, linked_ms: null, voucher: null }];
      this.byMember.set(member, devices);
    }
    return devices;
  }

  private memberToManage(member: string): string {
    if (!this.context.isAdmin()) throw ADMIN_ONLY;
    if (member === this.context.me()) throw OWN_DEVICES;
    if (!this.context.isMember(member)) throw NOT_A_MEMBER;
    return member;
  }

  private ownerOf(device: string): string {
    for (const [member, devices] of this.byMember) {
      if (devices.some((candidate) => candidate.id === device)) return this.memberToManage(member);
    }
    if (this.byMember.has(device)) throw NOT_A_MEMBER;
    return this.memberToManage(device);
  }

  private linkedThrough(member: string, device: string): string[] {
    const devices = this.devicesOf(member);
    const found: string[] = [];
    const toFollow = [device];
    for (let voucher = toFollow.pop(); voucher !== undefined; voucher = toFollow.pop()) {
      for (const linked of devices.filter((candidate) => candidate.voucher === voucher)) {
        if (linked.id === device || found.includes(linked.id)) continue;
        found.push(linked.id);
        toFollow.push(linked.id);
      }
    }
    return found;
  }

  private listed(member: string): DeviceInfo[] {
    const devices = this.devicesOf(member);
    const isLast = devices.length === 1;
    return devices.map((device) => ({
      id: device.id,
      is_this_device: false,
      is_first_device: device.id === member,
      platform: null,
      linked_ms: device.linked_ms,
      is_active_now: false,
      last_active_ms: null,
      has_no_activity_seen: true,
      is_removing: false,
      is_linking: false,
      linked_devices: this.linkedThrough(member, device.id),
      may_remove: !isLast,
      why_not_removable: isLast ? KEEP_ONE : null,
    }));
  }

  private remove(member: string, ids: string[]): null {
    const devices = this.devicesOf(member);
    if (devices.every((device) => ids.includes(device.id))) throw KEEP_ONE;
    this.byMember.set(
      member,
      devices.filter((device) => !ids.includes(device.id)),
    );
    this.context.onRemoved();
    return null;
  }
}
