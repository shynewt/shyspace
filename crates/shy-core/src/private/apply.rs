//! Applying key grants and sealed ops. A sealed op waits until we hold its
//! key, the channel's owner has vouched for that key, and the channel's rules
//! let it count. Each change retries the ops still waiting in that channel.

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use tracing::warn;

use super::{
    crypto::{Granting, SealedPayload, Slot, Wrap, commitment, key_hint, open, unwrap_key},
    ids::{MAX_DM_MEMBERS, PrivateKind, dm_id, private_kind},
    ops::{DeviceCut, GrantBody, MAX_WRAPS_PER_GRANT, PrivateBody, PrivateOp},
    owner_log::Verdict,
    owner_tree::Counted,
    rules::LOST_KEY_MEMBERSHIP,
};
use crate::{
    ops::{MAX_STORED_NUMBER, Op, OpBody, RuleViolation, VerifiedOp, rule_violation},
    storage::{Applied, ApplyContext, Closure, Ending, Origin, Settling, Store, StoredKey, WaitingSealed},
    views::Change,
};

pub(super) enum Settled {
    Applied(Applied),
    Void,
    Waiting,
}

fn slot<'a>(author: &'a iroh::PublicKey, seq: u64, context: ApplyContext<'a>) -> Slot<'a> {
    Slot {
        workspace_id: context.workspace_id,
        author,
        seq,
    }
}

impl Store {
    pub(crate) fn apply_key_grant(
        &self,
        verified: &VerifiedOp,
        wraps: &[Wrap],
        context: ApplyContext<'_>,
    ) -> Result<Applied> {
        if wraps.len() > MAX_WRAPS_PER_GRANT {
            return Err(rule_violation("a key grant with too many wraps"));
        }
        let granting = Granting {
            workspace_id: context.workspace_id,
            granter: &verified.author,
        };
        let secrets = self.sealing_secrets()?;
        let mut applied = Applied::default();
        let mut new_keys = Vec::new();
        for wrap in wraps {
            let Some(plaintext) = secrets
                .iter()
                .find_map(|secret| unwrap_key(granting, secret, wrap).ok())
            else {
                continue;
            };
            match postcard::from_bytes::<GrantBody>(&plaintext) {
                Ok(grant) => {
                    if let Some(key) = self.accept_grant(grant, verified, context, &mut applied)? {
                        new_keys.push(key);
                    }
                }
                Err(error) => warn!("ignoring an unreadable key grant: {error}"),
            }
        }
        if !new_keys.is_empty() {
            let channels = self.match_new_keys(&new_keys, context)?;
            applied.extend(self.retry_sealed(&channels, context)?);
            // A key rule 6 waited for lets the chain go on, even past ops
            // that were kept already.
            if self.settling.get() != Settling::Nothing {
                let mut gone_on = BTreeSet::new();
                for channel in &channels {
                    if private_kind(channel) == Some(PrivateKind::Channel)
                        && self.may_go_on_with_a_key(channel)?
                    {
                        applied.extend(self.follow_chosen_chain(channel, verified)?);
                        gone_on.insert(channel.clone());
                    }
                }
                // What waited on the fork may settle now.
                applied.extend(self.retry_sealed(&gone_on, context)?);
            }
        }
        Ok(applied)
    }

    /// Keeps a granted key; returns it if it's new. A DM's key also makes the
    /// DM, once its member list checks out.
    fn accept_grant(
        &self,
        grant: GrantBody,
        verified: &VerifiedOp,
        context: ApplyContext<'_>,
        applied: &mut Applied,
    ) -> Result<Option<StoredKey>> {
        let origin = Origin {
            author: &verified.author,
            seq: verified.seq,
        };
        if grant.generation > MAX_STORED_NUMBER {
            return Err(rule_violation(
                "a key grant with a generation too large to be real",
            ));
        }
        match private_kind(&grant.channel) {
            // Kept even if no owner announced it (yet): a newcomer gets
            // older keys before the ops that announced them. Keys are told
            // apart by commitment, and an unannounced one is never trusted.
            Some(PrivateKind::Channel) if grant.dm_members.is_empty() && grant.generation >= 1 => {}
            Some(PrivateKind::Dm)
                if is_valid_dm_grant(
                    &grant,
                    &self.person_of(&verified.author)?,
                    &self.person_of(&context.me)?,
                    context,
                ) && self.names_only_people(&grant.dm_members, verified.epoch)? =>
            {
                self.record_private_channel(&grant.channel, PrivateKind::Dm, origin)?;
                self.put_dm_members(&grant.channel, &grant.dm_members)?;
                if self.show_channel(&grant.channel, "", verified)? {
                    applied.changes.push(Change::Channels);
                }
            }
            _ => {
                warn!("ignoring a malformed key grant");
                return Ok(None);
            }
        }
        let key = StoredKey {
            channel: grant.channel,
            generation: grant.generation,
            key: grant.key,
        };
        Ok(self.put_channel_key(&key, origin)?.then_some(key))
    }

