//! Local changes: each one becomes a signed, encrypted op.

use anyhow::{Context, Result, bail, ensure};
use tracing::warn;

use super::{Profile, Workspace};
use crate::{
    crypto,
    ops::{
        EntityId, Envelope, MAX_EMOJI_CHARS, MAX_MESSAGE_CHARS, MAX_OP_BYTES, MAX_PAGE_TITLE_CHARS,
        MAX_PAGE_UPDATE_BYTES, MAX_PROFILE_NAME_CHARS, Op, OpBody, SignatureKind, VerifiedOp,
        clean_display_name, clean_emoji, clean_page_title, is_emoji_only, new_owned_id,
        normalize_channel_name, now_ms,
    },
    pages::{self, CLIENT_ID_NONCE_BYTES, Edit},
    private::{
        ids::{new_private_message_id, private_channel_of, private_kind},
        person_secrets::REMOVED,
    },
    profile::ProfileDetails,
    storage::{Applied, ItemKind, Store},
    views::{Change, Message, NotifyLevel, PageEditorSession},
};

const MAX_MENTION_SCAN: u32 = 500;

/// What a write says on a device the admin's device turned away. It stopped
/// syncing, so a change would wait unseen, and never go up if it was removed.
const LIKELY_REMOVED: &str =
    "This device may have been removed from the workspace, so it can't change anything here.";

/// Makes an op once its sequence number is known (sealed content is bound
/// to it), inside the transaction that stores it.
pub(crate) type OpMaker<'a> = Box<dyn FnOnce(&Store, u64) -> Result<MadeOp> + 'a>;

/// An op made for writing. A sealed op also says the signature its private
/// op needs, which only its maker can see.
pub(crate) struct MadeOp {
    pub op: Op,
    pub sealed_kind: Option<SignatureKind>,
}

impl From<Op> for MadeOp {
    fn from(op: Op) -> Self {
        Self {
            op,
            sealed_kind: None,
        }
    }
}

/// Our own private op didn't count on this device, so nothing was written.
#[derive(Debug)]
pub(crate) struct OwnPrivateOpDidntCount;

impl std::fmt::Display for OwnPrivateOpDidntCount {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("that isn't allowed in this channel")
    }
}

impl std::error::Error for OwnPrivateOpDidntCount {}

/// The workspace moved to a new epoch between reading who to list in an op
/// and sealing it, so nothing was written.
#[derive(Debug)]
pub(crate) struct EpochMoved;

impl std::fmt::Display for EpochMoved {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the workspace changed while this was being written; try again")
    }
}

impl std::error::Error for EpochMoved {}

