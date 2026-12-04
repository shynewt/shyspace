//! A person's secrets reaching their new devices. Each device of a person
//! who linked a device announces a device-only key (`DeviceKey`); a sibling
//! that holds the person's secrets seals them to it (`PersonSecrets`). Only
//! person secrets travel, never a device-only one, and only to a device that
//! is a current member of the person.

use anyhow::Result;
use iroh::PublicKey;
use serde::{Deserialize, Serialize};
use tracing::warn;
use zeroize::{Zeroize, Zeroizing};

use super::crypto::{
    Handing, SealingKeyPair, Wrap, is_key_pair, is_valid_sealing_public_key, new_sealing_key_pair,
    open_person_secrets, seal_person_secrets,
};
use crate::{
    ops::{Op, VerifiedOp, rule_violation},
    storage::{Applied, ApplyContext, SecretKind, Store},
    workspace::Workspace,
};

/// Most siblings one `PersonSecrets` op hands secrets to.
pub const MAX_SECRETS_WRAPS: usize = 8;
/// Most secrets one wrap carries; a person with more gets them over several
/// ops.
pub const MAX_SECRETS_PER_WRAP: usize = 16;
/// Bounds a wrap's sealed bytes: a key pair is well under 128 bytes.
const MAX_SEALED_LEN: usize = MAX_SECRETS_PER_WRAP * 128 + 256;

/// A person's secrets sealed for one sibling device. `publics` names, in
/// the clear, the sealing keys whose secrets it carries, so every device can
/// tell which secrets each sibling has been given.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecretsWrap {
    pub receiver: PublicKey,
    pub publics: Vec<Vec<u8>>,
    pub sealed: Wrap,
}

/// What a `SecretsWrap` seals: each secret with its sealing key.
#[derive(Serialize, Deserialize)]
struct SealedSecret {
    public: Vec<u8>,
    secret: Vec<u8>,
}

impl Drop for SealedSecret {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

/// What a device says while its person's secrets are on their way.
pub(crate) const SECRETS_AWAITED: &str = "Private channels and DMs arrive shortly.";
pub(crate) const REMOVED: &str =
    "This device was removed from the workspace, so it can't change anything here.";

/// Whether this device has its person's secrets, as the app tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum PrivateAccess {
    /// Not yet added to the workspace: it reads, and gets nothing private.
    NotAdded,
    /// Removed from the workspace: it keeps what it has, and changes nothing.
    Removed,
    /// Added, waiting for a sibling to hand it the person's secrets:
    /// "Private channels and DMs arrive shortly."
    AwaitingSecrets,
    Ready,
}

/// Whether a `PersonSecrets` op keeps within its limits: few enough wraps,
/// each for a different device, each naming at most so many well-formed
/// keys, once each, with bounded sealed bytes.
pub fn is_well_formed(wraps: &[SecretsWrap]) -> bool {
    !wraps.is_empty() && are_bounded(wraps)
}

/// Whether `wraps` keep within an op's limits: at most so many, each for a
/// different device, each naming at most so many well-formed keys, once
/// each, with bounded sealed bytes.
pub(super) fn are_bounded(wraps: &[SecretsWrap]) -> bool {
    let mut receivers: Vec<&[u8; 32]> = wraps.iter().map(|wrap| wrap.receiver.as_bytes()).collect();
    receivers.sort_unstable();
    receivers.dedup();
    wraps.len() <= MAX_SECRETS_WRAPS
        && receivers.len() == wraps.len()
        && wraps.iter().all(|wrap| {
            let mut publics: Vec<&Vec<u8>> = wrap.publics.iter().collect();
            publics.sort_unstable();
            publics.dedup();
            (1..=MAX_SECRETS_PER_WRAP).contains(&wrap.publics.len())
                && publics.len() == wrap.publics.len()
                && wrap
                    .publics
                    .iter()
                    .all(|public| is_valid_sealing_public_key(public))
                && wrap.sealed.kem_output.len() + wrap.sealed.ciphertext.len() <= MAX_SEALED_LEN
        })
}

