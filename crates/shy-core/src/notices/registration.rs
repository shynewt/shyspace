//! This device's registration for notices in a workspace: a VAPID pair and
//! a notice key it makes, and the endpoint and push keys the push service
//! reports. The notice key turns weekly, each workspace at its own point
//! in the week; the key it replaces still opens notices for a day, so
//! those in flight aren't lost.

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use web_push_native::p256::{SecretKey, elliptic_curve::Generate};

use super::{
    endpoint::{check_endpoint, check_push_keys},
    format::{Notice, Recipient, open_notice},
};
use crate::{
    ops::now_ms, private::crypto::new_sealing_key_pair, storage::PushEndpoint, workspace::Workspace,
};

const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// How long a replaced notice key still opens notices.
const REPLACED_KEY_OPENS_MS: i64 = 24 * 60 * 60 * 1000;

impl Workspace {
    /// Starts a new registration with a new VAPID pair and notice key, and
    /// returns the VAPID public key (base64url) to register with the push
    /// service. Until the service reports back, there is no endpoint.
    pub fn begin_notice_registration(&self) -> Result<String> {
        let now = now_ms()?;
        let vapid = SecretKey::generate();
        let notice_key = new_sealing_key_pair()?;
        let state = self.state();
        let current = state.store.notice_registration()?;
        let previous = current
            .as_ref()
            .map(|registration| (&registration.notice_key, now + REPLACED_KEY_OPENS_MS));
        let rotation_offset_ms = match &current {
            Some(registration) => registration.rotation_offset_ms,
            None => rand::random_range(0..WEEK_MS),
        };
        state.store.start_notice_registration(
            &vapid.to_bytes(),
            &notice_key,
            now,
            previous,
            rotation_offset_ms,
        )?;
        Ok(vapid_public_key(&vapid))
    }

    /// Keeps where the push service delivers, as it reported for the
    /// registration begun last. Returns whether that changed: the service
    /// may report the same at every start.
    pub fn finish_notice_registration(
        &self,
        endpoint: &str,
        push_key: &[u8],
        push_auth: &[u8],
    ) -> Result<bool> {
        check_endpoint(endpoint)?;
        check_push_keys(push_key, push_auth)?;
        let reported = PushEndpoint {
            url: endpoint.to_owned(),
            key: push_key.to_vec(),
            auth: push_auth.to_vec(),
        };
        let state = self.state();
        let registration = state
            .store
            .notice_registration()?
            .context("no notice registration was started")?;
        if registration.endpoint.as_ref() == Some(&reported) {
            return Ok(false);
        }
        state.store.set_push_endpoint(&reported)?;
        Ok(true)
    }

    /// The VAPID public key (base64url) of the current registration, to
    /// register again with the push service, which asks at every start.
    pub fn notice_vapid_key(&self) -> Result<Option<String>> {
        let Some(registration) = self.state().store.notice_registration()? else {
            return Ok(None);
        };
        let vapid =
            SecretKey::from_slice(&registration.vapid_secret).context("reading the stored VAPID key")?;
        Ok(Some(vapid_public_key(&vapid)))
    }

    /// Makes a new notice key if this registration's week has turned since
    /// the current one was made. Returns whether it did.
    pub fn rotate_notice_key_if_due(&self) -> Result<bool> {
        self.rotate_notice_key_if_due_at(now_ms()?)
    }

    pub(crate) fn rotate_notice_key_if_due_at(&self, now: i64) -> Result<bool> {
        let state = self.state();
        let Some(registration) = state.store.notice_registration()? else {
            return Ok(false);
        };
        let week_of = |time: i64| {
            time.saturating_sub(registration.rotation_offset_ms)
                .div_euclid(WEEK_MS)
        };
        // A key from the future came from a clock that ran ahead: waiting
        // for its week would stop the turn, so it is replaced now.
        let is_from_the_future = registration.notice_made_ms > now;
        if week_of(now) <= week_of(registration.notice_made_ms) && !is_from_the_future {
            return Ok(false);
        }
        state
            .store
            .rotate_notice_key(&new_sealing_key_pair()?, now, now + REPLACED_KEY_OPENS_MS)?;
        Ok(true)
    }

    /// Forgets this device's registration: notices are off here.
    pub fn withdraw_notices(&self) -> Result<()> {
        self.state().store.forget_notice_registration()
    }

    /// Opens a notice sealed to this device, with its current notice key or
    /// the one before within a day of its replacement.
    pub fn open_notice(&self, wire: &[u8]) -> Result<Notice> {
        self.open_notice_at(wire, now_ms()?)
    }

    pub(crate) fn open_notice_at(&self, wire: &[u8], now: i64) -> Result<Notice> {
        self.try_open_notice_at(wire, now)?
    }

    /// Opens `wire` as [`Workspace::open_notice`] does, keeping the errors
    /// apart: the outer one is this device's own (no registration, a failed
    /// read), the inner one says the bytes aren't a notice for it.
    pub(crate) fn try_open_notice_at(&self, wire: &[u8], now: i64) -> Result<Result<Notice>> {
        let registration = self
            .state()
            .store
            .notice_registration()?
            .context("no notice registration on this device")?;
        let mut keys = vec![&registration.notice_key];
        if let Some((previous, until)) = &registration.previous
            && now < *until
        {
            keys.push(previous);
        }
        let recipient = Recipient {
            workspace_id: &self.inner.config.workspace_id,
            device: &self.me(),
        };
        Ok(open_notice(recipient, &keys, wire))
    }
}

fn vapid_public_key(vapid: &SecretKey) -> String {
    URL_SAFE_NO_PAD.encode(vapid.public_key().to_sec1_bytes())
}
