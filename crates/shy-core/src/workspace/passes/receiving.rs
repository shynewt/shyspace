//! Taking what the admin's devices left for this one to write with.

use anyhow::{Context, Result, ensure};
use tracing::warn;
use zeroize::Zeroizing;

use super::{GRANT_META, HeldGrant, load};
use crate::{
    membership::storage_grant::{self, Addressee, StorageGrant},
    private::crypto::SealingKeyPair,
    storage::Store,
    transport::passes::can_have_passes,
    workspace::Workspace,
};

/// The private half of the key package this device joined with. Its first
/// grant is sealed to it, and so is one from an admin restored from before
/// the device announced a key of its own.
const JOIN_KEY_META: &str = "storage_join_key";

/// Keeps `pair` to open this device's first grant with.
pub(crate) fn keep_join_key(store: &Store, pair: &SealingKeyPair) -> Result<()> {
    let saved = Zeroizing::new(serde_json::to_vec(&(&*pair.secret, &pair.public))?);
    store.set_meta(JOIN_KEY_META, &saved)
}

fn join_key(store: &Store) -> Result<Option<SealingKeyPair>> {
    let saved: Option<(Vec<u8>, Vec<u8>)> = load(store, JOIN_KEY_META)?;
    Ok(saved.map(|(secret, public)| SealingKeyPair {
        secret: secret.into(),
        public,
    }))
}

/// Which of the grants in the bucket a device takes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Taking {
    NewerOnly,
    /// The bucket refuses the one held, so any other is worth a try.
    AnyOther,
}

impl Workspace {
    /// Takes the grant waiting in the bucket for this device. None there
    /// means the workspace doesn't use passes (any more), so a held one is
    /// dropped. Returns whether what this device writes with changed.
    pub(crate) async fn take_storage_grant(&self, taking: Taking) -> Result<bool> {
        let me = self.me();
        if !self.can_use_a_pass() {
            return Ok(false);
        }
        let waiting = self
            .bucket()
            .storage_grant(&me)
            .await
            .context("looking for this device's write pass")?;
        let has_changed = match waiting {
            Some(bytes) => match self.open_storage_grant(&bytes) {
                Ok(waiting) => self.keep_storage_grant(waiting, taking)?,
                Err(error) => {
                    warn!("passing over the write pass in the bucket: {error:#}");
                    false
                }
            },
            None => self.drop_storage_grant()?,
        };
        if has_changed {
            self.reconnect_bucket();
        }
        Ok(has_changed)
    }

    /// Whether a write pass could be waiting for this device: the bucket is
    /// on R2, and this isn't the admin's device, which signs them.
    pub(crate) fn can_use_a_pass(&self) -> bool {
        !self.is_admin()
            && self
                .bucket_config()
                .is_ok_and(|settings| can_have_passes(&settings))
    }

    fn open_storage_grant(&self, bytes: &[u8]) -> Result<HeldGrant> {
        let me = self.me();
        let to = Addressee {
            workspace_id: &self.inner.config.workspace_id,
            device: &me,
        };
        let state = self.state();
        let record = storage_grant::verify(bytes, to, |signer, scheme| {
            state.store.signing_key_hash(signer, scheme)
        })?;
        ensure!(
            state.may_hand_out_storage(&record.issuer, &self.inner.config.admin)?,
            "it isn't from one of the admin's devices"
        );
        let mut own = state.store.device_secrets()?;
        own.extend(state.store.sealing_secrets()?);
        own.extend(join_key(&state.store)?);
        let grant = record.open(to, &own)?;
        ensure!(
            matches!(grant, StorageGrant::Pass(_)) || state.store.person_of(&me)? == self.inner.config.admin,
            "it holds the main key, which is for the admin's devices"
        );
        Ok(HeldGrant {
            dated_ms: record.dated_ms,
            grant,
        })
    }

    fn keep_storage_grant(&self, waiting: HeldGrant, taking: Taking) -> Result<bool> {
        let state = self.state();
        let held: Option<HeldGrant> = load(&state.store, GRANT_META)?;
        if let Some(held) = held
            && (held.grant == waiting.grant
                || (taking == Taking::NewerOnly && waiting.dated_ms <= held.dated_ms))
        {
            return Ok(false);
        }
        waiting.keep(&state.store)?;
        Ok(true)
    }

    fn drop_storage_grant(&self) -> Result<bool> {
        let state = self.state();
        let had_one = state.store.meta(GRANT_META)?.is_some();
        state.store.delete_meta(GRANT_META)?;
        Ok(had_one)
    }
}