/// Seals `pairs`, some of a person's secrets, to `receiver`'s device-only
/// key.
pub(crate) fn seal_secrets(
    handing: Handing<'_>,
    receiver: PublicKey,
    receiver_key: &[u8],
    pairs: &[&SealingKeyPair],
) -> Result<SecretsWrap> {
    let secrets: Vec<SealedSecret> = pairs
        .iter()
        .map(|pair| SealedSecret {
            public: pair.public.clone(),
            secret: pair.secret.to_vec(),
        })
        .collect();
    let plaintext = Zeroizing::new(postcard::to_stdvec(&secrets)?);
    Ok(SecretsWrap {
        receiver,
        publics: pairs.iter().map(|pair| pair.public.clone()).collect(),
        sealed: seal_person_secrets(handing, receiver_key, &plaintext)?,
    })
}

impl Store {
    /// Records which secrets a `PersonSecrets` op handed each of its
    /// author's siblings, and takes those handed to this device.
    pub(crate) fn apply_person_secrets(
        &self,
        verified: &VerifiedOp,
        wraps: &[SecretsWrap],
        context: ApplyContext<'_>,
    ) -> Result<Applied> {
        if !is_well_formed(wraps) {
            return Err(rule_violation(
                "a person's secrets past their limits, or malformed",
            ));
        }
        let person = self.person_of(&verified.author)?;
        for wrap in wraps {
            // Only a device of the same person can be handed them.
            if self.person_of(&wrap.receiver)? != person {
                continue;
            }
            for public in &wrap.publics {
                self.record_secret_given(&wrap.receiver, public, (&verified.author, verified.seq))?;
            }
            if wrap.receiver == context.me
                && self.take_person_secrets(&verified.author, &person, wrap, context)?
            {
                // Grants open only when applied or replayed: a rebuild opens
                // every one these secrets open.
                self.owe_view_rebuild()?;
            }
        }
        Ok(Applied::default())
    }

    /// When `public`, a key that counts as `person`'s, is this device's
    /// person's, opens again the wraps handed to this device that name it:
    /// they may have arrived before it.
    pub(crate) fn reopen_secrets_naming(
        &self,
        person: &PublicKey,
        public: &[u8],
        context: ApplyContext<'_>,
    ) -> Result<()> {
        if self.person_of(&context.me)? != *person {
            return Ok(());
        }
        for (author, seq) in self.ops_giving(&context.me, public)? {
            let Op::PersonSecrets { wraps } = self.stored_op(&author, seq)?.body.op else {
                continue;
            };
            let person = self.person_of(&author)?;
            for wrap in wraps.iter().filter(|wrap| wrap.receiver == context.me) {
                if self.take_person_secrets(&author, &person, wrap, context)? {
                    self.owe_view_rebuild()?;
                }
            }
        }
        Ok(())
    }

    /// Opens `wrap` with this device's device-only keys and keeps each secret
    /// that is the secret half of a key that once counted as `person`'s.
    /// Returns whether it kept a new one.
    pub(super) fn take_person_secrets(
        &self,
        writer: &PublicKey,
        person: &PublicKey,
        wrap: &SecretsWrap,
        context: ApplyContext<'_>,
    ) -> Result<bool> {
        let handing = Handing {
            workspace_id: context.workspace_id,
            writer,
            person,
        };
        let opened = self
            .device_secrets()?
            .iter()
            .find_map(|own| open_person_secrets(handing, own, &wrap.sealed).ok());
        let Some(plaintext) = opened else {
            warn!("ignoring person secrets this device can't open");
            return Ok(false);
        };
        let Ok(secrets) = postcard::from_bytes::<Vec<SealedSecret>>(&plaintext) else {
            warn!("ignoring person secrets that don't decode");
            return Ok(false);
        };
        let names_what_it_holds = secrets.len() == wrap.publics.len()
            && secrets
                .iter()
                .zip(&wrap.publics)
                .all(|(secret, public)| secret.public == *public);
        if !names_what_it_holds {
            warn!("ignoring person secrets that don't hold the keys they name");
            return Ok(false);
        }
        let counted = self.person_publics(person)?;
        let mut is_new = false;
        for secret in &secrets {
            if !counted.contains(&secret.public)
                || self.has_sealing_secret(&secret.public)?
                || !is_key_pair(&secret.public, &secret.secret)
            {
                continue;
            }
            let pair = SealingKeyPair {
                secret: Zeroizing::new(secret.secret.clone()),
                public: secret.public.clone(),
            };
            self.put_sealing_secret(&pair, SecretKind::Person)?;
            is_new = true;
        }
        Ok(is_new)
    }
}

