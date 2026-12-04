import type { DeviceInfo, Platform } from "../../lib/api";

const PLATFORM_NAMES: Record<Platform, string> = {
  Linux: "Linux",
  MacOs: "Mac",
  Windows: "Windows",
  Android: "Android",
  Ios: "iPhone",
};

const linkedDate = new Intl.DateTimeFormat(undefined, { day: "numeric", month: "short" });

const PHONES: Platform[] = ["Android", "Ios"];

export function isPhone(platform: Platform): boolean {
  return PHONES.includes(platform);
}

/** What a device runs on, or "Device" where only the device that linked it knows. */
export function platformName(platform: Platform | null): string {
  return platform ? PLATFORM_NAMES[platform] : "Device";
}

/** A device as the person's own screens name it: "This device", or "Pixel, linked 3 Dec". */
export function deviceName(device: DeviceInfo): string {
  if (device.is_this_device) return "This device";
  if (device.linked_ms === null) return `${platformName(device.platform)}, your first device`;
  return `${platformName(device.platform)}, linked ${linkedDate.format(device.linked_ms)}`;
}

const linkedTime = new Intl.DateTimeFormat(undefined, {
  day: "numeric",
  month: "short",
  hour: "numeric",
  minute: "2-digit",
});

/**
 * A member's device as the admin sees it: "First device", or "Device linked
 * 3 Dec, 14:05". Only the device that confirmed a link knows what the new one
 * runs on, so the time tells two linked the same day apart.
 */
export function memberDeviceName(device: DeviceInfo): string {
  if (device.linked_ms === null) return "First device";
  return `Device linked ${linkedTime.format(device.linked_ms)}`;
}

/** Another of your devices, named in a sentence: "your laptop", "your phone" or "your other device". */
export function yourDeviceName(device: DeviceInfo): string {
  if (device.platform === null) return "your other device";
  return isPhone(device.platform) ? "your phone" : "your laptop";
}
