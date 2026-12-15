//! Each member's pinned signing key, by scheme: the hash of the ML-DSA key
//! that pairs with their Ed25519 key. A pin is written once and never
//! changed or deleted, so a removed member's old hybrid signatures still
//! verify, and nobody can swap in a key of their own under a member's name.

use anyhow::{Context, Result, bail};
use iroh::PublicKey;
use rusqlite::{OptionalExtension, params};

use super::Store;
use crate::signing::{Scheme, SignerId};

impl Store {
    /// The key hash pinned for `member` in `scheme`, if any.
    pub fn signing_key_hash(&self, member: &PublicKey, scheme: Scheme) -> Result<Option<[u8; 32]>> {
        let hash: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT key_hash FROM member_signing_keys WHERE member = ? AND scheme = ?",
                params![member.as_bytes(), scheme.number()],
                |row| row.get(0),
            )
            .optional()?;
        hash.map(|hash| hash.try_into().ok().context("a stored key hash isn't 32 bytes"))
            .transpose()
    }

    /// Fails if `signer`'s Ed25519 key is already pinned to another key in
    /// its scheme.
    pub fn check_signing_key(&self, signer: &SignerId) -> Result<()> {
        match self.signing_key_hash(&signer.ed25519, signer.scheme)? {
            Some(pinned) if pinned != signer.key_hash => {
                bail!("this member's signing key is already pinned, to another key")
            }
            _ => Ok(()),
        }
    }

    /// Pins `signer`'s key, unless the same pin is already there; a
    /// different one is refused.
    pub fn pin_signing_key(&self, signer: &SignerId) -> Result<()> {
        self.check_signing_key(signer)?;
        self.db.execute(
            "INSERT OR IGNORE INTO member_signing_keys (member, scheme, key_hash) VALUES (?, ?, ?)",
            params![signer.ed25519.as_bytes(), signer.scheme.number(), signer.key_hash],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;
    use crate::{signing::SigningKeys, storage::TEST_DB_KEY};

    fn signer(byte: u8) -> SignerId {
        SigningKeys::derive(&SecretKey::from_bytes(&[byte; 32]))
            .unwrap()
            .signer_id()
    }

    #[test]
    fn a_pin_reads_back_by_member_and_scheme() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), TEST_DB_KEY).unwrap();
        let alice = signer(1);
        assert_eq!(
            store.signing_key_hash(&alice.ed25519, alice.scheme).unwrap(),
            None
        );
        store.pin_signing_key(&alice).unwrap();
        store.pin_signing_key(&alice).unwrap();
        assert_eq!(
            store.signing_key_hash(&alice.ed25519, alice.scheme).unwrap(),
            Some(alice.key_hash)
        );
    }

    #[test]
    fn a_pinned_member_is_never_pinned_to_another_key() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), TEST_DB_KEY).unwrap();
        let alice = signer(1);
        store.pin_signing_key(&alice).unwrap();
        let swapped = SignerId {
            key_hash: signer(2).key_hash,
            ..alice
        };
        assert!(store.check_signing_key(&swapped).is_err());
        assert!(store.pin_signing_key(&swapped).is_err());
        assert_eq!(
            store.signing_key_hash(&alice.ed25519, alice.scheme).unwrap(),
            Some(alice.key_hash)
        );
        store.check_signing_key(&signer(2)).unwrap();
    }
}
