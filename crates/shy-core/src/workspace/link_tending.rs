//! What the device that confirmed a link does with it after each sync pass,
//! until the admin's app adds the new device or the record ends: finishes
//! what a restart left undone, vouches again for a certificate that went
//! stale, cancels a link whose hand-over never went up, and clears the
//! link's objects from the bucket once nobody needs them. The slots of every
//! code this device showed, confirmed or not, are cleared the same way.

use anyhow::Result;
use iroh::PublicKey;
use tracing::warn;

use super::Workspace;
use crate::{
    membership::{
        device::DeviceCertificate,
        device_change::DeviceChange,
        link::Token,
        link_answers::{Reason, SignedOutcome},
    },
    ops::{Op, now_ms},
    storage::{PendingLink, RecordedChange},
    transport::bucket::login::Reach,
};

impl Workspace {
    pub(crate) async fn tend_pending_links(&self) -> Result<()> {
        {
            let _one_at_a_time = self.inner.pending_links_lock.lock().await;
            let pending = self.state().store.pending_links()?;
            for link in pending {
                if let Err(error) = self.tend_pending_link(link).await {
                    warn!("a confirmed link is left for the next pass: {error:#}");
                }
            }
        }
        self.clear_run_out_link_codes().await
    }

    /// Clears the slots of the codes this device showed whose answer link
    /// has run out, so nobody can use them any more; a code is forgotten
    /// only once its slots are gone.
    async fn clear_run_out_link_codes(&self) -> Result<()> {
        let run_out = self.state().store.run_out_link_codes(now_ms()?)?;
        for token in run_out {
            if let Err(error) = self.clear_link_code(&token).await {
                warn!("a run-out link code is left for the next pass: {error:#}");
            }
        }
        Ok(())
    }

    async fn clear_link_code(&self, token: &Token) -> Result<()> {
        let _no_put = self.inner.shown_link_codes_lock.lock().await;
        self.delete_code_slots(token).await?;
        #[cfg(test)]
        self.pause_code_clearing();
        self.state().store.forget_shown_link_code(token)
    }

    async fn tend_pending_link(&self, mut link: PendingLink) -> Result<()> {
        let now = now_ms()?;
        let device = link.request.device;
        let token = link.code.token;
        if now >= link.until_ms {
            self.delete_link_slots(&link).await?;
            self.delete_outcome(&token, &device).await?;
            return self.state().store.delete_pending_link(&token);
        }
        // Before anything else: a device added without its hand-over can
        // never join, so it is taken back too.
        if !link.is_refused && !link.is_handed_over {
            return self.finish_or_cancel(link).await;
        }
        let is_added = self.state().store.was_ever_member(&device)?;
        // The admin's answer first: emptying the answer slot each pass
        // must not keep this device from reading a refusal.
        if !link.is_refused && !is_added {
            // A re-vouch saved without its request op (a passing error, or
            // a crash between the two) asks now.
            if !self.has_asked_to_link(&link)? {
                self.write(Op::DeviceChange {
                    change: DeviceChange::Link {
                        token,
                        linked: link.request.linked.clone(),
                        certificate: Box::new(link.certificate.clone()),
                    },
                })?;
            }
            match self.signed_outcome(&link).await? {
                Some(Reason::Stale) => return self.vouch_again(link).await,
                Some(_) => {
                    // A removal naming the device tells the person's other
                    // devices it isn't linking any more; the admin's app
                    // ignores it, as the link is already refused.
                    if !self.has_asked_to_remove(&device)? {
                        self.write(Op::DeviceChange {
                            change: DeviceChange::Remove {
                                devices: vec![device],
                            },
                        })?;
                    }
                    link.is_refused = true;
                    return self.state().store.put_pending_link(&link);
                }
                None => {}
            }
        }
        // Someone with the bucket keys may have taken the hand-over away
        // while the new device can still read it: the same one goes up again.
        if !link.is_refused && now < link.answer_until_ms && !self.is_handover_up(&link).await? {
            link.is_handed_over = false;
            return self.finish_pending_link(link).await;
        }
        if is_added {
            // The new device may not have fetched its hand-over yet: the slots
            // stay while the answer link works, then go with the record.
            if now < link.answer_until_ms {
                return Ok(());
            }
            self.delete_link_slots(&link).await?;
            self.delete_outcome(&token, &device).await?;
            return self.state().store.delete_pending_link(&token);
        }
        if now >= link.answer_until_ms && !link.are_slots_deleted {
            self.delete_link_slots(&link).await?;
            link.are_slots_deleted = true;
            self.state().store.put_pending_link(&link)?;
        }
        Ok(())
    }

    /// The admin's outcome for this link's current certificate, if it
    /// signed one. An outcome for an earlier certificate is passed over.
    async fn signed_outcome(&self, link: &PendingLink) -> Result<Option<Reason>> {
        let (token, device) = (&link.code.token, &link.request.device);
        let Some(bytes) = self.bucket().link_reply(token, device, "outcome").await? else {
            return Ok(None);
        };
        let (admin, workspace_id) = (link.code.admin_signer(), &link.code.workspace_id);
        let outcome = SignedOutcome::decode(&bytes)
            .and_then(|signed| Ok(signed.read(&admin, workspace_id, token, device)?.clone()));
        match outcome {
            Ok(outcome) if outcome.certificate_hash == link.certificate.certificate.hash()? => {
                Ok(Some(outcome.reason))
            }
            Ok(_) => Ok(None),
            Err(error) => {
                warn!("ignoring a link outcome the admin didn't sign: {error:#}");
                Ok(None)
            }
        }
    }

