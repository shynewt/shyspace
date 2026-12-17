//! MLS commits wrapped in the admin's hybrid signature. Members ignore
//! anything else in a commit slot, so junk in the bucket can't wedge the chain.
//!
//! The wrapper starts with its format, readable before the signature is
//! checked, then carries the commit's frozen list and device certificates,
//! the certificates sealed for the epoch it leaves, and the number of the
//! rules that count the certificates.

use anyhow::{Context, Result, anyhow, bail, ensure};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, Generate, KeyInit, Payload},
};
use iroh::PublicKey;
use serde::{Deserialize, Serialize};

use super::device::{CarriedCertificate, DEVICE_RULES, OLDEST_DEVICE_RULES};
use crate::{
    crypto::EpochKey,
    signing::{HybridSignature, Purpose, SignerId, SigningKeys},
};

const COMMIT_LABEL: &str = "shyspace commit v4";
pub(crate) const COMMIT_FORMAT: u32 = 5;
/// The oldest commit format this version follows: 0.1.8's, for good, as
/// the bucket keeps a workspace's commits from its start.
pub(crate) const OLDEST_COMMIT_FORMAT: u32 = 5;
const LISTS_KEY_CONTEXT: &str = "shyspace commit lists v2";
const DEVICES_KEY_CONTEXT: &str = "shyspace commit devices v1";

/// A removed member's log ends here. Ops they sign later with an old epoch
/// key are forgeries and get rejected; a hybrid op numbered past
/// `hybrid_count`, the numbers their log takes through `last_seq`, is void.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FrozenAuthor {
    pub member: PublicKey,
    pub last_seq: u64,
    pub hybrid_count: u64,
}

/// What the admin signs, after the format.
#[derive(Debug, Serialize, Deserialize)]
struct CommitPayload {
    rules: u32,
    from_epoch: u64,
    commit: Vec<u8>,
    frozen: Vec<FrozenAuthor>,
    /// The certificate list, sealed with a key derived from the epoch the
    /// commit leaves: the bucket and people removed earlier can't read it.
    sealed_devices: Vec<u8>,
}

/// What follows the format in a wrapper of this format.
#[derive(Debug, Serialize, Deserialize)]
struct SignedPayload {
    payload: Vec<u8>,
    signature: Vec<u8>,
}

/// A commit signed by the admin under rules newer than this version knows:
/// the admin's app is newer, and this one needs an update.
#[derive(Debug)]
pub struct NewerCommit;

impl std::fmt::Display for NewerCommit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .write_str("the workspace admin uses a newer version of shyspace; update shyspace to keep up")
    }
}

impl std::error::Error for NewerCommit {}

/// A wrapper claiming a newer format, whose signature this version can't
/// check: anyone with the bucket keys can put one, so it is only a hint,
/// and is ignored like any other junk in the slot.
#[derive(Debug)]
pub struct NewerFormatHint;

impl std::fmt::Display for NewerFormatHint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            "a commit slot holds a commit in a newer format, which this version can't check; \
             if the admin updated shyspace, update too",
        )
    }
}

impl std::error::Error for NewerFormatHint {}

/// A commit whose admin signature checked out.
#[derive(Debug)]
pub(crate) struct VerifiedCommit {
    /// The device rules it was made under, which its members count its
    /// certificates and digest the map by.
    pub rules: u32,
    pub commit: Vec<u8>,
    pub frozen: Vec<FrozenAuthor>,
    sealed_devices: Vec<u8>,
}

