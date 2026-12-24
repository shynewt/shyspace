import { useCallback } from "react";
import {
  api,
  type Change,
  type OldStorageKey,
  type StorageKeyKind,
  type StoragePasses,
  type StorageRotation,
} from "../../lib/api";
import { useLive } from "../../lib/useLive";
import { useWorkspace } from "../../lib/workspace";

/** What the admin has to do about the bucket's keys: one thing at a time, the most urgent first. */
export type KeyTask =
  /** Someone removed still has the shared key: make another, let everyone move, delete the old one. */
  | { kind: "change_shared_key" }
  /** The same, where giving each device its own access gets rid of the shared key for good. */
  | { kind: "give_own_access" }
  | { kind: "replace_main_key" }
  | { kind: "delete_old_keys"; keys: OldStorageKey[] };

export function keyTask(rotation: StorageRotation | null, passes: StoragePasses): KeyTask | null {
  if (!rotation) return null;
  if (rotation.key === "main" && !rotation.has_new_key) return { kind: "replace_main_key" };
  if (passes.stage === "on") return { kind: "delete_old_keys", keys: rotation.old_keys };
  // The shared key is still in use, so an old main key goes on its own.
  const mainKeys = rotation.old_keys.filter((old) => old.kind === "main");
  if (mainKeys.length > 0) return { kind: "delete_old_keys", keys: mainKeys };
  // It goes by itself once everyone has moved over.
  if (passes.stage === "moving_over") return null;
  return { kind: passes.is_possible && !rotation.has_new_key ? "give_own_access" : "change_shared_key" };
}

/** `task` in a few words, for a sign that points to it; null when there's no danger in waiting. */
export function describeKeyTask(task: KeyTask, rotation: StorageRotation): string | null {
  switch (task.kind) {
    case "change_shared_key":
    case "give_own_access":
      return rotation.has_new_key ? "Finish changing the storage key" : "Change the storage key";
    case "replace_main_key":
      return "Replace the main key";
    case "delete_old_keys": {
      const dangerous = task.keys.filter((old) => old.kind !== "reading");
      return dangerous.length > 0 ? oldKeysTitle(dangerous) : null;
    }
  }
}

const OLD_KEY_NAMES: Record<StorageKeyKind, string> = {
  shared: "old storage key",
  main: "old main key",
  reading: "old members' key",
};

export function oldKeysTitle(keys: OldStorageKey[]): string {
  const [first, ...others] = keys;
  if (!first) return "Delete the old keys";
  return others.every((old) => old.kind === first.kind)
    ? `Delete the ${OLD_KEY_NAMES[first.kind]}${others.length > 0 ? "s" : ""}`
    : "Delete the old keys";
}

/** Whether each device has its own access to the bucket, for the admin's screens. */
export function useStoragePasses(): StoragePasses | undefined {
  return useLive(api.storagePasses, isAboutKeys);
}

/** The bucket key change under way, for the admin; null when none is due. */
export function useStorageRotation(): StorageRotation | null | undefined {
  const { session } = useWorkspace();
  const load = useCallback(
    () => (session.is_admin ? api.storageRotation() : Promise.resolve(null)),
    [session.is_admin],
  );
  return useLive(load, isAboutKeys);
}

function isAboutKeys(change: Change): boolean {
  return change.kind === "key_rotation" || change.kind === "storage";
}
