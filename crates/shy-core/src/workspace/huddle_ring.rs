//! The ring for an incoming DM huddle on this device: it starts with the
//! call and stops when this member answers or declines on any of their
//! devices, when the caller leaves, or when nobody answers in time. One ring
//! at a time.

use anyhow::{Result, ensure};
use iroh::PublicKey;

use super::{Workspace, huddles::send_to_each};
use crate::{
    huddle::{
        decline::Decline,
        media::Ringing,
        ring::{Call, IncomingHuddle, RING_MS, ring_ends, rings},
    },
    transport::direct::DirectMessage,
    views::{self, Change, member_id},
};

pub(crate) struct Ring {
    call: Call,
    /// The person the calling device belongs to, as the ring names them.
    caller_person: PublicKey,
    /// This person's devices as the ring started: one of them joining
    /// answers it.
    answerers: Vec<PublicKey>,
    caller_name: String,
    started_ms: u64,
    _sound: Ringing,
}

impl Ring {
    fn view(&self) -> views::IncomingHuddle {
        views::IncomingHuddle {
            channel: self.call.channel.clone(),
            member: member_id(&self.caller_person),
            member_name: self.caller_name.clone(),
        }
    }
}

impl Workspace {
    /// Rings for `call`, if `incoming` should. A ring already sounding is
    /// replaced.
    pub(super) fn ring_for(
        &self,
        call: Call,
        caller_person: &PublicKey,
        caller_name: &str,
        answerers: Vec<PublicKey>,
        incoming: IncomingHuddle,
    ) {
        let Some(media) = &self.inner.huddle_media else {
            return;
        };
        if !rings(incoming) || self.is_locked() {
            return;
        }
        let sound = media.ring();
        let (replaced, ringing) = {
            let mut huddles = self.huddles();
            let started_ms = huddles.now();
            let ring = Ring {
                call,
                caller_person: *caller_person,
                answerers,
                caller_name: caller_name.to_owned(),
                started_ms,
                _sound: sound,
            };
            let ringing = ring.view();
            (huddles.ringing.replace(ring), ringing)
        };
        if let Some(replaced) = replaced {
            self.end_ring(replaced);
        }
        self.emit(Change::HuddleRinging {
            channel: ringing.channel,
            member: ringing.member,
            member_name: ringing.member_name,
        });
    }

    /// The incoming huddle ringing now, if any: for a window that opens or
    /// reloads mid-ring.
    pub fn huddle_ringing(&self) -> Option<views::IncomingHuddle> {
        self.huddles().ringing.as_ref().map(Ring::view)
    }

    /// Stops the ring: this member doesn't want to take the call. Their
    /// other devices are told to stop ringing too; one that's offline rings
    /// on until the ring times out.
    pub fn decline_huddle(&self) -> Result<()> {
        let Some(ring) = self.huddles().ringing.take() else {
            return Ok(());
        };
        let call = ring.call.clone();
        self.end_ring(ring);
        self.send_decline(call)
    }

    /// Sends a signed decline of `call` straight to this person's other
    /// current devices, and to nobody else.
    fn send_decline(&self, call: Call) -> Result<()> {
        let decline = Decline::sign(&self.inner.identity, &self.inner.config.workspace_id, call)?;
        let me = self.me();
        let members = self.current_members()?;
        let mut devices = self
            .state()
            .store
            .current_devices_of(&self.my_person(), &members)?;
        devices.retain(|device| *device != me);
        let mut huddles = self.huddles();
        #[cfg(test)]
        huddles
            .sent_declines
            .extend(devices.iter().map(|device| (*device, decline.clone())));
        if self.net().is_none() {
            return Ok(());
        }
        let workspace = self.clone();
        let send = self.inner.runtime.spawn(async move {
            send_to_each(&workspace, DirectMessage::Declined(decline), devices).await;
        });
        huddles.sending.retain(|send| !send.is_finished());
        huddles.sending.push(send);
        Ok(())
    }

    /// Takes a decline sent straight from `from`, after every check: it
    /// stops the ring if `from` is another of this person's current devices
    /// and the call it declined is the one ringing. A decline of another
    /// call, or one that arrives after the ring stopped, changes nothing.
    pub fn receive_decline(&self, decline: &Decline, from: PublicKey) -> Result<()> {
        let body = &decline.body;
        ensure!(
            from == body.device,
            "a decline sent by another device than it names"
        );
        decline.verify(&self.inner.config.workspace_id)?;
        let members = self.current_members()?;
        let my_devices = self
            .state()
            .store
            .current_devices_of(&self.my_person(), &members)?;
        ensure!(
            my_devices.contains(&body.device),
            "a decline from a device that isn't this person's"
        );
        let declined = {
            let mut huddles = self.huddles();
            let is_declined = huddles
                .ringing
                .as_ref()
                .is_some_and(|ring| ring.call == body.call);
            if is_declined { huddles.ringing.take() } else { None }
        };
        if let Some(ring) = declined {
            self.end_ring(ring);
        }
        Ok(())
    }

    /// The declines this device sent since the last call, with the device
    /// each went to.
    #[cfg(test)]
    pub(crate) fn take_sent_declines(&self) -> Vec<(PublicKey, Decline)> {
        std::mem::take(&mut self.huddles().sent_declines)
    }

    pub(crate) fn stop_ring(&self) {
        let ring = self.huddles().ringing.take();
        if let Some(ring) = ring {
            self.end_ring(ring);
        }
    }

    /// Stops the ring if its caller left a huddle in `changed` (or this
    /// person answered it on another device), or if nobody answered in time.
    pub(super) fn stop_ring_if_over(&self, changed: &[String]) {
        let over = {
            let mut huddles = self.huddles();
            let now = huddles.now();
            let is_over = huddles.ringing.as_ref().is_some_and(|ring| {
                let is_unanswered = now.saturating_sub(ring.started_ms) >= RING_MS;
                let has_changed = changed.contains(&ring.call.channel);
                is_unanswered
                    || (has_changed
                        && ring_ends(
                            &ring.call.caller,
                            &ring.answerers,
                            &huddles.roster(&ring.call.channel),
                        ))
            });
            if is_over { huddles.ringing.take() } else { None }
        };
        if let Some(ring) = over {
            self.end_ring(ring);
        }
    }

    /// Silences `ring` outside the huddle lock, and says so.
    fn end_ring(&self, ring: Ring) {
        let channel = ring.call.channel.clone();
        drop(ring);
        self.emit(Change::HuddleRingStopped { channel });
    }
}