    /// Notes which channel each unmatched sealed op belongs to, for the keys
    /// that just arrived. Returns the channels that gained keys.
    pub(super) fn match_new_keys(
        &self,
        new_keys: &[StoredKey],
        context: ApplyContext<'_>,
    ) -> Result<BTreeSet<String>> {
        let new_keys = self.worth_trying(new_keys.to_vec())?;
        if new_keys.is_empty() {
            return Ok(BTreeSet::new());
        }
        for waiting in self.unmatched_sealed()? {
            let slot = slot(&waiting.author, waiting.seq, context);
            for key in &new_keys {
                if key_hint(key.labeled(), slot)? == waiting.hint {
                    self.match_waiting_sealed(&waiting.author, waiting.seq, &key.channel)?;
                    break;
                }
            }
        }
        Ok(new_keys.iter().map(|key| key.channel.clone()).collect())
    }

    pub(crate) fn apply_sealed(
        &self,
        verified: &VerifiedOp,
        payload: &SealedPayload,
        context: ApplyContext<'_>,
    ) -> Result<Applied> {
        let slot = slot(&verified.author, verified.seq, context);
        let channel = self
            .matching_key(&verified.author, slot, &payload.hint, None)?
            .map(|key| key.channel);
        self.put_waiting_sealed(&WaitingSealed {
            author: verified.author,
            seq: verified.seq,
            hint: payload.hint,
            channel: channel.clone(),
        })?;
        let Some(channel) = channel else {
            return Ok(Applied::default());
        };
        match self.settle_sealed(verified, payload, &channel, context)? {
            Settled::Applied(mut applied) => {
                applied.extend(self.retry_sealed(&BTreeSet::from([channel]), context)?);
                Ok(applied)
            }
            Settled::Void | Settled::Waiting => Ok(Applied::default()),
        }
    }

    /// Tries the waiting ops of `channels` until none moves. While a
    /// rebuild only replays the log nothing may settle, so there's nothing
    /// to try: its later phases try every waiting op.
    pub(crate) fn retry_sealed(
        &self,
        channels: &BTreeSet<String>,
        context: ApplyContext<'_>,
    ) -> Result<Applied> {
        let mut applied = Applied::default();
        if self.settling.get() == Settling::Nothing {
            return Ok(applied);
        }
        loop {
            let mut has_progress = false;
            for channel in channels {
                for waiting in self.waiting_in(channel)? {
                    let verified = self.stored_op(&waiting.author, waiting.seq)?;
                    let Op::Sealed { payload } = &verified.body.op else {
                        bail!("a waiting sealed op isn't sealed");
                    };
                    match self.settle_sealed(&verified, payload, channel, context)? {
                        Settled::Applied(more) => {
                            applied.extend(more);
                            has_progress = true;
                        }
                        Settled::Void => has_progress = true,
                        Settled::Waiting => {}
                    }
                }
            }
            if !has_progress {
                return Ok(applied);
            }
        }
    }

    /// Opens a waiting op with the channel's keys and applies it if the
    /// channel's rules allow, drops it if they never will, or leaves it.
    fn settle_sealed(
        &self,
        verified: &VerifiedOp,
        payload: &SealedPayload,
        channel: &str,
        context: ApplyContext<'_>,
    ) -> Result<Settled> {
        let slot = slot(&verified.author, verified.seq, context);
        // The matching key first; the channel's other keys only if it
        // doesn't open the op.
        if let Some(key) = self.matching_key(&verified.author, slot, &payload.hint, Some(channel))?
            && let Some(settled) = self.settle_with(verified, payload, &key, context)?
        {
            return Ok(settled);
        }
        for key in self.channel_keys(Some(channel))? {
            if key_hint(key.labeled(), slot)? != payload.hint {
                continue;
            }
            if let Some(settled) = self.settle_with(verified, payload, &key, context)? {
                return Ok(settled);
            }
        }
        warn!("skipping a sealed op that none of the channel's keys opens");
        self.delete_waiting_sealed(&verified.author, verified.seq)?;
        Ok(Settled::Void)
    }

