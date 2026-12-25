import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { appLink } from "./appLinks";
import { reportError } from "./toast";
import type { RestartOutcome } from "./updateFlow";

export type Session = {
  workspace_id: string;
  workspace_name: string;
  me: string;
  is_admin: boolean;
  /** A new device's workspace that only reads until the admin's app adds it. */
  is_reading_only: boolean;
  /** One of a person's devices other than their first. */
  is_linked_device: boolean;
  /** Hidden, since this device may have been removed. */
  is_locked: boolean;
};
/** What a device runs on, as the device that linked it knows. */
export type Platform = "Linux" | "MacOs" | "Windows" | "Android" | "Ios";
/**
 * Where the open link code stands, on the device you use (Rust `PendingLink`): waiting for a new device, the
 * numbers to pick from (the one it shows among two decoys), or one of its two endings, which are states rather
 * than errors so no dead code stays on screen.
 */
export type PendingLink =
  | { kind: "waiting" }
  | { kind: "check"; choices: [string, string, string]; platform: Platform }
  | { kind: "refused"; message: string }
  | { kind: "ran_out" };
/** On the new device: the number to tap on the other device, or null if the person was quicker. */
export type LinkCheck = { code: string | null };
/** Where a link picked up after a restart stands before its hand-over (Rust `CheckAfterRestart`). */
export type CheckAfterRestart =
  | { kind: "code"; code: string }
  | { kind: "confirmed" }
  | { kind: "not_yet" }
  | { kind: "unreachable" };

/** A confirmed new device: its id, or, with `is_finishing`, kept and sent on by the next sync. */
export type ConfirmedLink = { device: string | null; is_finishing: boolean };

/** One of your own devices, for Settings › Devices. */
export type DeviceInfo = {
  id: string;
  is_this_device: boolean;
  /** Your first device, whose key is your id. */
  is_first_device: boolean;
  /** Known on the device that linked it. */
  platform: Platform | null;
  /** When this device learned of the link; null for your first device. */
  linked_ms: number | null;
  is_active_now: boolean;
  /** Heard from this run, or its newest message. */
  last_active_ms: number | null;
  /** No op from it and not heard this run: "No activity seen yet". */
  has_no_activity_seen: boolean;
  /** You asked to remove it; the admin's app hasn't yet. */
  is_removing: boolean;
  /** Confirmed on one of your devices, not added yet ("Linking…"); removing it stops the link. */
  is_linking: boolean;
  /** What removing it with the devices it linked would also take (ids). */
  linked_devices: string[];
  /** Whether this device may ask to remove it now; if not, `why_not_removable` says why. */
  may_remove: boolean;
  why_not_removable: string | null;
};
/** Something that happened to one of your own devices, for your own screens. */
export type DeviceNotice = {
  device: string;
  kind: "linked" | "removed";
  platform: Platform | null;
  at_ms: number;
  is_seen: boolean;
};
/** A workspace on this device, in the order the rail shows them. */
export type WorkspaceItem = {
  workspace_id: string;
  name: string;
  /** The workspace's picture; null shows its generated letter tile. */
  icon: string | null;
  /** Beyond the first few, a workspace checks the bucket less often (messages still arrive at once). */
  is_live: boolean;
  /** Muted on this device: no notifications from it. */
  is_muted: boolean;
  /** A linked device's workspace it only reads until the admin's app adds it: it can't be moved or left, only its link stopped. */
  is_reading: boolean;
};
/** The theme and accent an admin chose as the workspace's default; null for none. Names the app doesn't know mean none. */
export type WorkspaceLook = {
  theme: string | null;
  accent: string | null;
};
/** What a workspace's rail icon shows: the same counts as its sidebar. */
/** The version of shyspace that made a workspace's store, when that is why it won't open. */
export type StoreVersion = "older" | "newer" | "different";
/** A workspace on this device that didn't open the last time it was tried. */
export type OpenFailure = {
  workspace_id: string;
  reason: string;
  /** Null for a reason that can pass, such as a lock or storage out of reach: only then can trying again help. */
  store_version: StoreVersion | null;
};
export type WorkspaceBadge = {
  workspace_id: string;
  unread: boolean;
  mentions: number;
  /** What needs you, as the window's badge counts it: Inbox outside DMs, unread unmuted DMs, due reminders. */
  attention: number;
};

/** The workspace the app shows; changes from the others aren't passed on. */
let selectedWorkspaceId: string | null = null;

function rememberSelected<T extends Session | null>(session: T): T {
  selectedWorkspaceId = session?.workspace_id ?? null;
  return session;
}
export type NotifyLevel = "all" | "mentions" | "nothing";
export type ChannelKind = "public" | "private" | "dm" | "notes";
/**
 * Who is in a private channel (member ids, earliest added first), and who owns it. `invited` are
 * members who haven't shown yet that they can read it: they never opened it, or never got its key.
 */
export type PrivateMembers = {
  members: string[];
  invited: string[];
  owner: string | null;
  is_owner: boolean;
  /** Whether this device can change who's in it now, and if not, why; null unless you own it. */
  management: Management | null;
};
export type Management =
  | { kind: "here" }
  /** This device was removed from the workspace. */
  | { kind: "removed" }
  | { kind: "awaiting_secrets" }
  /** Your person asked to remove this device. */
  | { kind: "being_removed" }
  /** Another of your devices manages it; `device` is its id. */
  | { kind: "elsewhere"; device: string }
  /** The managing device was removed from the workspace, so none can. */
  | { kind: "device_removed" };
