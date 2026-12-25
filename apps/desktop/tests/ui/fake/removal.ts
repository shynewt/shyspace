/**
 * What a removal does on this device, in the fake: a workspace the admin
 * removed it from is deleted and noted, one that only looks removed is
 * hidden until a check, and one removed under 0.1.8 or earlier is kept.
 */

import type { InvokeArgs } from "@tauri-apps/api/core";
import type { Change, RemovalNote, Session, WorkspaceItem, WorkspaceStatus } from "../../../src/lib/api";
import { requireString } from "./helpers";

/** Returned by `answer` for commands that aren't about removals. */
export const NOT_REMOVAL = Symbol("not a removal command");

export type RemovalContext = {
  session: () => Session | null;
  /** Why this device's settings, which hold the notes, can't be read, if they can't. */
  settingsFailure: () => string | null;
  /** The workspaces open on this device. */
  open: () => WorkspaceItem[];
  /** Takes the workspace off this device; the next one is selected if it was the selected one. */
  drop: (workspaceId: string) => void;
  /** Has the commands act on another open workspace than `workspaceId`, as while that one is closed. */
  selectAnother: (workspaceId: string) => void;
  /** Sends `change` as coming from `workspaceId` (null for the app itself). */
  emitFrom: (workspaceId: string | null, change: Change) => void;
  /** Reports a deletion that failed, as the core's reason. */
  emitEraseFailed: (reason: string) => void;
};

/** How a check whether this device is still in ends: the admin's device says so, or the check can't be made. */
export type CheckAnswer = "accepted" | "refused" | "unreachable";

type Lock = { likely_removed: boolean; last_failed_ms: number | null };
const CHECKING: Lock = { likely_removed: false, last_failed_ms: null };
const failedCheck = (isRefused: boolean): Lock => ({ likely_removed: isRefused, last_failed_ms: Date.now() });

export class FakeRemoval {
  private readonly context: RemovalContext;
  private notes: RemovalNote[] = [];
  private keptAfterRemoval = new Map<string, { is_only_this_device: boolean }>();
  private locks = new Map<string, Lock>();
  private beingErased = new Set<string>();
  /** Keeps a deletion waiting, as a large workspace's folder would, until `finishErase()`. */
  holdErase = false;
  private finishHeldErase: (() => void) | null = null;
  /** Makes the next deletion fail with this, as a folder that can't be written would. */
  eraseFails: string | null = null;
  /** How the next check ends; "held" waits for `finishCheck`. */
  nextCheck: CheckAnswer | "held" = "refused";
  /** Makes `reopen_workspace` fail with this, as another window holding the folder would. */
  reopenFails: string | null = null;

  constructor(context: RemovalContext) {
    this.context = context;
  }

  // ---- Acting as the admin or your other device, for tests ---------------

  /** The admin removed you: this device follows it and deletes the workspace. */
  removeMe(workspaceId = this.shownId()): void {
    this.followRemoval(workspaceId, false);
  }

  /** This device alone was removed; you're still in on your other devices. */
  removeThisDevice(workspaceId = this.shownId()): void {
    this.followRemoval(workspaceId, true);
  }

  finishErase(): void {
    if (!this.finishHeldErase) throw new Error("fake backend: no deletion is waiting");
    this.finishHeldErase();
    this.finishHeldErase = null;
  }

  /** You were removed from the shown workspace under 0.1.8 or earlier: it's kept, to read or leave. */
  keepAfterRemovingMe(): void {
    this.keptAfterRemoval.set(this.shownId(), { is_only_this_device: false });
    this.context.emitFrom(this.shownId(), { kind: "sync" });
  }

  /** The same for this device alone. */
  keepAfterRemovingThisDevice(): void {
    this.keptAfterRemoval.set(this.shownId(), { is_only_this_device: true });
    this.context.emitFrom(this.shownId(), { kind: "sync" });
  }

  /** The admin's device refuses this device and its bucket key stopped working: the workspace is hidden. */
  lock(workspaceId = this.shownId()): void {
    this.locks.set(workspaceId, failedCheck(true));
    this.announceLock(workspaceId);
  }

