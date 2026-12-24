//! Members apply the admin's commits, in epoch order, as they appear.

use std::sync::atomic::Ordering;

use anyhow::{Context, Result, ensure};
use tracing::warn;

use super::{
    commit,
    mls::{MapKeyMismatch, Mls},
};
use crate::{
    transport::{bucket::login::Reach, read_failures::is_unreadable_object},
    views::Change,
    workspace::{State, Workspace},
};

pub(crate) const ANOTHER_ADMIN_DEVICE: &str = "Your admin key signed a change this device never made: another device is acting as admin, or this one was restored from an old recovery snapshot. Keep only one admin device.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommitOutcome {
    MovedOn,
    RemovedSelf,
}

impl Workspace {
    pub(crate) async fn follow_admin_commits(&self) -> Result<()> {
        self.finish_unsettled_epoch()?;
        if self.is_admin() {
            return Ok(());
        }
        loop {
            let epoch = {
                let state = self.state();
                if !state.mls.is_active() {
                    return Ok(());
                }
                state.mls.epoch()?
            };
            let Some(bytes) = self.bucket().commit(epoch).await? else {
                return Ok(());
            };
            if self.apply_admin_commit(epoch, &bytes)? == CommitOutcome::RemovedSelf {
                return Ok(());
            }
        }
    }

    /// Finishes a commit whose merge or settling failed, then seals the
    /// grants it owes while they still can be.
    pub(crate) fn finish_unsettled_epoch(&self) -> Result<()> {
        let (is_finished, sealed) = {
            let mut state = self.state();
            let is_finished = state
                .finish_unsettled_epoch(&self.inner.config)
                .context("can't finish the last membership change")?;
            let sealed = self
                .seal_owed_grants(&mut state)
                .context("can't seal the grants the last membership change owes");
            (is_finished, sealed)
        };
        let sealed_now = sealed.as_ref().copied().unwrap_or_default();
        // Memory forgets a late commit at a restart; an owed grant still says so.
        if (is_finished || sealed_now.has_sealed) && self.is_admin() {
            self.inner.has_late_commit.store(true, Ordering::SeqCst);
        }
        if is_finished || sealed_now.has_accepted {
            self.emit(Change::Members);
        }
        if sealed?.has_accepted {
            self.emit(Change::Invites);
        }
        Ok(())
    }

    /// Applies the admin's commit that moves us on from `epoch`, wherever
    /// its bytes came from: they're checked against the admin's signature.
    ///
    /// Everything that can be checked before MLS processes it is; only what
    /// MLS itself reveals (who signed it, which pre-shared keys it carries)
    /// is checked after. MLS processes and merges it in one transaction, so
    /// a refusal or a failed write (a full disk) leaves MLS as it was, and
    /// the commit can be tried again. What the commit froze is settled after
    /// the merge, by [`State::record_epoch`](crate::workspace::State::record_epoch).
    pub(crate) fn apply_admin_commit(&self, epoch: u64, bytes: &[u8]) -> Result<CommitOutcome> {
        let admin = self.inner.config.admin;
        // An epoch left half settled (a crash, a full disk) is finished first.
        self.state().record_epoch(&self.inner.config)?;
        let admin_signer = self.state().store.credential_signer(&admin)?;
        let verified = commit::verify(bytes, epoch, &admin_signer)
            .with_context(|| format!("ignoring invalid commit for epoch {epoch}"))?;
        let map_key = self
            .check_binding(epoch, &verified)
            .with_context(|| format!("ignoring invalid commit for epoch {epoch}"))?;
        let outcome = {
            let mut state = self.state();
            ensure!(state.mls.epoch()? == epoch, "the commit is for another epoch");
            state.mls.store_map_key(&map_key)?;
            state.save_commit(epoch, bytes)?;
            let state = &mut *state;
            let check_signer = |signer: &_| state.store.check_signing_key(signer);
            let mut processed = state.mls.process_commit(&verified.commit, &admin, check_signer);
            if processed
                .as_ref()
                .is_err_and(|error| error.downcast_ref::<MapKeyMismatch>().is_some())
            {
                // Our map may be damaged. It is a function of the grant and
                // the commits followed, so recompute it and try once more.
                let workspace_id = &self.inner.config.workspace_id;
                state.store.recompute_device_map(workspace_id, &admin)?;
                let recomputed = state.map_key(verified.rules, workspace_id, epoch, &verified.frozen)?;
                if recomputed != map_key {
                    state.mls.store_map_key(&recomputed)?;
                    processed = state.mls.process_commit(&verified.commit, &admin, check_signer);
                }
            }
            let outcome = match processed {
                Ok(outcome) => outcome,
                Err(error) => {
                    // Nothing was used up; the saved record is never
                    // republished (see `republish_commits`), and the
                    // admin's repair replaces it.
                    state.record_epoch(&self.inner.config)?;
                    return Err(error.context(format!("ignoring invalid commit for epoch {epoch}")));
                }
            };
            state.record_epoch(&self.inner.config)?;
            let removed: Vec<_> = verified.frozen.iter().map(|frozen| frozen.member).collect();
            self.note_removed_devices(&state.store, &removed)?;
            outcome
        };
        // At once, so the views don't lag; a failure is retried every pass.
        if let Err(error) = self.finish_view_work() {
            warn!("the views will catch up with the removal at the next pass: {error:#}");
        }
        self.forget_skipped_segments();
        if outcome.removed_self {
            self.mark_removed();
            self.emit(Change::Removed);
            return Ok(CommitOutcome::RemovedSelf);
        }
        self.emit(Change::Members);
        Ok(CommitOutcome::MovedOn)
    }