impl Workspace {
    /// A person's secrets reaching their devices: this device announces its
    /// device-only key once its person has linked a device, makes a new
    /// person key after a device removal when it's its turn, and hands each
    /// sibling the person secrets it hasn't been handed yet.
    pub(crate) fn tend_person_secrets(&self) -> Result<()> {
        self.announce_device_key()?;
        self.write_person_key_if_owed()?;
        self.hand_secrets_to_siblings()
    }

    /// Whether this device has its person's secrets yet.
    pub fn private_access(&self) -> Result<PrivateAccess> {
        let me = self.me();
        let state = self.state();
        if !state.mls.is_active() || !state.mls.is_member(&me)? {
            return Ok(match self.is_reading_only() {
                true => PrivateAccess::NotAdded,
                false => PrivateAccess::Removed,
            });
        }
        let person = self.my_person();
        let holds_it = match state.store.counted_person_key(&person)? {
            Some(counted) => state.store.has_sealing_secret(&counted.public)?,
            None => false,
        };
        Ok(match holds_it {
            true => PrivateAccess::Ready,
            false => PrivateAccess::AwaitingSecrets,
        })
    }

    fn announce_device_key(&self) -> Result<()> {
        let me = self.me();
        let public = {
            let state = self.state();
            if !state.mls.is_active() || state.store.devices_of(&self.my_person())?.len() < 2 {
                return Ok(());
            }
            let newest = match state.store.device_secrets()?.into_iter().next() {
                Some(pair) => pair.public,
                None => {
                    let pair = new_sealing_key_pair()?;
                    state.store.put_sealing_secret(&pair, SecretKind::Device)?;
                    pair.public
                }
            };
            if state.store.device_key_of(&me)?.as_deref() == Some(newest.as_slice()) {
                return Ok(());
            }
            newest
        };
        self.write(Op::DeviceKey { public })
    }

    /// This person's other devices that are current members and that the
    /// person hasn't asked to remove: one asked to remove may be lost or
    /// stolen, and the admin's app may not act on it for hours.
    pub(super) fn siblings_to_hand_to(&self) -> Result<Vec<PublicKey>> {
        let (me, current) = (self.me(), self.current_members()?);
        let devices = self
            .state()
            .store
            .current_devices_of(&self.my_person(), &current)?;
        let mut siblings = Vec::new();
        for device in devices {
            if device != me && !self.has_asked_to_remove(&device)? {
                siblings.push(device);
            }
        }
        Ok(siblings)
    }

    fn hand_secrets_to_siblings(&self) -> Result<()> {
        let (me, person) = (self.me(), self.my_person());
        let siblings = self.siblings_to_hand_to()?;
        let handouts: Vec<Op> = {
            let state = self.state();
            let store = &state.store;
            let counted = store.person_publics(&person)?;
            let held: Vec<SealingKeyPair> = store
                .sealing_secrets()?
                .into_iter()
                .filter(|pair| counted.contains(&pair.public))
                .collect();
            let handing = Handing {
                workspace_id: &self.inner.config.workspace_id,
                writer: &me,
                person: &person,
            };
            let mut handouts = Vec::new();
            for sibling in siblings {
                let Some(receiver_key) = store.device_key_of(&sibling)? else {
                    continue;
                };
                let given = store.secrets_given_to(&sibling)?;
                let missing: Vec<&SealingKeyPair> =
                    held.iter().filter(|pair| !given.contains(&pair.public)).collect();
                for chunk in missing.chunks(MAX_SECRETS_PER_WRAP) {
                    let wrap = seal_secrets(handing, sibling, &receiver_key, chunk)?;
                    handouts.push(Op::PersonSecrets { wraps: vec![wrap] });
                }
            }
            handouts
        };
        for op in handouts {
            self.write(op)?;
        }
        Ok(())
    }
}