impl VerifiedCommit {
    /// The commit's device certificates, opened with the key of the epoch it
    /// leaves.
    pub fn certificates(
        &self,
        from_epoch: u64,
        from_epoch_key: &EpochKey,
    ) -> Result<Vec<CarriedCertificate>> {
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
    admin: &SigningKeys,
    from_epoch_key: &EpochKey,
    from_epoch: u64,
    commit: Vec<u8>,
    frozen: Vec<FrozenAuthor>,
    certificates: &[CarriedCertificate],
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
    let payload = postcard::to_stdvec(&CommitPayload {
        rules: DEVICE_RULES,
        from_epoch,
        commit,
        frozen,
        sealed_devices: [nonce.as_slice(), &ciphertext].concat(),
    })?;
    signed(admin, COMMIT_FORMAT, payload)
}

/// A wrapper in any format and under any rules number, signed as this
/// version signs.
#[cfg(test)]
pub(crate) fn sign_in_format(
    admin: &SigningKeys,
    from_epoch: u64,
    format: u32,
    rules: u32,
) -> Result<Vec<u8>> {
    let payload = postcard::to_stdvec(&CommitPayload {
        rules,
        from_epoch,
        commit: Vec::new(),
        frozen: Vec::new(),
        sealed_devices: Vec::new(),
    })?;
    signed(admin, format, payload)
}

/// What a wrapper in a newer format could look like: its format, then
/// anything.
#[cfg(test)]
pub(crate) fn in_a_newer_format(rest: &[u8]) -> Result<Vec<u8>> {
    Ok([postcard::to_stdvec(&(COMMIT_FORMAT + 1))?.as_slice(), rest].concat())
}

fn signed(admin: &SigningKeys, format: u32, payload: Vec<u8>) -> Result<Vec<u8>> {
    let signature = admin.sign(Purpose::Commit, &signed_bytes(format, &payload)?)?;
    Ok(postcard::to_stdvec(&(
        format,
        SignedPayload {
            payload,
            signature: signature.to_bytes()?,
        },
    ))?)
}

/// The format is signed too, so nobody can change it without breaking the
/// signature.
fn signed_bytes(format: u32, payload: &[u8]) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(COMMIT_LABEL, format, payload))?)
}

/// What the admin's app puts in a commit's MLS authenticated data: a hash of
/// the lists its wrapper carries, keyed from the epoch the commit leaves. A
/// wrapper whose lists don't match is junk, so one MLS commit can't be
/// wrapped twice with different lists, or with valid and invalid halves of
/// the same certificates, to split the members.
pub(crate) fn lists_hash(
    from_epoch_key: &EpochKey,
    from_epoch: u64,
    frozen: &[FrozenAuthor],
    certificates: &[CarriedCertificate],
) -> Result<[u8; 32]> {
    let key = blake3::derive_key(LISTS_KEY_CONTEXT, from_epoch_key);
    let certificate_hashes = certificates
        .iter()
        .map(|carried| Ok((carried.certificate.hash()?, &carried.halves)))
        .collect::<Result<Vec<_>>>()?;
    let lists = postcard::to_stdvec(&(from_epoch, frozen, certificate_hashes))?;
    Ok(*blake3::keyed_hash(&key, &lists).as_bytes())
}

/// Checks that `bytes` is `admin`'s commit for `from_epoch`, in its one
/// encoding. One in a newer format is a [`NewerFormatHint`]; one signed
/// under newer rules is a [`NewerCommit`].
pub(crate) fn verify(bytes: &[u8], from_epoch: u64, admin: &SignerId) -> Result<VerifiedCommit> {
    let (format, rest) = postcard::take_from_bytes::<u32>(bytes).context("an unreadable commit")?;
    if format > COMMIT_FORMAT {
        bail!(NewerFormatHint);
    }
    ensure!(
        format >= OLDEST_COMMIT_FORMAT,
        "the commit was made by an older version of shyspace, which this version doesn't follow"
    );
    // Members re-upload a commit whose bytes differ from the ones they
    // followed, so a second encoding of the same commit would have them
    // write over each other's copies for good.
    let signed: SignedPayload = postcard::from_bytes(rest).context("an unreadable commit")?;
    ensure!(
        postcard::to_stdvec(&(format, &signed))? == bytes,
        "a commit not in its one encoding"
    );
    let signature = HybridSignature::from_bytes(&signed.signature).context("malformed signature")?;
    admin
        .verify(
            Purpose::Commit,
            &signed_bytes(format, &signed.payload)?,
            &signature,
        )
        .context("commit not signed by the admin")?;
    let body: CommitPayload = decode_exactly(&signed.payload).context("an unreadable commit")?;
    if body.rules > DEVICE_RULES {
        bail!(NewerCommit);
    }
    ensure!(
        body.rules >= OLDEST_DEVICE_RULES,
        "the commit was made under device rules older than any this version follows"
    );
    ensure!(body.from_epoch == from_epoch, "commit is for another epoch");
    Ok(VerifiedCommit {
        rules: body.rules,
        commit: body.commit,
        frozen: body.frozen,
        sealed_devices: body.sealed_devices,
    })
}