export type Channel = {
  id: string;
  kind: ChannelKind;
  /** "" for a DM; show its members instead. */
  name: string;
  /** A DM's members other than you (member ids). */
  dm_members: string[];
  /** False once you left or were removed from a private channel. */
  is_member: boolean;
  /** You're in this private channel, but its owner started a newer key your device never got. */
  is_missing_key: boolean;
  can_delete: boolean;
  unread: number;
  unread_mentions: number;
  last_read: MessageCursor | null;
  notify: NotifyLevel;
};
export type Reaction = { emoji: string; count: number; mine: boolean };
export type Message = {
  id: string;
  channel: string;
  /** The person who wrote it. */
  author: string;
  /** The device that wrote it: with `lamport`, its place in the channel's order. */
  device: string;
  author_name: string;
  author_is_bot: boolean;
  text: string;
  reply_to: string | null;
  created_ms: number;
  lamport: number;
  is_edited: boolean;
  can_edit: boolean;
  can_delete: boolean;
  mentions_me: boolean;
  saved: SavedMark | null;
  reply_count: number;
  last_reply_ms: number | null;
  recent_reply_authors: string[];
  last_reply_author: string | null;
  last_reply_preview: string | null;
  is_following: boolean;
  unread_replies: number;
  reactions: Reaction[];
  /** Files shared with it, in the order they were sent. */
  files: FileInfo[];
};
/** A selection in a page as Yjs relative positions (`Y.encodeRelativePosition`), so it stays put as text moves. */
export type CursorSelection = { anchor: number[]; head: number[] };
/** Another member's cursor on a page: none while they aren't in its text. */
export type PageCursor = { member: string; selection: CursorSelection | null; idle_ms: number };
/** Who else is on a page, and their cursors. */
export type PagePresence = { viewers: string[]; cursors: PageCursor[] };

/** A shared file. Its bytes come through `api.fileBytes`; show it by what they are, never by its name or type. */
export type FileInfo = {
  id: string;
  /** The channel, DM or page it was shared in. */
  place: string;
  /** Null for a page's file. */
  message: string | null;
  author: string;
  name: string;
  /** As the sender's system named it; only a hint. */
  media_type: string;
  size: number;
  created_ms: number;
  can_delete: boolean;
  /** Whether you may rename it (you shared it). */
  can_rename: boolean;
};
/** A file picked, dropped or pasted, waiting to be sent; the token is all the app can send. */
export type StagedFile = { token: string; name: string; size: number; media_type: string };
export type InboxItem = {
  message: Message;
  channel_name: string;
  thread_root: string | null;
  reason: "mention" | "thread_reply";
};
export type SectionSort = "name" | "recent";
export type SidebarSection = {
  id: string;
  name: string;
  sort: SectionSort;
  is_collapsed: boolean;
  is_builtin: boolean;
  channels: string[];
};
export type LaterItem = {
  id: string;
  saved_ms: number;
  remind_ms: number | null;
  is_done: boolean;
  message: LinkedMessage | null;
  page: Page | null;
};
export type Draft = {
  target: string;
  channel: string;
  text: string;
  updated_ms: number;
  /** Set when this is an unsaved edit of one of your messages, kept for the conversation in `target`. */
  editing: EditDraft | null;
};
/** The message an unsaved edit changes; `is_deleted` once it was deleted, its edit's text still kept. */
export type EditDraft = { message: string; is_deleted: boolean };
export type SavedMark = { remind_ms: number | null; is_done: boolean };
export type LinkedMessage = { message: Message; thread_root: string | null };
/** A mention of you in a page, the latest from its author there. */
export type PageMention = {
  page: string;
  page_title: string;
  author: string;
  /** The page's line at the mention now, as plain text. */
  preview: string;
  /** Where the mention is, as an encoded Yjs relative position. */
  position: number[];
  mentioned_ms: number;
};
export type Inbox = {
  /** The newest unread mentions of you and new replies in threads you follow. */
  attention: InboxItem[];
  /** How many there are in all. */
  attention_count: number;
  channels: Channel[];
  /** The newest unread mentions of you in pages. */
  page_mentions: PageMention[];
  /** How many there are in all, as the workspace badge counts them. */
  page_mention_count: number;
};
export type MessageCursor = { lamport: number; device: string };
export type Page = {
  id: string;
  parent: string | null;
  title: string;
  updated_ms: number;
  can_delete: boolean;
  is_saved: boolean;
};
/** One editing session's Yjs client id, bound to this member; `nonce` goes back with each of its updates. */
export type PageEditorSession = { client_id: number; nonce: string };
export type PresenceState = "online" | "away" | "unreachable";
export type MemberStatus = { emoji: string; text: string; until_ms: number | null; alerts: NotifyLevel };
/** One working interval in their time zone. `days`: bit 0 is Monday, bit 6 Sunday. An end not after the start crosses midnight. */
export type WorkingHours = { days: number; start_minute: number; end_minute: number };
/** What a member shares about themselves; an empty string is unset. */
export type ProfileDetails = {
  title: string;
  pronouns: string;
  bio: string;
  email: string;
  phone: string;
  website: string;
  location: string;
  time_zone: string;
  working_hours: WorkingHours | null;
};
export type Member = {
  id: string;
  name: string;
  is_bot: boolean;
  is_admin: boolean;
  active: boolean;
  status: MemberStatus | null;
  presence: PresenceState;
  details: ProfileDetails;
  /** Their picture's id, if they shared one; it changes with the picture. */
  picture: string | null;
  /** The code compared when they joined ("1234 5678 …"); it tells apart members who share a name. */
  safety_code: string;
};
export type SearchHit = {
  kind: "message" | "page";
  id: string;
  title: string;
  snippet: string;
  channel: string | null;
  thread_root: string | null;
  /** Who wrote a message; a page has no single author. */
  author: string | null;
  /** When a message was sent, or a page last changed. */
  time_ms: number;
};
export type InviteState = "open" | "requested" | "accepted" | "rejected" | "revoked" | "expired";
export type Invite = {
  token: string;
  label: string;
  created_ms: number;
  expires_ms: number;
  state: InviteState;
  requester_id: string | null;
  requester_name: string | null;
  requester_is_bot: boolean;
  requester_safety_code: string | null;
};
export type StorageSettings = {
  /** Every object in the bucket sits under this prefix, so bucket rules name it. */
  workspace_id: string;
  endpoint: string;
  bucket: string;
  region: string;
  access_key_id: string;
  /** Bytes in the admin's last recovery snapshot; null for members and before the admin made a kit. */
  recovery_snapshot_bytes: number | null;
  /** The largest recovery snapshot restore reads, in bytes. Past it, the kit can't restore the workspace. */
  recovery_snapshot_limit: number;
};
/**
 * Whether the bucket keeps deleted or overwritten data. "locked": deletes are refused, safe even from someone
 * with the keys. "versioned": accidents can be undone, but someone with the keys could delete old versions.
 * "unknown": never checked, or the last check failed. "old_versions_unreadable": versions are kept, but the key may
 * not read old ones, so whether they hold the data can't be checked.
 */
