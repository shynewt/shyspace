//! One open workspace: its channels and messages, and its changes.

use std::{sync::Arc, time::Duration};

use shy_core::{
    Workspace,
    private::person_secrets::PrivateAccess,
    sync::SyncStatus,
    views::{
        AlertReceipt, Change, Channel, DeviceInfo, Inbox, LinkedMessage, Member, Message, MessageCursor,
        MessageReceipt, NoticeOutcome, NotificationsAfterSync, NotifyLevel, OnScreen, PrivateMembers, Shown,
    },
};
use tokio::{sync::broadcast::error::RecvError, task::AbortHandle};

use crate::{
    ShyError,
    runtime::{handle, run, run_blocking},
};

#[derive(uniffi::Object)]
pub struct ShyWorkspace {
    pub(crate) inner: Workspace,
}

/// Told of every change in a workspace, on one of the core's threads. It must
/// return at once (hand the change to the app's own thread or queue), or it
/// holds up the core.
#[uniffi::export(with_foreign)]
pub trait ChangeListener: Send + Sync {
    fn on_change(&self, change: Change);

    /// Told after the last change, once the workspace has closed. One opened
    /// again is a new instance with changes of its own: subscribe to it anew.
    fn on_closed(&self);
}

/// What stands in the way of syncing, for a status line. Removal has its
/// own calls, `is_removed`, `is_likely_removed` and `is_locked`.
#[derive(Debug, PartialEq, uniffi::Record)]
pub struct SyncProblems {
    /// Why the last sync failed.
    pub error: Option<String>,
    /// When syncing started failing, in this run of failed passes.
    pub failing_since_ms: Option<i64>,
    /// When the latest pass of that run failed. A run that spans minutes is
    /// a lasting problem; a single failure spans none.
    pub last_failed_ms: Option<i64>,
    /// A teammate's newer app sent something this version can't read, or
    /// the admin's newer app made a change this one can't follow.
    pub needs_update: bool,
    /// The member ids whose apps sent it, when known.
    pub needs_update_from: Vec<String>,
    /// Someone signed a change as this device that it never made. It stays
    /// for good, beside the rest.
    pub signed_as_this_device: bool,
    /// What this device sends reaches only who is online, until one of the
    /// admin's devices renews its access to the bucket.
    pub waiting_for_pass: bool,
}

impl From<SyncStatus> for SyncProblems {
    fn from(status: SyncStatus) -> Self {
        Self {
            error: status.error,
            failing_since_ms: status.failing_since_ms,
            last_failed_ms: status.last_failed_ms,
            needs_update: status.needs_update,
            needs_update_from: status.needs_update_from,
            signed_as_this_device: status.signed_as_this_device,
            waiting_for_pass: status.waiting_for_pass,
        }
    }
}

/// Changes reach the listener until this is cancelled or dropped.
#[derive(uniffi::Object)]
pub struct Subscription {
    task: AbortHandle,
}

impl ShyWorkspace {
    pub(crate) fn new(inner: Workspace) -> Arc<Self> {
        Arc::new(Self { inner })
    }
}

#[uniffi::export]
impl ShyWorkspace {
    pub fn workspace_id(&self) -> String {
        self.inner.workspace_id().to_owned()
    }

    pub fn name(&self) -> String {
        self.inner.name().to_owned()
    }

    /// Whether this workspace talks with the other members' devices: not
    /// before the app goes online, or once it's closed or removed.
    pub fn is_online(&self) -> bool {
        self.inner.is_online()
    }

