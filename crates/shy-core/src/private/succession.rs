//! Owner succession. When a private channel's owner is removed from the
//! workspace, the member they added earliest who is still around takes over
//! with a `Succeed` op at the channel's next position. Every device judges
//! that op from facts that, once known, never change, and waits until it
//! knows them all:
//! - the owner's removal, and their whole log up to it, so nothing of theirs
//!   can still take the position;
//! - every channel key announced so far, so no owner op sits unread;
//! - no owner op of the owner's for that position still waiting, as when a
//!   rebuild settles the claimant's ops before the owner's;
//! - for each member ranked earlier, their removal too, and no claim of
//!   theirs for that position still waiting, so they can't still claim
//!   first.
//!
//! A claim must be written after the owner left the workspace, so nobody can
//! plant one in advance, and by the successor's designated device as of
//! the epoch the last of the owner and those ranked earlier left by. Every
//! member works that epoch out alike, so only one of the successor's devices
//! can ever claim the position.

use anyhow::{Result, bail};
use iroh::PublicKey;

use super::{
    crypto::{Slot, key_hint, open},
    ops::{OwnerChange, PrivateBody, PrivateOp},
    owner_log::{OwnerFacts, Verdict},
};
use crate::{
    ops::Op,
    storage::{ApplyContext, Store},
};

impl Store {
    /// The verdict on device `claiming` taking over `channel` at
    /// `position`, the next position of its owner log, with an op sealed in
    /// `epoch`. Everything about the old owner goes by person: every device
    /// of theirs must be removed with its whole log here, and the claim
    /// written after the last of them left.
    pub(crate) fn judge_succession(
        &self,
        channel: &str,
        position: u64,
        claiming: &PublicKey,
        epoch: u64,
        context: ApplyContext<'_>,
    ) -> Result<Verdict> {
        if !self.holds_keys_announced_before(channel, position)? {
            return Ok(Verdict::Wait);
        }
        let facts = self.owner_facts(channel);
        let Some(owner) = facts.owner_at(position)? else {
            return Ok(Verdict::Void("a channel without an owner"));
        };
        let claimant = self.person_at(claiming, epoch)?;
        if owner == claimant {
            return Ok(Verdict::Void("already the owner"));
        }
        if !self.is_person_removal_settled(&owner)? {
            return Ok(Verdict::Wait);
        }
        // Every device that applied the owner's ops knows their epochs.
        let Some(last_owner_epoch) = self.last_person_epoch(&owner)? else {
            return Ok(Verdict::Wait);
        };
        if epoch <= last_owner_epoch {
            return Ok(Verdict::Void("a claim written before the owner was removed"));
        }
        // Their whole log is here, and one we can't open was sealed with a
        // key the channel never announced; one we can open may still take
        // the position first.
        if self.has_waiting_owner_op(channel, &owner, position, context, |_| true)? {
            return Ok(Verdict::Wait);
        }
        let candidates: Vec<PublicKey> = facts
            .members_in_order()?
            .into_iter()
            .filter(|member| *member != owner)
            .collect();
        let Some(rank) = candidates.iter().position(|member| *member == claimant) else {
            return Ok(Verdict::Void("a claim from someone not in the channel"));
        };
        // Someone ranked earlier holds the claim back until they too are
        // removed with their whole log here, which, as above, leaves nothing
        // of theirs that could still count.
        let mut last_gone_epoch = last_owner_epoch;
        for earlier in &candidates[..rank] {
            let may_still_claim = !self.is_person_removal_settled(earlier)?
                || self.has_waiting_owner_op(channel, earlier, position, context, |op| {
                    matches!(
                        op,
                        PrivateOp::Owner {
                            change: OwnerChange::Claim { .. },
                            ..
                        }
                    )
                })?;
            if may_still_claim {
                return Ok(Verdict::Wait);
            }
            let Some(last_epoch) = self.last_person_epoch(earlier)? else {
                return Ok(Verdict::Wait);
            };
            last_gone_epoch = last_gone_epoch.max(last_epoch);
        }
        let claimed_in = last_gone_epoch + 1;
        if self.designated_device_if_any_at(&claimant, claimed_in)? != Some(*claiming) {
            return Ok(Verdict::Void(
                "a claim from another device than the one that manages for its person",
            ));
        }
        Ok(Verdict::Apply)
    }

    /// Whether every device of `person` was removed from the workspace and
    /// its log up to the removal has all arrived.
    fn is_person_removal_settled(&self, person: &PublicKey) -> Result<bool> {
        for device in self.devices_of(person)? {
            let Some(cut) = self.frozen_last_seq(&device)? else {
                return Ok(false);
            };
            if self.last_seq(&device)? < cut {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether a device of `person` has an op still waiting in `channel`
    /// that would take `position` and that `kind` picks, under a key
    /// announced before it.
    fn has_waiting_owner_op(
        &self,
        channel: &str,
        person: &PublicKey,
        position: u64,
        context: ApplyContext<'_>,
        kind: impl Fn(&PrivateOp) -> bool,
    ) -> Result<bool> {
        let devices = self.devices_of(person)?;
        for waiting in self.waiting_in(channel)? {
            if !devices.contains(&waiting.author) {
                continue;
            }
            let Some(body) = self.open_waiting(channel, &waiting.author, waiting.seq, context)? else {
                continue;
            };
            let is_announced_before = self
                .generation_position(channel, body.generation)?
                .is_some_and(|announced_at| announced_at < position);
            if body.op.position() == Some(position) && kind(&body.op) && is_announced_before {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// A waiting op of `channel`, opened with its keys, if one of them opens
    /// it, it's a kind this version knows, and it isn't void wherever it's
    /// judged.
    fn open_waiting(
        &self,
        channel: &str,
        author: &PublicKey,
        seq: u64,
        context: ApplyContext<'_>,
    ) -> Result<Option<PrivateBody>> {
        let stored = self.stored_op(author, seq)?;
        let Op::Sealed { payload } = &stored.body.op else {
            bail!("a waiting sealed op isn't sealed");
        };
        let slot = Slot {
            workspace_id: context.workspace_id,
            author,
            seq,
        };
        for key in self.channel_keys(Some(channel))? {
            if key_hint(key.labeled(), slot)? != payload.hint {
                continue;
            }
            if let Ok(plaintext) = open(key.labeled(), slot, payload) {
                return Ok(postcard::from_bytes::<PrivateBody>(&plaintext)
                    .ok()
                    .filter(|body| {
                        body.has_storable_numbers() && body.op.signature_kind() == stored.signature_kind()
                    }));
            }
        }
        Ok(None)
    }

    /// The latest epoch any device of `person` was a member in, before that
    /// device was first removed.
    fn last_person_epoch(&self, person: &PublicKey) -> Result<Option<u64>> {
        let mut latest = None;
        for device in self.devices_of(person)? {
            latest = latest.max(self.first_membership_end(&device)?);
        }
        Ok(latest)
    }
}