    /// Notes the person's own devices a followed commit removed, for their
    /// own screens.
    pub(crate) fn note_removed_devices(
        &self,
        store: &crate::storage::Store,
        removed: &[iroh::PublicKey],
    ) -> Result<()> {
        let now = crate::ops::now_ms()?;
        for device in removed {
            if *device != self.me() && store.person_of(device)? == self.my_person() {
                store.note_device(device, crate::storage::DeviceNoticeKind::Removed, now)?;
            }
        }
        Ok(())
    }

    /// Does what freezing removed members' logs left for the views, and
    /// tells the screens if they changed. Retried at every pass until done.
    pub(crate) fn finish_view_work(&self) -> Result<()> {
        let is_changed = self.state().store.finish_view_work(self.apply_context())?;
        if is_changed {
            self.emit_all_views_changed()?;
        }
        Ok(())
    }

    /// Checks the commit's authenticated data against the wrapper's lists,
    /// before the commit is saved or MLS sees it: a wrapper whose lists
    /// don't match is junk, and the right one may come later. Returns this
    /// device's digest of the device map, the key MLS needs to follow the
    /// commit.
    fn check_binding(&self, epoch: u64, verified: &commit::VerifiedCommit) -> Result<[u8; 32]> {
        let binding = Mls::commit_binding(&verified.commit)?;
        let state = self.state();
        ensure!(state.mls.epoch()? == epoch, "the commit is for another epoch");
        let from_epoch_key = state.mls.epoch_key()?;
        let certificates = verified.certificates(epoch, &from_epoch_key)?;
        let expected = commit::lists_hash(&from_epoch_key, epoch, &verified.frozen, &certificates)?;
        ensure!(binding == expected, "the commit's lists don't match the commit");
        state.map_key(
            verified.rules,
            &self.inner.config.workspace_id,
            epoch,
            &verified.frozen,
        )
    }

    /// Re-uploads any admin commit we know of that is missing or altered in
    /// the bucket. Every member does this, so deleting commit slots (to make
    /// a stale recovery snapshot look current) gets undone. Commits are
    /// admin-signed, so anyone may re-upload them. On the admin's device it
    /// also clears the next commit slot of anything the admin didn't put
    /// there.
    /// One listing tells which slots changed since we last found them
    /// right; only those are fetched and compared. A slot that can't be read
    /// is written over: anyone with the bucket keys can put an object there
    /// that a plain GET is refused, to keep members from following.
    /// Not on a device with a write pass: nobody without the main key could
    /// have changed a slot, and it can't write one.
    pub(crate) async fn republish_commits(&self) -> Result<()> {
        if self.bucket().reach() != Reach::Everywhere {
            return Ok(());
        }
        // Before the commits are read, so one finished meanwhile is put up
        // by a later pass.
        let had_late_commit = self.inner.has_late_commit.swap(false, Ordering::SeqCst);
        let republished = self.republish_known_commits().await;
        let is_still_due = match &republished {
            Ok(is_holding_back) => *is_holding_back,
            Err(_) => had_late_commit,
        };
        if is_still_due {
            self.inner.has_late_commit.store(true, Ordering::SeqCst);
        }
        republished.map(|_| ())
    }

    /// Puts up the admin's commits finished too late for their own change
    /// to upload, and nudges peers to follow them. Only once the recovery
    /// snapshot that covers them is up.
    pub(crate) async fn publish_late_commits(&self) -> Result<()> {
        if !self.inner.has_late_commit.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.republish_commits().await?;
        self.nudge_peers().await;
        Ok(())
    }