impl Workspace {
    /// Why this device can't write anything here, if it can't: it only reads
    /// until it is added, or it was (or most likely was) removed.
    pub(crate) fn why_cant_write(&self) -> Option<&'static str> {
        if self.is_reading_only() {
            return Some(super::reading::READING_ONLY);
        }
        let status = self.status();
        if status.removed {
            return Some(REMOVED);
        }
        status.likely_removed.then_some(LIKELY_REMOVED)
    }

    pub(crate) fn ensure_can_write(&self) -> Result<()> {
        match self.why_cant_write() {
            Some(why) => bail!(why),
            None => Ok(()),
        }
    }

    /// Seals, stores and applies a local change, then sends it live. The
    /// bucket upload happens on the next sync pass.
    /// Content of a private channel or DM is sealed for its members.
    pub(crate) fn write(&self, op: Op) -> Result<()> {
        let private_channel = op
            .named_ids()
            .into_iter()
            .find_map(private_channel_of)
            .map(str::to_owned);
        match private_channel {
            Some(channel) => self.write_private_op(&channel, op),
            None => self.write_with(|_, _| Ok(op.into())),
        }
    }

    /// The op maker for a change to content (a message, a file): sealed for
    /// its members in a private channel or DM, where making the key for a
    /// DM may write a grant first. Owner deletes go through
    /// [`Workspace::write`].
    pub(crate) fn content_maker(&self, op: Op) -> Result<OpMaker<'static>> {
        let private_channel = op
            .named_ids()
            .into_iter()
            .find_map(private_channel_of)
            .map(str::to_owned);
        match private_channel {
            Some(channel) => self.private_content_maker(&channel, op),
            None => Ok(Box::new(move |_, _| Ok(op.into()))),
        }
    }

    /// Like [`Workspace::write`], for an op that needs its own sequence number
    /// (sealed content is bound to it).
    pub(crate) fn write_with(&self, make_op: impl FnOnce(&Store, u64) -> Result<MadeOp>) -> Result<()> {
        self.write_together(vec![Box::new(make_op)])
    }

    /// Seals, stores and applies changes that belong together, each with the
    /// next sequence number: all of them or none. They go out live only once
    /// they are all stored.
    pub(crate) fn write_together(&self, makers: Vec<OpMaker<'_>>) -> Result<()> {
        self.write_together_in(makers, None)
    }

    /// Like [`Self::write_together`], but only if the ops would be sealed in
    /// `epoch`, the one their contents were read in; otherwise [`EpochMoved`].
    pub(crate) fn write_together_in(&self, makers: Vec<OpMaker<'_>>, epoch: Option<u64>) -> Result<()> {
        self.ensure_can_write()?;
        let (envelopes, changes) = {
            let state = self.state();
            ensure!(state.mls.is_active(), REMOVED);
            ensure!(
                !state.store.is_catching_up()?,
                "this device is still reading its changes back after a restore; try again in a moment"
            );
            ensure!(
                !state.has_unsettled_epoch()?,
                "this device is still finishing a membership change; try again in a moment"
            );
            let current_epoch = state.mls.epoch()?;
            if epoch.is_some_and(|read_in| read_in != current_epoch) {
                return Err(EpochMoved.into());
            }
            let epoch = current_epoch;
            let key = state
                .store
                .epoch_key(epoch)?
                .context("missing key for the current epoch")?;
            let author = self.me();
            let context = self.apply_context();
            #[cfg(test)]
            let should_refuse_sealed = self
                .inner
                .refuse_next_sealed_write
                .swap(false, std::sync::atomic::Ordering::SeqCst);
            state.store.atomically(|store| {
                let mut envelopes = Vec::new();
                let mut changes = Vec::new();
                for make_op in makers {
                    let seq = store.next_seq(&author)?;
                    let MadeOp { op, sealed_kind } = make_op(store, seq)?;
                    #[cfg(test)]
                    ensure!(
                        !(should_refuse_sealed && matches!(op, Op::Sealed { .. })),
                        "refused on purpose"
                    );
                    if !store.is_permitted(&op, &author, epoch, &self.inner.config.admin)? {
                        bail!("only its owner or the admin can do that");
                    }
                    let is_sealed = matches!(op, Op::Sealed { .. });
                    let is_private = is_sealed || matches!(op, Op::KeyGrant { .. });
                    // Private state may still hold what a removed member's
                    // late ops did, like a key their rotation brought.
                    ensure!(
                        !is_private || !store.has_view_rebuild_pending()?,
                        "private channels wait until this device has caught up; try again in a moment"
                    );
                    let signature_kind = match sealed_kind {
                        Some(kind) => kind,
                        None => store
                            .required_signature(&op, &author, epoch)?
                            .context("a sealed op was made without the kind of what it holds")?,
                    };
                    let hybrid_number = match signature_kind {
                        SignatureKind::Ed25519 => None,
                        SignatureKind::Hybrid => Some(store.next_hybrid_number(&author)?),
                    };
                    let body = OpBody {
                        lamport: store.next_lamport()?,
                        timestamp_ms: now_ms()?,
                        op,
                    };
                    let envelope =
                        crypto::seal(&self.inner.signing_keys, &key, epoch, seq, hybrid_number, &body)?;
                    ensure!(envelope.fits_size_limit(&body.op), too_large(&body.op));
                    let verified = VerifiedOp {
                        author,
                        seq,
                        epoch,
                        hybrid_number,
                        body,
                    };
                    // Out of order when someone forked this place, or when a
                    // number of ours is missing here, its op hidden behind a
                    // forged one: then this counts everywhere else at once,
                    // and here once that op arrives.
                    let is_in_order = store.is_next_in_order(&author, seq, hybrid_number)?;
                    let mut applied = match is_in_order {
                        true => store.apply_any(&verified, context)?,
                        false => Applied::default(),
                    };
                    store.insert_applied(&envelope, hybrid_number, false)?;
                    let placed = store.place_new_op(&author, seq, hybrid_number)?;
                    ensure!(
                        !placed.has_changed_earlier,
                        "this change would change which of this device's earlier changes count"
                    );
                    if !is_in_order && placed.counts {
                        applied = store.apply_any(&verified, context)?;
                    }
                    if applied.needs_rebuild {
                        store.rebuild_views(context)?;
                    }
                    // Our own private op must count where its place does, or
                    // nobody else would see it.
                    if is_sealed && placed.counts && !store.is_private_applied(&author, seq)? {
                        return Err(anyhow::Error::new(OwnPrivateOpDidntCount));
                    }
                    changes.extend(applied.changes);
                    if applied.needs_rebuild {
                        changes.extend(store.all_view_changes()?);
                    }
                    envelopes.push(envelope);
                }
                Ok((envelopes, changes))
            })?
        };
        for change in changes {
            self.emit(change);
        }
        for envelope in envelopes {
            self.send_live(envelope);
        }
        self.inner.push_now.notify_one();
        Ok(())
    }

    /// Writes come from any thread, such as the app's main thread, which
    /// has no runtime of its own, so this starts its task on the workspace's.
    fn send_live(&self, envelope: Envelope) {
        if self.net().is_none() {
            return;
        }
        let workspace = self.clone();
        self.inner.runtime.spawn(async move {
            if let Some(net) = workspace.net()
                && let Err(error) = net.broadcast(envelope).await
            {
                warn!("live send failed, the bucket will deliver it: {error:#}");
            }
        });
    }

    pub fn create_channel(&self, name: &str) -> Result<EntityId> {
        let id = new_owned_id(&self.me());
        self.write(Op::ChannelCreate {
            id: id.clone(),
            name: normalize_channel_name(name)?,
        })?;
        Ok(id)
    }

    pub fn rename_channel(&self, channel: &str, name: &str) -> Result<()> {
        self.require_item(channel, ItemKind::Channel)?;
        self.write(Op::ChannelRename {
            id: channel.to_owned(),
            name: normalize_channel_name(name)?,
        })
    }

    /// Deletes the channel and every message in it. Owner or admin only.
    pub fn delete_channel(&self, channel: &str) -> Result<()> {
        self.require_item(channel, ItemKind::Channel)?;
        self.write(Op::Delete {
            id: channel.to_owned(),
        })
    }

    pub fn send_message(&self, channel: &str, text: &str, reply_to: Option<EntityId>) -> Result<EntityId> {
        let text = checked_message_text(text)?;
        self.require_channel_to_write_in(channel)?;
        if let Some(target) = &reply_to {
            self.ensure_can_reply_to(channel, target)?;
        }
        let id = self.new_item_id(channel);
        self.post_message(channel, &id, text, reply_to)?;
        Ok(id)
    }

    /// A reply belongs in a thread of the same channel: one to a message in
    /// no thread (its replies loop, or run too deep) would show nowhere. One
    /// to a message we don't have yet shows in the channel until it arrives,
    /// as before.
    pub(super) fn ensure_can_reply_to(&self, channel: &str, target: &str) -> Result<()> {
        let store = &self.state().store;
        if store.item_kind(target)? != Some(ItemKind::Message) {
            return Ok(());
        }
        ensure!(
            store.message_channel(target)?.as_deref() == Some(channel),
            "replies stay in the channel of the message they answer"
        );
        ensure!(
            store.thread_root(target)?.is_some(),
            "that message isn't in a thread you can reply in"
        );
        Ok(())
    }

    /// An id for something new in `channel`, owned by this member. Private
    /// channels' ids name the channel, so their content can't leave it.
    pub(crate) fn new_item_id(&self, channel: &str) -> EntityId {
        match private_kind(channel) {
            Some(_) => new_private_message_id(channel, &self.me()),
            None => new_owned_id(&self.me()),
        }
    }

    /// Writes message `id`, already checked, and clears the draft it came from.
    pub(crate) fn post_message(
        &self,
        channel: &str,
        id: &str,
        text: &str,
        reply_to: Option<EntityId>,
    ) -> Result<()> {
        self.write(Op::Message {
            id: id.to_owned(),
            channel: channel.to_owned(),
            text: text.to_owned(),
            reply_to,
        })?;
        self.after_posting(channel, id)
    }

    /// What posting message `id` means for you: you've read what came
    /// before, and the draft it came from is done. One that doesn't count
    /// here (written where someone forged a fork) shows nowhere, so its
    /// draft stays.
    pub(crate) fn after_posting(&self, channel: &str, id: &str) -> Result<()> {
        {
            let state = self.state();
            if state.store.message_channel(id)?.as_deref() != Some(channel) {
                return Ok(());
            }
            state.store.mark_read(channel, id)?;
            let draft_target = match state.store.thread_root(id)? {
                Some(root) if root != id => {
                    state.store.mark_thread_read(&root, id)?;
                    Some(root)
                }
                Some(_) => Some(channel.to_owned()),
                // In no thread: it shows nowhere, so no draft is done.
                None => None,
            };
            if let Some(target) = draft_target {
                state.store.set_draft(&target, "", now_ms()?)?;
            }
        }
        self.emit(Change::Drafts);
        Ok(())
    }

    /// Whether new replies in the thread starting at `root` alert you.
    /// Personal: overrides following threads you started or joined.
    pub fn set_following(&self, root: &str, is_following: bool) -> Result<()> {
        self.require_item(root, ItemKind::Message)?;
        self.state().store.set_following(root, is_following)?;
        self.emit_messages_of(root)
    }

    /// Moves your read position in the thread starting at `root` up to
    /// `message`. Personal, like channel read positions.
    pub fn mark_thread_read(&self, root: &str, message: &str) -> Result<()> {
        self.state().store.mark_thread_read(root, message)?;
        self.emit_messages_of(root)
    }

    fn emit_messages_of(&self, message: &str) -> Result<()> {
        let channel = self
            .thread(message)?
            .first()
            .context("no such message")?
            .channel
            .clone();
        self.emit(Change::Messages { channel });
        Ok(())
    }

    /// Your unread messages that mention you, in every channel, and marks
    /// them read: each is returned once. Looks at the latest
    /// `MAX_MENTION_SCAN` messages of each channel.
    pub fn take_unread_mentions(&self) -> Result<Vec<Message>> {
        let mut found = Vec::new();
        for channel in self.channels()? {
            if channel.unread_mentions == 0 {
                continue;
            }
            let mentioning: Vec<Message> = self
                .messages(&channel.id, None, MAX_MENTION_SCAN)?
                .into_iter()
                .filter(|message| {
                    message.mentions_me
                        && channel
                            .last_read
                            .as_ref()
                            .is_none_or(|read| read.precedes(message))
                })
                .collect();
            if let Some(last) = mentioning.last() {
                self.state().store.mark_read(&channel.id, &last.id)?;
            }
            found.extend(mentioning);
        }
        if !found.is_empty() {
            self.emit(Change::Channels);
        }
        Ok(found)
    }

    /// Which new messages in `channel` alert you. Personal, like read positions.
    pub fn set_notify_level(&self, channel: &str, level: NotifyLevel) -> Result<()> {
        self.require_item(channel, ItemKind::Channel)?;
        self.state().store.set_notify_level(channel, level)?;
        self.emit(Change::Channels);
        Ok(())
    }

    /// Moves your read position in `channel` up to `message`. Personal: kept
    /// on this device, never sent to others.
    pub fn mark_read(&self, channel: &str, message: &str) -> Result<()> {
        self.require_item(channel, ItemKind::Channel)?;
        self.state().store.mark_read(channel, message)?;
        self.emit(Change::Channels);
        Ok(())
    }

    /// Marks `channel` read up to its newest message, as "mark everything
    /// read" does for each channel. Nothing to do in an empty channel.
    pub fn mark_channel_read(&self, channel: &str) -> Result<()> {
        self.require_item(channel, ItemKind::Channel)?;
        {
            let state = self.state();
            let Some(newest) = state.store.latest_message(channel)? else {
                return Ok(());
            };
            state.store.mark_read(channel, &newest)?;
        }
        self.emit(Change::Channels);
        Ok(())
    }

    /// Replaces a message's text. Its author only.
    pub fn edit_message(&self, message: &str, text: &str) -> Result<()> {
        let text = checked_message_text(text)?;
        self.require_item(message, ItemKind::Message)?;
        self.write(Op::MessageEdit {
            id: message.to_owned(),
            text: text.to_owned(),
        })
    }

    /// Author or admin only.
    pub fn delete_message(&self, message: &str) -> Result<()> {
        self.require_item(message, ItemKind::Message)?;
        self.write(Op::Delete {
            id: message.to_owned(),
        })
    }

    pub fn react(&self, message: &str, emoji: &str, active: bool) -> Result<()> {
        ensure!(
            clean_emoji(emoji) == emoji && is_emoji_only(emoji),
            "a reaction is one emoji (up to {MAX_EMOJI_CHARS} characters)"
        );
        let reaction = Op::Reaction {
            message: message.to_owned(),
            emoji: emoji.to_owned(),
            active,
        };
        // The limit counts this device's own log, where a reaction another of
        // my devices took back is still on. At the limit, take back just the
        // one the new reaction needs, the one taken back longest ago: a
        // fresh take-back could hide a re-add this device hasn't heard of.
        let freed = match active {
            true => {
                let store = &self.state().store;
                match store.own_reactions_on(message, &self.me(), emoji)?
                    >= crate::ops::MAX_REACTIONS_PER_AUTHOR
                {
                    true => store.oldest_own_reaction_shown_off(message, &self.me())?,
                    false => None,
                }
            }
            false => None,
        };
        let Some(freed) = freed else {
            return self.write(reaction);
        };
        let take_back = Op::Reaction {
            message: message.to_owned(),
            emoji: freed,
            active: false,
        };
        self.write_together(vec![
            self.content_maker(take_back)?,
            self.content_maker(reaction)?,
        ])
    }

    pub fn create_page(&self, title: &str, parent: Option<EntityId>) -> Result<EntityId> {
        let title = checked_page_title(title)?;
        let id = new_owned_id(&self.me());
        self.write(Op::PageCreate {
            id: id.clone(),
            parent,
            title: title.to_owned(),
        })?;
        Ok(id)
    }

    pub fn rename_page(&self, page: &str, title: &str) -> Result<()> {
        let title = checked_page_title(title)?;
        self.write(Op::PageRename {
            id: page.to_owned(),
            title: title.to_owned(),
        })
    }

    /// Its sub-pages stay, moving to the top level. Owner or admin only.
    pub fn delete_page(&self, page: &str) -> Result<()> {
        self.require_item(page, ItemKind::Page)?;
        self.write(Op::Delete { id: page.to_owned() })
    }

    /// Edits and deletes name an existing item of the expected kind, so a
    /// mistaken id fails here instead of silently doing nothing.
    /// Ensures this device knows `channel`. A device waiting for its
    /// person's secrets can't know a private one yet, and is told why.
    pub(super) fn require_channel_to_write_in(&self, channel: &str) -> Result<()> {
        if private_kind(channel).is_some() {
            self.ensure_holds_person_secrets()?;
        }
        self.require_item(channel, ItemKind::Channel)
    }

    pub(crate) fn require_item(&self, id: &str, kind: ItemKind) -> Result<()> {
        let found = self.state().store.item_kind(id)?;
        if found != Some(kind) {
            bail!("no such {} here", kind.noun());
        }
        Ok(())
    }

    /// A fresh Yjs client id for one editing session of `page`, bound to
    /// this member. The editor sends the session's nonce with every update,
    /// so others can check the id is this member's.
    pub fn page_editor_session(&self, page: &str) -> PageEditorSession {
        let nonce: [u8; CLIENT_ID_NONCE_BYTES] = rand::random();
        PageEditorSession {
            client_id: pages::client_id(&self.me(), page, &nonce),
            nonce: hex::encode(nonce),
        }
    }

    /// A Yjs update from an editor session of [`Workspace::page_editor_session`].
    pub fn apply_doc_update(&self, page: &str, nonce: &str, update: Vec<u8>) -> Result<()> {
        let nonce = hex::decode(nonce)
            .context("reading the page editor's nonce")?
            .try_into()
            .map_err(|_| anyhow::anyhow!("a page editor nonce has {CLIENT_ID_NONCE_BYTES} bytes"))?;
        self.write(Op::DocUpdate {
            page: page.to_owned(),
            nonce,
            update,
        })
    }

    pub fn edit_page(&self, page: &str, edit: Edit) -> Result<()> {
        let session = self.page_editor_session(page);
        let state = self.state().store.page_state(page)?;
        let update = pages::edit(state.as_deref(), edit, session.client_id)?;
        self.apply_doc_update(page, &session.nonce, update)
    }

    pub fn set_profile(&self, profile: Profile<'_>) -> Result<()> {
        self.write(Op::Profile {
            name: checked_profile_name(profile.name)?,
            is_bot: profile.is_bot,
        })
    }

    /// Shares your profile details with everyone in the workspace,
    /// replacing what you shared before. Refused, not changed, if a field
    /// is too long or malformed.
    pub fn set_profile_details(&self, details: &ProfileDetails) -> Result<()> {
        self.write(Op::ProfileDetails {
            details: details.checked()?,
        })
    }
}

