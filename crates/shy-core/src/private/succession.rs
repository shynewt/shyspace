//! Owner succession. When a private channel's owner is removed from the
//! workspace, the member they added earliest who is still around takes over
//! with a `Succeed` op at the channel's next position. Every device judges
//! that op from facts that, once known, never change, and waits until it
//! knows them all:
//! - the owner's removal, and their whole log up to it, so nothing of theirs
//!   can still take the position;
//! - every channel key announced so far, so no owner op sits unread;
//! - for each member ranked earlier, their removal too, so they can't still
//!   claim first.
//!
//! A claim must be written after the owner left the workspace, so nobody can
//! plant one in advance.

use anyhow::Result;
use iroh::PublicKey;

use super::owner_log::{OwnerFacts, Verdict};
use crate::storage::Store;

impl Store {
    /// The verdict on `claimant` taking over `channel` at `position`, the
    /// next position of its chosen chain, with an op sealed in `epoch`.
    pub(crate) fn judge_succession(
        &self,
        channel: &str,
        position: u64,
        claimant: &PublicKey,
        epoch: u64,
    ) -> Result<Verdict> {
        if !self.holds_keys_announced_before(channel, position)? {
            return Ok(Verdict::Wait);
        }
        self.judge_claim(&self.owner_facts(channel), claimant, epoch)
    }

    /// The verdict on `claimant` taking over `channel` at the end of the
    /// branch `facts` describe. Everything about the old owner goes by
    /// person: every device of theirs must be removed with its whole log
    /// here, and the claim written after the last of them left.
    pub(crate) fn judge_claim(
        &self,
        facts: &impl OwnerFacts,
        claimant: &PublicKey,
        epoch: u64,
    ) -> Result<Verdict> {
        let position = facts.next_position()?;
        let Some(owner) = facts.owner_at(position)? else {
            return Ok(Verdict::Void("a channel without an owner"));
        };
        let claimant = self.person_at(claimant, epoch)?;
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
        // Nothing of the owner's still waiting can count: their whole log is
        // here. One we can't open was sealed with a key the chain never
        // announced, so it can't extend the chain where the claim goes; if
        // its branch ever wins, the claim no longer counts there (rule 8)
        // and the successor claims again. One naming a parent that isn't
        // kept names an op of theirs that is void or waits for the same
        // reasons, or one that never comes.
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
        for earlier in &candidates[..rank] {
            if !self.is_person_removal_settled(earlier)? {
                return Ok(Verdict::Wait);
            }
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

    /// The latest epoch any device of `person` was a member in.
    fn last_person_epoch(&self, person: &PublicKey) -> Result<Option<u64>> {
        let mut latest = None;
        for device in self.devices_of(person)? {
            latest = latest.max(self.last_member_epoch(&device)?);
        }
        Ok(latest)
    }
}
