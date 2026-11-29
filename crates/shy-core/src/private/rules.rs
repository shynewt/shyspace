//! The rules of private channels and DMs: which opened private ops count,
//! which must wait for something still missing, and which never will.
//!
//! Owner ops form a tree per channel, and the chosen chain through it is
//! the same on every device (`owner_tree.rs`); their rules live in
//! `owner_log.rs`, over the facts of a branch.
//! Everything else is judged by who belonged when, which only ever shrinks as removals and
//! leaves arrive; content that turns out not to count is undone by a rebuild.

use anyhow::Result;
use iroh::PublicKey;

use super::{
    crypto::commitment,
    ids::{PrivateKind, is_message_in, private_kind},
    ops::{PrivateBody, PrivateOp},
    owner_log::Verdict,
};
use crate::{
    ops::{Op, VerifiedOp, is_owned_by},
    storage::{Store, StoredKey},
};

/// Why a leave (or join) sealed with a lost key doesn't count; its author's
/// device writes a leave again under a chain key.
pub(super) const LOST_KEY_MEMBERSHIP: &str = "sealed with a key from a branch that lost";

impl Store {
    /// Whether `body`, opened from `verified` with `key`, may apply now.
    pub(crate) fn judge(
        &self,
        verified: &VerifiedOp,
        body: &PrivateBody,
        key: &StoredKey,
    ) -> Result<Verdict> {
        if body.channel != key.channel || body.generation != key.generation {
            return Ok(Verdict::Void("sealed for another channel or key"));
        }
        // Until private channels and DMs go by person, linked devices have
        // no part in them.
        if self.is_linked_device_at(&verified.author, verified.epoch)? {
            return Ok(Verdict::Void("written by a linked device"));
        }
        match private_kind(&body.channel) {
            Some(PrivateKind::Channel) => self.judge_in_channel(verified, body, key),
            Some(PrivateKind::Dm) => self.judge_in_dm(verified, body),
            None => Ok(Verdict::Void("not a private channel")),
        }
    }

    fn judge_in_channel(
        &self,
        verified: &VerifiedOp,
        body: &PrivateBody,
        key: &StoredKey,
    ) -> Result<Verdict> {
        let channel = body.channel.as_str();
        if body.op.is_owner_op() {
            return Ok(Verdict::InOwnerTree);
        }
        // The key is told by its commitment, not its generation number. One a
        // kept owner op off the chosen chain announced (a lost key) still
        // reads, for what was said before the author moved on.
        let sealed_with = commitment(&key.key);
        if self.announced_generation(channel, &sealed_with)? != Some(key.generation) {
            let Some(position) = self.lost_key_position(channel, &sealed_with, key.generation)? else {
                return Ok(match self.commitment_of(channel, key.generation)? {
                    None => Verdict::Wait,
                    Some(_) => Verdict::Void("a key the channel's owner didn't announce"),
                });
            };
            if matches!(body.op, PrivateOp::Leave | PrivateOp::Joined) {
                return Ok(Verdict::Void(LOST_KEY_MEMBERSHIP));
            }
            // Touching a message sealed with this same key always may be.
            let is_on_its_own_message = self
                .target_sealing(channel, &body.op)?
                .is_some_and(|(key, _)| key == sealed_with);
            if !is_on_its_own_message {
                // The author's earlier op under the key the chain stopped at
                // may be waiting for it.
                if self.is_chain_stopped(channel)? {
                    return Ok(Verdict::Wait);
                }
                if self.used_a_later_chain_key_before(channel, &verified.author, verified.seq, position)? {
                    return Ok(Verdict::Void("sealed with a lost key after a newer one"));
                }
            }
        }
        // An edit, reaction or delete of a message sealed with a lost key uses
        // that same key, or it would show more to people than the message did.
        if let Some((key, true)) = self.target_sealing(channel, &body.op)?
            && key != sealed_with
        {
            return Ok(Verdict::Void(
                "not sealed with the key its message was sealed with",
            ));
        }
        match &body.op {
            PrivateOp::Leave | PrivateOp::Joined => self.judge_membership(verified, channel, key.generation),
            PrivateOp::Content(op) => match self.judge_membership(verified, channel, key.generation)? {
                Verdict::Apply => Ok(judge_content(channel, &verified.author, op, PrivateKind::Channel)),
                other => Ok(other),
            },
            _ => Ok(Verdict::InOwnerTree),
        }
    }

    /// For content touching a message (an edit, reaction, delete or file
    /// rename), the key that message was sealed with and whether it's lost.
    fn target_sealing(&self, channel: &str, op: &PrivateOp) -> Result<Option<([u8; 32], bool)>> {
        let PrivateOp::Content(content) = op else {
            return Ok(None);
        };
        let target = match content {
            Op::Reaction { message, .. } => message,
            Op::MessageEdit { id, .. } | Op::FileRename { id, .. } | Op::Delete { id } => id,
            _ => return Ok(None),
        };
        self.message_sealing(channel, target)
    }

    fn judge_in_dm(&self, verified: &VerifiedOp, body: &PrivateBody) -> Result<Verdict> {
        if body.generation != 0 {
            return Ok(Verdict::Void("DM keys have no generations"));
        }
        if !self.dm_members(&body.channel)?.contains(&verified.author) {
            return Ok(Verdict::Void("written by someone outside the DM"));
        }
        Ok(match &body.op {
            PrivateOp::Content(op) => judge_content(&body.channel, &verified.author, op, PrivateKind::Dm),
            _ => Verdict::Void("DMs have no owners or membership changes"),
        })
    }

    /// An op counts only while its author belongs. One sealed with a key
    /// older than the newest can never come to count: any later add starts at
    /// the newest key.
    fn judge_membership(&self, verified: &VerifiedOp, channel: &str, generation: u64) -> Result<Verdict> {
        Ok(
            if self.is_covered(channel, &verified.author, verified.seq, generation)? {
                Verdict::Apply
            } else if generation < self.latest_generation(channel)? {
                Verdict::Void("written by someone who isn't a member")
            } else {
                Verdict::Wait
            },
        )
    }
}

/// Content stays inside its channel: it names only the channel and its
/// messages, and changes only what its author may change.
fn judge_content(channel: &str, author: &PublicKey, op: &Op, kind: PrivateKind) -> Verdict {
    let is_inside = match op {
        Op::Message {
            id,
            channel: target,
            reply_to,
            ..
        } => {
            target == channel
                && is_message_in(id, channel)
                && is_owned_by(id, author)
                && reply_to
                    .as_deref()
                    .is_none_or(|parent| is_message_in(parent, channel))
        }
        Op::Reaction { message, .. } => is_message_in(message, channel),
        Op::MessageEdit { id, .. } | Op::FileRename { id, .. } | Op::Delete { id } => {
            is_message_in(id, channel) && is_owned_by(id, author)
        }
        Op::ChannelRename { id, .. } => kind == PrivateKind::Channel && id == channel,
        Op::File { file } => {
            file.place == channel
                && is_message_in(&file.id, channel)
                && is_owned_by(&file.id, author)
                && file
                    .message
                    .as_deref()
                    .is_none_or(|message| is_message_in(message, channel) && is_owned_by(message, author))
        }
        _ => false,
    };
    if is_inside {
        Verdict::Apply
    } else {
        Verdict::Void("content that reaches outside its channel")
    }
}
