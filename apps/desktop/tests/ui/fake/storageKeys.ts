/**
 * The bucket's keys and each device's own access to it, mirroring `passes/turning_on.rs`, `key_rotation.rs` and
 * `storage_moves.rs` in `crates/shy-core/src/workspace`.
 */
import type { InvokeArgs } from "@tauri-apps/api/core";
import type {
  DeviceMove,
  OldKeyCheck,
  OldKeyState,
  OldStorageKey,
  PassStage,
  StorageKey,
  StorageKeyKind,
  StoragePasses,
  StorageProvider,
  StorageRotation,
} from "../../../src/lib/api";
import { argument } from "./helpers";

export const NOT_STORAGE_KEYS = Symbol("not a storage key command");

/** The fake bucket refuses this secret, like a provider rejecting bad keys. */
const REJECTED_SECRET = "wrong-secret";
/** A members' key made with too many permissions: the fake bucket lets this one write. */
const WRITING_SECRET = "read-write-secret";

const REFUSED_KEYS = "the bucket refused these keys: 403 Forbidden: The request signature we calculated does not match";

type Context = {
  isAdmin: () => boolean;
  isOnR2: () => boolean;
  /** The key everyone shares, or the members' key. */
  keyInSettings: () => string;
  /** Every current device but this one, with the person it belongs to. */
  otherDevices: () => { device: string; member: string }[];
  /** Puts another key in the settings. */
  putInSettings: (keyId: string) => void;
  onChange: () => void;
};

/** What the core says about a key the bucket refuses; null when all is well. */
export function problemWithKey(key: StorageKey): string | null {
  return key.secret_access_key === REJECTED_SECRET ? REFUSED_KEYS : null;
}

/** What the core says about a pair of keys the bucket doesn't take for what they are for; null when all is well. */
export function problemWithKeys(main: StorageKey, reading: StorageKey): string | null {
  if (main.access_key_id === reading.access_key_id) {
    return "both keys are the same one: make a second key that can only read";
  }
  const refusal = problemWithKey(main) ?? problemWithKey(reading);
  if (refusal) return refusal;
  if (reading.secret_access_key === WRITING_SECRET) {
    return "the members' key can also write; make one with “Object Read only” permission";
  }
  return null;
}

export class FakeStorageKeys {
  private stage: PassStage = "off";
  private mainKeyId: string | null = null;
  private readingKeyId = "";
  /** The keys a removed device had. */
  private exposed = new Set<string>();
  private oldKeys: OldStorageKey[] = [];
  private oldKey: OldKeyState = "not_checked";
  /** The devices using the newest keys. */
  private moved = new Set<string>();
  readonly context: Context;

  /** The provider the core tells from the endpoint. */
  provider: StorageProvider = "r2";
  /** What `check_old_key_deleted` finds next. */
  nextCheck: OldKeyCheck = "dead";

  constructor(context: Context) {
    this.context = context;
  }

  // ---- Test controls ----

  /** A workspace that has had each device's own access from its first day. */
  startOn(mainKeyId: string): void {
    this.stage = "on";
    this.mainKeyId = mainKeyId;
  }

  isOn(): boolean {
    return this.stage === "on";
  }

  /** One more of `member`'s devices uses the newest keys. Nothing announces it: its head in the bucket says so. */
  deviceMoves(member: string): void {
    const next = this.context
      .otherDevices()
      .find((device) => device.member === member && !this.moved.has(device.device));
    if (!next) throw new Error(`fake backend: every device of ${member} has moved`);
    this.moved.add(next.device);
  }

  /** The admin removed a device of their own, which had every key. */
  loseDeviceWithMainKey(): void {
    if (this.mainKeyId) this.exposed.add(this.mainKeyId);
    this.exposeSharedKey();
  }

  /** A removed device had the key in the settings, which only matters if it writes. */
  exposeSharedKey(): void {
    if (this.stage !== "on") this.exposed.add(this.context.keyInSettings());
    this.oldKey = "not_checked";
    this.context.onChange();
  }

  /** The admin saved another key as the one in the settings. */
  replaceKeyInSettings(keyId: string): void {
    const current = this.context.keyInSettings();
    this.context.putInSettings(keyId);
    if (current !== keyId) this.retire(current, this.kindInSettings());
  }

  // ---- Commands ----