    /// Returns whether it held back a commit the last recovery snapshot
    /// doesn't cover yet.
    async fn republish_known_commits(&self) -> Result<bool> {
        // Only commits this device has left behind: a saved one that MLS then
        // refused must never be written back over the admin's repair.
        // Nor any the last recovery snapshot doesn't cover yet, whatever
        // finished since it was taken: a restore from it would split the
        // group.
        let (records, is_holding_back, foreign_slot) = {
            let state = self.state();
            let current = state.mls.epoch()?;
            let covered = Workspace::commits_the_snapshot_covers(&state.store)?;
            let foreign_slot = match self.is_admin() {
                true => unsaved_next_slot(&state)?,
                false => None,
            };
            let mut records = state.store.commit_records()?;
            records.retain(|(from_epoch, _)| {
                *from_epoch < current && covered.is_none_or(|covered| *from_epoch < covered)
            });
            (
                records,
                covered.is_some_and(|covered| covered < current),
                foreign_slot,
            )
        };
        let listed: std::collections::HashMap<u64, String> =
            self.bucket().listed_commits().await?.into_iter().collect();
        for (from_epoch, signed) in records {
            let listed_version = listed.get(&from_epoch);
            let verified = self.verified_commits().get(&from_epoch).cloned();
            if listed_version.is_some() && listed_version == verified.as_ref() {
                continue;
            }
            // Verified at the version the bytes were read at, not the one
            // listed: the slot may change in between.
            let fetched = match self.bucket().commit_versioned(from_epoch).await {
                Ok(fetched) => fetched,
                Err(error) => {
                    tracing::warn!(
                        "commit slot {from_epoch} can't be read, so it is written again: {error:#}"
                    );
                    None
                }
            };
            match fetched {
                Some((bytes, version)) if bytes.as_ref() == signed.as_slice() => {
                    self.verified_commits().insert(from_epoch, version);
                }
                _ => self.bucket().put_commit(from_epoch, signed).await?,
            }
        }
        let has_commit_from_another_admin_device = match foreign_slot.filter(|slot| listed.contains_key(slot))
        {
            Some(slot) if self.is_signed_with_my_admin_key(slot).await? => true,
            Some(slot) => {
                self.clear_foreign_commit(slot).await?;
                false
            }
            None => false,
        };
        self.inner
            .has_commit_from_another_admin_device
            .store(has_commit_from_another_admin_device, Ordering::SeqCst);
        Ok(is_holding_back)
    }

    /// Refuses a commit of the admin's own while its next slot holds a
    /// commit signed with its key that it never made: writing over that one
    /// could leave members who followed it and members who didn't in
    /// different groups. An object it can't read doesn't stop it: anyone
    /// with the bucket keys could put one there that a plain GET is refused,
    /// and so block every commit, their own removal too. A read that fails on
    /// the way makes it wait, as the slot may hold another device's commit.
    pub(crate) async fn ensure_no_commit_from_another_admin_device(&self) -> Result<()> {
        let Some(slot) = unsaved_next_slot(&self.state())? else {
            return Ok(());
        };
        let has_commit_from_another_admin_device = match self.is_signed_with_my_admin_key(slot).await {
            Ok(is_signed) => is_signed,
            Err(error) if is_unreadable_object(&error) => {
                warn!(
                    "the admin's next commit slot holds an object it can't read; committing over it: {error:#}"
                );
                false
            }
            Err(error) => {
                return Err(
                    error.context("couldn't check the admin's next commit slot before committing; try again")
                );
            }
        };
        self.inner
            .has_commit_from_another_admin_device
            .store(has_commit_from_another_admin_device, Ordering::SeqCst);
        ensure!(!has_commit_from_another_admin_device, ANOTHER_ADMIN_DEVICE);
        Ok(())
    }

    /// Whether a commit slot holds a commit signed with this device's admin
    /// key, under rules this version knows or newer ones. In the admin's
    /// next slot, one it never saved means a second device holds the
    /// admin's key, or this one was restored from an old snapshot: it is
    /// never cleared.
    async fn is_signed_with_my_admin_key(&self, slot: u64) -> Result<bool> {
        let Some(bytes) = self.bucket().commit(slot).await? else {
            return Ok(false);
        };
        let verified = commit::verify(&bytes, slot, &self.inner.signing_keys.signer_id());
        Ok(match verified {
            Ok(_) => true,
            Err(error) => error.downcast_ref::<commit::NewerCommit>().is_some(),
        })
    }

    /// Clears the admin's next commit slot, which holds something this
    /// device never saved: members would wait on it, and one claiming a
    /// newer format asks them to update, until the admin's next commit.
    async fn clear_foreign_commit(&self, slot: u64) -> Result<()> {
        warn!("the admin's next commit slot holds something the admin didn't put there; clearing it");
        self.bucket().delete_commit(slot).await
    }

    fn verified_commits(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<u64, String>> {
        self.inner
            .verified_commits
            .lock()
            .expect("verified commits lock poisoned by an earlier panic")
    }

    fn emit_all_views_changed(&self) -> Result<()> {
        let changes = self.state().store.all_view_changes()?;
        for change in changes {
            self.emit(change);
        }
        Ok(())
    }
}

/// The admin's next commit slot, unless this device saved a commit for it:
/// the admin saves each commit before it uploads it, so whatever is in an
/// unsaved slot isn't one this device made.
fn unsaved_next_slot(state: &State) -> Result<Option<u64>> {
    let current = state.mls.epoch()?;
    Ok(state.store.commit_record(current)?.is_none().then_some(current))
}