    /// Settles the op if `key` opens it, else `None`.
    fn settle_with(
        &self,
        verified: &VerifiedOp,
        payload: &SealedPayload,
        key: &StoredKey,
        context: ApplyContext<'_>,
    ) -> Result<Option<Settled>> {
        let slot = slot(&verified.author, verified.seq, context);
        let Ok(plaintext) = open(key.labeled(), slot, payload) else {
            return Ok(None);
        };
        let Ok(body) = postcard::from_bytes::<PrivateBody>(&plaintext) else {
            // A kind of private op a newer version added.
            return Ok(Some(Settled::Waiting));
        };
        if !body.has_storable_numbers() {
            warn!("skipping a private op with a number too large to be real");
            self.delete_waiting_sealed(&verified.author, verified.seq)?;
            return Ok(Some(Settled::Void));
        }
        if !may_settle_now(self.settling.get(), &body.op) {
            return Ok(Some(Settled::Waiting));
        }
        Ok(Some(match self.judge(verified, &body, key)? {
            Verdict::Wait => Settled::Waiting,
            Verdict::InOwnerTree => self.settle_owner_op(verified, &body, key, context)?,
            Verdict::Void(reason) => {
                warn!("skipping a private op: {reason}");
                if reason == LOST_KEY_MEMBERSHIP && verified.author == context.me && body.op.is_leave() {
                    self.owe_leave(&body.channel)?;
                }
                self.delete_waiting_sealed(&verified.author, verified.seq)?;
                Settled::Void
            }
            Verdict::Apply => {
                self.delete_waiting_sealed(&verified.author, verified.seq)?;
                self.apply_judged(verified, &body, key)?
            }
        }))
    }

    fn apply_judged(&self, verified: &VerifiedOp, body: &PrivateBody, key: &StoredKey) -> Result<Settled> {
        match self.with_savepoint(|store| store.apply_private(verified, body)) {
            Ok(mut applied) => {
                let sealed_with = commitment(&key.key);
                let lost_position = match private_kind(&body.channel) {
                    Some(PrivateKind::Channel) => self
                        .lost_key_position(&body.channel, &sealed_with, key.generation)?
                        .map(|lost| lost.position),
                    _ => None,
                };
                let counted = Counted {
                    channel: &body.channel,
                    author: &verified.author,
                    seq: verified.seq,
                    generation: key.generation,
                };
                applied.needs_rebuild |= self.record_counted(counted, &sealed_with, lost_position)?;
                Ok(Settled::Applied(applied))
            }
            Err(error) if error.downcast_ref::<RuleViolation>().is_some() => {
                warn!("skipping a private op that breaks a rule: {error:#}");
                Ok(Settled::Void)
            }
            Err(error) => Err(error),
        }
    }

    /// Applies a member's op the rules allowed. Owner ops apply by their
    /// place in the owner tree instead.
    fn apply_private(&self, verified: &VerifiedOp, body: &PrivateBody) -> Result<Applied> {
        let channel = body.channel.as_str();
        let author = &verified.author;
        let mut applied = Applied::default();
        match &body.op {
            PrivateOp::Leave | PrivateOp::LeaveWithSiblings { .. } => {
                let origin = Origin {
                    author,
                    seq: verified.seq,
                };
                let siblings: &[DeviceCut] = match &body.op {
                    PrivateOp::LeaveWithSiblings { siblings } => siblings,
                    _ => &[],
                };
                let person = self.person_at(author, verified.epoch)?;
                let mut device_ends = siblings.to_vec();
                let at_seq = match person == *author {
                    true => verified.seq,
                    false => {
                        device_ends.push(DeviceCut {
                            device: *author,
                            seq: verified.seq,
                        });
                        self.first_devices_end(&person, siblings)?
                    }
                };
                let closure = Closure {
                    at_seq,
                    before_generation: body.generation + 1,
                    ending: Ending::Left,
                };
                self.record_closure(channel, &person, closure, origin, verified.epoch)?;
                self.record_closure_cuts(channel, &device_ends, origin)?;
                let mut needs_rebuild = self.has_applied_after(channel, &person, at_seq)?;
                for end in &device_ends {
                    needs_rebuild |= self.has_applied_after(channel, &end.device, end.seq)?;
                }
                applied.needs_rebuild = needs_rebuild;
                applied.changes.push(Change::Channels);
            }
            PrivateOp::Content(op) => applied.extend(self.apply_content(verified, op.clone())?),
            PrivateOp::OwnerDeleteMessage { id } => {
                applied.extend(self.apply_content(verified, Op::Delete { id: id.clone() })?);
            }
            PrivateOp::Joined => applied.changes.push(Change::Channels),
            _ => bail!("an owner op applies by its place in the owner tree"),
        }
        Ok(applied)
    }

