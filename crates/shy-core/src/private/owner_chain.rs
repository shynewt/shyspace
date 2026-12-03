//! A private channel's owner ops, settled by position. Each position is
//! taken by one op, written by the device managing the channel there
//! (`owner_log.rs`), so no two devices race for it. An op for a position
//! already taken is void, unless it comes earlier in the log of the device
//! that took it: it should have won, and the views rebuild, settling each
//! author's ops in order.

use anyhow::{Context, Result, bail};
use iroh::PublicKey;

use super::{
    crypto::commitment,
    ids::PrivateKind,
    ops::{OwnerChange, PrivateBody, PrivateOp},
    owner_log::{OwnerEffect, People, Verdict, Writing, judge_creation, judge_owner_change, owner_effects},
};
use crate::{
    ops::{Op, VerifiedOp},
    storage::{Applied, ApplyContext, Origin, Store, StoredKey},
    views::Change,
};

/// The people an owner op names, judged as of its epoch.
pub(super) struct PeopleAt<'a> {
    store: &'a Store,
    epoch: u64,
}

impl People for PeopleAt<'_> {
    fn is_nameable(&self, key: &PublicKey) -> Result<bool> {
        self.store.is_nameable_at(key, self.epoch)
    }

    fn designated_device(&self, person: &PublicKey) -> Result<PublicKey> {
        self.store.designated_device_at(person, self.epoch)
    }
}

