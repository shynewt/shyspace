//! The rules of private channels and DMs: which opened private ops count,
//! which must wait for something still missing, and which never will.
//!
//! Owner ops form a tree per channel, and the chosen chain through it is
//! the same on every device (`owner_tree.rs`); their rules live in
//! `owner_log.rs`, over the facts of a branch.
//! Everything else is judged by who belonged when, which only ever shrinks as removals and
//! leaves arrive; content that turns out not to count is undone by a rebuild.

use anyhow::Result;

use super::{
    crypto::commitment,
    ids::{PrivateKind, is_message_in, private_kind},
    ops::{PrivateBody, PrivateOp, is_bounded_list},
    owner_log::Verdict,
};
use crate::{
    ops::{Op, VerifiedOp, is_owned_by},
    storage::{Store, StoredKey},
};

/// Why a leave (or join) sealed with a lost key doesn't count; its author's
/// device writes a leave again under a chain key.
pub(super) const LOST_KEY_MEMBERSHIP: &str = "sealed with a key from a branch that lost";

/// How the message an op touches stands.
enum Target {
    /// The op touches no message of the channel.
    NotAMessage,
    /// The message hasn't counted yet.
    Unsettled,
    /// Deleted: touching it changes nothing.
    Deleted,
    /// Counted, sealed with the key `key`, from a branch that lost or not.
    Sealed { key: [u8; 32], is_lost: bool },
}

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
        // What touches a message is judged against how it was sealed, so it
        // waits for the message, whatever the order they come in.
        let target = self.target_of(channel, &body.op)?;
        let target_key = match target {
            Target::Unsettled => return Ok(Verdict::Wait),
            Target::Sealed { key, is_lost } => Some((key, is_lost)),
            Target::NotAMessage | Target::Deleted => None,
        };
        let mut lost_fork = None;
        if self.announced_generation(channel, &sealed_with)? != Some(key.generation) {
            let Some(lost) = self.lost_key_position(channel, &sealed_with, key.generation)? else {
                return Ok(match self.commitment_of(channel, key.generation)? {
                    None => Verdict::Wait,
                    Some(_) => Verdict::Void("a key the channel's owner didn't announce"),
                });
            };
            if body.op.is_leave() || matches!(body.op, PrivateOp::Joined) {
                return Ok(Verdict::Void(LOST_KEY_MEMBERSHIP));
            }
            // Touching a message sealed with this same key always may be.
            let is_on_its_own_message = target_key.is_some_and(|(key, _)| key == sealed_with);
            if !is_on_its_own_message {
                // The limit must see every earlier op of its author: one may
                // still wait here, or for the key the chain stopped at. Behind
                // a reaction to a message that never counts, it waits for good.
                if self.is_chain_stopped(channel)?
                    || self.has_earlier_waiting_in(channel, &verified.author, verified.seq)?
                {
                    return Ok(Verdict::Wait);
                }
                if self.used_a_later_chain_key_before(
                    channel,
                    &verified.author,
                    verified.seq,
                    lost.position,
                )? {
                    return Ok(Verdict::Void("sealed with a lost key after a newer one"));
                }
            }
            lost_fork = Some(lost.fork);
        }
        // An edit, reaction or delete of a message sealed with a lost key uses
        // that same key, or it would show more to people than the message did.
        if let Some((key, true)) = target_key
            && key != sealed_with
        {
            return Ok(Verdict::Void(
                "not sealed with the key its message was sealed with",
            ));
        }
        let membership = match lost_fork {
            Some(fork) => self.judge_membership_before(verified, channel, fork)?,
            None => self.judge_membership(verified, channel, key.generation)?,
        };
        match &body.op {
            PrivateOp::LeaveWithSiblings { siblings } if !is_bounded_list(siblings) => {
                Ok(Verdict::Void("a device list too long, or naming a device twice"))
            }
            PrivateOp::Leave | PrivateOp::LeaveWithSiblings { .. }
                if self.leaves_out_first_device(verified, &body.op)? =>
            {
                Ok(Verdict::Void("a leave leaving out its person's first device"))
            }
            PrivateOp::Leave | PrivateOp::LeaveWithSiblings { .. } | PrivateOp::Joined => Ok(membership),
            PrivateOp::OwnerDeleteMessage { id } => Ok(match membership {
                Verdict::Apply if id != channel && !is_message_in(id, channel) => {
                    Verdict::Void("a delete outside the channel")
                }
                // Ownership can still come to cover it: a hand-over may not
                // have arrived, or may hand the channel back.
                Verdict::Apply if !self.owned_when(channel, &verified.author, verified.seq)? => Verdict::Wait,
                other => other,
            }),
            PrivateOp::Content(op) => match membership {
                Verdict::Apply => self.judge_content(channel, verified, op, PrivateKind::Channel),
                other => Ok(other),
            },
            _ => Ok(Verdict::InOwnerTree),
        }
    }

    /// For an op sealed with a lost key, whose branch left the chain at
    /// position `fork`: whether its author belonged there by an add the two
    /// branches share. Generation numbers from different branches mean
    /// nothing to each other, so positions decide.
    fn judge_membership_before(&self, verified: &VerifiedOp, channel: &str, fork: u64) -> Result<Verdict> {
        Ok(
            match self.is_covered_by_an_add_up_to(channel, &verified.author, verified.seq, fork)? {
                true => Verdict::Apply,
                false => Verdict::Void("written by someone who wasn't a member where its key's branch left"),
            },
        )
    }

    /// For content touching a message or file of `channel` (an edit,
    /// reaction, delete or file rename), how it stands.
    fn target_of(&self, channel: &str, op: &PrivateOp) -> Result<Target> {
        let PrivateOp::Content(content) = op else {
            return Ok(Target::NotAMessage);
        };
        let (id, is_file) = match content {
            Op::Reaction { message: id, .. } | Op::MessageEdit { id, .. } | Op::Delete { id } => (id, false),
            Op::FileRename { id, .. } => (id, true),
            _ => return Ok(Target::NotAMessage),
        };
        if !is_message_in(id, channel) {
            return Ok(Target::NotAMessage);
        }
        let sealing = match is_file {
            true => self.file_sealing(channel, id)?,
            false => self.message_sealing(channel, id)?,
        };
        if let Some((key, is_lost)) = sealing {
            return Ok(Target::Sealed { key, is_lost });
        }
        Ok(match self.is_deleted(id)? {
            true => Target::Deleted,
            false => Target::Unsettled,
        })
    }

    fn judge_in_dm(&self, verified: &VerifiedOp, body: &PrivateBody) -> Result<Verdict> {
        if body.generation != 0 {
            return Ok(Verdict::Void("DM keys have no generations"));
        }
        let person = self.person_at(&verified.author, verified.epoch)?;
        if !self.dm_members(&body.channel)?.contains(&person) {
            return Ok(Verdict::Void("written by someone outside the DM"));
        }
        match &body.op {
            PrivateOp::Content(op) => self.judge_content(&body.channel, verified, op, PrivateKind::Dm),
            _ => Ok(Verdict::Void("DMs have no owners or membership changes")),
        }
    }

    /// An op counts only while its author belongs. One sealed with a key
    /// older than the newest can never come to count: any later add starts at
    /// the newest key.
    /// Whether a leave from a linked device fails to list its person's first
    /// device while that device is current: the person's own time ends at
    /// that device's cut.
    fn leaves_out_first_device(&self, verified: &VerifiedOp, leave: &PrivateOp) -> Result<bool> {
        let person = self.person_at(&verified.author, verified.epoch)?;
        if person == verified.author {
            return Ok(false);
        }
        let is_listed = matches!(
            leave,
            PrivateOp::LeaveWithSiblings { siblings } if siblings.iter().any(|cut| cut.device == person)
        );
        Ok(!is_listed && self.was_member_at(verified.epoch, &person)?)
    }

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
impl Store {
    /// Whether content stays inside its channel and is the author's to
    /// write: a new message or file names the writing device; an edit,
    /// rename or delete takes any device of the person who wrote it.
    fn judge_content(
        &self,
        channel: &str,
        verified: &VerifiedOp,
        op: &Op,
        kind: PrivateKind,
    ) -> Result<Verdict> {
        let author = &verified.author;
        let is_persons = |id: &str| self.is_owner(id, author, verified.epoch);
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
                is_message_in(id, channel) && is_persons(id)?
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
        Ok(if is_inside {
            Verdict::Apply
        } else {
            Verdict::Void("content that reaches outside its channel")
        })
    }
}