export type StorageProtection = "locked" | "versioned" | "unprotected" | "unknown" | "old_versions_unreadable";
export type ProtectionCheck = { state: StorageProtection; checked_ms: number | null };
/** The storage provider, told from the bucket's endpoint. */
export type StorageProvider = "scaleway" | "r2" | "b2" | "s3" | "other";
/** A device other than the admin's, the person it belongs to, and whether it uses the newest keys yet (a hint only). */
export type DeviceMove = { device: string; member: string; has_moved: boolean };
/** What the last check of the old key found, while it isn't proved dead. */
export type OldKeyState = "not_checked" | "still_works" | "unknown";
/** What checking the old key found: `dead` once every replaced key is refused. */
export type OldKeyCheck = "dead" | "still_works" | "unknown";
/**
 * Which of a bucket's keys. "shared": the one key everyone reads and writes with. "main": gives each device its own
 * access; only the admin's devices have it. "reading": only reads; everyone has it, beside their own access.
 */
export type StorageKeyKind = "shared" | "main" | "reading";
/** A key that was replaced, named as the provider does. */
export type OldStorageKey = { kind: StorageKeyKind; access_key_id: string };
/** A change of bucket key under way, after a member was removed or a key replaced. Admin only. */
export type StorageRotation = {
  provider: StorageProvider;
  /** The key to change, or once that's done, the one still to delete. */
  key: StorageKeyKind;
  /** The key in use is one no removed member had. */
  has_new_key: boolean;
  /** The replaced keys still to delete at the provider, the oldest first. */
  old_keys: OldStorageKey[];
  old_key: OldKeyState;
};
/** "off": everyone shares one key. "moving_over": the shared key still writes for devices without their own access yet. */
export type PassStage = "off" | "moving_over" | "on";
/** Whether each device has its own access to the bucket, for the admin. */
export type StoragePasses = {
  stage: PassStage;
  /** The bucket is at a provider where shyspace can give each device its own access. */
  is_possible: boolean;
  main_key_id: string | null;
};
export type SyncStatus = {
  peers: number;
  last_sync_ms: number | null;
  error: string | null;
  /** When the current run of failed passes began; null once one succeeds. */
  failing_since_ms: number | null;
  /** When the latest pass of that run failed. How long the run spans tells a lasting problem from a blip. */
  last_failed_ms: number | null;
  removed: boolean;
  /** The admin's device refused this device as not a member and its bucket key stopped working; it stopped syncing until it opens again. */
  likely_removed: boolean;
  /** It may have been removed, so nothing of the workspace shows until a check finds it still in. It lasts across restarts. */
  locked: boolean;
  needs_update: boolean;
  /** Member ids of the teammates whose apps sent what this version can't read. */
  needs_update_from: string[];
  /** Someone signed a change as this device that it never made. It stays for good, beside the rest of the status. */
  signed_as_this_device: boolean;
  /** This device has nothing to write to storage with yet: what it sends reaches only who is online, until the admin's app hands it access. */
  waiting_for_pass: boolean;
};
/** A workspace's sync status, with what a removal this device followed means for its copy. */
export type WorkspaceStatus = SyncStatus & {
  /** The removal left the person in on their other devices. */
  is_only_this_device_removed: boolean;
  /** The copy here is due to be deleted. */
  is_to_be_erased: boolean;
};
/** A workspace deleted from this device after a removal, kept until the person has read so. */
export type RemovalNote = {
  workspace_id: string;
  name: string;
  /** The person is still in on their other devices. */
  is_only_this_device: boolean;
};
export type BucketConfig = {
  endpoint: string;
  region: string;
  bucket: string;
  access_key_id: string;
  secret_access_key: string;
};
/** A key made at the storage provider. */
export type StorageKey = { access_key_id: string; secret_access_key: string };

export type Change =
  | {
      kind: "alert";
      channel: string;
      channel_name: string;
      message: string;
      author: string;
      author_name: string;
      preview: string;
    }
  /** Someone mentioned you in a page just now, and your status allows alerts. */
  | {
      kind: "page_alert";
      page: string;
      page_title: string;
      author: string;
      author_name: string;
      preview: string;
      position: number[];
    }
  /** Unread mentions of you in pages changed. */
  | { kind: "page_mentions" }
  | { kind: "channels" }
  | { kind: "drafts" }
  /** This reading workspace closed: its device was added, or its link ended. Let go of it. */
  | { kind: "reading_closed" }
  | { kind: "later" }
  | { kind: "messages"; channel: string }
  | { kind: "pages" }
  | { kind: "doc"; page: string; update: number[] }
  | { kind: "page_reset"; page: string }
  | { kind: "page_files"; page: string }
  /** Who is on the page, or where their cursors are, changed. */
  | { kind: "page_presence"; page: string }
  | { kind: "members" }
  | { kind: "invites" }
  | { kind: "storage" }
  | { kind: "storage_protection" }
  /** The bucket key rotation (`storage_rotation`) changed. */
  | { kind: "key_rotation" }
  /** The workspaces on this device changed: added, left, moved, selected, renamed or given an icon, or run live or not. */
  | { kind: "workspaces" }
  /** The shown workspace's default theme or accent changed. */
  | { kind: "workspace_look" }
  /** How far this device's upload into `channel` has got, in bytes of the files. */
  | { kind: "upload"; channel: string; sent: number; total: number }
  | { kind: "sync" }
  | { kind: "removed" }
  /** Who is in `channel`'s huddle changed. */
  | { kind: "huddle"; channel: string }
  /** Something about this device's own huddle changed. */
  | { kind: "my_huddle" }
  /** Someone started a huddle in a DM you're in; raised once, and only if the DM may alert you. */
  | { kind: "huddle_started"; channel: string; member: string; member_name: string }
  /** An incoming huddle started ringing on this device; exactly one `huddle_ring_stopped` follows. */
  | { kind: "huddle_ringing"; channel: string; member: string; member_name: string }
  /** The ring for an incoming huddle stopped: answered, declined, the caller left, or nobody answered in time. */
  | { kind: "huddle_ring_stopped"; channel: string }
  /** Someone in this device's huddle started or stopped speaking; your own member id for your voice. */
  | { kind: "huddle_speaking"; member: string; speaking: boolean }
  /** The microphones and speakers offered, or the choice among them, changed. */
  | { kind: "huddle_devices" }
  /** Whether huddles play join and leave sounds on this device changed. */
  | { kind: "huddle_sounds" };