impl Store {
    pub(super) fn people_at(&self, epoch: u64) -> PeopleAt<'_> {
        PeopleAt { store: self, epoch }
    }

    /// Whether an owner op, opened with `key`, takes the next position of
    /// its channel's owner log now, waits for an earlier one, or never will.
    /// But for a creation, `key` is one the channel announced.
    pub(super) fn judge_owner_op(
        &self,
        verified: &VerifiedOp,
        body: &PrivateBody,
        key: &StoredKey,
        context: ApplyContext<'_>,
    ) -> Result<Verdict> {
        let channel = body.channel.as_str();
        let position = body.op.position().context("an owner op without a position")?;
        if position == 0 {
            return Ok(Verdict::Void("positions start at 1"));
        }
        let next = self.next_position(channel)?;
        if position > next {
            return Ok(Verdict::Wait);
        }
        if position < next {
            return self.judge_taken_position(channel, verified, key.generation, position);
        }
        let facts = self.owner_facts(channel);
        let person = self.person_at(&verified.author, verified.epoch)?;
        let writing = Writing {
            author: &verified.author,
            person: &person,
            generation: key.generation,
        };
        if body.op.is_creation() {
            return judge_creation(&facts, channel, writing, &body.op, &commitment(&key.key));
        }
        let (op, _) = body.op.as_numbered();
        if let PrivateOp::Create { .. } = op {
            return Ok(Verdict::Void("the channel was already started"));
        }
        if let PrivateOp::Owner { change, .. } = &body.op
            && !change.has_bounded_lists()
        {
            return Ok(Verdict::Void("a device list too long, or naming a device twice"));
        }
        if !matches!(body.op, PrivateOp::Owner { .. })
            && self.has_linked_device_at(&person, verified.epoch)?
        {
            return Ok(Verdict::Void(
                "a numbered owner op from a person with several devices",
            ));
        }
        if verified.epoch < self.position_epoch(channel, position - 1)? {
            return Ok(Verdict::Void("sealed in an epoch before the op it follows"));
        }
        if let PrivateOp::Succeed { .. } = op {
            return self.judge_succession(channel, position, &verified.author, verified.epoch, context);
        }
        if let PrivateOp::HandOver { to, .. } = &op
            && !self.was_person_member_at(verified.epoch, to)?
        {
            return Ok(Verdict::Void("handed over to someone who isn't in the workspace"));
        }
        if let PrivateOp::Owner {
            change: OwnerChange::HandOver { to, new_devices, .. },
            ..
        } = &body.op
            && !self.lists_every_device_of(to, new_devices, verified.epoch)?
        {
            return Ok(Verdict::Void("a hand-over leaving out a device of the new owner"));
        }
        judge_owner_change(&facts, channel, writing, &op)
    }

    /// The verdict on an owner op for a position another op took: it
    /// should have won if it comes earlier in the same device's log, sealed
    /// with a key the channel had announced by then.
    fn judge_taken_position(
        &self,
        channel: &str,
        verified: &VerifiedOp,
        generation: u64,
        position: u64,
    ) -> Result<Verdict> {
        let (holder, holder_seq) = self
            .position_origin(channel, position)?
            .context("a taken position without its op")?;
        let could_have_counted = self
            .generation_position(channel, generation)?
            .is_some_and(|announced_at| announced_at < position);
        Ok(
            match holder == verified.author && verified.seq < holder_seq && could_have_counted {
                true => Verdict::Supersede,
                false => Verdict::Void("a position already taken"),
            },
        )
    }

    /// Applies an owner op the rules allowed to its channel's tables.
    pub(super) fn apply_owner_op(&self, verified: &VerifiedOp, body: &PrivateBody) -> Result<Applied> {
        let channel = body.channel.as_str();
        let author = verified.author;
        let (numbered, listed) = body.op.as_numbered();
        let origin = Origin {
            author: &author,
            seq: verified.seq,
        };
        if let PrivateOp::Create { .. } = &numbered {
            self.record_private_channel(channel, PrivateKind::Channel, origin)?;
        }
        let effects = owner_effects(
            &self.owner_facts(channel),
            author,
            self.person_at(&author, verified.epoch)?,
            verified.seq,
            &numbered,
            &listed,
            &self.people_at(verified.epoch),
        )?;
        self.apply_owner_effects(channel, &effects, origin, verified.epoch)?;
        let mut applied = Applied::default();
        match &numbered {
            PrivateOp::Create { name, .. } => {
                self.show_channel(channel, name, verified)?;
                applied.changes.push(Change::Channels);
            }
            PrivateOp::Add { .. } | PrivateOp::HandOver { .. } | PrivateOp::Succeed { .. } => {
                applied.changes.push(Change::Channels);
            }
            PrivateOp::Remove { member, .. } => {
                for effect in &effects {
                    if let OwnerEffect::Removal { at_seq, .. } = effect {
                        applied.needs_rebuild = self.has_applied_after(channel, member, *at_seq)?;
                    }
                }
                applied.changes.push(Change::Channels);
            }
            PrivateOp::Rotate { .. } => {}
            PrivateOp::OwnerDelete { id, .. } => {
                applied.extend(self.apply_content(verified, Op::Delete { id: id.clone() })?);
            }
            PrivateOp::Leave
            | PrivateOp::Content(_)
            | PrivateOp::Joined
            | PrivateOp::RetiredOwnerForm
            | PrivateOp::Owner { .. }
            | PrivateOp::CreateWithDevices { .. }
            | PrivateOp::LeaveWithSiblings { .. }
            | PrivateOp::OwnerDeleteMessage { .. } => bail!("not a numbered owner op"),
        }
        Ok(applied)
    }

    /// Matches the waiting ops against a key the owner op just applied
    /// announces: keys the channel hadn't announced weren't tried on them.
    pub(super) fn match_the_key_it_announces(
        &self,
        channel: &str,
        op: &PrivateOp,
        context: ApplyContext<'_>,
    ) -> Result<()> {
        let Some((generation, announced)) = op.announced_key() else {
            return Ok(());
        };
        let keys: Vec<StoredKey> = self
            .keys_of_generation(channel, generation)?
            .into_iter()
            .filter(|key| commitment(&key.key) == announced)
            .collect();
        if !keys.is_empty() {
            self.match_new_keys(&keys, context)?;
        }
        Ok(())
    }
}
