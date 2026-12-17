//! A member's identity: one Ed25519 key, their network address, and an
//! ML-DSA-65 key derived from it for hybrid signatures (`signing.rs`). Their
//! MLS credential names the Ed25519 key and the ML-DSA key's hash. Only the
//! Ed25519 key is kept, in the encrypted store.

use anyhow::{Context, Result};
use iroh::SecretKey;
use zeroize::Zeroizing;

use crate::storage::Store;

const IDENTITY_META: &str = "identity_key";

/// The identity of a store that holds a workspace. It has one from the start,
/// so a missing one is an error: a new identity would make this device
/// someone nobody in the workspace knows.
pub fn load(store: &Store) -> Result<SecretKey> {
    stored(store)?.context("this workspace's identity key is missing from its database")
}

/// The identity of a store that doesn't hold a workspace yet, made the
/// first time.
pub fn load_or_create(store: &Store) -> Result<SecretKey> {
    if let Some(identity) = stored(store)? {
        return Ok(identity);
    }
    let identity = SecretKey::generate();
    store.set_meta(IDENTITY_META, Zeroizing::new(identity.to_bytes()).as_slice())?;
    Ok(identity)
}

fn stored(store: &Store) -> Result<Option<SecretKey>> {
    let Some(bytes) = store.meta(IDENTITY_META)? else {
        return Ok(None);
    };
    let bytes = Zeroizing::new(bytes);
    let key: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| anyhow::anyhow!("the stored identity key is corrupt"))?;
    Ok(Some(SecretKey::from_bytes(&key)))
}

/// Makes `identity` this store's identity: a new device's own, in the store
/// it reads from before it is added, or a key a test chose.
pub fn store(store: &Store, identity: &SecretKey) -> Result<()> {
    store.set_meta(IDENTITY_META, Zeroizing::new(identity.to_bytes()).as_slice())
}
