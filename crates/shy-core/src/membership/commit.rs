//! MLS commits wrapped in the admin's identity signature. Members ignore
//! anything else in a commit slot, so junk in the bucket can't wedge the chain.
//!
//! The wrapper carries the commit's frozen list and device certificates,
//! the certificates sealed for the epoch it leaves, and the numbers of its
//! format and of the rules that count the certificates.

use anyhow::{Context, Result, anyhow, bail, ensure};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, Generate, KeyInit, Payload},
};
use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};

use super::device::{DEVICE_RULES, DeviceCertificate};
use crate::crypto::EpochKey;

const COMMIT_LABEL: &[u8] = b"shyspace commit v3";
pub(crate) const COMMIT_FORMAT: u32 = 4;
const LISTS_KEY_CONTEXT: &str = "shyspace commit lists v1";
const DEVICES_KEY_CONTEXT: &str = "shyspace commit devices v1";

/// A removed member's log ends here. Ops they sign later with an old epoch
/// key are forgeries and get rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FrozenAuthor {
    pub member: PublicKey,
    pub last_seq: u64,
}

/// What follows the format and rules numbers in a payload.
#[derive(Debug, Serialize, Deserialize)]
struct CommitPayload {
    from_epoch: u64,
    commit: Vec<u8>,
    frozen: Vec<FrozenAuthor>,
    /// The certificate list, sealed with a key derived from the epoch the
    /// commit leaves: the bucket and people removed earlier can't read it.
    sealed_devices: Vec<u8>,
}

#[derive(Debug, Serialize, Deserialize)]
struct SignedCommit {
    payload: Vec<u8>,
    signature: Vec<u8>,
}

/// A commit in a newer format, or counted under newer rules, than this
/// version knows: the admin's app is newer, and this one needs an update.
#[derive(Debug)]
pub struct NewerCommit;

impl std::fmt::Display for NewerCommit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .write_str("the workspace admin uses a newer version of shyspace; update shyspace to keep up")
    }
}

impl std::error::Error for NewerCommit {}

/// A commit whose admin signature checked out.
#[derive(Debug)]
pub(crate) struct VerifiedCommit {
    pub commit: Vec<u8>,
    pub frozen: Vec<FrozenAuthor>,
    sealed_devices: Vec<u8>,
}

impl VerifiedCommit {
    /// The commit's device certificates, opened with the key of the epoch it
    /// leaves.
    pub fn certificates(&self, from_epoch: u64, from_epoch_key: &EpochKey) -> Result<Vec<DeviceCertificate>> {
        let (nonce, ciphertext) = self
            .sealed_devices
            .split_at_checked(24)
            .context("the sealed device list is too short")?;
        let nonce: [u8; 24] = nonce.try_into()?;
        let plaintext = devices_cipher(from_epoch_key)
            .decrypt(
                &nonce.into(),
                Payload {
                    msg: ciphertext,
                    aad: &from_epoch.to_le_bytes(),
                },
            )
            .map_err(|_| anyhow!("the sealed device list doesn't open with this epoch's key"))?;
        Ok(postcard::from_bytes(&plaintext)?)
    }
}

fn devices_cipher(from_epoch_key: &EpochKey) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new(&blake3::derive_key(DEVICES_KEY_CONTEXT, from_epoch_key).into())
}

pub(crate) fn sign(
    admin: &SecretKey,
    from_epoch_key: &EpochKey,
    from_epoch: u64,
    commit: Vec<u8>,
    frozen: Vec<FrozenAuthor>,
    certificates: &[DeviceCertificate],
) -> Result<Vec<u8>> {
    let nonce = XNonce::generate();
    let ciphertext = devices_cipher(from_epoch_key)
        .encrypt(
            &nonce,
            Payload {
                msg: &postcard::to_stdvec(certificates)?,
                aad: &from_epoch.to_le_bytes(),
            },
        )
        .map_err(|_| anyhow!("sealing the device list failed"))?;
    let body = postcard::to_stdvec(&CommitPayload {
        from_epoch,
        commit,
        frozen,
        sealed_devices: [nonce.as_slice(), &ciphertext].concat(),
    })?;
    let payload = [postcard::to_stdvec(&(COMMIT_FORMAT, DEVICE_RULES))?, body].concat();
    signed(admin, COMMIT_LABEL, payload)
}