/** How the app shows itself outside its window on this device, and on which system. */
export type AppIcon = {
  platform: string;
  /** A menu bar item on macOS (Linux and Windows always have a tray icon). */
  is_in_menu_bar: boolean;
  /** The unread count on the Dock or taskbar icon. */
  shows_unread_count: boolean;
  /** The tray icon as a one-colour planet instead of the app icon (Linux, Windows). */
  is_tray_monochrome: boolean;
};
/** Whether the system lets shyspace notify; only macOS ever says anything but "allowed". */
export type NotificationPermission = "not_asked" | "allowed" | "denied";
/** What was done with a desktop notification, waiting to be carried out: a click, or a button (macOS). */
export type AlertAction =
  /** No workspace means the one shown. */
  | { action: "open"; workspace_id: string | null; target: AlertTarget }
  | { action: "reply"; workspace_id: string; message: string; text: string }
  | { action: "mark_read"; workspace_id: string; target: AlertTarget }
  /** A reply that waited too long: kept as a draft, never sent. */
  | { action: "keep_as_draft"; workspace_id: string; message: string; text: string };
/** Who can be mentioned in a workspace, for a reply typed outside the composer. */
export type PeopleIn = { me: string; members: Member[] };

/** What a desktop notification is: only message and page-mention alerts offer buttons (on macOS). */
export type AlertKind = "message" | "page_mention" | "huddle" | "reminder" | "notice";

/** What a click on a desktop notification opens. */
export type AlertTarget =
  | { kind: "message" | "channel"; id: string }
  /** A spot in a page, as an encoded Yjs relative position. */
  | { kind: "page"; id: string; position: number[] };

/** Who is in a channel's huddle; you first when you're in it. */
export type Huddle = { channel: string; participants: HuddleParticipant[]; is_full: boolean };
export type HuddleParticipant = {
  member: string;
  camera: boolean;
  screen: boolean;
  is_me: boolean;
  /** Their app can't exchange audio with yours; one of you must update. */
  needs_update: boolean;
};
/** `joining` lasts only while joining runs; each peer's `link` shows the real wait. */
export type HuddlePhase = "joining" | "in";
/** `relayed` works, but may sound worse than `direct`. */
export type HuddleLink = "connecting" | "direct" | "relayed" | "reconnecting";
/** `off` means muted, with the microphone really closed; `silent` is open but delivering exact silence. */
export type MicState = "off" | "opening" | "live" | "permission_denied" | "silent" | "lost";
export type OutputState = "playing" | "bluetooth_call_mode" | "lost";
export type HuddlePeer = { member: string; link: HuddleLink; speaking: boolean };
/** Your huddle, in whichever workspace on this device holds it (one at a time). */
export type MyHuddle = {
  workspace_id: string;
  channel: string;
  /** "#general", or a DM's people joined by ", ": enough to name it while another workspace is shown. */
  channel_name: string;
  phase: HuddlePhase;
  muted: boolean;
  mic: MicState;
  output: OutputState;
  peers: HuddlePeer[];
};
/** The incoming huddle ringing on this device. */
export type IncomingHuddle = { workspace_id: string; channel: string; member: string; member_name: string };
export type AudioDevice = {
  id: string;
  name: string;
  is_default: boolean;
  /** Using its microphone drops it to call quality. */
  is_bluetooth: boolean;
};
/** `chosen` is null for the system's default, which is also what a chosen device that's gone shows as. */
export type AudioDevices = { inputs: AudioDevice[]; outputs: AudioDevice[]; chosen: AudioDeviceChoice };
/** null means the system's default. */
export type AudioDeviceChoice = { input: string | null; output: string | null };

export type CloudflarePlace = "eu" | "anywhere";
/** What a Cloudflare setup does, in order. */
export type CloudflareStep =
  | "limit_code"
  | "make_storage"
  | "make_keys"
  | "protect_messages"
  | "create_workspace"
  | "delete_code";
export type CloudflareResult = { session: Session; is_code_deleted: boolean };

function rememberSetUp(result: CloudflareResult): CloudflareResult {
  rememberSelected(result.session);
  return result;
}

