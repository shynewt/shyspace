//! What each device writes with, waiting for it at `passes/<device>` (see
//! `membership::storage_grant`). Only the main key can put anything there.

use anyhow::Result;
use bytes::Bytes;
use futures_lite::StreamExt;
use iroh::PublicKey;
use object_store::{ObjectStoreExt, PutPayload, path::Path};

use super::{Bucket, object_version};
use crate::{
    membership::storage_grant::MAX_GRANT_BYTES,
    views::{member_id, parse_member_id},
};

const GRANTS_PREFIX: &str = "passes";

pub struct ListedGrant {
    pub device: PublicKey,
    /// Changes whenever the grant is replaced.
    pub version: String,
}

fn grant_path(device: &PublicKey) -> Path {
    Path::from(format!("{GRANTS_PREFIX}/{}", member_id(device)))
}

impl Bucket {
    pub async fn storage_grant(&self, device: &PublicKey) -> Result<Option<Bytes>> {
        self.get_at_most(&grant_path(device), MAX_GRANT_BYTES).await
    }

    /// A device's grant and the version it was read at.
    pub async fn storage_grant_versioned(&self, device: &PublicKey) -> Result<Option<(Bytes, String)>> {
        self.get_versioned(&grant_path(device), MAX_GRANT_BYTES).await
    }

    /// Puts a device's grant there and returns its version, as a listing
    /// will show it (the ETag).
    pub async fn put_storage_grant(&self, device: &PublicKey, grant: Vec<u8>) -> Result<String> {
        let written = self
            .store
            .put(&grant_path(device), PutPayload::from(grant))
            .await?;
        Ok(written.e_tag.unwrap_or_default())
    }

    pub async fn delete_storage_grant(&self, device: &PublicKey) -> Result<()> {
        self.delete(&grant_path(device)).await
    }

    /// Every grant in the bucket. Names that aren't a device id are skipped.
    pub async fn storage_grants(&self) -> Result<Vec<ListedGrant>> {
        let mut listing = self.store.list(Some(&Path::from(GRANTS_PREFIX)));
        let mut grants = Vec::new();
        while let Some(meta) = listing.next().await {
            let meta = meta?;
            if let Some(device) = meta
                .location
                .filename()
                .and_then(|name| parse_member_id(name).ok())
            {
                grants.push(ListedGrant {
                    device,
                    version: object_version(&meta),
                });
            }
        }
        Ok(grants)
    }
}