/// A wrapper claiming any format and rules numbers, as a newer admin's app
/// would sign it.
#[cfg(test)]
pub(crate) fn sign_in_format(admin: &SecretKey, from_epoch: u64, format: u32, rules: u32) -> Result<Vec<u8>> {
    let body = postcard::to_stdvec(&CommitPayload {
        from_epoch,
        commit: Vec::new(),
        frozen: Vec::new(),
        sealed_devices: Vec::new(),
    })?;
    signed(
        admin,
        COMMIT_LABEL,
        [postcard::to_stdvec(&(format, rules))?, body].concat(),
    )
}

fn signed(admin: &SecretKey, label: &[u8], payload: Vec<u8>) -> Result<Vec<u8>> {
    let signature = admin.sign(&[label, &payload].concat());
    Ok(postcard::to_stdvec(&SignedCommit {
        payload,
        signature: signature.to_bytes().to_vec(),
    })?)
}

/// What the admin's app puts in a commit's MLS authenticated data: a hash of
/// the lists its wrapper carries, keyed from the epoch the commit leaves. A
/// wrapper whose lists don't match is junk, so one MLS commit can't be
/// wrapped twice with different lists to split the members.
pub(crate) fn lists_hash(
    from_epoch_key: &EpochKey,
    from_epoch: u64,
    frozen: &[FrozenAuthor],
    certificates: &[DeviceCertificate],
) -> Result<[u8; 32]> {
    let key = blake3::derive_key(LISTS_KEY_CONTEXT, from_epoch_key);
    let certificate_hashes = certificates
        .iter()
        .map(DeviceCertificate::hash)
        .collect::<Result<Vec<_>>>()?;
    let lists = postcard::to_stdvec(&(from_epoch, frozen, certificate_hashes))?;
    Ok(*blake3::keyed_hash(&key, &lists).as_bytes())
}

/// Checks that `bytes` is the admin's commit for `from_epoch`. One in a
/// newer format, or under newer rules, is a [`NewerCommit`].
pub(crate) fn verify(bytes: &[u8], from_epoch: u64, admin: &PublicKey) -> Result<VerifiedCommit> {
    let signed: SignedCommit = postcard::from_bytes(bytes)?;
    let signature: [u8; 64] = signed
        .signature
        .as_slice()
        .try_into()
        .context("malformed signature")?;
    admin
        .verify(
            &[COMMIT_LABEL, &signed.payload].concat(),
            &Signature::from_bytes(&signature),
        )
        .context("commit not signed by the admin")?;
    let (signed_from_epoch, verified) = open(&signed.payload)?;
    ensure!(signed_from_epoch == from_epoch, "commit is for another epoch");
    Ok(verified)
}