export const api = {
  session: () => invoke<Session | null>("session").then(rememberSelected),
  /** With `reading`, the key in `bucket` is the main one and `reading` the one members get. */
  createWorkspace: (workspaceName: string, name: string, bucket: BucketConfig, reading: StorageKey | null) =>
    invoke<Session>("create_workspace", { workspaceName, name, bucket, reading }).then(rememberSelected),
  joinWorkspace: (invite: string, name: string) =>
    invoke<Session>("join_workspace", { invite, name }).then(rememberSelected),
  /**
   * Makes the storage at Cloudflare with a code made there, and the workspace on it. After a failure,
   * `continueCloudflareSetup` goes on where it stopped and `cancelCloudflareSetup` removes what it made.
   */
  startCloudflareSetup: (code: string, place: CloudflarePlace, workspaceName: string, name: string) =>
    invoke<CloudflareResult>("start_cloudflare_setup", { code, place, workspaceName, name }).then(rememberSetUp),
  continueCloudflareSetup: () => invoke<CloudflareResult>("continue_cloudflare_setup").then(rememberSetUp),
  /** Whether the code is gone too. */
  cancelCloudflareSetup: () => invoke<boolean>("cancel_cloudflare_setup"),
  /** Stops a join still waiting for the admin; `joinWorkspace` then fails. */
  cancelJoin: () => invoke<void>("cancel_join"),
  /** Shows how many things need you in the window title, the taskbar and the tray. */
  setAttentionCount: (count: number) => invoke<void>("set_attention_count", { count }),
  restoreWorkspace: (kit: string) => invoke<Session>("restore_workspace", { kit }).then(rememberSelected),
  workspaces: () => invoke<WorkspaceItem[]>("workspaces"),
  openFailures: () => invoke<OpenFailure[]>("open_failures"),
  /** Shows another workspace; every other command then acts on it. */
  selectWorkspace: (workspaceId: string) => invoke<Session>("select_workspace", { workspaceId }).then(rememberSelected),
  moveWorkspace: (workspaceId: string, position: number) => invoke<void>("move_workspace", { workspaceId, position }),
  /** Deletes the workspace from this device for good; resolves to what to show next, if any. */
  leaveWorkspace: (workspaceId: string) =>
    invoke<Session | null>("leave_workspace", { workspaceId }).then(rememberSelected),
  workspaceBadges: () => invoke<WorkspaceBadge[]>("workspace_badges"),
  setWorkspaceMuted: (workspaceId: string, muted: boolean) =>
    invoke<void>("set_workspace_muted", { workspaceId, muted }),
  markWorkspaceRead: (workspaceId: string) => invoke<void>("mark_workspace_read", { workspaceId }),
  workspaceLook: () => invoke<WorkspaceLook>("workspace_look"),
  /** Admin only; null clears a default. */
  setWorkspaceLook: (theme: string | null, accent: string | null) =>
    invoke<void>("set_workspace_look", { theme, accent }),
  /** Empty if it has none. */
  workspaceIcon: async (workspaceId: string) =>
    new Uint8Array(await invoke<ArrayBuffer>("workspace_icon", { workspaceId })),
  /** Admin only: an already cropped PNG, JPEG or WebP; null goes back to the letter. */
  setWorkspaceIcon: (image: Uint8Array | null) =>
    invoke<void>("set_workspace_icon", { image: image ? Array.from(image) : [] }),
  /** Holds every workspace's notifications until then; null lets them show again. */
  setNotificationsPaused: (untilMs: number | null) => invoke<void>("set_notifications_paused", { untilMs }),
  notificationsPaused: () => invoke<number | null>("notifications_paused"),
  /** Whether the system opens shyspace at login on this device, as it says now. */
  openAtLogin: () => invoke<boolean>("open_at_login"),
  setOpenAtLogin: (isOn: boolean) => invoke<void>("set_open_at_login", { isOn }),
  appIcon: () => invoke<AppIcon>("app_icon"),
  setInMenuBar: (isShown: boolean) => invoke<void>("set_in_menu_bar", { isShown }),
  setShowsUnreadCount: (isShown: boolean) => invoke<void>("set_shows_unread_count", { isShown }),
  setTrayMonochrome: (isMonochrome: boolean) => invoke<void>("set_tray_monochrome", { isMonochrome }),
  /** With `reading`, the key in `bucket` is the main one and `reading` the one members get. */
  testBucket: (bucket: BucketConfig, reading: StorageKey | null) => invoke<void>("test_bucket", { bucket, reading }),
  storageSettings: () => invoke<StorageSettings>("storage_settings"),
  /** The last check's result, without asking the bucket. */
  storageProtection: () => invoke<ProtectionCheck>("storage_protection"),
  /** Checks the bucket now (takes a few seconds). */
  checkStorageProtection: () => invoke<ProtectionCheck>("check_storage_protection"),
  /** Resolves to the admin's new recovery kit, if they have one. */
  updateStorage: (region: string, accessKeyId: string, secretAccessKey: string) =>
    invoke<void>("update_storage", { region, accessKeyId, secretAccessKey }),
  /** The bucket key change under way, or null when none is due. Admin only. */
  storageRotation: () => invoke<StorageRotation | null>("storage_rotation"),
  /** Tries the old keys; `dead` ends the change unless the key in use is a removed member's too. */
  checkOldKeyDeleted: () => invoke<OldKeyCheck>("check_old_key_deleted"),
  /** Ends the change without proving the old key dead, and forgets which keys were compromised. */
  cancelStorageRotation: () => invoke<void>("cancel_storage_rotation"),
  storagePasses: () => invoke<StoragePasses>("storage_passes"),
  /** Who uses the newest keys. Admin only; asks the bucket about each device. */
  storageMoves: () => invoke<DeviceMove[]>("storage_moves"),
  /** Tries both keys, then hands every device its own access. */
  startUsingPasses: (main: StorageKey, reading: StorageKey) => invoke<void>("start_using_passes", { main, reading }),
  /** Doesn't wait for the devices that haven't moved. */
  finishMovingToPasses: () => invoke<void>("finish_moving_to_passes"),
  /** Goes back to the shared key. */
  stopMovingToPasses: () => invoke<void>("stop_moving_to_passes"),
  replaceMainKey: (key: StorageKey) => invoke<void>("replace_main_key", { key }),
  safetyCode: (invite: string) => invoke<string>("safety_code", { invite }),
  /** Makes the code a new device of yours links with; refuses with the reason when linking can't work now. */
  createLinkCode: () => invoke<string>("create_link_code"),
  /** Where the open code stands: polled while it shows. */
  pendingLink: () => invoke<PendingLink>("pending_link"),
  /** Links the device whose number was picked; any other pick ends the link. */
  confirmLink: (picked: string) => invoke<ConfirmedLink>("confirm_link", { picked }),
  /** "None of these", or closing the dialog: the new device is told the link stopped. */
  cancelLink: () => invoke<void>("cancel_link"),
  myDevices: () => invoke<DeviceInfo[]>("my_devices"),
  removeMyDevice: (id: string) => invoke<void>("remove_my_device", { id }),
  removeMyDeviceAndItsLinks: (id: string) => invoke<void>("remove_my_device_and_its_links", { id }),
  /** Another member's devices, for the admin, with which may be removed. */
  memberDevices: (memberId: string) => invoke<DeviceInfo[]>("member_devices", { memberId }),
  /** The admin removes one of a member's devices at once. */
  removeMemberDevice: (id: string) => invoke<void>("remove_member_device", { id }),
  removeMemberDeviceAndItsLinks: (id: string) => invoke<void>("remove_member_device_and_its_links", { id }),
  deviceNotices: () => invoke<DeviceNotice[]>("device_notices"),
  /** The notices in one open workspace, shown or not. */
  workspaceDeviceNotices: (workspaceId: string) => invoke<DeviceNotice[]>("workspace_device_notices", { workspaceId }),
  markDeviceNoticesSeen: () => invoke<void>("mark_device_notices_seen"),
  /** Whether pasted text is a usable link code, or why not, without contacting anything. */
  readLinkCode: (code: string) => invoke<void>("read_link_code", { code }),
  /** On the new device: starts linking, and waits for the number to show. */
  beginDeviceLink: (code: string) => invoke<LinkCheck>("begin_device_link", { code }),
  /** On the new device: waits for what the other device hands over, then shows the workspace for reading. */
  waitForDeviceLinkHandover: () => invoke<Session>("wait_for_device_link_handover").then(rememberSelected),
  /** Stops linking this device, for good: what it was handed is wiped. */
  stopDeviceLink: () => invoke<void>("stop_device_link"),
  /** A link a restart interrupted before its hand-over, to show again; go on with `waitForDeviceLinkHandover`. */
  waitingDeviceLink: () => invoke<CheckAfterRestart | null>("waiting_device_link"),
  /** Asks again where a link picked up after a restart stands. */
  recheckDeviceLink: () => invoke<CheckAfterRestart>("recheck_device_link"),
  /** Why this device's last link ended without it being added, once; null if it didn't. */
  /** The clipboard's text, for a Paste button. */
  clipboardText: () => invoke<string>("clipboard_text"),
  takeEndedDeviceLink: () => invoke<string | null>("take_ended_device_link"),
  recoveryKit: () => invoke<string>("recovery_kit"),
  /** The admin's kit as it is after the storage keys it holds changed; null if they never made one. */
  updatedRecoveryKit: () => invoke<string | null>("updated_recovery_kit"),
  channels: () => invoke<Channel[]>("channels"),
  createChannel: (name: string) => invoke<string>("create_channel", { name }),
  createPrivateChannel: (name: string, members: string[]) =>
    invoke<string>("create_private_channel", { name, members }),
  /** The DM with exactly these members and you; opening it again finds the same one. */
  openDm: (members: string[]) => invoke<string>("open_dm", { members }),
  /** Your notes to yourself, made the first time. */
  openNotes: () => invoke<string>("open_notes"),
  privateMembers: (channel: string) => invoke<PrivateMembers>("private_members", { channel }),
  addToPrivateChannel: (channel: string, member: string) => invoke<void>("add_to_private_channel", { channel, member }),
  removeFromPrivateChannel: (channel: string, member: string) =>
    invoke<void>("remove_from_private_channel", { channel, member }),
  handOverPrivateChannel: (channel: string, member: string) =>
    invoke<void>("hand_over_private_channel", { channel, member }),
  leavePrivateChannel: (channel: string) => invoke<void>("leave_private_channel", { channel }),
  rotatePrivateChannelKey: (channel: string) => invoke<void>("rotate_private_channel_key", { channel }),
  renameChannel: (channel: string, name: string) => invoke<void>("rename_channel", { channel, name }),
  deleteChannel: (channel: string) => invoke<void>("delete_channel", { channel }),
  markRead: (channel: string, message: string) => invoke<void>("mark_read", { channel, message }),
  markChannelRead: (channel: string) => invoke<void>("mark_channel_read", { channel }),
  thread: (root: string) => invoke<Message[]>("thread", { root }),
  inbox: () => invoke<Inbox>("inbox"),
  drafts: () => invoke<Draft[]>("drafts"),
  /** Your own messages, newest first; `text` narrows them, `before` pages back from the oldest shown. */
  sentMessages: (text: string, before: MessageCursor | null, limit: number) =>
    invoke<LinkedMessage[]>("sent_messages", { text, before, limit }),
  later: () => invoke<LaterItem[]>("later"),
  sidebarSections: () => invoke<SidebarSection[]>("sidebar_sections"),
  createSection: (name: string) => invoke<string>("create_section", { name }),
  renameSection: (section: string, name: string) => invoke<void>("rename_section", { section, name }),
  deleteSection: (section: string) => invoke<void>("delete_section", { section }),
  setSectionSort: (section: string, sort: SectionSort) => invoke<void>("set_section_sort", { section, sort }),
  setSectionCollapsed: (section: string, collapsed: boolean) =>
    invoke<void>("set_section_collapsed", { section, collapsed }),
  moveChannel: (channel: string, section: string | null) => invoke<void>("move_channel", { channel, section }),
  saveForLater: (item: string, remindMs: number | null) => invoke<void>("save_for_later", { item, remindMs }),
  removeFromLater: (item: string) => invoke<void>("remove_from_later", { item }),
  markLaterDone: (item: string, done: boolean) => invoke<void>("mark_later_done", { item, done }),
  /** Due reminders from every workspace on this device, each marked fired. */
  takeDueReminders: () => invoke<{ workspace_id: string; item: LaterItem }[]>("take_due_reminders"),
  /** When the next reminder comes due, in any workspace. */
  nextReminderMs: () => invoke<number | null>("next_reminder_ms"),
  setDraft: (target: string, text: string) => invoke<void>("set_draft", { target, text }),
  /** Keeps an unsaved edit of your `message`, made in `conversation`; blank text removes it. */
  setEditDraft: (conversation: string, message: string, text: string) =>
    invoke<void>("set_edit_draft", { conversation, message, text }),
  /** Moves a deleted message's unsaved edit into `conversation`'s draft, after any draft there. */
  keepEditOfDeletedMessage: (conversation: string, message: string) =>
    invoke<void>("keep_edit_of_deleted_message", { conversation, message }),
  linkedMessage: (id: string) => invoke<LinkedMessage | null>("linked_message", { id }),
  markAllRead: () => invoke<void>("mark_all_read"),
  markPageMentionsRead: (page: string) => invoke<void>("mark_page_mentions_read", { page }),
  setFollowing: (root: string, following: boolean) => invoke<void>("set_following", { root, following }),
  markThreadRead: (root: string, message: string) => invoke<void>("mark_thread_read", { root, message }),
  setNotifyLevel: (channel: string, level: NotifyLevel) => invoke<void>("set_notify_level", { channel, level }),
  /** A desktop notification; a click on it opens `target` (taken back through `takeAlertActions`). */
  /** `picture` is PNG bytes shown with the notification, named for the member it shows. */
  showAlert: (
    kind: AlertKind,
    workspaceId: string,
    title: string,
    body: string,
    target: AlertTarget | null,
    picture: { member: string; png: number[] } | null,
  ) => invoke<void>("show_alert", { alert: { kind, workspace_id: workspaceId, title, body, target, picture } }),
  /** Says a reply typed in a notification is lost, even where alerts are muted or paused. */
  sayReplyLost: (workspaceId: string, body: string) => invoke<void>("say_reply_lost", { workspaceId, body }),
  notificationPermission: () => invoke<NotificationPermission>("notification_permission"),
  /** Shows the system's prompt if it was never answered; resolves to the answer. */
  requestNotificationPermission: () => invoke<NotificationPermission>("request_notification_permission"),
  openNotificationSettings: () => invoke<void>("open_notification_settings"),
  /** The notification buttons used whose workspace is open; each is returned once. */
  takeAlertActions: () => invoke<AlertAction[]>("take_alert_actions"),
  peopleIn: (workspaceId: string) => invoke<PeopleIn>("people_in", { workspaceId }),
  /** Sends `text` (mentions already written) where the alerted message is: its thread, or its channel. */
  replyToAlert: (workspaceId: string, message: string, text: string) =>
    invoke<void>("reply_to_alert", { workspaceId, message, text }),
  /** Keeps an unsent reply as a draft there, and says so in a notification. */
  keepUnsentReply: (workspaceId: string, message: string, text: string) =>
    invoke<void>("keep_unsent_reply", { workspaceId, message, text }),
  markAlertRead: (workspaceId: string, target: AlertTarget) => invoke<void>("mark_alert_read", { workspaceId, target }),
  messages: (channel: string, before: MessageCursor | null = null, limit = 100) =>
    invoke<Message[]>("messages", { channel, before, limit }),
  sendMessage: (channel: string, text: string, replyTo: string | null) =>
    invoke<string>("send_message", { channel, text, replyTo }),
  editMessage: (message: string, text: string) => invoke<void>("edit_message", { message, text }),
  deleteMessage: (message: string) => invoke<void>("delete_message", { message }),
  react: (message: string, emoji: string, active: boolean) => invoke<void>("react", { message, emoji, active }),
  pages: () => invoke<Page[]>("pages"),
  createPage: (title: string, parent: string | null) => invoke<string>("create_page", { title, parent }),
  renamePage: (page: string, title: string) => invoke<void>("rename_page", { page, title }),
  deletePage: (page: string) => invoke<void>("delete_page", { page }),
  pageState: async (page: string) => new Uint8Array(await invoke<ArrayBuffer>("page_state", { page })),
  pageEditorSession: (page: string) => invoke<PageEditorSession>("page_editor_session", { page }),
  applyDocUpdate: (page: string, nonce: string, update: Uint8Array) =>
    invoke<void>("apply_doc_update", { page, nonce, update: Array.from(update) }),
  members: () => invoke<Member[]>("members"),
  setProfile: (name: string) => invoke<void>("set_profile", { name }),
  setProfileDetails: (details: ProfileDetails) => invoke<void>("set_profile_details", { details }),
  setStatus: (emoji: string, text: string, untilMs: number | null, alerts: NotifyLevel) =>
    invoke<void>("set_status", { emoji, text, untilMs, alerts }),
  clearStatus: () => invoke<void>("clear_status"),
  setAway: (away: boolean) => invoke<void>("set_away", { away }),
  appearOffline: () => invoke<boolean>("appear_offline"),
  setAppearOffline: (offline: boolean) => invoke<void>("set_appear_offline", { offline }),
  removeMember: (member: string) => invoke<void>("remove_member", { member }),
  invites: () => invoke<Invite[]>("invites"),
  createInvite: (label: string) => invoke<string>("create_invite", { label }),
  approveInvite: (token: string) => invoke<void>("approve_invite", { token }),
  rejectInvite: (token: string) => invoke<void>("reject_invite", { token }),
  revokeInvite: (token: string) => invoke<void>("revoke_invite", { token }),
  search: (query: string) => invoke<SearchHit[]>("search", { query }),
  /** Opens the system's file picker; resolves to what was picked (nothing if cancelled). */
  pickFiles: () => invoke<StagedFile[]>("pick_files"),
  /** The file crosses the bridge as raw bytes, framed by `framePastedFile`. */
  stagePastedFile: async (file: File) =>
    invoke<StagedFile>(
      "stage_pasted_file",
      framePastedFile(file.name, file.type, new Uint8Array(await file.arrayBuffer())),
    ),
  /** The system clipboard's image: width and height (little-endian u32 each), then RGBA pixels. */
  clipboardImage: async () => new Uint8Array(await invoke<ArrayBuffer>("clipboard_image")),
  unstageFile: (token: string) => invoke<void>("unstage_file", { token }),
  /** A staged image's bytes, for its thumbnail; refused for anything over the inline image limit. */
  stagedFileBytes: async (token: string) => new Uint8Array(await invoke<ArrayBuffer>("staged_file_bytes", { token })),
  /** Uploads the staged files, then sends one message carrying them; `text` may be empty. */
  sendFiles: (channel: string, text: string, replyTo: string | null, tokens: string[]) =>
    invoke<string>("send_files", { channel, text, replyTo, tokens }),
  fileBytes: async (file: string) => new Uint8Array(await invoke<ArrayBuffer>("file_bytes", { file })),
  /** Asks where to save it, then saves; false if cancelled. */
  saveFile: (file: string) => invoke<boolean>("save_file", { file }),
  deleteFile: (file: string) => invoke<void>("delete_file", { file }),
  renameFile: (file: string, name: string) => invoke<void>("rename_file", { file, name }),
  files: () => invoke<FileInfo[]>("files"),
  /** Uploads a staged file into a page; resolves to its id, for the page's text to link. */
  sharePageFile: (page: string, token: string) => invoke<string>("share_page_file", { page, token }),
  pageFiles: (page: string) => invoke<FileInfo[]>("page_files", { page }),
  /** Starts hearing who is on the page and where their cursors are; with `share`, they hear you too. */
  joinPage: (page: string, share: boolean) => invoke<void>("join_page", { page, share }),
  leavePage: (page: string) => invoke<void>("leave_page", { page }),
  /** Your selection on a page you joined sharing, or null when you're not in its text. */
  moveCursor: (page: string, selection: CursorSelection | null) => invoke<void>("move_cursor", { page, selection }),
  pagePresence: (page: string) => invoke<PagePresence>("page_presence", { page }),
  /** A page's own file only; any other is refused, so page text can't pull one in by id. */
  pageFileBytes: async (page: string, file: string) =>
    new Uint8Array(await invoke<ArrayBuffer>("page_file_bytes", { page, file })),
  /** Asks where to save one of a page's files, then saves; false if cancelled. */
  savePageFile: (page: string, file: string) => invoke<boolean>("save_page_file", { page, file }),
  /** Empty if they have none. */
  profilePicture: async (member: string) => new Uint8Array(await invoke<ArrayBuffer>("profile_picture", { member })),
  /** An already cropped PNG, JPEG or WebP; null removes yours. */
  setProfilePicture: (image: Uint8Array | null) =>
    invoke<void>("set_profile_picture", { image: image ? Array.from(image) : [] }),
  /** Null while that workspace isn't open, as while it closes to be deleted or to open again. */
  /** Asks for a sync pass now; its end is a "sync" change. Fails with why no pass will come. */
  trySyncingAgain: () => invoke<void>("try_syncing_again"),
  status: (workspaceId: string) => invoke<WorkspaceStatus | null>("status", { workspaceId }),
  /** Opens a workspace again, which checks whether this device is still in; doesn't select it. */
  reopenWorkspace: (workspaceId: string) => invoke<void>("reopen_workspace", { workspaceId }),
  removalNotes: () => invoke<RemovalNote[]>("removal_notes"),
  dismissRemovalNote: (workspaceId: string) => invoke<void>("dismiss_removal_note", { workspaceId }),
  huddle: (channel: string) => invoke<Huddle>("huddle", { channel }),
  myHuddle: () => invoke<MyHuddle | null>("my_huddle"),
  /** Leaves any other huddle first. */
  joinHuddle: (channel: string, muted: boolean) => invoke<void>("join_huddle", { channel, muted }),
  leaveHuddle: () => invoke<void>("leave_huddle"),
  /** Stops the ring for an incoming huddle without joining it. */
  declineHuddle: (workspaceId: string) => invoke<void>("decline_huddle", { workspaceId }),
  /** The version downloaded and ready to install, or null while there's nothing newer. */
  appVersion: getVersion,
  checkForUpdate: () => invoke<string | null>("check_for_update"),
  /** Installs the ready update and restarts into it, after uploading unsent changes; refused during a huddle. */
  restartToUpdate: () => invoke<RestartOutcome>("restart_to_update"),
  /** The incoming huddle ringing now, if any. */
  huddleRinging: () => invoke<IncomingHuddle | null>("huddle_ringing"),
  setHuddleMuted: (muted: boolean) => invoke<void>("set_huddle_muted", { muted }),
  huddleDevices: () => invoke<AudioDevices>("huddle_devices"),
  setHuddleDevices: (choice: AudioDeviceChoice) => invoke<void>("set_huddle_devices", { choice }),
  /** Whether huddles play join and leave sounds on this device. */
  huddleSounds: () => invoke<boolean>("huddle_sounds"),
  setHuddleSounds: (isOn: boolean) => invoke<void>("set_huddle_sounds", { isOn }),
};

