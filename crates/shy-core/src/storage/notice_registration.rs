//! This device's registration for notices in this workspace: its keys, and
//! where its push service delivers them. One row; members only ever see
//! the address built from it.

use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use zeroize::Zeroizing;

use super::Store;
use crate::private::crypto::SealingKeyPair;

/// Where the push service delivers, as it reported: its URL and the keys
/// it encrypts to (RFC 8291).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PushEndpoint {
    pub url: String,
    pub key: Vec<u8>,
    pub auth: Vec<u8>,
}

pub(crate) struct NoticeRegistration {
    pub vapid_secret: Zeroizing<Vec<u8>>,
    pub notice_key: SealingKeyPair,
    pub notice_made_ms: i64,
    /// The key before, and until when it still opens notices.
    pub previous: Option<(SealingKeyPair, i64)>,
    /// None until the push service confirms the registration.
    pub endpoint: Option<PushEndpoint>,
    pub rotation_offset_ms: i64,
}

fn key_pair(secret: Vec<u8>, public: Vec<u8>) -> SealingKeyPair {
    SealingKeyPair {
        secret: Zeroizing::new(secret),
        public,
    }
}

impl Store {
    pub(crate) fn notice_registration(&self) -> Result<Option<NoticeRegistration>> {
        Ok(self
            .db
            .query_row(
                "SELECT vapid_secret, notice_secret, notice_public, notice_made_ms,
                        previous_secret, previous_public, previous_until_ms,
                        endpoint, push_key, push_auth, rotation_offset_ms
                 FROM notice_registration WHERE id = 1",
                [],
                |row| {
                    let previous = match (row.get(4)?, row.get(5)?, row.get(6)?) {
                        (Some(secret), Some(public), Some(until)) => Some((key_pair(secret, public), until)),
                        _ => None,
                    };
                    let endpoint = match (row.get(7)?, row.get(8)?, row.get(9)?) {
                        (Some(url), Some(key), Some(auth)) => Some(PushEndpoint { url, key, auth }),
                        _ => None,
                    };
                    Ok(NoticeRegistration {
                        vapid_secret: Zeroizing::new(row.get(0)?),
                        notice_key: key_pair(row.get(1)?, row.get(2)?),
                        notice_made_ms: row.get(3)?,
                        previous,
                        endpoint,
                        rotation_offset_ms: row.get(10)?,
                    })
                },
            )
            .optional()?)
    }

    /// Replaces the registration with a new one that has no endpoint yet.
    /// `previous` is the key that still opens notices in flight, and until when.
    pub(crate) fn start_notice_registration(
        &self,
        vapid_secret: &[u8],
        notice_key: &SealingKeyPair,
        made_ms: i64,
        previous: Option<(&SealingKeyPair, i64)>,
        rotation_offset_ms: i64,
    ) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO notice_registration
                (id, vapid_secret, notice_secret, notice_public, notice_made_ms,
                 previous_secret, previous_public, previous_until_ms, rotation_offset_ms)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                vapid_secret,
                notice_key.secret.as_slice(),
                notice_key.public,
                made_ms,
                previous.map(|(key, _)| key.secret.to_vec()),
                previous.map(|(key, _)| key.public.clone()),
                previous.map(|(_, until)| until),
                rotation_offset_ms
            ],
        )?;
        Ok(())
    }

    pub(crate) fn set_push_endpoint(&self, endpoint: &PushEndpoint) -> Result<()> {
        self.db.execute(
            "UPDATE notice_registration SET endpoint = ?, push_key = ?, push_auth = ? WHERE id = 1",
            params![endpoint.url, endpoint.key, endpoint.auth],
        )?;
        Ok(())
    }

    /// Makes `notice_key` current; the one it replaces opens notices until
    /// `previous_until_ms`.
    pub(crate) fn rotate_notice_key(
        &self,
        notice_key: &SealingKeyPair,
        made_ms: i64,
        previous_until_ms: i64,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE notice_registration SET
                previous_secret = notice_secret, previous_public = notice_public, previous_until_ms = ?1,
                notice_secret = ?2, notice_public = ?3, notice_made_ms = ?4
             WHERE id = 1",
            params![
                previous_until_ms,
                notice_key.secret.as_slice(),
                notice_key.public,
                made_ms
            ],
        )?;
        Ok(())
    }

    pub(crate) fn forget_notice_registration(&self) -> Result<()> {
        self.db.execute("DELETE FROM notice_registration", [])?;
        Ok(())
    }
}