fn open(payload: &[u8]) -> Result<(u64, VerifiedCommit)> {
    let (format, rest) = postcard::take_from_bytes::<u32>(payload)?;
    if format > COMMIT_FORMAT {
        bail!(NewerCommit);
    }
    ensure!(
        format == COMMIT_FORMAT,
        "the commit was made by an older version of shyspace, which this version doesn't follow"
    );
    let (rules, rest) = postcard::take_from_bytes::<u32>(rest)?;
    if rules > DEVICE_RULES {
        bail!(NewerCommit);
    }
    ensure!(rules == DEVICE_RULES, "a commit under unknown rules");
    let body: CommitPayload = postcard::from_bytes(rest)?;
    Ok((
        body.from_epoch,
        VerifiedCommit {
            commit: body.commit,
            frozen: body.frozen,
            sealed_devices: body.sealed_devices,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_admins_signature_for_that_epoch_verifies() {
        let admin = SecretKey::generate();
        let frozen = vec![FrozenAuthor {
            member: SecretKey::generate().public(),
            last_seq: 9,
        }];
        let signed = sign(&admin, &[5; 32], 3, b"commit".to_vec(), frozen.clone(), &[]).unwrap();
        let verified = verify(&signed, 3, &admin.public()).unwrap();
        assert_eq!(verified.commit, b"commit");
        assert_eq!(verified.frozen, frozen);
        assert!(verify(&signed, 4, &admin.public()).is_err());
        assert!(verify(&signed, 3, &SecretKey::generate().public()).is_err());
        assert!(verify(b"junk", 3, &admin.public()).is_err());
    }

    fn certificate() -> DeviceCertificate {
        let person = SecretKey::generate();
        let device = SecretKey::generate();
        let acceptance = super::super::device::accept(&device, "workspace-1", &person.public()).unwrap();
        DeviceCertificate::vouch(
            &person,
            "workspace-1",
            person.public(),
            device.public(),
            2,
            acceptance,
        )
        .unwrap()
    }

    #[test]
    fn a_commit_carries_its_certificates_sealed_for_the_epoch_it_leaves() {
        let admin = SecretKey::generate();
        let key = [5; 32];
        let certificates = vec![certificate()];
        let signed = sign(&admin, &key, 3, b"commit".to_vec(), Vec::new(), &certificates).unwrap();

        let verified = verify(&signed, 3, &admin.public()).unwrap();

        assert_eq!(verified.certificates(3, &key).unwrap(), certificates);
        // Someone removed before epoch 3 doesn't hold its key.
        assert!(verified.certificates(3, &[6; 32]).is_err());
        assert!(
            !signed
                .windows(32)
                .any(|window| window == certificates[0].device.as_bytes())
        );
    }

    #[test]
    fn a_commit_signed_by_someone_else_is_ignored() {
        let admin = SecretKey::generate();
        let key = [5; 32];
        let by_someone_else = sign(&SecretKey::generate(), &key, 3, b"c".to_vec(), Vec::new(), &[]).unwrap();
        assert!(verify(&by_someone_else, 3, &admin.public()).is_err());
        assert!(verify(b"junk under any label", 3, &admin.public()).is_err());
    }

    /// 0.1.5 wrapped commits in a workspace without devices this way, binding
    /// no device certificates and no device map.
    #[test]
    fn a_commit_in_the_old_v2_wrapper_never_verifies() {
        let admin = SecretKey::generate();
        let payload = postcard::to_stdvec(&(3u64, b"mls".to_vec(), Vec::<FrozenAuthor>::new())).unwrap();
        let old = signed(&admin, b"shyspace commit v2", payload).unwrap();

        let error = verify(&old, 3, &admin.public()).unwrap_err();

        assert!(
            format!("{error:#}").contains("not signed by the admin"),
            "{error:#}"
        );
    }

    #[test]
    fn a_commit_in_a_newer_format_or_under_newer_rules_asks_for_an_update() {
        let admin = SecretKey::generate();
        let body = postcard::to_stdvec(&CommitPayload {
            from_epoch: 3,
            commit: Vec::new(),
            frozen: Vec::new(),
            sealed_devices: Vec::new(),
        })
        .unwrap();
        for (format, rules) in [
            (COMMIT_FORMAT + 1, DEVICE_RULES),
            (COMMIT_FORMAT, DEVICE_RULES + 1),
        ] {
            let payload = [postcard::to_stdvec(&(format, rules)).unwrap(), body.clone()].concat();
            let newer = signed(&admin, COMMIT_LABEL, payload).unwrap();
            let error = verify(&newer, 3, &admin.public()).unwrap_err();
            assert!(error.downcast_ref::<NewerCommit>().is_some(), "{error:#}");
        }
    }

    #[test]
    fn the_lists_hash_changes_with_every_list_and_the_epoch_key() {
        let key = [7; 32];
        let frozen = [FrozenAuthor {
            member: SecretKey::generate().public(),
            last_seq: 9,
        }];
        let hash = lists_hash(&key, 3, &frozen, &[]).unwrap();
        assert_eq!(lists_hash(&key, 3, &frozen, &[]).unwrap(), hash);

        let one_later = [FrozenAuthor {
            last_seq: 10,
            ..frozen[0]
        }];
        for other in [
            lists_hash(&[8; 32], 3, &frozen, &[]),
            lists_hash(&key, 4, &frozen, &[]),
            lists_hash(&key, 3, &[], &[]),
            lists_hash(&key, 3, &one_later, &[]),
        ] {
            assert_ne!(other.unwrap(), hash);
        }
    }
}
