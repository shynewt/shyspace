//! Creating private channels and DMs, changing who is in them, and sealing
//! their content.

use std::cell::Cell;

use anyhow::{Context, Result, bail, ensure};
use iroh::PublicKey;
use tracing::warn;

use super::{
    crypto::{ChannelKey, Granting, Slot, commitment, new_channel_key, seal, wrap_key},
    ids::{
        MAX_DM_MEMBERS, PrivateKind, dm_id, private_channel_id, private_channel_id_listing_devices,
        private_kind,
    },
    ops::{
        DeviceCut, FirstMember, GrantBody, Invitee, MAX_WRAPS_PER_GRANT, OpRef, OwnerChange, PrivateBody,
        PrivateOp,
    },
    owner_log::Verdict,
    person_secrets::{PrivateAccess, SECRETS_AWAITED},
};
use crate::{
    ops::{EntityId, Op, normalize_channel_name},
    storage::{Ending, Store, StoredKey},
    views::parse_member_id,
    workspace::{EpochMoved, OpMaker, OwnPrivateOpDidntCount, READING_ONLY, Workspace},
};

impl Workspace {
    /// Private actions wait until this device holds its person's current
    /// secret: a key it granted before then would go to a key it can't open.
    fn ensure_holds_person_secrets(&self) -> Result<()> {
        match self.private_access()? {
            PrivateAccess::Ready => Ok(()),
            PrivateAccess::AwaitingSecrets => bail!(SECRETS_AWAITED),
            PrivateAccess::NotAdded => bail!(READING_ONLY),
        }
    }

    /// A private channel only you and `members` (member ids) can read. You
    /// own it: you add and remove people.
    pub fn create_private_channel(&self, name: &str, members: &[String]) -> Result<EntityId> {
        self.ensure_holds_person_secrets()?;
        let name = normalize_channel_name(name)?;
        let others = self.members_to_seal_for(members)?;
        retrying_when_the_epoch_moves(|| self.write_creation(&name, &others))
    }

    /// Writes a new channel's first key and its creation together.
    fn write_creation(&self, name: &str, others: &[PublicKey]) -> Result<EntityId> {
        let me = self.me();
        let present = self.present()?;
        let invitees: Vec<Invitee> = {
            let state = self.state();
            others
                .iter()
                .map(|member| {
                    Ok(Invitee {
                        member: *member,
                        after_seq: state.store.last_seq(member)?,
                    })
                })
                .collect::<Result<_>>()?
        };
        let person = self.my_person();
        let creator_siblings = self.current_devices_of(&present, &person, Some(&me))?;
        let members: Vec<FirstMember> = invitees
            .iter()
            .map(|invitee| {
                Ok(FirstMember {
                    invitee: *invitee,
                    siblings: self.current_devices_of(&present, &invitee.member, Some(&invitee.member))?,
                })
            })
            .collect::<Result<_>>()?;
        let key = new_channel_key();
        let announced = commitment(&key);
        let lists_devices =
            !creator_siblings.is_empty() || members.iter().any(|member| !member.siblings.is_empty());
        let (channel, creation) = match lists_devices {
            true => (
                private_channel_id_listing_devices(&me, &announced, name, &creator_siblings, &members)?,
                PrivateOp::CreateWithDevices {
                    name: name.to_owned(),
                    commitment: announced,
                    creator_siblings,
                    members,
                },
            ),
            false => (
                private_channel_id(&me, &announced, name, &invitees)?,
                PrivateOp::Create {
                    name: name.to_owned(),
                    commitment: announced,
                    members: invitees,
                },
            ),
        };
        let mut recipients = others.to_vec();
        recipients.push(person);
        let first_key = StoredKey {
            channel: channel.clone(),
            generation: 1,
            key,
        };
        // Written together: a creation that can't be written takes its key
        // back with it.
        let mut makers = self.grant_makers(&channel, &[(1, key)], &recipients, &[])?;
        makers.push(self.sealed_maker(first_key, creation));
        self.write_together_in(makers, Some(present.epoch))?;
        Ok(channel)
    }