/// Your own name, refused rather than cut, so what you typed is what others see.
pub(crate) fn checked_profile_name(name: &str) -> Result<String> {
    let name = name.trim();
    ensure!(
        clean_display_name(name) == name,
        "a name has up to {MAX_PROFILE_NAME_CHARS} characters, without invisible ones"
    );
    Ok(name.to_owned())
}

pub(crate) fn checked_message_text(text: &str) -> Result<&str> {
    let text = text.trim();
    ensure!(!text.is_empty(), "message is empty");
    ensure!(
        text.chars().count() <= MAX_MESSAGE_CHARS,
        "a message has at most {MAX_MESSAGE_CHARS} characters"
    );
    Ok(text)
}

fn checked_page_title(title: &str) -> Result<&str> {
    let title = title.trim();
    ensure!(
        title.chars().count() <= MAX_PAGE_TITLE_CHARS,
        "a page title has at most {MAX_PAGE_TITLE_CHARS} characters"
    );
    ensure!(
        clean_page_title(title) == title,
        "a page title can't hold line breaks or invisible characters"
    );
    Ok(title)
}

fn too_large(op: &Op) -> String {
    match op {
        Op::DocUpdate { .. } => format!(
            "this change is too large to save (over {} MB); paste it in smaller parts",
            MAX_PAGE_UPDATE_BYTES / (1024 * 1024)
        ),
        _ => format!("this is too large to send (over {} KB)", MAX_OP_BYTES / 1024),
    }
}
