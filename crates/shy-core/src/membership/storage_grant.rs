//! What a device writes to the bucket with, as it waits for that device at
//! `passes/<device>`: sealed to the device, so no other member can use it,
//! and signed by one of the admin's devices, so nobody else can hand out
//! keys that would send a device's uploads elsewhere.

use anyhow::{Context, Result, ensure};
use iroh::PublicKey;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    private::crypto::{SealingKeyPair, Wrap, hpke_open, hpke_seal},
    signing::{self, HybridSignature, Purpose, Scheme, SigningKeys},
    transport::{
        bucket::links::LinkFolder,
        passes::{StorageKey, WritePass},
    },
};

const SEAL_CONTEXT: &str = "shyspace storage grant v1";
const GRANT_FORMAT: u32 = 1;
/// Many times what a genuine one takes.
pub const MAX_GRANT_BYTES: u64 = 256 * 1024;

/// What the admin's devices hand one device to write with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum StorageGrant {
    Pass(PassGrant),
    /// For the admin's other devices, which renew everyone's passes too.
    MainKey(StorageKey),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PassGrant {
    pub pass: WritePass,
    /// For the link codes this device shows: a link signed with the pass
    /// would hold all of it, too long for a QR code.
    pub link_slots: Vec<LinkSlot>,
}

/// A place for one link code at a time, with the main key's links to it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkSlot {
    pub folder: LinkFolder,
    pub request_url: String,
    pub answer_url: String,
}

/// Never prints the presigned links, as a link code doesn't.
impl std::fmt::Debug for LinkSlot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LinkSlot")
            .field("folder", &self.folder)
            .finish_non_exhaustive()
    }
}

/// The device a record is for, in its workspace.
#[derive(Clone, Copy)]
pub struct Addressee<'a> {
    pub workspace_id: &'a str,
    pub device: &'a PublicKey,
}

/// Says without opening the record whether it is still what its device
/// should have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Terms(pub [u8; 32]);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GrantRecord {
    pub issuer: PublicKey,
    pub dated_ms: i64,
    pub terms: Terms,
    sealed: Wrap,
}

fn seal_info(to: Addressee<'_>, issuer: &PublicKey, recipient_key: &[u8]) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(
        SEAL_CONTEXT,
        to.workspace_id,
        issuer.as_bytes(),
        to.device.as_bytes(),
        recipient_key,
    ))?)
}

fn signed_bytes(to: Addressee<'_>, record: &[u8]) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(
        GRANT_FORMAT,
        to.workspace_id,
        to.device.as_bytes(),
        record,
    ))?)
}

/// Seals `grant` to `recipient_key`, a key of `to.device`'s, and signs it.
pub fn seal(
    issuer: &SigningKeys,
    to: Addressee<'_>,
    recipient_key: &[u8],
    grant: &StorageGrant,
    terms: Terms,
    dated_ms: i64,
) -> Result<Vec<u8>> {
    let issuer_id = issuer.signer_id().ed25519;
    let plaintext = Zeroizing::new(postcard::to_stdvec(grant)?);
    let record = postcard::to_stdvec(&GrantRecord {
        issuer: issuer_id,
        dated_ms,
        terms,
        sealed: hpke_seal(
            &seal_info(to, &issuer_id, recipient_key)?,
            recipient_key,
            &plaintext,
        )?,
    })?;
    let signature = issuer
        .sign(Purpose::StorageGrant, &signed_bytes(to, &record)?)?
        .to_bytes()?;
    Ok(postcard::to_stdvec(&(GRANT_FORMAT, record, signature))?)
}

/// Reads a record and checks its signature. Whether the signer may hand out
/// write passes is the caller's to check.
pub fn verify(
    bytes: &[u8],
    to: Addressee<'_>,
    pinned: impl Fn(&PublicKey, Scheme) -> Result<Option<[u8; 32]>>,
) -> Result<GrantRecord> {
    let (format, rest) = postcard::take_from_bytes::<u32>(bytes).context("unreadable write pass")?;
    ensure!(
        format <= GRANT_FORMAT,
        "a newer version of shyspace wrote this write pass; update shyspace"
    );
    let ((encoded, signature), rest) =
        postcard::take_from_bytes::<(Vec<u8>, Vec<u8>)>(rest).context("unreadable write pass")?;
    ensure!(format == GRANT_FORMAT && rest.is_empty(), "unreadable write pass");
    let record: GrantRecord = postcard::from_bytes(&encoded).context("unreadable write pass")?;
    signing::verify(
        Purpose::StorageGrant,
        &signed_bytes(to, &encoded)?,
        &record.issuer,
        &HybridSignature::from_bytes(&signature)?,
        pinned,
    )
    .context("a write pass that its issuer didn't sign")?;
    Ok(record)
}