    pub async fn channels(&self) -> Result<Vec<Channel>, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.channels()).await
    }

    /// The latest `limit` messages in `channel`, or with `before`, the ones
    /// just older.
    pub async fn messages(
        &self,
        channel: String,
        before: Option<MessageCursor>,
        limit: u32,
    ) -> Result<Vec<Message>, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.messages(&channel, before.as_ref(), limit)).await
    }

    /// Sends a message, or with `reply_to`, a reply in that message's thread.
    /// Returns the new message's id.
    pub async fn send_message(
        &self,
        channel: String,
        text: String,
        reply_to: Option<String>,
    ) -> Result<String, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.send_message(&channel, &text, reply_to)).await
    }

    /// What a reader sees of each of `texts` as a message's body: app links
    /// named, no markdown marks, lines and list items kept.
    pub async fn plain_texts(&self, texts: Vec<String>) -> Result<Vec<String>, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.plain_texts(&texts)).await
    }

    /// Everyone in the workspace, people once each: names for direct messages
    /// and mentions, admins and agents marked.
    pub async fn members(&self) -> Result<Vec<Member>, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.members()).await
    }

    /// Adds your `emoji` to a message, or with `active` false, takes it away.
    pub async fn react(&self, message: String, emoji: String, active: bool) -> Result<(), ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.react(&message, &emoji, active)).await
    }

    /// Replaces the text of a message of yours.
    pub async fn edit_message(&self, message: String, text: String) -> Result<(), ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.edit_message(&message, &text)).await
    }

    /// Deletes a message of yours (or anyone's, for the admin).
    pub async fn delete_message(&self, message: String) -> Result<(), ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.delete_message(&message)).await
    }

    /// Syncs once, for at most `deadline_ms`, and says whether it finished:
    /// for a background check, or after a notice asked for a sync. Then
    /// `notifications_after_sync` says what to show.
    pub async fn sync_once(&self, deadline_ms: u64) -> Result<bool, ShyError> {
        let workspace = self.inner.clone();
        run(async move { workspace.sync_once(Duration::from_millis(deadline_ms)).await }).await
    }

    /// Forgets the alerts these receipts cover: shown, or not shown on
    /// purpose (their conversation was open).
    pub async fn confirm_alerts(&self, receipts: Vec<AlertReceipt>) -> Result<(), ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.confirm_alerts(&receipts)).await
    }

    /// Forgets the alerts for these messages, and any saved later: each
    /// notification showed its message as stored, or was swiped away.
    pub async fn confirm_message_alerts(&self, receipts: Vec<MessageReceipt>) -> Result<(), ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.confirm_message_alerts(&receipts)).await
    }

    /// Judges a notice that arrived by push: show it now, drop it, or sync
    /// first and then pass it to `notifications_after_sync`.
    pub async fn receive_notice(&self, wire: Vec<u8>) -> Result<NoticeOutcome, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.receive_notice(&wire)).await
    }

    /// After any sync, whether it ran or not, in the background or while
    /// open: `waiting` are the notices that asked for it, `shown` the
    /// messages whose notifications still show, `on_screen` the channel or
    /// thread in front of the person, whose saved alerts for what it shows
    /// are confirmed rather than shown. Says which notices to show, what to do with each shown
    /// notification, and which saved alerts to show; confirm those with
    /// `confirm_alerts`.
    pub async fn notifications_after_sync(
        &self,
        waiting: Vec<Vec<u8>>,
        shown: Vec<Shown>,
        on_screen: Option<OnScreen>,
    ) -> Result<NotificationsAfterSync, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.notifications_after_sync(&waiting, &shown, on_screen.as_ref())).await
    }

    /// Starts a new registration for notices, with new keys, and returns
    /// the VAPID public key (base64url) to register with the push service.
    pub async fn begin_notice_registration(&self) -> Result<String, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.begin_notice_registration()).await
    }

    /// Keeps where the push service delivers, as it reported for the
    /// registration begun last; says whether that changed.
    pub async fn finish_notice_registration(
        &self,
        endpoint: String,
        push_key: Vec<u8>,
        push_auth: Vec<u8>,
    ) -> Result<bool, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.finish_notice_registration(&endpoint, &push_key, &push_auth)).await
    }

    /// The current registration's VAPID public key, to register again with
    /// the push service; none before a registration began.
    pub async fn notice_vapid_key(&self) -> Result<Option<String>, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.notice_vapid_key()).await
    }

    /// Makes a new notice key once this registration's week has turned;
    /// says whether it did.
    pub async fn rotate_notice_key_if_due(&self) -> Result<bool, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.rotate_notice_key_if_due()).await
    }

    /// Forgets this device's registration: notices are off here.
    pub async fn withdraw_notices(&self) -> Result<(), ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.withdraw_notices()).await
    }

    /// Whether this phone can only read here yet: linked, and waiting for
    /// the workspace to add it before it can send.
    pub fn is_reading_only(&self) -> bool {
        self.inner.is_reading_only()
    }

    /// Whether this device followed its own removal from the workspace: it
    /// syncs and changes nothing.
    pub fn is_removed(&self) -> bool {
        self.inner.status().removed
    }

    /// Whether this device followed its own removal and its copy is due to
    /// be deleted (`ShyApp::erase_removed`). One removed before versions did
    /// that keeps what it has.
    pub async fn is_to_be_erased(&self) -> Result<bool, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.is_to_be_erased()).await
    }

    /// Whether the admin's device turned this one away: most likely it was
    /// removed while away. It stopped syncing until the workspace opens again.
    pub fn is_likely_removed(&self) -> bool {
        self.inner.status().likely_removed
    }

    /// Whether to show nothing of the workspace: this device was likely
    /// removed, now or before a restart, and no sync has worked since.
    /// Nothing is deleted, as a changed storage key can look the same. A
    /// change of it comes with a `Change::Sync`.
    pub fn is_locked(&self) -> bool {
        self.inner.status().locked
    }

    /// Whether this device followed a removal that left its person in: only
    /// this device was removed, and they're still in on their others. False
    /// while it's in, and when it can't tell.
    pub async fn is_only_this_device_removed(&self) -> Result<bool, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.is_only_this_device_removed()).await
    }

    pub fn sync_problems(&self) -> SyncProblems {
        self.inner.status().into()
    }

    /// Asks for a sync pass now, as Try again after a failure does: at once,
    /// or right after the pass that's running, going online first if that
    /// failed before. Its end is a `Change::Sync`; an error says why no pass
    /// will come.
    pub async fn try_again(&self) -> Result<(), ShyError> {
        let workspace = self.inner.clone();
        run(async move { workspace.try_again().await }).await
    }

    /// Marks `channel` read up to its newest message.
    pub async fn mark_channel_read(&self, channel: String) -> Result<(), ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.mark_channel_read(&channel)).await
    }

    /// What needs your attention: mentions and followed replies, unread channels and page mentions.
    pub async fn inbox(&self) -> Result<Inbox, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.inbox()).await
    }

    /// The thread starting at `root`: its first message, then every reply.
    pub async fn thread(&self, root: String) -> Result<Vec<Message>, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.thread(&root)).await
    }

    /// The message `id`, with the first message of its thread if it's a reply; none once deleted.
    pub async fn linked_message(&self, id: String) -> Result<Option<LinkedMessage>, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.linked_message(&id)).await
    }

    /// Moves your read position in the thread starting at `root` up to `message`.
    pub async fn mark_thread_read(&self, root: String, message: String) -> Result<(), ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.mark_thread_read(&root, &message)).await
    }

    /// Moves your read position in `channel` up to `message`, on this device only.
    pub async fn mark_read(&self, channel: String, message: String) -> Result<(), ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.mark_read(&channel, &message)).await
    }

    /// Which new messages in `channel` alert you, on this device only.
    pub async fn set_notify_level(&self, channel: String, level: NotifyLevel) -> Result<(), ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.set_notify_level(&channel, level)).await
    }

    /// Whether this device has its person's secrets yet, and so its private
    /// channels and direct messages.
    pub async fn private_access(&self) -> Result<PrivateAccess, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.private_access()).await
    }

    /// Who is in a private channel you hold a key for, who owns it, and if
    /// you do, whether this device can change who's in it.
    pub async fn private_members(&self, channel: String) -> Result<PrivateMembers, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.private_members(&channel)).await
    }

    /// Your devices in this workspace, this one first, each with whether
    /// it may be removed from here and, if not, why.
    pub async fn my_devices(&self) -> Result<Vec<DeviceInfo>, ShyError> {
        let workspace = self.inner.clone();
        run_blocking(move || workspace.my_devices()).await
    }

    /// Asks the admin's app to remove one of your devices.
    pub async fn remove_my_device(&self, id: String) -> Result<(), ShyError> {
        let workspace = self.inner.clone();
        run(async move { workspace.remove_my_device(&id).await }).await
    }

    /// Asks to remove one of your devices and the devices it linked.
    pub async fn remove_my_device_and_its_links(&self, id: String) -> Result<(), ShyError> {
        let workspace = self.inner.clone();
        run(async move { workspace.remove_my_device_and_its_links(&id).await }).await
    }

    /// Tells `listener` of every change from now on, then that the workspace
    /// closed. Missed changes (the listener fell behind) arrive as one
    /// `Change::Sync`: reload everything.
    pub fn subscribe(&self, listener: Arc<dyn ChangeListener>) -> Arc<Subscription> {
        let mut changes = self.inner.subscribe();
        let task = handle().spawn(async move {
            loop {
                let change = match changes.recv().await {
                    Ok(change) => change,
                    Err(RecvError::Lagged(_)) => Change::Sync,
                    Err(RecvError::Closed) => break,
                };
                listener.on_change(change);
            }
            listener.on_closed();
        });
        Arc::new(Subscription {
            task: task.abort_handle(),
        })
    }
}

#[cfg(any(test, feature = "memory-bucket"))]
#[uniffi::export]
impl ShyWorkspace {
    /// Checks at the pace of a workspace not used lately, at least five
    /// minutes apart, from the next pass on. For tests.
    pub fn sync_in_the_background(&self) {
        self.inner.set_cadence(shy_core::sync::Cadence::Background);
    }

    /// Leaves this device as following its own removal does. For tests.
    pub fn rehearse_removal(&self) {
        self.inner.rehearse_removal();
    }

    /// Leaves this device as being turned away by the bucket and the
    /// admin's device does. For tests.
    pub fn rehearse_likely_removal(&self) {
        self.inner.rehearse_likely_removal();
    }
}

#[uniffi::export]
impl Subscription {
    pub fn cancel(&self) {
        self.task.abort();
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.task.abort();
    }
}
