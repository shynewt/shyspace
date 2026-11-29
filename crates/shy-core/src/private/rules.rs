//! The rules of private channels and DMs: which opened private ops count,
//! which must wait for something still missing, and which never will.
//!
//! Owner ops form one numbered log per channel, applied strictly in order,
//! so each is judged against the same state on every device (if an owner
//! writes two ops for one position, the earlier in their log wins). Their
//! rules live in `owner_log.rs`, over the facts of the chain so far.
//! Everything else is judged by who belonged when, which only ever shrinks as removals and
//! leaves arrive; content that turns out not to count is undone by a rebuild.

use anyhow::Result;
use iroh::PublicKey;

use super::{
    crypto::commitment,
    ids::{PrivateKind, is_message_in, private_kind},
    ops::{PrivateBody, PrivateOp},
    owner_log::{Verdict, Writing, judge_creation, judge_owner_change, judge_position},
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
        // Until private channels and DMs go by person, linked devices have
        // no part in them.
        if self.is_linked_device_at(&verified.author, verified.epoch)? {
            return Ok(Verdict::Void("written by a linked device"));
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
        let facts = self.owner_facts(channel);
        let writing = Writing {
            author: &verified.author,
            seq: verified.seq,
            generation: key.generation,
        };
        if let PrivateOp::Create { .. } = &body.op {
            return judge_creation(&facts, channel, writing, &body.op, &commitment(&key.key));
        }
        // The key is told by its commitment, not its generation number.
        if self.announced_generation(channel, &commitment(&key.key))? != Some(key.generation) {
            return Ok(match self.commitment_of(channel, key.generation)? {
                None => Verdict::Wait,
                Some(_) => Verdict::Void("a key the channel's owner didn't announce"),
            });
        }
        match &body.op {
            PrivateOp::Create { .. }
            | PrivateOp::Add { .. }
            | PrivateOp::Remove { .. }
            | PrivateOp::Rotate { .. }
            | PrivateOp::HandOver { .. }
            | PrivateOp::OwnerDelete { .. } => {
                judge_owner_change(&facts, channel, writing, &body.op, |member| {
                    self.is_linked_device_at(member, verified.epoch)
                })
            }
            PrivateOp::Succeed { position } => match judge_position(&facts, writing, *position)? {
                Some(verdict) => Ok(verdict),
                None => self.judge_succession(channel, *position, &verified.author, verified.epoch, context),
            },
            PrivateOp::Leave | PrivateOp::Joined => self.judge_membership(verified, channel, key.generation),
            PrivateOp::Content(op) => match self.judge_membership(verified, channel, key.generation)? {
                Verdict::Apply => Ok(judge_content(channel, &verified.author, op, PrivateKind::Channel)),
                other => Ok(other),
            },
        }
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