  answer(command: string, args: InvokeArgs | undefined): unknown {
    switch (command) {
      case "storage_passes":
        return this.passes();
      case "storage_moves":
        return this.moves();
      case "start_using_passes":
        this.start(argument(args, "main") as StorageKey, argument(args, "reading") as StorageKey);
        return null;
      case "finish_moving_to_passes":
        this.finish();
        return null;
      case "stop_moving_to_passes":
        this.stop();
        return null;
      case "replace_main_key":
        this.replaceMainKey(argument(args, "key") as StorageKey);
        return null;
      case "storage_rotation":
        if (!this.context.isAdmin()) throw new Error("only the admin can see the storage key change");
        return this.rotation();
      case "check_old_key_deleted":
        return this.check();
      case "cancel_storage_rotation":
        this.exposed.clear();
        this.oldKeys = [];
        this.context.onChange();
        return null;
      default:
        return NOT_STORAGE_KEYS;
    }
  }

  private passes(): StoragePasses {
    return { stage: this.stage, is_possible: this.context.isOnR2(), main_key_id: this.mainKeyId };
  }

  moves(): DeviceMove[] {
    const isWaitingForNewKey = this.stage !== "moving_over" && this.isKeyInUseExposed();
    const moves = this.context
      .otherDevices()
      .map((device) => ({ ...device, has_moved: !isWaitingForNewKey && this.moved.has(device.device) }));
    if (this.stage === "moving_over" && moves.every((move) => move.has_moved)) queueMicrotask(() => this.finish());
    return moves;
  }

  private start(main: StorageKey, reading: StorageKey): void {
    const problem = problemWithKeys(main, reading);
    if (problem) throw problem;
    const shared = this.context.keyInSettings();
    if ([main, reading].some((key) => key.access_key_id === shared)) {
      throw `every member has the key ${shared} already; make two new ones`;
    }
    this.stage = "moving_over";
    this.mainKeyId = main.access_key_id;
    this.readingKeyId = reading.access_key_id;
    this.moved.clear();
    this.context.onChange();
  }

  private finish(): void {
    if (this.stage !== "moving_over") return;
    const shared = this.context.keyInSettings();
    this.context.putInSettings(this.readingKeyId);
    this.retire(shared, "shared");
    this.stage = "on";
    this.context.onChange();
  }

  private stop(): void {
    if (this.mainKeyId && this.exposed.has(this.mainKeyId)) this.retire(this.mainKeyId, "main");
    this.stage = "off";
    this.mainKeyId = null;
    this.context.onChange();
  }

  private replaceMainKey(key: StorageKey): void {
    const refusal = problemWithKey(key);
    if (refusal) throw refusal;
    if (key.access_key_id === this.mainKeyId) throw "this is the main key in use already";
    const old = this.mainKeyId;
    this.mainKeyId = key.access_key_id;
    if (old) this.retire(old, "main");
  }

  private retire(keyId: string, kind: StorageKeyKind): void {
    this.oldKeys.push({ kind, access_key_id: keyId });
    this.oldKey = "not_checked";
    this.moved.clear();
    this.context.onChange();
  }

  private kindInSettings(): StorageKeyKind {
    return this.stage === "on" ? "reading" : "shared";
  }

  private isKeyInUseExposed(): boolean {
    return this.exposed.has(this.context.keyInSettings()) || this.exposed.has(this.mainKeyId ?? "");
  }

  private rotation(): StorageRotation | null {
    if (this.oldKeys.length === 0 && !this.isKeyInUseExposed()) return null;
    const lastOld = this.oldKeys.at(-1);
    const isMainExposed = this.exposed.has(this.mainKeyId ?? "");
    const key = !this.isKeyInUseExposed() && lastOld ? lastOld.kind : this.kindInSettings();
    return {
      provider: this.provider,
      key: isMainExposed ? "main" : key,
      has_new_key: !this.isKeyInUseExposed(),
      old_keys: this.oldKeys,
      old_key: this.oldKey,
    };
  }

  private check(): OldKeyCheck {
    if (this.oldKeys.length === 0) throw new Error("save the new bucket key first");
    if (this.nextCheck === "dead") this.oldKeys = [];
    this.oldKey = this.nextCheck === "dead" ? "not_checked" : this.nextCheck;
    this.context.onChange();
    return this.nextCheck;
  }
}
