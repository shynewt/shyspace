/**
 * Several workspaces on one device, in the fake: the rail's list, badges,
 * mute, the global pause, leaving, and workspaces that won't open. Every
 * workspace shares the fake's one set of channels and messages; selecting
 * one swaps the session, which is what the screens see.
 */

import type { InvokeArgs } from "@tauri-apps/api/core";
import type {
  Change,
  OpenFailure,
  Session,
  StoreVersion,
  WorkspaceBadge,
  WorkspaceItem,
  WorkspaceLook,
} from "../../../src/lib/api";
import { argument, requireString, workspaceIdFor } from "./helpers";

/** Returned by `answer` for commands that aren't about workspaces. */
export const NOT_WORKSPACES = Symbol("not a workspaces command");

export type WorkspacesContext = {
  session: () => Session | null;
  setSession: (session: Session | null) => void;
  /** Sends `change` as coming from `workspaceId` (null for the app itself). */
  emitFrom: (workspaceId: string | null, change: Change) => void;
  /** Whether `workspaceId` is hidden, since this device may have been removed: nothing of it shows. */
  isLocked: (workspaceId: string) => boolean;
  /** The shown workspace's own badge, counted from the fake's messages as the core counts it. */
  shownBadge: () => Omit<WorkspaceBadge, "workspace_id">;
};

export class FakeWorkspaces {
  private readonly context: WorkspacesContext;
  /** Workspaces besides the one the fake started in, which joins the list on first use. */
  private list: WorkspaceItem[] | null = null;
  private badges = new Map<string, Omit<WorkspaceBadge, "workspace_id">>();
  /** Workspaces marked read with "Mark all as read", in order. */
  readonly markedRead: string[] = [];
  /** Makes reading the list fail with this, as a data folder this device can't read would; opening then fails too. */
  listFails: string | null = null;
  /** Makes the next `leave_workspace` fail with this, as a folder still in use would. */
  leaveFails: string | null = null;
  /** Until when every workspace's notifications are held, as `set_notifications_paused` left it. */
  pausedUntil: number | null = null;
  private looks = new Map<string, WorkspaceLook>();
  private icons = new Map<string, number[]>();
  /** Why each workspace that didn't open the last time it was tried won't. */
  private failures = new Map<string, OpenFailure>();

  constructor(context: WorkspacesContext) {
    this.context = context;
  }

  // ---- Acting as the device, for tests ----------------------------------

  /** Another workspace on this device, joined earlier; returns its id. */
  add(name: string): string {
    const id = workspaceIdFor(name);
    this.items().push({ workspace_id: id, name, icon: null, is_live: true, is_muted: false, is_reading: false });
    this.context.emitFrom(null, { kind: "workspaces" });
    return id;
  }

  /** Another workspace on this device that won't open, for `reason`; returns its id. */
  addUnopened(name: string, reason: string, storeVersion: StoreVersion | null): string {
    const id = workspaceIdFor(name);
    this.items().push({ workspace_id: id, name, icon: null, is_live: false, is_muted: false, is_reading: false });
    this.failToOpen(id, reason, storeVersion);
    return id;
  }

  /** `workspaceId` won't open any more, for `reason`. */
  failToOpen(workspaceId: string, reason: string, storeVersion: StoreVersion | null): void {
    this.item(workspaceId);
    this.failures.set(workspaceId, { workspace_id: workspaceId, reason, store_version: storeVersion });
    this.context.emitFrom(null, { kind: "workspaces" });
  }

  /** What kept `workspaceId` from opening has passed (a lock let go): it opens the next time it's tried. */
  openAgain(workspaceId: string): void {
    this.failures.delete(workspaceId);
  }

  /** Why opening fails as a whole, as the core says it: when there are workspaces and none opens. */
  reasonNothingOpens(): string | null {
    // Reading the list fixes it, so not before a failure set it up.
    if (this.failures.size === 0) return null;
    const items = this.items();
    if (items.length === 0 || items.some((item) => !this.failures.has(item.workspace_id))) return null;
    return this.failures.get(items[0].workspace_id)?.reason ?? null;
  }