impl GrantRecord {
    /// Opens it with the first of `own` it is sealed to.
    pub fn open(&self, to: Addressee<'_>, own: &[SealingKeyPair]) -> Result<StorageGrant> {
        for pair in own {
            let info = seal_info(to, &self.issuer, &pair.public)?;
            if let Ok(plaintext) = hpke_open(&info, pair, &self.sealed) {
                return postcard::from_bytes(&plaintext).context("unreadable write pass");
            }
        }
        anyhow::bail!("this write pass is sealed to a key this device doesn't have")
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;
    use crate::private::crypto::new_sealing_key_pair;

    const TERMS: Terms = Terms([7; 32]);

    fn keys(byte: u8) -> SigningKeys {
        SigningKeys::derive(&SecretKey::from_bytes(&[byte; 32])).unwrap()
    }

    fn pinned_to(signer: &SigningKeys) -> impl Fn(&PublicKey, Scheme) -> Result<Option<[u8; 32]>> {
        let pin = signer.signer_id();
        move |member, scheme| Ok((pin.ed25519 == *member && pin.scheme == scheme).then_some(pin.key_hash))
    }

    fn grant() -> StorageGrant {
        StorageGrant::MainKey(StorageKey {
            access_key_id: "main".into(),
            secret_access_key: "main-secret".into(),
        })
    }

    fn device(byte: u8) -> PublicKey {
        SecretKey::from_bytes(&[byte; 32]).public()
    }

    #[test]
    fn only_the_device_it_is_for_opens_a_grant() {
        let (admin, bob) = (keys(1), device(2));
        let to = Addressee {
            workspace_id: "ws",
            device: &bob,
        };
        let (bobs_key, carols_key) = (new_sealing_key_pair().unwrap(), new_sealing_key_pair().unwrap());
        let bytes = seal(&admin, to, &bobs_key.public, &grant(), TERMS, 5).unwrap();

        let record = verify(&bytes, to, pinned_to(&admin)).unwrap();
        assert_eq!((record.dated_ms, record.terms), (5, TERMS));
        assert_eq!(record.open(to, &[bobs_key]).unwrap(), grant());
        assert!(record.open(to, &[carols_key]).is_err());
    }

    #[test]
    fn a_grant_moved_to_another_device_or_workspace_or_changed_is_refused() {
        let (admin, bob, carol) = (keys(1), device(2), device(3));
        let to = Addressee {
            workspace_id: "ws",
            device: &bob,
        };
        let own = new_sealing_key_pair().unwrap();
        let bytes = seal(&admin, to, &own.public, &grant(), TERMS, 5).unwrap();

        let elsewhere = [
            Addressee { device: &carol, ..to },
            Addressee {
                workspace_id: "other",
                ..to
            },
        ];
        for moved in elsewhere {
            assert!(verify(&bytes, moved, pinned_to(&admin)).is_err());
        }
        assert!(verify(&bytes, to, pinned_to(&keys(4))).is_err(), "another signer");
        // Every byte would check the slow signature thousands of times.
        for index in (0..bytes.len()).step_by(37) {
            let mut changed = bytes.clone();
            changed[index] ^= 1;
            assert!(verify(&changed, to, pinned_to(&admin)).is_err(), "byte {index}");
        }
    }

    #[test]
    fn a_grant_in_a_newer_format_says_so() {
        let to = Addressee {
            workspace_id: "ws",
            device: &device(2),
        };
        let bytes = postcard::to_stdvec(&(GRANT_FORMAT + 1, "anything")).unwrap();
        let error = verify(&bytes, to, pinned_to(&keys(1))).unwrap_err();
        assert!(error.to_string().contains("update shyspace"), "{error:#}");
    }
}