    /// Applies content from a sealed op as if its author had written it plainly.
    pub(super) fn apply_content(&self, verified: &VerifiedOp, op: Op) -> Result<Applied> {
        let content = VerifiedOp {
            author: verified.author,
            seq: verified.seq,
            epoch: verified.epoch,
            body: OpBody {
                lamport: verified.body.lamport,
                timestamp_ms: verified.body.timestamp_ms,
                op,
            },
        };
        Ok(match self.apply(&content)? {
            Some(change) => Applied {
                changes: vec![change],
                readable: vec![content],
                needs_rebuild: false,
            },
            None => Applied::default(),
        })
    }
}

#[cfg(test)]
impl Store {
    /// The chosen chain's owner ops of `channel`, opened, in position order.
    pub(crate) fn chosen_owner_ops(
        &self,
        channel: &str,
        context: ApplyContext<'_>,
    ) -> Result<Vec<(VerifiedOp, PrivateBody)>> {
        let mut chosen = Vec::new();
        for position in 1..self.next_position(channel)? {
            let Some((author, seq)) = self.position_origin(channel, position)? else {
                bail!("position {position} of a chosen chain is missing");
            };
            let verified = self.stored_op(&author, seq)?;
            let Op::Sealed { payload } = &verified.body.op else {
                bail!("an owner op isn't sealed");
            };
            let slot = slot(&author, seq, context);
            let body = self
                .channel_keys(Some(channel))?
                .iter()
                .find_map(|key| open(key.labeled(), slot, payload).ok())
                .and_then(|plaintext| postcard::from_bytes::<PrivateBody>(&plaintext).ok());
            let Some(body) = body else {
                bail!("no key we hold opens the owner op at position {position}");
            };
            chosen.push((verified, body));
        }
        Ok(chosen)
    }
}

/// While a rebuild settles in phases, only some kinds of private op apply.
fn may_settle_now(settling: Settling, op: &PrivateOp) -> bool {
    match settling {
        Settling::Nothing => false,
        Settling::OwnerOps => op.is_owner_op(),
        Settling::Leaves => op.is_owner_op() || op.is_leave(),
        Settling::Everything => true,
    }
}

impl Store {
    /// Whether every key in `members` can be named as a person as of `epoch`.
    /// Where a leave written by a linked device ends its person's first
    /// device: its listed cut, or, once removed, the end of its frozen log.
    fn first_devices_end(&self, person: &iroh::PublicKey, siblings: &[DeviceCut]) -> Result<u64> {
        if let Some(cut) = siblings.iter().find(|cut| cut.device == *person) {
            return Ok(cut.seq);
        }
        self.frozen_last_seq(person)?
            .context("a leave left out its person's first device while it was current")
    }

    fn names_only_people(&self, members: &[iroh::PublicKey], epoch: u64) -> Result<bool> {
        for member in members {
            if !self.is_nameable_at(member, epoch)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// A DM's key comes from one of its members, for another, and its id is the
/// hash of exactly that member list.
/// Its members are people: the granter's person and this device's must be
/// among them.
fn is_valid_dm_grant(
    grant: &GrantBody,
    granter: &iroh::PublicKey,
    me: &iroh::PublicKey,
    context: ApplyContext<'_>,
) -> bool {
    let mut unique = grant.dm_members.clone();
    unique.sort_unstable_by_key(|member| *member.as_bytes());
    unique.dedup();
    grant.generation == 0
        && unique.len() == grant.dm_members.len()
        && (1..=MAX_DM_MEMBERS).contains(&unique.len())
        && unique.contains(granter)
        && unique.contains(me)
        && dm_id(context.workspace_id, &unique) == grant.channel
}