    /// Adds someone to a private channel you own. They can read its history.
    pub fn add_to_private_channel(&self, channel: &str, member_id: &str) -> Result<()> {
        self.ensure_holds_person_secrets()?;
        self.ensure_owner(channel)?;
        let [member] = self.members_to_seal_for(&[member_id.to_owned()])?[..] else {
            bail!("pick someone other than yourself");
        };
        let (is_listed, has_left) = {
            let store = &self.state().store;
            (
                store.owner_membership(channel, &member)?.is_some(),
                !store.private_members(channel, Ending::Left)?.contains(&member),
            )
        };
        ensure!(!is_listed || has_left, "they are already in this channel");
        // Someone who left still counts until the owner removes them, which
        // also makes a key they don't have.
        if is_listed {
            self.rotate(channel, Some(member))?;
        }
        self.retrying_a_stale_form(channel, |wrote_named| {
            let (keys, after_seq, latest, position) = {
                let store = &self.state().store;
                (
                    store.vouched_keys(channel)?,
                    store.last_seq(&member)?,
                    store.latest_generation(channel)?,
                    store.next_position(channel)?,
                )
            };
            let writing_key = self.writing_key(channel)?;
            let history: Vec<(u64, ChannelKey)> = keys.iter().map(|key| (key.generation, key.key)).collect();
            // Written together: a refused add takes its grant back with it.
            let mut makers = self.grant_makers(channel, &history, &[member], &[])?;
            let (add, epoch) = self.owner_op_in_form(
                channel,
                PrivateOp::Add {
                    invitee: Invitee { member, after_seq },
                    from_generation: latest,
                    position,
                },
            )?;
            wrote_named.set(matches!(add, PrivateOp::Owner { .. }));
            makers.push(self.sealed_maker(writing_key, add));
            self.write_together_in(makers, epoch)
        })
    }

    /// Removes someone from a private channel you own. They keep what they
    /// already read; a new key keeps them out of what comes next.
    pub fn remove_from_private_channel(&self, channel: &str, member_id: &str) -> Result<()> {
        self.ensure_holds_person_secrets()?;
        let member = parse_member_id(member_id)?;
        ensure!(
            member != self.my_person(),
            "to leave a channel you own, hand it over first"
        );
        ensure!(
            self.state().store.owner_membership(channel, &member)?.is_some(),
            "they aren't in this channel"
        );
        self.rotate(channel, Some(member))
    }

    /// Starts a new key for a private channel you own, for its current members.
    pub fn rotate_private_channel_key(&self, channel: &str) -> Result<()> {
        self.ensure_holds_person_secrets()?;
        self.rotate(channel, None)
    }

    fn rotate(&self, channel: &str, removing: Option<PublicKey>) -> Result<()> {
        self.rotate_granting_history(channel, removing, &[])
    }

    /// Rotates `channel`'s key, and grants every earlier key too to
    /// `history_for`, people whose new person key holds none of them.
    fn rotate_granting_history(
        &self,
        channel: &str,
        removing: Option<PublicKey>,
        history_for: &[PublicKey],
    ) -> Result<()> {
        self.ensure_owner(channel)?;
        let (recipients, generation, last_seq, history) = {
            let store = &self.state().store;
            let recipients: Vec<PublicKey> = store
                .private_members(channel, Ending::Left)?
                .into_iter()
                .filter(|member| Some(*member) != removing)
                .collect();
            let last_seq = removing.map(|member| store.last_seq(&member)).transpose()?;
            let history: Vec<(u64, ChannelKey)> = store
                .vouched_keys(channel)?
                .into_iter()
                .map(|key| (key.generation, key.key))
                .collect();
            (
                recipients,
                store.latest_generation(channel)? + 1,
                last_seq,
                history,
            )
        };
        let key = new_channel_key();
        let commitment = commitment(&key);
        // Written together: a rotation that doesn't go through leaves no key
        // granted behind.
        let grant = || {
            let mut makers = self.grant_makers(channel, &[(generation, key)], &recipients, &[])?;
            if !history_for.is_empty() {
                makers.extend(self.grant_makers(channel, &history, history_for, &[])?);
            }
            Ok(makers)
        };
        let rotation = |position| match (removing, last_seq) {
            (Some(member), Some(last_seq)) => PrivateOp::Remove {
                member,
                last_seq,
                generation,
                commitment,
                position,
            },
            _ => PrivateOp::Rotate {
                generation,
                commitment,
                position,
            },
        };
        self.write_owner_op_with(channel, rotation, grant)
    }

