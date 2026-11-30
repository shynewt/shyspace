//! Sealing keys: this device's secrets for receiving private channel keys,
//! the public key each member announced, each device's device-only key, and
//! which of a person's secrets each sibling was handed.

use anyhow::Result;
use iroh::PublicKey;
use rusqlite::{OptionalExtension, params};
use zeroize::Zeroizing;

use super::Store;
use crate::{ops::now_ms, private::crypto::SealingKeyPair};

/// A person secret opens what's granted to the person; a device-only secret
/// opens only what a sibling hands this device, and never leaves it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SecretKind {
    Person,
    Device,
}

impl SecretKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Device => "device",
        }
    }
}

impl Store {
    pub fn put_sealing_secret(&self, pair: &SealingKeyPair, kind: SecretKind) -> Result<()> {
        self.db.execute(
            "INSERT INTO sealing_secrets (public, secret, created_ms, kind) VALUES (?, ?, ?, ?)",
            params![pair.public, pair.secret.as_slice(), now_ms()?, kind.as_str()],
        )?;
        Ok(())
    }

    /// This device's person secrets, newest first.
    pub fn sealing_secrets(&self) -> Result<Vec<SealingKeyPair>> {
        self.secrets_of_kind(SecretKind::Person)
    }

    /// This device's device-only secrets, newest first.
    pub fn device_secrets(&self) -> Result<Vec<SealingKeyPair>> {
        self.secrets_of_kind(SecretKind::Device)
    }

    pub fn has_sealing_secret(&self, public: &[u8]) -> Result<bool> {
        self.exists("SELECT 1 FROM sealing_secrets WHERE public = ?", [public])
    }

    fn secrets_of_kind(&self, kind: SecretKind) -> Result<Vec<SealingKeyPair>> {
        let mut statement = self.db.prepare(
            "SELECT public, secret FROM sealing_secrets WHERE kind = ? ORDER BY created_ms DESC, rowid DESC",
        )?;
        let pairs = statement
            .query_map([kind.as_str()], |row| {
                Ok(SealingKeyPair {
                    public: row.get(0)?,
                    secret: Zeroizing::new(row.get(1)?),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(pairs)
    }

    pub(super) fn put_sealing_key(&self, member: &PublicKey, public: &[u8], lamport: u64) -> Result<()> {
        self.db.execute(
            "INSERT INTO sealing_keys (member, public, lamport) VALUES (?1, ?2, ?3)
             ON CONFLICT (member) DO UPDATE SET public = ?2, lamport = ?3 WHERE lamport < ?3",
            params![member.as_bytes(), public, lamport],
        )?;
        Ok(())
    }

    pub fn sealing_key_of(&self, member: &PublicKey) -> Result<Option<Vec<u8>>> {
        Ok(self
            .db
            .query_row(
                "SELECT public FROM sealing_keys WHERE member = ?",
                [member.as_bytes()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Keeps `device`'s device-only key; the one with the latest clock wins.
    pub(super) fn put_device_key(&self, device: &PublicKey, public: &[u8], lamport: u64) -> Result<()> {
        self.db.execute(
            "INSERT INTO device_keys (device, public, lamport) VALUES (?1, ?2, ?3)
             ON CONFLICT (device) DO UPDATE SET public = ?2, lamport = ?3 WHERE lamport < ?3",
            params![device.as_bytes(), public, lamport],
        )?;
        Ok(())
    }

    pub fn device_key_of(&self, device: &PublicKey) -> Result<Option<Vec<u8>>> {
        Ok(self
            .db
            .query_row(
                "SELECT public FROM device_keys WHERE device = ?",
                [device.as_bytes()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Notes that `public` counted as `person`'s sealing key.
    pub(super) fn record_person_public(&self, person: &PublicKey, public: &[u8]) -> Result<bool> {
        Ok(self.db.execute(
            "INSERT OR IGNORE INTO person_publics (person, public) VALUES (?, ?)",
            params![person.as_bytes(), public],
        )? > 0)
    }

    /// The sealing keys that once counted as `person`'s.
    pub fn person_publics(&self, person: &PublicKey) -> Result<Vec<Vec<u8>>> {
        let mut statement = self
            .db
            .prepare("SELECT public FROM person_publics WHERE person = ?")?;
        let publics = statement
            .query_map([person.as_bytes()], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(publics)
    }

    /// Notes that the op `origin` handed `receiver` the secret of `public`.
    pub(crate) fn record_secret_given(
        &self,
        receiver: &PublicKey,
        public: &[u8],
        origin: (&PublicKey, u64),
    ) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO secrets_given (receiver, public, origin_author, origin_seq) VALUES (?, ?, ?, ?)",
            params![receiver.as_bytes(), public, origin.0.as_bytes(), origin.1],
        )?;
        Ok(())
    }

    /// The sealing keys whose secrets some sibling handed `receiver`.
    pub fn secrets_given_to(&self, receiver: &PublicKey) -> Result<Vec<Vec<u8>>> {
        let mut statement = self
            .db
            .prepare("SELECT DISTINCT public FROM secrets_given WHERE receiver = ?")?;
        let publics = statement
            .query_map([receiver.as_bytes()], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(publics)
    }

    /// The ops that handed `receiver` the secret of `public`.
    pub(crate) fn ops_giving(&self, receiver: &PublicKey, public: &[u8]) -> Result<Vec<(PublicKey, u64)>> {
        let mut statement = self.db.prepare(
            "SELECT origin_author, origin_seq FROM secrets_given WHERE receiver = ? AND public = ?",
        )?;
        let rows: Vec<(Vec<u8>, u64)> = statement
            .query_map(params![receiver.as_bytes(), public], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(|(author, seq)| Ok((super::private::read_key(author)?, seq)))
            .collect()
    }
}
