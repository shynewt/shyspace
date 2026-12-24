//! Where a link code's two slots are in the bucket, and the presigned
//! links to them that go into the code.

use std::time::Duration;

use anyhow::{Context, Result};
use bytes::Bytes;
use iroh::PublicKey;
use object_store::{path::Path, signer::Method};
use serde::{Deserialize, Serialize};

use super::{Bucket, InviteLinks};
use crate::{membership::link::Token, views::member_id};

/// The folder of a link code's slots: `request` (the new device's) and
/// `answer` (the voucher's).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkFolder(String);

/// The folder of a code whose device can write anywhere.
impl From<&Token> for LinkFolder {
    fn from(token: &Token) -> Self {
        Self(format!("links/{}", hex::encode(token)))
    }
}

impl From<&LinkFolder> for LinkFolder {
    fn from(folder: &LinkFolder) -> Self {
        folder.clone()
    }
}

impl LinkFolder {
    /// A new folder under `device`'s own, which its write pass reaches.
    pub fn new_of(device: &PublicKey) -> Self {
        Self(format!(
            "{}{}",
            folder_of(device),
            hex::encode(rand::random::<[u8; 16]>())
        ))
    }

    pub(crate) fn stored(folder: String) -> Self {
        Self(folder)
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    fn slot(&self, slot: &str) -> Path {
        Path::from(format!("{}/{slot}", self.0))
    }
}

/// Where the slots of `device`'s codes are, once it writes with a pass.
pub(crate) fn folder_of(device: &PublicKey) -> String {
    format!("links/by/{}/", member_id(device))
}

impl Bucket {
    /// A link code's two links: the new device puts its request with one
    /// and reads the answer with the other, which outlives the code so a
    /// late confirmation still reaches it.
    pub async fn presign_link(
        &self,
        folder: impl Into<LinkFolder>,
        request_for: Duration,
        answer_for: Duration,
    ) -> Result<InviteLinks> {
        let folder = folder.into();
        let signing = self.signing.as_ref().context("this bucket can't presign links")?;
        let full_path = |slot| Path::from(format!("{}/{}", signing.prefix, folder.slot(slot)));
        let request = signing
            .signer
            .signed_url(Method::PUT, &full_path("request"), request_for)
            .await?;
        let answer = signing
            .signer
            .signed_url(Method::GET, &full_path("answer"), answer_for)
            .await?;
        Ok(InviteLinks {
            request_url: request.to_string(),
            answer_url: answer.to_string(),
        })
    }

    pub async fn put_link_slot(
        &self,
        folder: impl Into<LinkFolder>,
        slot: &str,
        bytes: Vec<u8>,
    ) -> Result<()> {
        self.put(&folder.into().slot(slot), bytes).await
    }

    pub async fn link_slot(&self, folder: impl Into<LinkFolder>, slot: &str) -> Result<Option<Bytes>> {
        self.get(&folder.into().slot(slot)).await
    }

    pub async fn delete_link_slot(&self, folder: impl Into<LinkFolder>, slot: &str) -> Result<()> {
        self.delete(&folder.into().slot(slot)).await
    }
}