    /// Vouches for the same device again at the current epoch and asks
    /// again, unless the person has removed it since.
    async fn vouch_again(&self, mut link: PendingLink) -> Result<()> {
        if self.has_asked_to_remove(&link.request.device)? {
            link.is_refused = true;
            return self.state().store.put_pending_link(&link);
        }
        link.certificate = DeviceCertificate::vouch_as(
            &self.inner.signing_keys,
            &self.inner.config.workspace_id,
            self.my_person(),
            link.request.device,
            self.state().mls.epoch()?,
            link.request.linked.acceptance.clone(),
        )?;
        self.state().store.put_pending_link(&link)?;
        self.finish_pending_link(link).await
    }

    /// Finishes a link a restart interrupted while the new device can still
    /// read its hand-over, and otherwise cancels it, or removes the device
    /// if it was added already, since it can never join.
    async fn finish_or_cancel(&self, link: PendingLink) -> Result<()> {
        if now_ms()? < link.answer_until_ms {
            return self.finish_pending_link(link).await;
        }
        let token = link.code.token;
        if !self.has_asked_to_link(&link)? {
            return self.state().store.delete_pending_link(&token);
        }
        if !self.has_asked_to_remove(&link.request.device)? {
            self.write(Op::DeviceChange {
                change: DeviceChange::Remove {
                    devices: vec![link.request.device],
                },
            })?;
        }
        let mut link = link;
        link.is_refused = true;
        self.state().store.put_pending_link(&link)
    }

    /// Whether the person still asks to remove `device`: a removal naming it
    /// by one of their devices that is still a member and not frozen. The
    /// admin's app acts on such a request even after other commits moved
    /// the epoch.
    pub(crate) fn has_asked_to_remove(&self, device: &iroh::PublicKey) -> Result<bool> {
        Ok(!self.live_removals_naming(device)?.is_empty())
    }

    /// Whether to show the person's removal of `device` as under way: a live
    /// removal written in the current epoch. Once the epoch moves and the
    /// device is still there, the person may ask again.
    pub(super) fn is_being_removed(&self, device: &iroh::PublicKey) -> Result<bool> {
        let epoch = self.state().mls.epoch()?;
        Ok(self
            .live_removals_naming(device)?
            .iter()
            .any(|removal| removal.epoch >= epoch))
    }

    /// The removals naming `device` that can still count: written by one of
    /// the person's devices that is a member now and not frozen. Members
    /// can't see which requests the admin's app skipped, so callers that
    /// show or skip a removal also look at the epoch it was written in.
    pub(super) fn live_removals_naming(&self, device: &iroh::PublicKey) -> Result<Vec<RecordedChange>> {
        let person = self.my_person();
        let state = self.state();
        let mut live = Vec::new();
        for change in state.store.device_changes()? {
            let names_it =
                matches!(&change.change, DeviceChange::Remove { devices } if devices.contains(device));
            if change.person == person
                && names_it
                && state.mls.is_member(&change.author)?
                && state.store.frozen_last_seq(&change.author)?.is_none()
            {
                live.push(change);
            }
        }
        Ok(live)
    }

    /// Whether the answer slot holds the very hand-over this device put up:
    /// one someone removed or overwrote goes up again.
    async fn is_handover_up(&self, link: &PendingLink) -> Result<bool> {
        let folder = self.link_folder(&link.code.token)?;
        let answer = self.bucket().link_slot(&folder, "answer").await?;
        Ok(answer
            .zip(link.handover.as_ref())
            .is_some_and(|(answer, handover)| answer.as_ref() == handover.as_slice()))
    }

    async fn delete_link_slots(&self, link: &PendingLink) -> Result<()> {
        if link.are_slots_deleted {
            return Ok(());
        }
        self.delete_code_slots(&link.code.token).await
    }

    #[cfg(test)]
    fn pause_code_clearing(&self) {
        let pause = self
            .inner
            .code_clearing_pause
            .lock()
            .expect("code clearing pause lock")
            .take();
        if let Some((paused, resume)) = pause {
            let _ = paused.send(());
            let _ = resume.recv();
        }
    }

    async fn delete_code_slots(&self, token: &Token) -> Result<()> {
        // A code from before this device wrote with a pass: its slots are
        // where a pass doesn't reach.
        let has_own_place = self.state().store.link_folder(token)?.is_some();
        if !has_own_place && self.bucket().reach() != Reach::Everywhere {
            return Ok(());
        }
        let (bucket, folder) = (self.bucket(), self.link_folder(token)?);
        bucket.delete_link_slot(&folder, "request").await?;
        bucket.delete_link_slot(&folder, "answer").await
    }

    /// The admin's answer about the link. A device with a write pass can't
    /// reach it: the admin's app deletes it once the record ends there.
    async fn delete_outcome(&self, token: &Token, device: &PublicKey) -> Result<()> {
        match self.bucket().reach() {
            Reach::Everywhere => self.bucket().delete_link_reply(token, device, "outcome").await,
            Reach::OwnPlaces(_) => Ok(()),
        }
    }
}