    /// Leaves a private channel. Its owner hands it over first, unless
    /// they're the last one in it.
    pub fn leave_private_channel(&self, channel: &str) -> Result<()> {
        self.ensure_holds_person_secrets()?;
        {
            let store = &self.state().store;
            let is_owner = store.current_owner(channel)? == Some(self.my_person());
            let others = store
                .private_members(channel, Ending::Left)?
                .len()
                .saturating_sub(1);
            ensure!(
                !is_owner || others == 0,
                "hand the channel over before leaving it"
            );
        }
        retrying_when_the_epoch_moves(|| self.write_leave(channel))
    }

    /// Writes a leave, listing this device's siblings' last ops when it has
    /// any.
    fn write_leave(&self, channel: &str) -> Result<()> {
        let present = self.present()?;
        let siblings = self.current_devices_of(&present, &self.my_person(), Some(&self.me()))?;
        let leave = match siblings.is_empty() {
            true => PrivateOp::Leave,
            false => PrivateOp::LeaveWithSiblings { siblings },
        };
        let key = self.writing_key(channel)?;
        self.write_together_in(vec![self.sealed_maker(key, leave)], Some(present.epoch))
    }

    /// The workspace's current devices and its epoch, read together, so ops
    /// listing devices are sealed in the epoch the list is true of.
    fn present(&self) -> Result<Present> {
        let state = self.state();
        let present = Present {
            devices: state.mls.members()?,
            epoch: state.mls.epoch()?,
        };
        #[cfg(test)]
        if self
            .inner
            .stale_present_once
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            let mut people = Vec::new();
            for device in present.devices {
                if state.store.person_of(&device)? == device {
                    people.push(device);
                }
            }
            return Ok(Present {
                devices: people,
                epoch: present.epoch - 1,
            });
        }
        Ok(present)
    }

    /// `person`'s devices among `present`'s, but `except`, each with the last
    /// op of theirs this device holds.
    fn current_devices_of(
        &self,
        present: &Present,
        person: &PublicKey,
        except: Option<&PublicKey>,
    ) -> Result<Vec<DeviceCut>> {
        let store = &self.state().store;
        store
            .devices_of(person)?
            .into_iter()
            .filter(|device| present.devices.contains(device) && Some(device) != except)
            .map(|device| {
                Ok(DeviceCut {
                    device,
                    seq: store.last_seq(&device)?,
                })
            })
            .collect()
    }

    /// `change` with the devices it lists filled in, from `present`.
    fn listing_devices(&self, present: &Present, change: OwnerChange) -> Result<OwnerChange> {
        let (me, person) = (self.me(), self.my_person());
        Ok(match change {
            OwnerChange::Add {
                invitee,
                from_generation,
                ..
            } => OwnerChange::Add {
                siblings: self.current_devices_of(present, &invitee.member, Some(&invitee.member))?,
                invitee,
                from_generation,
            },
            OwnerChange::Remove {
                member,
                last_seq,
                generation,
                commitment,
                ..
            } => OwnerChange::Remove {
                siblings: self.current_devices_of(present, &member, Some(&member))?,
                member,
                last_seq,
                generation,
                commitment,
            },
            OwnerChange::HandOver { to, .. } => OwnerChange::HandOver {
                old_siblings: self.current_devices_of(present, &person, Some(&me))?,
                new_devices: self.current_devices_of(present, &to, None)?,
                to,
            },
            OwnerChange::Claim { .. } => OwnerChange::Claim {
                siblings: self.current_devices_of(present, &person, Some(&me))?,
            },
            rotate @ OwnerChange::Rotate { .. } => rotate,
        })
    }

    /// Makes another member the channel's owner.
    pub fn hand_over_private_channel(&self, channel: &str, member_id: &str) -> Result<()> {
        self.ensure_holds_person_secrets()?;
        self.ensure_owner(channel)?;
        let to = parse_member_id(member_id)?;
        ensure!(to != self.my_person(), "you already own this channel");
        self.write_owner_op(channel, |position| PrivateOp::HandOver { to, position })
    }

    /// The DM with exactly these members (member ids) and you. Opening it
    /// again finds the same one.
    pub fn open_dm(&self, members: &[String]) -> Result<EntityId> {
        self.ensure_holds_person_secrets()?;
        let mut everyone = self.members_to_seal_for(members)?;
        everyone.push(self.my_person());
        everyone.sort_unstable_by_key(|member| *member.as_bytes());
        ensure!(
            (2..=MAX_DM_MEMBERS).contains(&everyone.len()),
            "a DM is you and 1 to {} others",
            MAX_DM_MEMBERS - 1
        );
        let channel = dm_id(&self.inner.config.workspace_id, &everyone);
        if !self.state().store.channel_keys(Some(&channel))?.is_empty() {
            return Ok(channel);
        }
        self.grant(&channel, &[(0, new_channel_key())], &everyone, &everyone)?;
        Ok(channel)
    }

    /// Your notes to yourself: a DM whose only member is you, made the first
    /// time and shared by all your devices. Its key is granted to you alone,
    /// so only you can read or write it.
    pub fn open_notes(&self) -> Result<EntityId> {
        self.ensure_holds_person_secrets()?;
        let me = self.my_person();
        let channel = dm_id(&self.inner.config.workspace_id, &[me]);
        if !self.state().store.channel_keys(Some(&channel))?.is_empty() {
            return Ok(channel);
        }
        self.grant(&channel, &[(0, new_channel_key())], &[me], &[me])?;
        Ok(channel)
    }

    /// Takes over channels whose removed owner we succeed, passes on those
    /// we own but left, and on channels we own keeps out who left or was
    /// removed from the workspace: the owner removes them, which makes a key
    /// they don't get.
    pub(crate) fn tend_private_channels(&self) -> Result<()> {
        let workspace_people = self.current_people()?;
        let channel_ids = self.state().store.private_channel_ids()?;
        // One channel's upkeep failing mustn't hold up the rest; the first
        // failure is reported once all are done, and the next pass tries
        // again.
        let mut first_failure = None;
        for channel in channel_ids {
            if private_kind(&channel) != Some(PrivateKind::Channel) {
                continue;
            }
            if let Err(error) = self.tend_channel(&channel, &workspace_people) {
                warn!("a private channel's upkeep failed: {error:#}");
                first_failure.get_or_insert(error);
            }
        }
        first_failure.map_or(Ok(()), Err)
    }

    /// One private channel's upkeep: this member's own duties there, and an
    /// owner's.
    fn tend_channel(&self, channel: &str, workspace_people: &[PublicKey]) -> Result<()> {
        if self
            .state()
            .store
            .may_have_been_removed(channel, &self.my_person())?
        {
            return Ok(());
        }
        let mut first_failure = None;
        for duty in [Self::confirm_joined, Self::leave_again_if_owed] {
            if let Err(error) = duty(self, channel) {
                warn!("a private channel's upkeep failed: {error:#}");
                first_failure.get_or_insert(error);
            }
        }
        let owned = self.tend_ownership(channel, workspace_people);
        match first_failure {
            Some(error) => Err(error),
            None => owned,
        }
    }

    /// An owner's upkeep of `channel`: claiming it as a successor, passing it
    /// on, removing who left, and rotating after a dropped add.
    fn tend_ownership(&self, channel: &str, workspace_people: &[PublicKey]) -> Result<()> {
        let me = self.my_person();
        self.claim_if_successor(channel)?;
        if self.ensure_owner(channel).is_err() || self.pass_on_if_left(channel, workspace_people)? {
            return Ok(());
        }
        let to_remove: Vec<PublicKey> = {
            let store = &self.state().store;
            let staying = store.private_members(channel, Ending::Left)?;
            store
                .private_members(channel, Ending::RemovedByOwner)?
                .into_iter()
                .filter(|member| {
                    *member != me && (!staying.contains(member) || !workspace_people.contains(member))
                })
                .collect()
        };
        for member in to_remove {
            self.rotate(channel, Some(member))?;
        }
        if self.state().store.owes_a_rotation_for_a_dropped_add(channel)? {
            self.rotate(channel, None)?;
        }
        let with_new_keys = self.people_with_a_new_person_key(channel, workspace_people)?;
        if !with_new_keys.is_empty() {
            self.rotate_granting_history(channel, None, &with_new_keys)?;
        }
        Ok(())
    }

    /// The people in `channel` whose person key, made after one of their
    /// devices was removed, this device hasn't granted the channel's newest
    /// key to: the keys so far were granted to a key the removed device
    /// holds.
    fn people_with_a_new_person_key(
        &self,
        channel: &str,
        workspace_people: &[PublicKey],
    ) -> Result<Vec<PublicKey>> {
        let store = &self.state().store;
        let mut people = Vec::new();
        for member in store.private_members(channel, Ending::Left)? {
            if !workspace_people.contains(&member) {
                continue;
            }
            if let Some(counted) = store.counted_person_key(&member)?
                && counted.is_person_key
                && !store.is_rekeyed_for(channel, &counted.public)?
            {
                people.push(member);
            }
        }
        Ok(people)
    }

    /// Writes a leave again under a chain key if one we wrote turned out
    /// sealed with a lost key and we're still in `channel`.
    fn leave_again_if_owed(&self, channel: &str) -> Result<()> {
        let still_in = {
            let store = &self.state().store;
            if !store.owed_leaves()?.iter().any(|owed| owed == channel) {
                return Ok(());
            }
            store
                .private_members(channel, Ending::Left)?
                .contains(&self.my_person())
        };
        if still_in {
            self.write_leave(channel)?;
        }
        self.state().store.forget_owed_leave(channel)
    }

    /// Writes that we joined `channel` once we hold the key for our time in
    /// it and have read a message there since we were added, unless an op of
    /// ours there already shows it. Only our own reading triggers it: an add,
    /// or a re-add after a removal, alone never does.
    fn confirm_joined(&self, channel: &str) -> Result<()> {
        let (me, person) = (self.me(), self.my_person());
        let should_write = {
            let store = &self.state().store;
            match (
                store.owner_membership(channel, &person)?,
                sending_key(store, channel).ok(),
            ) {
                (Some(membership), Some(key)) => {
                    key.generation >= membership.from_generation
                        && store.private_members(channel, Ending::Left)?.contains(&person)
                        && !store.has_joined(channel, &person)?
                        && store.is_covered(channel, &me, store.next_seq(&me)?, key.generation)?
                        && store.has_read_since_added(channel, &person)?
                }
                _ => false,
            }
        };
        if should_write {
            self.write_private(channel, PrivateOp::Joined)?;
        }
        Ok(())
    }

    /// Writes our claim on `channel` if its owner was removed and we are
    /// next in line, judged exactly as every other device will judge it.
    fn claim_if_successor(&self, channel: &str) -> Result<()> {
        let verdict = {
            let state = self.state();
            let position = state.store.next_position(channel)?;
            let epoch = state.mls.epoch()?;
            state
                .store
                .judge_succession(channel, position, &self.me(), epoch)?
        };
        if matches!(verdict, Verdict::Apply) {
            self.write_owner_op(channel, |position| PrivateOp::Succeed { position })?;
        }
        Ok(())
    }

    /// An owner who left (only a successor can be one) hands the channel to
    /// the earliest member still in it. Returns whether it did.
    fn pass_on_if_left(&self, channel: &str, workspace_people: &[PublicKey]) -> Result<bool> {
        let me = self.my_person();
        let next_owner = {
            let store = &self.state().store;
            let staying = store.private_members(channel, Ending::Left)?;
            if staying.contains(&me) {
                return Ok(false);
            }
            store
                .members_in_owner_order(channel)?
                .into_iter()
                .find(|member| *member != me && staying.contains(member) && workspace_people.contains(member))
        };
        let Some(to) = next_owner else {
            return Ok(false);
        };
        self.write_owner_op(channel, |position| PrivateOp::HandOver { to, position })?;
        Ok(true)
    }

    /// Seals `op` into `channel`. A delete of someone else's message (or of
    /// the channel) is the owner's to make.
    pub(crate) fn write_private_op(&self, channel: &str, op: Op) -> Result<()> {
        match op {
            Op::Delete { id } if !self.is_my_persons(&id)? => {
                self.ensure_owner(channel)?;
                self.write_owner_op(channel, |position| PrivateOp::OwnerDelete {
                    id: id.clone(),
                    position,
                })
            }
            other => self.write_private(channel, PrivateOp::Content(other)),
        }
    }

    /// Writes the channel's next owner op.
    fn write_owner_op(&self, channel: &str, make_op: impl Fn(u64) -> PrivateOp) -> Result<()> {
        self.write_owner_op_with(channel, make_op, || Ok(Vec::new()))
    }

    /// Writes the channel's next owner op after the ops `together` makes, in
    /// one batch: all of them or none.
    fn write_owner_op_with(
        &self,
        channel: &str,
        make_op: impl Fn(u64) -> PrivateOp,
        together: impl Fn() -> Result<Vec<OpMaker<'static>>>,
    ) -> Result<()> {
        self.retrying_a_stale_form(channel, |wrote_named| {
            let position = self.state().store.next_position(channel)?;
            let (op, epoch) = self.owner_op_in_form(channel, make_op(position))?;
            wrote_named.set(matches!(op, PrivateOp::Owner { .. }));
            let key = self.writing_key(channel)?;
            let mut makers = together()?;
            makers.push(self.sealed_maker(key, op));
            self.write_together_in(makers, epoch)
        })
    }

    /// Runs `write`, an owner op's write, again once if our own op didn't
    /// count and the form to write it in changed meanwhile, or if the epoch
    /// moved between listing devices and sealing: a link can land between
    /// reading and sealing. A second miss is told plainly.
    fn retrying_a_stale_form(&self, channel: &str, write: impl Fn(&Cell<bool>) -> Result<()>) -> Result<()> {
        let didnt_count = |error: &anyhow::Error| error.downcast_ref::<OwnPrivateOpDidntCount>().is_some();
        let wrote_named = Cell::new(false);
        match write(&wrote_named) {
            Err(error) if didnt_count(&error) || error.is::<EpochMoved>() => {
                if !error.is::<EpochMoved>() && self.owner_op_must_name_parent(channel)? == wrote_named.get()
                {
                    return Err(error);
                }
                write(&wrote_named).map_err(|error| match didnt_count(&error) {
                    true => anyhow::anyhow!("Your change to this channel didn't count; try again."),
                    false => error,
                })
            }
            other => other,
        }
    }

    /// Whether the channel's next owner op must name its parent: the chain
    /// holds one that does, or someone in the workspace (this person
    /// included) has linked a device, so the op can list devices and numbered
    /// ops from a person with a linked device wouldn't count.
    fn owner_op_must_name_parent(&self, channel: &str) -> Result<bool> {
        let store = &self.state().store;
        let next = store.next_position(channel)?;
        Ok(store.has_devices()? || store.chain_names_parents_before(channel, next)?)
    }

    /// `numbered`, the channel's next owner op, in the form to write it in:
    /// naming the op it builds on once the chain holds one that does, or
    /// once this person has a linked device (numbered ones from them don't
    /// count).
    /// With the epoch the devices it lists were read in, when it lists any.
    fn owner_op_in_form(&self, channel: &str, numbered: PrivateOp) -> Result<(PrivateOp, Option<u64>)> {
        let must_name_parent = self.owner_op_must_name_parent(channel)?;
        #[cfg(test)]
        let must_name_parent = must_name_parent
            && !self
                .inner
                .stale_owner_op_form_once
                .swap(false, std::sync::atomic::Ordering::SeqCst);
        let chain_end = {
            let store = &self.state().store;
            let next = store.next_position(channel)?;
            store.position_origin(channel, next - 1)?
        };
        if !must_name_parent {
            return Ok((numbered, None));
        }
        let (device, seq) = chain_end.context("a private channel without its creation")?;
        match numbered.owner_change() {
            Some(change) => {
                let present = self.present()?;
                let op = PrivateOp::Owner {
                    after: OpRef { device, seq },
                    change: self.listing_devices(&present, change)?,
                };
                Ok((op, Some(present.epoch)))
            }
            None => Ok((
                match numbered {
                    PrivateOp::OwnerDelete { id, .. } => PrivateOp::OwnerDeleteMessage { id },
                    other => other,
                },
                None,
            )),
        }
    }

    /// Seals `op` into `channel` with the key we write there with.
    fn write_private(&self, channel: &str, op: PrivateOp) -> Result<()> {
        let key = self.writing_key(channel)?;
        self.write_sealed(key, op)
    }

    /// Makes `op`, content for `channel`, sealed with the key we write there
    /// with once its sequence number is known.
    pub(crate) fn private_content_maker(&self, channel: &str, op: Op) -> Result<OpMaker<'static>> {
        let key = self.writing_key(channel)?;
        Ok(self.sealed_maker(key, PrivateOp::Content(op)))
    }

    fn writing_key(&self, channel: &str) -> Result<StoredKey> {
        self.ensure_holds_person_secrets()?;
        match private_kind(channel) {
            Some(PrivateKind::Dm) => self.own_dm_key(channel),
            _ => {
                let store = &self.state().store;
                ensure!(
                    !store.may_have_been_removed(channel, &self.my_person())?,
                    "You may have been removed from this channel."
                );
                ensure!(
                    store.holds_newest_key(channel)?,
                    "Waiting for this channel's newest key."
                );
                sending_key(store, channel)
            }
        }
    }

    /// The key we write a DM with: the newest one this device made, else one
    /// a sibling we'd hand secrets to made (never one being removed, which
    /// may be stolen and have granted it to our person alone); made the
    /// first time, and again
    /// once someone in the DM has a new person key, as the keys so far were
    /// granted to one a removed device holds. A key someone else made may
    /// have reached only some members. Safe only while every DM grant our
    /// devices write goes to all of the DM's current members at once, as
    /// here and in `open_dm`.
    fn own_dm_key(&self, channel: &str) -> Result<StoredKey> {
        let (me, person) = (self.me(), self.my_person());
        let workspace_people = self.current_people()?;
        let siblings = self.siblings_to_hand_to()?;
        let members = {
            let store = &self.state().store;
            let members = store.dm_members(channel)?;
            let mut has_new_person_key = false;
            for member in members.iter().filter(|member| workspace_people.contains(member)) {
                if let Some(counted) = store.counted_person_key(member)? {
                    has_new_person_key |=
                        counted.is_person_key && !store.is_rekeyed_for(channel, &counted.public)?;
                }
            }
            if !has_new_person_key {
                for device in std::iter::once(me).chain(siblings) {
                    if let Some(key) = store.dm_key_granted_by(channel, &device)? {
                        return Ok(key);
                    }
                }
            }
            members
        };
        ensure!(members.contains(&person), "you aren't a member of this channel");
        let recipients: Vec<PublicKey> = members
            .iter()
            .copied()
            .filter(|member| workspace_people.contains(member))
            .collect();
        self.grant(channel, &[(0, new_channel_key())], &recipients, &members)?;
        self.state()
            .store
            .dm_key_granted_by(channel, &me)?
            .context("a DM key we just granted ourselves is missing")
    }

    fn write_sealed(&self, key: StoredKey, op: PrivateOp) -> Result<()> {
        self.write_together(vec![self.sealed_maker(key, op)])
    }

    fn sealed_maker(&self, key: StoredKey, op: PrivateOp) -> OpMaker<'static> {
        let workspace_id = self.inner.config.workspace_id.clone();
        let me = self.me();
        Box::new(move |_, seq| {
            let body = PrivateBody {
                channel: key.channel.clone(),
                generation: key.generation,
                op,
            };
            let slot = Slot {
                workspace_id: &workspace_id,
                author: &me,
                seq,
            };
            let payload = seal(key.labeled(), slot, &postcard::to_stdvec(&body)?)?;
            Ok(Op::Sealed { payload })
        })
    }

    /// Wraps each key for each recipient, in as many grants as it takes.
    fn grant(
        &self,
        channel: &str,
        keys: &[(u64, ChannelKey)],
        recipients: &[PublicKey],
        dm_members: &[PublicKey],
    ) -> Result<()> {
        self.write_together(self.grant_makers(channel, keys, recipients, dm_members)?)
    }

    /// The grants that wrap each key for each recipient, in as many ops as
    /// it takes, to be written together with what they belong to. Each
    /// recipient's key is sealed to the key counted as their person's; the
    /// first grant also notes, on this device only, that `channel`'s newest
    /// key reached each of those keys, as every caller grants it.
    fn grant_makers(
        &self,
        channel: &str,
        keys: &[(u64, ChannelKey)],
        recipients: &[PublicKey],
        dm_members: &[PublicKey],
    ) -> Result<Vec<OpMaker<'static>>> {
        let me = self.me();
        let granting = Granting {
            workspace_id: &self.inner.config.workspace_id,
            granter: &me,
        };
        let mut wraps = Vec::new();
        let mut sealed_to = Vec::new();
        for recipient in recipients {
            // Keys go to people. A device an add named before its link
            // stays listed, and gets no key of its own, rather than stopping
            // every rotation: it reads with its person's.
            if self.state().store.person_of(recipient)? != *recipient {
                continue;
            }
            let public = self
                .state()
                .store
                .counted_person_key(recipient)?
                .context("someone hasn't updated shyspace yet, so they can't join private channels")?
                .public;
            for (generation, key) in keys {
                let grant = GrantBody {
                    channel: channel.to_owned(),
                    generation: *generation,
                    key: *key,
                    dm_members: dm_members.to_vec(),
                };
                wraps.push(wrap_key(granting, &public, &postcard::to_stdvec(&grant)?)?);
            }
            sealed_to.push(public);
        }
        let mut makers: Vec<OpMaker<'static>> = Vec::new();
        for (index, chunk) in wraps.chunks(MAX_WRAPS_PER_GRANT).enumerate() {
            let wraps = chunk.to_vec();
            let noted = match index {
                0 => std::mem::take(&mut sealed_to),
                _ => Vec::new(),
            };
            let channel = channel.to_owned();
            makers.push(Box::new(move |store: &Store, _: u64| {
                for public in &noted {
                    store.record_rekeyed_for(&channel, public)?;
                }
                Ok(Op::KeyGrant { wraps })
            }));
        }
        Ok(makers)
    }

    /// People in the workspace now other than you; an id of one of a
    /// person's devices names that person.
    fn members_to_seal_for(&self, member_ids: &[String]) -> Result<Vec<PublicKey>> {
        let me = self.my_person();
        let current = self.current_people()?;
        let mut members = Vec::new();
        for id in member_ids {
            let member = self.state().store.person_of(&parse_member_id(id)?)?;
            ensure!(current.contains(&member), "{id} isn't a member of this workspace");
            if member != me && !members.contains(&member) {
                members.push(member);
            }
        }
        Ok(members)
    }

    /// Whether `id` is content our person created, on any of their devices.
    fn is_my_persons(&self, id: &str) -> Result<bool> {
        let state = self.state();
        let epoch = state.mls.epoch()?;
        state.store.is_owner(id, &self.me(), epoch)
    }

    fn ensure_owner(&self, channel: &str) -> Result<()> {
        ensure!(
            private_kind(channel) == Some(PrivateKind::Channel),
            "only private channels have owners"
        );
        ensure!(
            self.state().store.current_owner(channel)? == Some(self.my_person()),
            "only the channel's owner can do that"
        );
        Ok(())
    }
}

fn sending_key(store: &Store, channel: &str) -> Result<StoredKey> {
    store
        .vouched_keys(channel)?
        .pop()
        .context("you aren't a member of this channel")
}

/// The workspace's current devices, and the epoch they're current in.
struct Present {
    devices: Vec<PublicKey>,
    epoch: u64,
}

/// Runs `write` again once if the epoch moved between reading what it
/// lists and sealing; a second move is told plainly.
fn retrying_when_the_epoch_moves<T>(write: impl Fn() -> Result<T>) -> Result<T> {
    match write() {
        Err(error) if error.is::<EpochMoved>() => write(),
        other => other,
    }
}
