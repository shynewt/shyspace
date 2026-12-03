//! The rules of private channels and DMs: which opened private ops count,
//! which must wait for something still missing, and which never will.
//!
//! Owner ops take their channel's positions one by one (`owner_chain.rs`);
//! their rules live in `owner_log.rs`. Everything else is judged by who
//! belonged when, which only ever shrinks as removals and leaves arrive;
//! content that turns out not to count is undone by a rebuild.

use anyhow::{Result, bail};

use super::{
    crypto::commitment,
    ids::{PrivateKind, is_message_in, private_kind},
    ops::{PrivateBody, PrivateOp, is_bounded_list},
    owner_log::Verdict,
};
use crate::{
    ops::{Op, VerifiedOp, is_owned_by},
    storage::{ApplyContext, Store, StoredKey},
};

impl Store {
    /// Whether `body`, opened from `verified` with `key`, may apply now.
    pub(crate) fn judge(
        &self,
        verified: &VerifiedOp,
        body: &PrivateBody,
        key: &StoredKey,
        context: ApplyContext<'_>,
    ) -> Result<Verdict> {
        if body.channel != key.channel || body.generation != key.generation {
            return Ok(Verdict::Void("sealed for another channel or key"));
        }
        match private_kind(&body.channel) {
            Some(PrivateKind::Channel) => self.judge_in_channel(verified, body, key, context),
            Some(PrivateKind::Dm) => self.judge_in_dm(verified, body),
            None => Ok(Verdict::Void("not a private channel")),
        }
    }

    fn judge_in_channel(
        &self,
        verified: &VerifiedOp,
        body: &PrivateBody,
        key: &StoredKey,
        context: ApplyContext<'_>,
    ) -> Result<Verdict> {
        let channel = body.channel.as_str();
        if body.op.is_creation() {
            return self.judge_owner_op(verified, body, key, context);
        }
        // The key is told by its commitment, not its generation number.
        if self.announced_generation(channel, &commitment(&key.key))? != Some(key.generation) {
            return Ok(match self.commitment_of(channel, key.generation)? {
                None => Verdict::Wait,
                Some(_) => Verdict::Void("a key the channel's owner didn't announce"),
            });
        }
        if body.op.is_owner_op() {
            return self.judge_owner_op(verified, body, key, context);
        }
        let membership = self.judge_membership(verified, channel, key.generation)?;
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
            PrivateOp::RetiredOwnerForm => Ok(Verdict::Void("a form of owner op no version writes")),
            _ => bail!("an owner op judged by membership"),
        }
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
