//! What a device signs in to the bucket with. Everyone reads with the key
//! in the workspace's settings. Writing takes that same key, or, where the
//! settings hold a key that only reads, the device's own write pass or the
//! bucket's main key, which stays on the admin's devices.

use std::sync::Arc;

use anyhow::Result;
use iroh::PublicKey;
use object_store::{ObjectStore, prefix::PrefixStore, signer::Signer};

use super::{Bucket, BucketConfig, Signing, split::SplitStore};
use crate::transport::passes::{StorageKey, WritePass};

#[derive(Debug, Clone, PartialEq)]
pub struct Login {
    pub settings: BucketConfig,
    pub writing: WriteKey,
}

/// The key a device writes with.
#[derive(Debug, Clone, PartialEq)]
pub enum WriteKey {
    /// The one in the settings.
    Shared,
    Main(StorageKey),
    /// Writes only in `owner`'s own places (see `passes::places_of`).
    Pass {
        pass: WritePass,
        owner: PublicKey,
    },
}

/// Where a bucket's keys let this device write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    Everywhere,
    OwnPlaces(PublicKey),
}

/// One set of S3 credentials.
#[derive(Clone, Copy)]
pub struct Credentials<'a> {
    pub access_key_id: &'a str,
    pub secret_access_key: &'a str,
    pub session_token: Option<&'a str>,
}

impl<'a> Credentials<'a> {
    fn of_key(key: &'a StorageKey) -> Self {
        Self {
            access_key_id: &key.access_key_id,
            secret_access_key: &key.secret_access_key,
            session_token: None,
        }
    }
}

/// A store reached with one set of credentials, and what presigns with them.
pub struct SignedIn {
    pub(super) store: Arc<dyn ObjectStore>,
    pub(super) signing: Option<Signing>,
}

impl SignedIn {
    /// The workspace's part of the bucket behind `store`.
    pub fn new(store: Arc<dyn ObjectStore>, signer: Arc<dyn Signer>, workspace_id: &str) -> Self {
        Self {
            store: Arc::new(PrefixStore::new(store, workspace_id)),
            signing: Some(Signing {
                signer,
                prefix: workspace_id.to_owned(),
            }),
        }
    }
}

impl Login {
    pub fn shared(settings: BucketConfig) -> Self {
        Self {
            settings,
            writing: WriteKey::Shared,
        }
    }

    pub fn is_shared(&self) -> bool {
        self.writing == WriteKey::Shared
    }

    pub fn connect(&self, workspace_id: &str) -> Result<Bucket> {
        self.connect_with(|credentials| self.settings.sign_in(workspace_id, credentials))
    }

    /// A bucket over the stores `sign_in` gives for each key this login has.
    pub(crate) fn connect_with(
        &self,
        sign_in: impl Fn(Credentials<'_>) -> Result<SignedIn>,
    ) -> Result<Bucket> {
        let reads = sign_in(Credentials {
            access_key_id: &self.settings.access_key_id,
            secret_access_key: &self.settings.secret_access_key,
            session_token: None,
        })?;
        let (writes, reach) = match &self.writing {
            WriteKey::Shared => {
                return Ok(Bucket {
                    store: reads.store,
                    signing: reads.signing,
                    reach: Reach::Everywhere,
                });
            }
            WriteKey::Main(key) => (sign_in(Credentials::of_key(key))?, Reach::Everywhere),
            WriteKey::Pass { pass, owner } => {
                let credentials = Credentials {
                    session_token: Some(&pass.session_token),
                    ..Credentials::of_key(&pass.key)
                };
                (sign_in(credentials)?, Reach::OwnPlaces(*owner))
            }
        };
        Ok(Bucket {
            store: Arc::new(SplitStore {
                reads: reads.store,
                writes: writes.store,
            }),
            // A link signed with a pass is only good for its places, and
            // too long for a QR code with the pass in it.
            signing: writes.signing.filter(|_| reach == Reach::Everywhere),
            reach,
        })
    }
}
