import { createContext, useContext } from "react";
import {
  api,
  type Channel,
  type LaterItem,
  type LinkedMessage,
  type Member,
  type Page,
  type Session,
  type SyncStatus,
} from "./api";
import type { SettingsTarget } from "./settings";

export type View =
  /** `thread` opens that thread beside the channel; `focus` scrolls to and highlights a message. */
  | { kind: "channel"; id: string; thread?: string; focus?: string }
  /** `at` puts the caret at that spot (an encoded Yjs relative position) and shows it. */
  | { kind: "page"; id: string; at?: number[] }
  | { kind: "inbox" }
  | { kind: "later" }
  | { kind: "files" }
  /** Drafts & sent. */
  | { kind: "drafts" };

export function viewKey(view: View): string {
  return view.kind === "channel" || view.kind === "page" ? `${view.kind}:${view.id}` : view.kind;
}

/**
 * Why this device can't write here: it only reads until the admin's app adds it, or it was removed, or the admin's
 * device turned it away (most likely removed). The core refuses writes in each case.
 */
export type WriteBlock = "reading" | "removed" | "likely_removed";

export function writeBlockOf(session: Session, status: SyncStatus | undefined): WriteBlock | null {
  if (session.is_reading_only) return "reading";
  if (status?.removed) return "removed";
  if (status?.likely_removed) return "likely_removed";
  return null;
}

type Removal = Extract<WriteBlock, "removed" | "likely_removed">;

export function isRemoval(block: WriteBlock | null): block is Removal {
  return block === "removed" || block === "likely_removed";
}

/**
 * Why this device stopped syncing: it followed its own removal, with you still in on your other devices
 * (`device_removed`), or yours, with every device (`you_removed`); or the admin's device turned it away
 * (`likely_removed`).
 */
export type DeviceRemoval = "device_removed" | "you_removed" | "likely_removed";

/** The sync status and the removal it shows, read in one load, so a reload of one can't land beside the other's last answer. */
export type SyncState = { status: SyncStatus; removal: DeviceRemoval | null };

export async function loadSyncState(): Promise<SyncState> {
  const status = await api.status();
  return { status, removal: await removalShownBy(status) };
}

async function removalShownBy(status: SyncStatus): Promise<DeviceRemoval | null> {
  if (status.removed) return (await api.isOnlyThisDeviceRemoved()) ? "device_removed" : "you_removed";
  return status.likely_removed ? "likely_removed" : null;
}

/** The still line a removed device shows where it can't `what` ("post here", "edit pages"). */
export function removedLine(block: Removal, what: string): string {
  const why = block === "removed" ? "was removed" : "may have been removed";
  return `This device ${why} from the workspace, so it can't ${what}.`;
}

export type WorkspaceContextValue = {
  session: Session;
  /** Null while this device can write here. */
  writeBlock: WriteBlock | null;
  channels: Channel[];
  pages: Page[];
  /** Everyone, former members too, with ended statuses dropped; undefined until loaded. */
  members: Member[] | undefined;
  view: View | null;
  navigate: (view: View) => void;
  /** Opens Settings, at Profile unless a section is given. */
  openSettings: (target?: SettingsTarget) => void;
  /** Opens the search palette, with `query` typed in. */
  openSearch: (query?: string) => void;
  /** Opens the dialog for setting your status. */
  openStatus: () => void;
  /** Shows everything a member shares; focus goes to `returnFocusTo` when it closes. */
  openProfile: (memberId: string, returnFocusTo?: HTMLElement | null) => void;
};

export const WorkspaceContext = createContext<WorkspaceContextValue | null>(null);

export function useWorkspace() {
  const value = useContext(WorkspaceContext);
  if (!value) throw new Error("useWorkspace must be used inside the workspace shell");
  return value;
}

/** The channel with a linked message shown in place, in its thread if it's a reply. */
export function linkedMessageView({ message, thread_root }: LinkedMessage): View {
  return { kind: "channel", id: message.channel, thread: thread_root ?? undefined, focus: message.id };
}

/** Where a saved item lives: its message, or its page. */
export function savedItemView(item: LaterItem): View | null {
  if (item.message) return linkedMessageView(item.message);
  if (item.page) return { kind: "page", id: item.page.id };
  return null;
}

export function sameView(left: View | null, right: View | null) {
  return left !== null && right !== null && viewKey(left) === viewKey(right);
}

/** Channels (in the order their sections show them) then pages, as in the sidebar. */
export function sidebarViews(channelOrder: string[], pages: Page[]): View[] {
  const ordered: View[] = channelOrder.map((id) => ({ kind: "channel", id }));
  const addPages = (parent: string | null) => {
    for (const page of pages.filter((candidate) => candidate.parent === parent)) {
      ordered.push({ kind: "page", id: page.id });
      addPages(page.id);
    }
  };
  addPages(null);
  return ordered;
}