  /** The admin's app added this linking device: its workspace is a member's from now on. */
  finishReading(workspaceId: string): void {
    const found = this.items().find((item) => item.workspace_id === workspaceId);
    if (found) found.is_reading = false;
  }

  /** What `workspaceId`'s rail icon shows, as its own unread messages would make it. */
  setBadge(workspaceId: string, unread: boolean, mentions: number, attention = mentions): void {
    this.badges.set(workspaceId, { unread, mentions, attention });
    this.context.emitFrom(workspaceId, { kind: "channels" });
  }

  /** The admin of `workspaceId` chose this look, as their op arriving would set it. */
  receiveLook(workspaceId: string, look: WorkspaceLook): void {
    this.looks.set(workspaceId, look);
    this.context.emitFrom(workspaceId, { kind: "workspace_look" });
  }

  /** The admin of `workspaceId` set its icon (empty for the letter), as their op arriving would. */
  receiveIcon(workspaceId: string, image: number[]): void {
    this.setIcon(workspaceId, image);
  }

  /** Whether the core would hold back a notification from `workspaceId`. */
  isSilenced(workspaceId: string): boolean {
    const isPaused = this.pausedUntil !== null && this.pausedUntil > Date.now();
    const isMuted = Boolean(this.items().find((item) => item.workspace_id === workspaceId)?.is_muted);
    return isPaused || isMuted || this.context.isLocked(workspaceId);
  }

  /** The workspaces open on this device. */
  open(): WorkspaceItem[] {
    return this.items().filter((item) => !this.failures.has(item.workspace_id));
  }

  /** Takes a workspace off this device; the next open one is selected if it was the selected one. */
  drop(id: string): void {
    this.items().splice(this.items().indexOf(this.item(id)), 1);
    this.badges.delete(id);
    this.failures.delete(id);
    if (this.context.session()?.workspace_id !== id) return;
    if (this.open().length > 0) this.selectAnother(id);
    else this.context.setSession(null);
  }

  /** Has the commands act on another open workspace than `id`, if there is one. */
  selectAnother(id: string): void {
    const other = this.open().find((item) => item.workspace_id !== id);
    if (other) this.select(other.workspace_id);
  }

  // ---- The command surface ----------------------------------------------

  answer(command: string, args: InvokeArgs | undefined): unknown {
    switch (command) {
      case "workspaces":
        if (this.listFails) throw new Error(this.listFails);
        return this.items();
      case "open_failures":
        return [...this.failures.values()];
      case "workspace_badges":
        return this.items().map((item) => ({
          workspace_id: item.workspace_id,
          ...this.badgeOf(item.workspace_id),
        }));
      case "select_workspace":
        return this.select(requireString(args, "workspaceId"));
      case "move_workspace":
        return this.move(requireString(args, "workspaceId"), Number(argument(args, "position")));
      case "leave_workspace":
        return this.leave(requireString(args, "workspaceId"));
      case "set_workspace_muted":
        this.item(requireString(args, "workspaceId")).is_muted = argument(args, "muted") === true;
        this.context.emitFrom(null, { kind: "workspaces" });
        return null;
      case "mark_workspace_read": {
        const id = requireString(args, "workspaceId");
        this.markedRead.push(id);
        this.badges.set(id, { unread: false, mentions: 0, attention: 0 });
        this.context.emitFrom(id, { kind: "channels" });
        return null;
      }
      case "set_notifications_paused": {
        const until = argument(args, "untilMs");
        this.pausedUntil = typeof until === "number" ? until : null;
        return null;
      }
      case "notifications_paused":
        return this.pausedUntil;
      case "workspace_look":
        return this.looks.get(this.shownId()) ?? { theme: null, accent: null };
      case "set_workspace_look": {
        this.requireAdmin();
        const look = { theme: lookName(argument(args, "theme")), accent: lookName(argument(args, "accent")) };
        this.looks.set(this.shownId(), look);
        this.context.emitFrom(this.shownId(), { kind: "workspace_look" });
        return null;
      }
      case "workspace_icon":
        return new Uint8Array(this.icons.get(requireString(args, "workspaceId")) ?? []).buffer;
      case "set_workspace_icon": {
        this.requireAdmin();
        const image = argument(args, "image");
        if (!Array.isArray(image)) throw new Error("fake backend: set_workspace_icon takes bytes");
        this.setIcon(this.shownId(), image);
        return null;
      }
      default:
        return NOT_WORKSPACES;
    }
  }