/**
 * A pasted file as one byte string: its name and media type, each as a
 * 2-byte big-endian length and UTF-8, then the file's bytes. Must match
 * `unframe_pasted_file` in src-tauri/src/files.rs.
 */
export function framePastedFile(name: string, mediaType: string, bytes: Uint8Array): Uint8Array {
  const encoder = new TextEncoder();
  const parts = [encoder.encode(name.slice(0, 1000)), encoder.encode(mediaType.slice(0, 200))];
  const framed = new Uint8Array(parts.reduce((sum, part) => sum + 2 + part.length, 0) + bytes.length);
  let offset = 0;
  for (const part of parts) {
    framed[offset] = part.length >> 8;
    framed[offset + 1] = part.length & 0xff;
    framed.set(part, offset + 2);
    offset += 2 + part.length;
  }
  framed.set(bytes, offset);
  return framed;
}

type ChangeListener = (change: Change) => void;
const listeners = new Set<ChangeListener>();
let isListening = false;
/** Listeners for every workspace's changes, each told which workspace it came from. */
const everyWorkspaceListeners = new Set<(workspaceId: string | null, change: Change) => void>();

function listenOnce() {
  if (isListening) return;
  isListening = true;
  listen<{ workspace_id: string | null; change: Change }>("change", (event) => {
    const { workspace_id: workspaceId, change } = event.payload;
    for (const notify of everyWorkspaceListeners) notify(workspaceId, change);
    if (workspaceId !== null && workspaceId !== selectedWorkspaceId) return;
    for (const notify of listeners) notify(change);
  }).catch(reportError);
}