/// Decodes `bytes` as one `T` in its one encoding: postcard alone also
/// takes overlong numbers and ignores what follows.
fn decode_exactly<T: Serialize + serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let (value, rest) = postcard::take_from_bytes::<T>(bytes)?;
    ensure!(rest.is_empty(), "followed by extra bytes");
    ensure!(postcard::to_stdvec(&value)? == bytes, "not in its one encoding");
    Ok(value)
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;
    use crate::membership::device::{BoundFreeze, DeviceCertificate, DeviceRecord, accept, map_digest};

    fn admin() -> SigningKeys {
        SigningKeys::derive(&SecretKey::generate()).unwrap()
    }

    #[test]
    fn only_the_admins_signature_for_that_epoch_verifies() {
        let admin = admin();
        let frozen = vec![FrozenAuthor {
            member: SecretKey::generate().public(),
            last_seq: 9,
            hybrid_count: 2,
        }];
        let signed = sign(&admin, &[5; 32], 3, b"commit".to_vec(), frozen.clone(), &[]).unwrap();
        let verified = verify(&signed, 3, &admin.signer_id()).unwrap();
        assert_eq!(verified.commit, b"commit");
        assert_eq!(verified.frozen, frozen);
        assert!(verify(&signed, 4, &admin.signer_id()).is_err());
        assert!(verify(&signed, 3, &self::admin().signer_id()).is_err());
        assert!(verify(b"junk", 3, &admin.signer_id()).is_err());
    }

    fn certificate() -> CarriedCertificate {
        let person = SecretKey::generate();
        let device = SecretKey::generate();
        let acceptance = accept(&device, "workspace-1", &person.public()).unwrap();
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
        let admin = admin();
        let key = [5; 32];
        let certificates = vec![certificate()];
        let signed = sign(&admin, &key, 3, b"commit".to_vec(), Vec::new(), &certificates).unwrap();

        let verified = verify(&signed, 3, &admin.signer_id()).unwrap();

        assert_eq!(verified.certificates(3, &key).unwrap(), certificates);
        // Someone removed before epoch 3 doesn't hold its key.
        assert!(verified.certificates(3, &[6; 32]).is_err());
        assert!(
            !signed
                .windows(32)
                .any(|window| window == certificates[0].certificate.device.as_bytes())
        );
    }

    #[test]
    fn a_commit_signed_by_someone_else_is_ignored() {
        let admin = admin();
        let key = [5; 32];
        let by_someone_else = sign(&self::admin(), &key, 3, b"c".to_vec(), Vec::new(), &[]).unwrap();
        assert!(verify(&by_someone_else, 3, &admin.signer_id()).is_err());
        assert!(verify(b"junk under any label", 3, &admin.signer_id()).is_err());
    }

    /// Someone who broke Ed25519 signs with the admin's Ed25519 key and an
    /// ML-DSA key of their own.
    #[test]
    fn a_commit_with_a_forged_ed25519_half_is_ignored() {
        let admin_key = SecretKey::generate();
        let admin = SigningKeys::derive(&admin_key).unwrap();
        let forged = SigningKeys::forged(&admin_key, &SecretKey::generate());

        let signed = sign(&forged, &[5; 32], 3, b"commit".to_vec(), Vec::new(), &[]).unwrap();

        let error = verify(&signed, 3, &admin.signer_id()).unwrap_err();
        assert!(
            format!("{error:#}").contains("not signed by the admin"),
            "{error:#}"
        );
    }

    /// 0.1.6 and 0.1.7 wrapped commits in an Ed25519 signature alone. Such
    /// a wrapper, signed by the admin's real key, must not be followed.
    #[test]
    fn a_commit_in_the_ed25519_only_wrapper_never_verifies() {
        let admin_key = SecretKey::generate();
        let admin = SigningKeys::derive(&admin_key).unwrap();
        for commit in [Vec::new(), vec![7; 300]] {
            let payload = postcard::to_stdvec(&(
                (4u32, 1u32),
                3u64,
                commit,
                Vec::<FrozenAuthor>::new(),
                Vec::<u8>::new(),
            ))
            .unwrap();
            let signature = admin_key.sign(&[b"shyspace commit v3".as_slice(), &payload].concat());
            let old = postcard::to_stdvec(&SignedPayload {
                payload,
                signature: signature.to_bytes().to_vec(),
            })
            .unwrap();

            let error = verify(&old, 3, &admin.signer_id()).unwrap_err();

            // Its first number is the payload's length, which reads as a
            // newer format: only a hint, so never followed.
            assert!(error.downcast_ref::<NewerFormatHint>().is_some(), "{error:#}");
        }
    }

    /// A varint's bytes with one more, saying the same number.
    fn overlong(varint: &[u8]) -> Vec<u8> {
        let (last, first) = varint.split_last().unwrap();
        [first, &[last | 0x80, 0x00]].concat()
    }

    #[test]
    fn only_a_commits_one_encoding_verifies() {
        let admin = admin();
        let genuine = sign(&admin, &[5; 32], 3, b"commit".to_vec(), Vec::new(), &[]).unwrap();
        verify(&genuine, 3, &admin.signer_id()).unwrap();
        let (format, rest) = postcard::take_from_bytes::<u32>(&genuine).unwrap();
        let wrapper: SignedPayload = postcard::from_bytes(rest).unwrap();
        let length = |bytes: &[u8]| postcard::to_stdvec(&bytes.len()).unwrap();

        let with_extra_bytes = [genuine.as_slice(), &[0]].concat();
        let with_overlong_format =
            [overlong(&postcard::to_stdvec(&format).unwrap()).as_slice(), rest].concat();
        let with_overlong_payload_length = [
            postcard::to_stdvec(&format).unwrap(),
            overlong(&length(&wrapper.payload)),
            wrapper.payload.clone(),
            length(&wrapper.signature),
            wrapper.signature.clone(),
        ]
        .concat();
        // What the admin signs is held to its one encoding too.
        let with_extra_signed_bytes =
            signed(&admin, COMMIT_FORMAT, [wrapper.payload.as_slice(), &[0]].concat()).unwrap();
        let (rules, after_rules) = wrapper.payload.split_at(1);
        let with_overlong_signed_rules = signed(
            &admin,
            COMMIT_FORMAT,
            [overlong(rules).as_slice(), after_rules].concat(),
        )
        .unwrap();
        for other_encoding in [
            with_extra_bytes,
            with_overlong_format,
            with_overlong_payload_length,
            with_extra_signed_bytes,
            with_overlong_signed_rules,
        ] {
            assert!(
                postcard::from_bytes::<(u32, SignedPayload)>(&other_encoding).is_ok(),
                "postcard alone accepts it"
            );
            let error = verify(&other_encoding, 3, &admin.signer_id()).unwrap_err();
            assert!(error.downcast_ref::<NewerFormatHint>().is_none(), "{error:#}");
        }
    }

    #[test]
    fn a_commit_in_a_newer_format_is_only_a_hint() {
        let admin = admin();
        let current = sign(&admin, &[5; 32], 3, b"commit".to_vec(), Vec::new(), &[]).unwrap();
        let (_, rest) = postcard::take_from_bytes::<u32>(&current).unwrap();

        for newer in [in_a_newer_format(rest).unwrap(), in_a_newer_format(b"").unwrap()] {
            let error = verify(&newer, 3, &admin.signer_id()).unwrap_err();
            assert!(error.downcast_ref::<NewerFormatHint>().is_some(), "{error:#}");
            assert!(error.downcast_ref::<NewerCommit>().is_none(), "{error:#}");
        }
    }

    #[test]
    fn the_signature_covers_the_format() {
        let admin = admin();
        let current = sign(&admin, &[5; 32], 3, b"commit".to_vec(), Vec::new(), &[]).unwrap();
        let (_, rest) = postcard::take_from_bytes::<u32>(&current).unwrap();
        let signed: SignedPayload = postcard::from_bytes(rest).unwrap();
        let signature = HybridSignature::from_bytes(&signed.signature).unwrap();

        assert!(
            admin
                .signer_id()
                .verify(
                    Purpose::Commit,
                    &signed_bytes(COMMIT_FORMAT + 1, &signed.payload).unwrap(),
                    &signature
                )
                .is_err()
        );
    }

    #[test]
    fn a_commit_under_newer_rules_asks_for_an_update() {
        let admin = admin();
        let newer = sign_in_format(&admin, 3, COMMIT_FORMAT, DEVICE_RULES + 1).unwrap();
        let error = verify(&newer, 3, &admin.signer_id()).unwrap_err();
        assert!(error.downcast_ref::<NewerCommit>().is_some(), "{error:#}");

        let by_someone_else = sign_in_format(&self::admin(), 3, COMMIT_FORMAT, DEVICE_RULES + 1).unwrap();
        let error = verify(&by_someone_else, 3, &admin.signer_id()).unwrap_err();
        assert!(error.downcast_ref::<NewerCommit>().is_none(), "{error:#}");
    }

    /// 0.1.7 wrote commits in format 4 under device rules 1.
    #[test]
    fn a_commit_in_an_older_format_or_under_older_rules_is_refused_as_older() {
        let admin = admin();
        for format in [4, OLDEST_COMMIT_FORMAT - 1] {
            let older = sign_in_format(&admin, 3, format, DEVICE_RULES).unwrap();
            let error = verify(&older, 3, &admin.signer_id()).unwrap_err().to_string();
            assert!(error.contains("older version"), "format {format}: {error}");
        }
        for rules in [1, OLDEST_DEVICE_RULES - 1] {
            let older = sign_in_format(&admin, 3, COMMIT_FORMAT, rules).unwrap();
            let error = verify(&older, 3, &admin.signer_id()).unwrap_err().to_string();
            assert!(error.contains("older than any"), "rules {rules}: {error}");
        }
        let current = sign_in_format(&admin, 3, OLDEST_COMMIT_FORMAT, OLDEST_DEVICE_RULES).unwrap();
        verify(&current, 3, &admin.signer_id()).unwrap();
    }

    /// A commit made once and kept: every later version must open it the
    /// same way, and digest the map for it under the rules it was made
    /// under, as a restore or a slow member may meet it.
    #[test]
    fn a_stored_commit_keeps_verifying() {
        let stored = include_bytes!("commit/commit_v5.bin");
        let admin = SigningKeys::derive(&SecretKey::from_bytes(&[3; 32])).unwrap();
        let verified = verify(stored, 3, &admin.signer_id()).unwrap();
        assert_eq!(verified.commit, b"a stored mls commit");
        assert_eq!(
            verified.frozen,
            [FrozenAuthor {
                member: SecretKey::from_bytes(&[4; 32]).public(),
                last_seq: 9,
                hybrid_count: 3,
            }]
        );
        let certificates = verified.certificates(3, &[5; 32]).unwrap();
        assert_eq!(certificates.len(), 1);
        certificates[0].verify("workspace-1").unwrap();
        assert_eq!(certificates[0].certificate.epoch, 2);
        assert_eq!(verified.rules, 2);
        assert_eq!(
            stored_map_digest(&verified),
            *include_bytes!("commit/map_digest_rules_2.bin")
        );
    }

    /// A device map digest under the stored commit's rules (2), from fixed
    /// inputs: its certificate already in the map and its freeze bound.
    fn stored_map_digest(verified: &VerifiedCommit) -> [u8; 32] {
        let admin = SigningKeys::derive(&SecretKey::from_bytes(&[3; 32])).unwrap();
        let records: Vec<DeviceRecord> = verified
            .certificates(3, &[5; 32])
            .unwrap()
            .into_iter()
            .map(|carried| DeviceRecord {
                certificate: carried.certificate,
                added_epoch: 2,
            })
            .collect();
        let freezes: Vec<BoundFreeze> = verified
            .frozen
            .iter()
            .map(|author| BoundFreeze {
                member: author.member,
                last_seq: author.last_seq,
                hybrid_count: author.hybrid_count,
                epoch: 4,
            })
            .collect();
        map_digest(
            verified.rules,
            "workspace-1",
            &records,
            &freezes,
            &[admin.signer_id()],
            &[8; 32],
        )
        .unwrap()
    }

    /// Writes the stored commit's map digest. Run by hand only, once per
    /// device rules.
    #[test]
    #[ignore = "writes the stored commit's map digest"]
    fn write_the_stored_map_digest() {
        let admin = SigningKeys::derive(&SecretKey::from_bytes(&[3; 32])).unwrap();
        let verified = verify(include_bytes!("commit/commit_v5.bin"), 3, &admin.signer_id()).unwrap();
        crate::tests::samples::write_new_sample(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/membership/commit/map_digest_rules_2.bin"
            ),
            &stored_map_digest(&verified),
        );
    }

    /// Writes the stored commit's file. Run by hand only, once per format.
    #[test]
    #[ignore = "writes the stored commit's file"]
    fn write_the_stored_commit() {
        let admin = SigningKeys::derive(&SecretKey::from_bytes(&[3; 32])).unwrap();
        let person = SecretKey::from_bytes(&[6; 32]);
        let device = SecretKey::from_bytes(&[7; 32]);
        let acceptance = accept(&device, "workspace-1", &person.public()).unwrap();
        let certificate = DeviceCertificate::vouch(
            &person,
            "workspace-1",
            person.public(),
            device.public(),
            2,
            acceptance,
        )
        .unwrap();
        let frozen = vec![FrozenAuthor {
            member: SecretKey::from_bytes(&[4; 32]).public(),
            last_seq: 9,
            hybrid_count: 3,
        }];
        let signed = sign(
            &admin,
            &[5; 32],
            3,
            b"a stored mls commit".to_vec(),
            frozen,
            &[certificate],
        )
        .unwrap();
        crate::tests::samples::write_new_sample(
            concat!(env!("CARGO_MANIFEST_DIR"), "/src/membership/commit/commit_v5.bin"),
            &signed,
        );
    }

    #[test]
    fn the_lists_hash_changes_with_every_list_and_the_epoch_key() {
        let key = [7; 32];
        let frozen = [FrozenAuthor {
            member: SecretKey::generate().public(),
            last_seq: 9,
            hybrid_count: 2,
        }];
        let certificates = [certificate()];
        let hash = lists_hash(&key, 3, &frozen, &certificates).unwrap();
        assert_eq!(lists_hash(&key, 3, &frozen, &certificates).unwrap(), hash);

        let one_later = [FrozenAuthor {
            last_seq: 10,
            ..frozen[0]
        }];
        let fewer_hybrid_ops = [FrozenAuthor {
            hybrid_count: 1,
            ..frozen[0]
        }];
        let mut other_halves = certificates.clone();
        other_halves[0].halves.voucher = certificate().halves.voucher;
        for other in [
            lists_hash(&[8; 32], 3, &frozen, &certificates),
            lists_hash(&key, 4, &frozen, &certificates),
            lists_hash(&key, 3, &[], &certificates),
            lists_hash(&key, 3, &one_later, &certificates),
            lists_hash(&key, 3, &fewer_hybrid_ops, &certificates),
            lists_hash(&key, 3, &frozen, &[]),
            lists_hash(&key, 3, &frozen, &other_halves),
        ] {
            assert_ne!(other.unwrap(), hash);
        }
    }
}