  /** Ends the check going on in the hidden workspace. */
  finishCheck(answer: CheckAnswer, workspaceId = this.shownId()): void {
    if (answer === "accepted") this.locks.delete(workspaceId);
    else this.locks.set(workspaceId, failedCheck(answer === "refused"));
    this.announceLock(workspaceId);
  }

  /** Notes a workspace deleted before the app started. */
  noteErased(workspaceId: string, name: string, isOnlyThisDevice: boolean): void {
    this.notes.push({ workspace_id: workspaceId, name, is_only_this_device: isOnlyThisDevice });
  }

  isLocked(workspaceId: string): boolean {
    return this.locks.has(workspaceId);
  }

  // ---- The command surface ----------------------------------------------

  answer(command: string, args: InvokeArgs | undefined): unknown {
    switch (command) {
      case "status":
        return this.status(requireString(args, "workspaceId"));
      case "try_syncing_again":
        return null;
      case "reopen_workspace":
        return this.reopen(requireString(args, "workspaceId"));
      case "removal_notes": {
        const failure = this.context.settingsFailure();
        if (failure !== null) throw new Error(failure);
        return this.notes;
      }
      case "dismiss_removal_note": {
        const id = requireString(args, "workspaceId");
        this.notes = this.notes.filter((note) => note.workspace_id !== id);
        return null;
      }
      default:
        return NOT_REMOVAL;
    }
  }

  private shownId(): string {
    const id = this.context.session()?.workspace_id;
    if (!id) throw new Error("fake backend: no workspace");
    return id;
  }

  private isOpen(workspaceId: string): boolean {
    return this.context.open().some((item) => item.workspace_id === workspaceId);
  }

  private status(workspaceId: string): WorkspaceStatus | null {
    if (!this.isOpen(workspaceId)) return null;
    const kept = this.keptAfterRemoval.get(workspaceId);
    const lock = this.locks.get(workspaceId);
    return {
      peers: 1,
      last_sync_ms: Date.now(),
      error: null,
      failing_since_ms: null,
      last_failed_ms: lock?.last_failed_ms ?? null,
      removed: kept !== undefined || this.beingErased.has(workspaceId),
      likely_removed: lock?.likely_removed ?? false,
      locked: lock !== undefined,
      needs_update: false,
      needs_update_from: [],
      signed_as_this_device: false,
      waiting_for_pass: false,
      is_only_this_device_removed: kept?.is_only_this_device ?? false,
      is_to_be_erased: this.beingErased.has(workspaceId),
    };
  }

  /** Hiding a workspace takes its counts away, so they're announced too. */
  private announceLock(workspaceId: string): void {
    this.context.emitFrom(workspaceId, { kind: "channels" });
    this.context.emitFrom(workspaceId, { kind: "sync" });
  }

  /** As in the app: the screens hear of the removal first, then the workspace goes and the list changes. */
  private followRemoval(workspaceId: string, isOnlyThisDevice: boolean): void {
    this.beingErased.add(workspaceId);
    this.context.emitFrom(workspaceId, { kind: "removed" });
    const erase = () => {
      const failure = this.eraseFails;
      this.eraseFails = null;
      const name = this.context.open().find((item) => item.workspace_id === workspaceId)?.name ?? "";
      this.notes = this.notes.filter((note) => note.workspace_id !== workspaceId);
      this.noteErased(workspaceId, name, isOnlyThisDevice);
      this.beingErased.delete(workspaceId);
      this.locks.delete(workspaceId);
      this.context.drop(workspaceId);
      if (failure !== null) this.context.emitEraseFailed(failure);
      this.context.emitFrom(null, { kind: "workspaces" });
    };
    if (this.holdErase) this.finishHeldErase = erase;
    else erase();
  }

  /** As in the app: closed, so another workspace is selected, then open again and checking. */
  private reopen(workspaceId: string): null {
    this.context.selectAnother(workspaceId);
    if (this.reopenFails !== null) {
      this.context.emitFrom(null, { kind: "workspaces" });
      throw this.reopenFails;
    }
    if (this.isLocked(workspaceId)) this.locks.set(workspaceId, CHECKING);
    this.context.emitFrom(null, { kind: "workspaces" });
    const { nextCheck } = this;
    if (nextCheck !== "held") this.finishCheck(nextCheck, workspaceId);
    return null;
  }
}