/** One native subscription, fanned out to every component that cares. Only the shown workspace's changes, and the app's own. */
export function onChange(listener: ChangeListener): () => void {
  listenOnce();
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Changes from every workspace on this device, for what spans them: the rail's badges and notifications. */
export function onAnyWorkspaceChange(listener: (workspaceId: string | null, change: Change) => void): () => void {
  listenOnce();
  everyWorkspaceListeners.add(listener);
  return () => everyWorkspaceListeners.delete(listener);
}

/** The workspace the app shows, as the last session said. */
export function shownWorkspaceId(): string | null {
  return selectedWorkspaceId;
}

/** Files dropped on the window, already staged; and whether files are being dragged over it. */
/** A point in the window, in page pixels. */
export type DropPoint = { x: number; y: number };
/** Files dropped on the window, staged, and where: null when the window couldn't say. */
export type FilesDropped = { files: StagedFile[]; position: DropPoint | null };

export function onFilesDropped(listener: (drop: FilesDropped) => void): () => void {
  return subscribe<FilesDropped>("files-dropped", listener);
}
/** Where files are being dragged over the window; null once the drag leaves or drops. */
export function onFileDrag(listener: (position: DropPoint | null) => void): () => void {
  return subscribe<DropPoint | null>("file-drag", listener);
}

/** Linking this device ended without it being added, after its workspace opened for reading. */
/** This device's link ended without it being added: `takeEndedDeviceLink` says why. */
export function onLinkEnded(listener: () => void): () => void {
  return subscribe<null>("link-ended", () => listener());
}

/** The step a Cloudflare setup is on. */
export function onCloudflareStep(listener: (step: CloudflareStep) => void): () => void {
  return subscribe<CloudflareStep>("cloudflare-step", listener);
}

/** A workspace this device was removed from couldn't be deleted, and why; the next start tries again. */
export function onEraseFailed(listener: (reason: string) => void): () => void {
  return subscribe<string>("erase-failed", listener);
}

function subscribe<T>(event: string, listener: (payload: T) => void): () => void {
  let isActive = true;
  let stop: (() => void) | null = null;
  listen<T>(event, (received) => {
    if (isActive) listener(received.payload);
  })
    .then((unlisten) => {
      if (isActive) stop = unlisten;
      else unlisten();
    })
    .catch(reportError);
  return () => {
    isActive = false;
    stop?.();
  };
}

export const messageLink = (workspaceId: string, id: string) => appLink(workspaceId, "message", id);
export const pageLink = (workspaceId: string, id: string) => appLink(workspaceId, "page", id);