  private badgeOf(id: string): Omit<WorkspaceBadge, "workspace_id"> {
    const none = { unread: false, mentions: 0, attention: 0 };
    if (this.context.isLocked(id)) return none;
    return id === this.context.session()?.workspace_id ? this.context.shownBadge() : (this.badges.get(id) ?? none);
  }

  private shownId(): string {
    const id = this.context.session()?.workspace_id;
    if (!id) throw new Error("fake backend: no workspace");
    return id;
  }

  private requireAdmin(): void {
    if (!this.context.session()?.is_admin)
      throw new Error("only the workspace admin can change the workspace's icon and look");
  }

  private setIcon(workspaceId: string, image: number[]): void {
    if (image.length === 0) this.icons.delete(workspaceId);
    else this.icons.set(workspaceId, image);
    this.item(workspaceId).icon = image.length === 0 ? null : `icon-${Math.random().toString(16).slice(2)}`;
    this.context.emitFrom(workspaceId, { kind: "workspaces" });
  }

  private items(): WorkspaceItem[] {
    if (this.list) return this.list;
    const session = this.context.session();
    this.list = session
      ? [
          {
            workspace_id: session.workspace_id,
            name: session.workspace_name,
            icon: null,
            is_live: true,
            is_muted: false,
            is_reading: session.is_reading_only,
          },
        ]
      : [];
    return this.list;
  }

  private item(id: string): WorkspaceItem {
    const found = this.items().find((item) => item.workspace_id === id);
    if (!found) throw new Error(`fake backend: no workspace ${id}`);
    return found;
  }

  private select(id: string): Session {
    const chosen = this.item(id);
    const failure = this.failures.get(id);
    if (failure) {
      // As in the core: opening it was tried again, and still failed.
      this.context.emitFrom(null, { kind: "workspaces" });
      throw new Error(failure.reason);
    }
    const current = this.context.session();
    if (!current) throw new Error("fake backend: no workspace");
    const session = {
      ...current,
      workspace_id: chosen.workspace_id,
      workspace_name: chosen.name,
      is_locked: this.context.isLocked(id),
    };
    this.context.setSession(session);
    this.context.emitFrom(null, { kind: "workspaces" });
    return session;
  }

  private move(id: string, position: number): null {
    const items = this.items();
    const moved = this.item(id);
    items.splice(items.indexOf(moved), 1);
    items.splice(position, 0, moved);
    this.context.emitFrom(null, { kind: "workspaces" });
    return null;
  }

  /** As in the core: gone for good, and the next one is shown if the shown one went. */
  private leave(id: string): Session | null {
    if (this.leaveFails !== null) {
      const message = this.leaveFails;
      this.leaveFails = null;
      this.context.emitFrom(null, { kind: "workspaces" });
      throw new Error(message);
    }
    this.drop(id);
    this.context.emitFrom(null, { kind: "workspaces" });
    return this.context.session();
  }
}

/** As in the core: a theme or accent name is a-z, 1 to 24 letters, or null for none. */
function lookName(value: unknown): string | null {
  if (value === null || value === undefined) return null;
  if (typeof value !== "string" || !/^[a-z]{1,24}$/.test(value))
    throw new Error(`not a theme or accent name: ${String(value)}`);
  return value;
}
