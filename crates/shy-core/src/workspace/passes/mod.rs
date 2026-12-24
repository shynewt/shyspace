//! Write passes, where the bucket is on Cloudflare R2: members share a key
//! that only reads, and each device writes with a pass of its own that
//! lasts a week and reaches only that device's places. The bucket's main
//! key signs them and stays on the admin's devices, which renew everyone's
//! daily (`issuing`), so a removed device's pass runs out by itself.
//!
//! A device needs to know no mode: with a pass it writes with that, without
//! one with the key in the settings.

mod issuing;
mod receiving;
mod turning_on;

use anyhow::Result;
use iroh::PublicKey;
use serde::{Deserialize, Serialize};

pub(crate) use issuing::Issued;
pub(crate) use receiving::{Taking, keep_join_key};
#[cfg(test)]
pub(crate) use turning_on::start_moving;
pub use turning_on::{NewStorage, TwoKeys};
pub(crate) use turning_on::{check_two_keys, key_in, settings_for_the_kit};

use super::Workspace;
use crate::{
    config,
    membership::storage_grant::{LinkSlot, PassGrant, StorageGrant},
    storage::Store,
    transport::{
        bucket::login::{Login, WriteKey},
        heads::key_tag,
        passes::StorageKey,
    },
    views::PassStage,
};

/// The bucket's main key, as the admin entered it.
pub(crate) const MAIN_KEY_META: &str = "storage_main_key";
/// What the admin's devices handed this one to write with.
const GRANT_META: &str = "storage_grant";
/// The key that only reads, while devices are still moving to passes: the
/// settings hold it once they all have.
pub(crate) const NEXT_SETTINGS_META: &str = "storage_next_settings";

/// Loads what `key` holds as JSON. The error leaves the content out: it
/// could quote a secret.
fn load<T: serde::de::DeserializeOwned>(store: &Store, key: &str) -> Result<Option<T>> {
    let Some(bytes) = store.meta(key)? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| anyhow::anyhow!("the saved {key} is unreadable"))
}

#[derive(Serialize, Deserialize)]
struct HeldGrant {
    /// The date on the record it came in, so an older one put back in the
    /// bucket doesn't replace it.
    dated_ms: i64,
    grant: StorageGrant,
}

impl HeldGrant {
    fn keep(&self, store: &Store) -> Result<()> {
        store.set_meta(GRANT_META, &serde_json::to_vec(self)?)
    }
}

/// Has the store hold `grant` without one in the bucket.
#[cfg(test)]
pub(crate) fn hold_grant(store: &Store, dated_ms: i64, grant: StorageGrant) -> Result<()> {
    HeldGrant { dated_ms, grant }.keep(store)
}

/// The bucket's main key, on the admin's device and on the admin's other
/// devices, which were handed it.
pub(crate) fn main_key(store: &Store) -> Result<Option<StorageKey>> {
    if let Some(key) = load(store, MAIN_KEY_META)? {
        return Ok(Some(key));
    }
    let held: Option<HeldGrant> = load(store, GRANT_META)?;
    Ok(held.and_then(|held| match held.grant {
        StorageGrant::MainKey(key) => Some(key),
        StorageGrant::Pass(_) => None,
    }))
}

/// How far the workspace is, as the admin's device knows it.
pub(crate) fn stage(store: &Store) -> Result<PassStage> {
    Ok(match store.meta(MAIN_KEY_META)? {
        None => PassStage::Off,
        Some(_) if store.meta(NEXT_SETTINGS_META)?.is_some() => PassStage::MovingOver,
        Some(_) => PassStage::On,
    })
}

/// What this device signs in to the bucket with now.
pub(crate) fn login(store: &Store, me: &PublicKey) -> Result<Login> {
    let held: Option<HeldGrant> = load(store, GRANT_META)?;
    let writing = match (main_key(store)?, held.map(|held| held.grant)) {
        (Some(key), _) => WriteKey::Main(key),
        (None, Some(StorageGrant::Pass(PassGrant { pass, .. }))) => WriteKey::Pass { pass, owner: *me },
        (None, _) => WriteKey::Shared,
    };
    Ok(Login {
        settings: config::current_bucket(store)?,
        writing,
    })
}

/// The tag a device's head names its keys by.
pub(crate) fn login_tag(login: &Login) -> [u8; 8] {
    let reading = &login.settings.access_key_id;
    match &login.writing {
        WriteKey::Shared => key_tag(reading),
        WriteKey::Main(key) => tag_with_passes(&key.access_key_id, reading),
        WriteKey::Pass { pass, .. } => tag_with_passes(&pass.key.access_key_id, reading),
    }
}

/// The tag of a device that writes with a pass `main` signed and reads
/// with `reading`.
pub(crate) fn tag_with_passes(main: &str, reading: &str) -> [u8; 8] {
    key_tag(&format!("{main}+{reading}"))
}

/// The places this device's link codes can use; `None` on one that signs
/// their links itself.
pub(crate) fn link_slots(store: &Store) -> Result<Option<Vec<LinkSlot>>> {
    let held: Option<HeldGrant> = load(store, GRANT_META)?;
    Ok(held.and_then(|held| match held.grant {
        StorageGrant::Pass(grant) => Some(grant.link_slots),
        StorageGrant::MainKey(_) => None,
    }))
}

/// Keeps the main key of a workspace made with one.
pub(crate) fn keep_main_key(store: &Store, key: &StorageKey) -> Result<()> {
    store.set_meta(MAIN_KEY_META, &serde_json::to_vec(key)?)
}

impl Workspace {
    pub(crate) fn login(&self) -> Result<Login> {
        login(&self.state().store, &self.me())
    }
}
