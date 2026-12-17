//! Device certificates: a person's existing device vouches for a new one, and
//! the new device signs that it agrees to belong to that person. Both
//! signatures are hybrid and name the workspace, so a certificate means
//! nothing elsewhere.

use anyhow::{Context, Result, ensure};
use iroh::{PublicKey, Signature};
use serde::{Deserialize, Serialize};

use crate::signing::{HybridSignature, MlDsaHalf, Purpose, Scheme, SignerId, SigningKeys};

const ACCEPTANCE_LABEL: &str = "shyspace device acceptance v2";
const CERTIFICATE_LABEL: &str = "shyspace device certificate v2";
const CERTIFICATE_HASH_CONTEXT: &str = "shyspace device certificate hash v2";
const MAP_DIGEST_CONTEXT: &str = "shyspace device map v1";

/// The rules that decide which certificates count. A commit made under
/// higher rules asks for an update, as every device must count alike.
pub const DEVICE_RULES: u32 = 2;
/// The oldest rules this version follows: 0.1.8's, for good, as the bucket
/// keeps a workspace's commits from its start.
pub const OLDEST_DEVICE_RULES: u32 = 2;

/// Says that `device` belongs to `person`, vouched for by `voucher` (one of
/// the person's devices at `epoch`) and accepted by `device` itself. It
/// keeps the Ed25519 halves of the two hybrid signatures; their ML-DSA
/// halves travel only in the commit that adds the device (see
/// [`CarriedCertificate`]), where every member checks them, so the records
/// a map, a grant or a snapshot holds stay small.
///
/// Many byte strings decode to the same certificate (postcard accepts
/// overlong integers and trailing bytes), so bytes received from others are
/// never hashed or compared: use [`DeviceCertificate::to_bytes`], which is
/// built from the fields, and decode with [`DeviceCertificate::from_bytes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCertificate {
    pub person: PublicKey,
    pub device: PublicKey,
    pub voucher: PublicKey,
    /// The voucher's epoch when it signed.
    pub epoch: u64,
    /// The hash of the voucher's ML-DSA key, which must be its pin.
    pub voucher_key_hash: [u8; 32],
    /// The hash of the device's ML-DSA key, which its MLS credential must pin.
    pub device_key_hash: [u8; 32],
    pub voucher_signature: Vec<u8>,
    pub device_signature: Vec<u8>,
}

/// The ML-DSA halves of a certificate's two signatures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertificateHalves {
    pub voucher: MlDsaHalf,
    pub device: MlDsaHalf,
}

/// A certificate with the ML-DSA halves of its signatures, as the voucher
/// hands it to the admin's app and a commit carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarriedCertificate {
    pub certificate: DeviceCertificate,
    pub halves: CertificateHalves,
}

/// A certificate that counted, and the epoch its commit moved to: from then
/// on the device is its person's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub certificate: DeviceCertificate,
    pub added_epoch: u64,
}

#[cfg(test)]
thread_local! {
    /// How many certificates this thread has verified, to show which never are.
    pub(crate) static VERIFIED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Where a removed device's log ends, as a commit froze it: in the device
/// map's digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundFreeze {
    pub member: PublicKey,
    pub last_seq: u64,
    /// How many hybrid numbers the log takes through `last_seq`.
    pub hybrid_count: u64,
    /// The epoch the freezing commit moved to.
    pub epoch: u64,
}

/// Refuses device rules this version doesn't follow: it can't count
/// certificates or digest the map as a commit under them needs.
pub(crate) fn ensure_rules_followed(rules: u32) -> Result<()> {
    ensure!(
        (OLDEST_DEVICE_RULES..=DEVICE_RULES).contains(&rules),
        "device rules {rules} aren't ones this version follows"
    );
    Ok(())
}

/// What every member hands MLS as the pre-shared key of a commit, so only
/// devices holding the same map and history share the next epoch's keys.
/// `rules` are the device rules the commit was made under, so a member that
/// updated since digests the map as its maker did. `records` is the map
/// before the commit; `frozen` holds the freezes bound so far, the commit's
/// own included; `pins` are the signing keys pinned before the commit (all
/// three are sorted here); `history_fold` is the fold through the epoch the
/// commit leaves.
pub fn map_digest(
    rules: u32,
    workspace_id: &str,
    records: &[DeviceRecord],
    frozen: &[BoundFreeze],
    pins: &[SignerId],
    history_fold: &[u8; 32],
) -> Result<[u8; 32]> {
    ensure_rules_followed(rules)?;
    let mut devices = records
        .iter()
        .map(|record| {
            let certificate = &record.certificate;
            Ok((
                *certificate.device.as_bytes(),
                *certificate.person.as_bytes(),
                record.added_epoch,
                certificate.hash()?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    devices.sort();
    let mut freezes: Vec<_> = frozen
        .iter()
        .map(|freeze| {
            (
                *freeze.member.as_bytes(),
                freeze.last_seq,
                freeze.hybrid_count,
                freeze.epoch,
            )
        })
        .collect();
    freezes.sort();
    let mut pins = pins.to_vec();
    pins.sort_unstable_by_key(SignerId::to_bytes);
    let bytes = postcard::to_stdvec(&(rules, workspace_id, devices, freezes, pins, history_fold))?;
    Ok(blake3::derive_key(MAP_DIGEST_CONTEXT, &bytes))
}

#[cfg(test)]
pub(crate) fn accept(
    device_key: &iroh::SecretKey,
    workspace_id: &str,
    person: &PublicKey,
) -> Result<Vec<u8>> {
    accept_as(&SigningKeys::derive(device_key)?, workspace_id, person)
}

/// The new device's consent to belong to `person`, sent with its request:
/// the bytes of a hybrid signature.
pub(crate) fn accept_as(
    device_keys: &SigningKeys,
    workspace_id: &str,
    person: &PublicKey,
) -> Result<Vec<u8>> {
    let bytes = acceptance_bytes(workspace_id, person, &device_keys.signer_id().ed25519)?;
    device_keys.sign(Purpose::DeviceAcceptance, &bytes)?.to_bytes()
}

fn acceptance_bytes(workspace_id: &str, person: &PublicKey, device: &PublicKey) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(
        ACCEPTANCE_LABEL,
        workspace_id,
        person.as_bytes(),
        device.as_bytes(),
    ))?)
}

fn voucher_bytes(workspace_id: &str, certificate: &DeviceCertificate) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(
        CERTIFICATE_LABEL,
        workspace_id,
        certificate.person.as_bytes(),
        certificate.device.as_bytes(),
        certificate.voucher.as_bytes(),
        certificate.epoch,
        certificate.device_key_hash,
    ))?)
}

pub(super) fn verify_signature(signer: &PublicKey, bytes: &[u8], signature: &[u8]) -> Result<()> {
    let signature: [u8; 64] = signature.try_into().context("malformed signature")?;
    signer.verify(bytes, &Signature::from_bytes(&signature))?;
    Ok(())
}

fn signer(ed25519: PublicKey, key_hash: [u8; 32]) -> SignerId {
    SignerId {
        ed25519,
        scheme: Scheme::Ed25519MlDsa65,
        key_hash,
    }
}

impl DeviceCertificate {
    #[cfg(test)]
    pub(crate) fn vouch(
        voucher_key: &iroh::SecretKey,
        workspace_id: &str,
        person: PublicKey,
        device: PublicKey,
        epoch: u64,
        acceptance: Vec<u8>,
    ) -> Result<CarriedCertificate> {
        Self::vouch_as(
            &SigningKeys::derive(voucher_key)?,
            workspace_id,
            person,
            device,
            epoch,
            acceptance,
        )
    }

    /// Vouches for `device` as one of `person`'s devices. Refuses unless
    /// `acceptance` is that device's acceptance for this workspace. It
    /// doesn't check that the voucher is one of the person's devices, that
    /// `epoch` is current, nor that the device's key is the one its
    /// credential pins: the caller and the members check those.
    pub(crate) fn vouch_as(
        voucher_keys: &SigningKeys,
        workspace_id: &str,
        person: PublicKey,
        device: PublicKey,
        epoch: u64,
        acceptance: Vec<u8>,
    ) -> Result<CarriedCertificate> {
        let acceptance = HybridSignature::from_bytes(&acceptance).context("a malformed acceptance")?;
        let device_key_hash = acceptance.key_hash();
        signer(device, device_key_hash)
            .verify(
                Purpose::DeviceAcceptance,
                &acceptance_bytes(workspace_id, &person, &device)?,
                &acceptance,
            )
            .context("the device hasn't accepted belonging to this person here")?;
        let (device_signature, device_half) = acceptance.into_halves();
        let unsigned = Self {
            person,
            device,
            voucher: voucher_keys.signer_id().ed25519,
            epoch,
            voucher_key_hash: voucher_keys.signer_id().key_hash,
            device_key_hash,
            voucher_signature: Vec::new(),
            device_signature,
        };
        unsigned.check_roles()?;
        let (voucher_signature, voucher_half) = voucher_keys
            .sign(Purpose::DeviceVoucher, &voucher_bytes(workspace_id, &unsigned)?)?
            .into_halves();
        Ok(CarriedCertificate {
            certificate: Self {
                voucher_signature,
                ..unsigned
            },
            halves: CertificateHalves {
                voucher: voucher_half,
                device: device_half,
            },
        })
    }

    /// Checks the Ed25519 halves of both signatures for this workspace, and
    /// the roles. That proves nothing to someone who can forge Ed25519, so
    /// it is only for a record whose ML-DSA halves were checked when its
    /// commit counted it, and that the map's digest vouches for since.
    pub fn verify_ed25519_halves(&self, workspace_id: &str) -> Result<()> {
        self.check_roles()?;
        signer(self.voucher, self.voucher_key_hash)
            .verify_ed25519_half(
                Purpose::DeviceVoucher,
                &voucher_bytes(workspace_id, self)?,
                &self.voucher_signature,
            )
            .context("device certificate not signed by its voucher")?;
        signer(self.device, self.device_key_hash)
            .verify_ed25519_half(
                Purpose::DeviceAcceptance,
                &acceptance_bytes(workspace_id, &self.person, &self.device)?,
                &self.device_signature,
            )
            .context("device certificate not accepted by its device")?;
        Ok(())
    }

    /// The one encoding of this certificate, built from its fields.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        Ok(postcard::to_stdvec(self)?)
    }

    /// The one hash of this certificate, whichever way it arrived.
    pub fn hash(&self) -> Result<[u8; 32]> {
        Ok(blake3::derive_key(CERTIFICATE_HASH_CONTEXT, &self.to_bytes()?))
    }

    /// Decodes a certificate, refusing any bytes but its one encoding.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let (certificate, rest) =
            postcard::take_from_bytes::<Self>(bytes).context("unreadable device certificate")?;
        ensure!(rest.is_empty(), "device certificate followed by extra bytes");
        ensure!(
            certificate.to_bytes()? == bytes,
            "device certificate not in its one encoding"
        );
        Ok(certificate)
    }

    fn check_roles(&self) -> Result<()> {
        ensure!(self.device != self.voucher, "a device can't vouch for itself");
        ensure!(
            self.device != self.person,
            "a person's first device needs no certificate"
        );
        Ok(())
    }
}

impl CarriedCertificate {
    /// Checks both whole signatures for this workspace, and the roles.
    /// Whether the voucher may vouch, and whether the two key hashes are
    /// the voucher's and the device's pins, is for the caller, who knows the
    /// members.
    pub fn verify(&self, workspace_id: &str) -> Result<()> {
        #[cfg(test)]
        VERIFIED.with(|verified| verified.set(verified.get() + 1));
        let certificate = &self.certificate;
        certificate.check_roles()?;
        signer(certificate.voucher, certificate.voucher_key_hash)
            .verify(
                Purpose::DeviceVoucher,
                &voucher_bytes(workspace_id, certificate)?,
                &HybridSignature::from_halves(
                    certificate.voucher_signature.clone(),
                    self.halves.voucher.clone(),
                ),
            )
            .context("device certificate not signed by its voucher")?;
        signer(certificate.device, certificate.device_key_hash)
            .verify(
                Purpose::DeviceAcceptance,
                &acceptance_bytes(workspace_id, &certificate.person, &certificate.device)?,
                &HybridSignature::from_halves(
                    certificate.device_signature.clone(),
                    self.halves.device.clone(),
                ),
            )
            .context("device certificate not accepted by its device")?;
        Ok(())
    }

    /// The device's acceptance, whole, as its request carried it.
    pub fn acceptance(&self) -> Result<Vec<u8>> {
        HybridSignature::from_halves(
            self.certificate.device_signature.clone(),
            self.halves.device.clone(),
        )
        .to_bytes()
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    const WORKSPACE: &str = "workspace-1";

    struct Keys {
        person: SecretKey,
        voucher: SecretKey,
        device: SecretKey,
    }

    fn keys() -> Keys {
        let person = SecretKey::generate();
        Keys {
            voucher: person.clone(),
            person,
            device: SecretKey::generate(),
        }
    }

    fn certificate(keys: &Keys) -> CarriedCertificate {
        let acceptance = accept(&keys.device, WORKSPACE, &keys.person.public()).unwrap();
        DeviceCertificate::vouch(
            &keys.voucher,
            WORKSPACE,
            keys.person.public(),
            keys.device.public(),
            7,
            acceptance,
        )
        .unwrap()
    }

    fn key_hash(key: &SecretKey) -> [u8; 32] {
        SigningKeys::derive(key).unwrap().signer_id().key_hash
    }

    /// `voucher`'s whole signature on `certificate`, split into its halves.
    fn vouched_by(voucher: &SigningKeys, certificate: &DeviceCertificate) -> (Vec<u8>, MlDsaHalf) {
        voucher
            .sign(
                Purpose::DeviceVoucher,
                &voucher_bytes(WORKSPACE, certificate).unwrap(),
            )
            .unwrap()
            .into_halves()
    }

    /// Both signatures are whole, and their ML-DSA halves are by the keys
    /// whose hashes the certificate names.
    fn assert_whole(carried: &CarriedCertificate) {
        carried.verify(WORKSPACE).unwrap();
        let certificate = &carried.certificate;
        assert_eq!(
            crate::signing::key_hash(&carried.halves.voucher.ml_dsa_public),
            certificate.voucher_key_hash
        );
        assert_eq!(
            crate::signing::key_hash(&carried.halves.device.ml_dsa_public),
            certificate.device_key_hash
        );
    }

    #[test]
    fn a_certificate_signed_by_voucher_and_device_verifies() {
        let keys = keys();
        let carried = certificate(&keys);
        assert_whole(&carried);
        assert_eq!(carried.certificate.voucher_key_hash, key_hash(&keys.voucher));
        assert_eq!(carried.certificate.device_key_hash, key_hash(&keys.device));
        carried.certificate.verify_ed25519_halves(WORKSPACE).unwrap();
    }

    #[test]
    fn a_certificate_vouched_by_a_later_device_of_the_person_verifies() {
        let keys = Keys {
            voucher: SecretKey::generate(),
            ..keys()
        };
        let carried = certificate(&keys);
        assert_eq!(carried.certificate.voucher, keys.voucher.public());
        carried.verify(WORKSPACE).unwrap();
    }

    #[test]
    fn a_certificate_round_trips_through_its_encoding() {
        let carried = certificate(&keys());
        let certificate = &carried.certificate;
        let decoded = DeviceCertificate::from_bytes(&certificate.to_bytes().unwrap()).unwrap();
        assert_eq!(&decoded, certificate);
        decoded.verify_ed25519_halves(WORKSPACE).unwrap();
        let carried_again: CarriedCertificate =
            postcard::from_bytes(&postcard::to_stdvec(&carried).unwrap()).unwrap();
        assert_eq!(carried_again, carried);
        carried_again.verify(WORKSPACE).unwrap();
    }

    #[test]
    fn the_acceptance_comes_back_whole() {
        let keys = keys();
        let acceptance = accept(&keys.device, WORKSPACE, &keys.person.public()).unwrap();
        let carried = DeviceCertificate::vouch(
            &keys.voucher,
            WORKSPACE,
            keys.person.public(),
            keys.device.public(),
            7,
            acceptance.clone(),
        )
        .unwrap();
        assert_eq!(carried.acceptance().unwrap(), acceptance);
    }

    #[test]
    fn only_a_certificates_one_encoding_decodes() {
        let certificate = certificate(&keys()).certificate;
        let bytes = certificate.to_bytes().unwrap();
        let with_extra_bytes = [bytes.as_slice(), &[0]].concat();
        // The epoch, 7, follows the three 32-byte keys; 0x87 0x00 also reads as 7.
        assert_eq!(bytes[96], 7);
        let with_overlong_epoch = [&bytes[..96], &[0x87, 0x00], &bytes[97..]].concat();
        assert_eq!(
            postcard::from_bytes::<DeviceCertificate>(&with_overlong_epoch).unwrap(),
            certificate,
            "postcard alone accepts it"
        );
        for other_encoding in [with_extra_bytes, with_overlong_epoch] {
            assert!(DeviceCertificate::from_bytes(&other_encoding).is_err());
        }
    }

    #[test]
    fn the_signed_bytes_and_the_encoding_stay_the_same() {
        let keys = Keys {
            person: SecretKey::from_bytes(&[1; 32]),
            voucher: SecretKey::from_bytes(&[2; 32]),
            device: SecretKey::from_bytes(&[3; 32]),
        };
        let certificate = certificate(&keys).certificate;
        let (person, device, voucher) = (keys.person.public(), keys.device.public(), keys.voucher.public());

        let acceptance = acceptance_bytes(WORKSPACE, &person, &device).unwrap();
        let expected_acceptance = [
            &[ACCEPTANCE_LABEL.len() as u8][..],
            ACCEPTANCE_LABEL.as_bytes(),
            &[WORKSPACE.len() as u8],
            WORKSPACE.as_bytes(),
            person.as_bytes(),
            device.as_bytes(),
        ]
        .concat();
        assert_eq!(acceptance, expected_acceptance);
        assert_eq!((acceptance.len(), acceptance[0]), (106, 29));

        let vouched = voucher_bytes(WORKSPACE, &certificate).unwrap();
        let expected_vouched = [
            &[CERTIFICATE_LABEL.len() as u8][..],
            CERTIFICATE_LABEL.as_bytes(),
            &[WORKSPACE.len() as u8],
            WORKSPACE.as_bytes(),
            person.as_bytes(),
            device.as_bytes(),
            voucher.as_bytes(),
            &[7],
            &key_hash(&keys.device),
        ]
        .concat();
        assert_eq!(vouched, expected_vouched);
        assert_eq!((vouched.len(), vouched[0]), (172, 30));

        assert_eq!(hex::encode(certificate.to_bytes().unwrap()), KNOWN_CERTIFICATE);
        assert_eq!(certificate.to_bytes().unwrap().len(), 291);
    }

    /// Person, device and voucher keys from bytes 1, 3 and 2, epoch 7, the
    /// voucher's and the device's key hashes; then the two 64-byte Ed25519
    /// halves, each after its length.
    const KNOWN_CERTIFICATE: &str = concat!(
        "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
        "ed4928c628d1c2c6eae90338905995612959273a5c63f93636c14614ac8737d1",
        "8139770ea87d175f56a35466c34c7ecccb8d8a91b4ee37a25df60f5b8fc9b394",
        "074be7883aa05bfa298250e23abb53de874d7febbbecc04f48bee6fb805ce51c",
        "b4efed98ac1c0e7a36c0f29ee5bb2d5bab41eee28fd83c28ffa0f09efd54aaad",
        "6f404381e2fc82adfe93ab787652c123188e2b010c3460cd984c7f5bc73edfc4",
        "a14cb8f404861baef31fe76b6c8321950d58e2649cd906c50c7822a86c2d73ed",
        "ab0b40ab484ff7288c936efc5ed098df71dc60952a26a18ada0849e3a684ca80",
        "58fb0e948ab6baddcd92a4cfecd8043e981053277251c6fc70b70d9b78fe5048",
        "57ef0d",
    );

    #[test]
    fn a_certificate_for_another_workspace_fails() {
        let carried = certificate(&keys());
        assert!(carried.verify("workspace-2").is_err());
        assert!(carried.certificate.verify_ed25519_halves("workspace-2").is_err());
    }

    #[test]
    fn a_certificate_with_either_signature_missing_or_swapped_fails() {
        let carried = certificate(&keys());
        let certificate = &carried.certificate;
        let swapped = DeviceCertificate {
            voucher_signature: certificate.device_signature.clone(),
            device_signature: certificate.voucher_signature.clone(),
            ..certificate.clone()
        };
        let without_voucher = DeviceCertificate {
            voucher_signature: Vec::new(),
            ..certificate.clone()
        };
        let without_device = DeviceCertificate {
            device_signature: Vec::new(),
            ..certificate.clone()
        };
        let both_by_voucher = DeviceCertificate {
            device_signature: certificate.voucher_signature.clone(),
            ..certificate.clone()
        };
        let mut wrong_lengths = Vec::new();
        for signature in [&certificate.voucher_signature, &certificate.device_signature] {
            for length in [63, 65] {
                let mut resized = signature.clone();
                resized.resize(length, 0);
                let mut broken = certificate.clone();
                if signature == &certificate.voucher_signature {
                    broken.voucher_signature = resized;
                } else {
                    broken.device_signature = resized;
                }
                wrong_lengths.push(broken);
            }
        }
        let broken = [swapped, without_voucher, without_device, both_by_voucher]
            .into_iter()
            .chain(wrong_lengths);
        for broken in broken {
            assert!(broken.verify_ed25519_halves(WORKSPACE).is_err(), "{broken:?}");
            let carried = CarriedCertificate {
                certificate: broken,
                halves: carried.halves.clone(),
            };
            assert!(carried.verify(WORKSPACE).is_err(), "{carried:?}");
        }
    }

    /// The Ed25519 halves alone check out; only the whole signatures show
    /// that someone who broke Ed25519 made the certificate up.
    #[test]
    fn a_certificate_with_a_missing_or_foreign_ml_dsa_half_fails() {
        let carried = certificate(&keys());
        let other = certificate(&keys());
        let empty = MlDsaHalf {
            ml_dsa_public: Vec::new(),
            ml_dsa: Vec::new(),
        };
        let mut corrupted = carried.halves.voucher.clone();
        corrupted.ml_dsa[0] ^= 1;
        let broken_halves = [
            CertificateHalves {
                voucher: empty.clone(),
                ..carried.halves.clone()
            },
            CertificateHalves {
                device: empty,
                ..carried.halves.clone()
            },
            CertificateHalves {
                voucher: other.halves.voucher.clone(),
                ..carried.halves.clone()
            },
            CertificateHalves {
                device: other.halves.device.clone(),
                ..carried.halves.clone()
            },
            CertificateHalves {
                voucher: carried.halves.device.clone(),
                device: carried.halves.voucher.clone(),
            },
            CertificateHalves {
                voucher: corrupted,
                ..carried.halves.clone()
            },
        ];
        for halves in broken_halves {
            let broken = CarriedCertificate {
                certificate: carried.certificate.clone(),
                halves,
            };
            broken.certificate.verify_ed25519_halves(WORKSPACE).unwrap();
            assert!(broken.verify(WORKSPACE).is_err(), "{broken:?}");
        }
    }

    #[test]
    fn a_certificate_whose_person_device_voucher_epoch_or_key_hash_was_changed_fails() {
        let carried = certificate(&keys());
        let certificate = &carried.certificate;
        let stranger = SecretKey::generate();
        let altered = [
            DeviceCertificate {
                person: stranger.public(),
                ..certificate.clone()
            },
            DeviceCertificate {
                device: stranger.public(),
                ..certificate.clone()
            },
            DeviceCertificate {
                voucher: stranger.public(),
                ..certificate.clone()
            },
            DeviceCertificate {
                epoch: certificate.epoch + 1,
                ..certificate.clone()
            },
            DeviceCertificate {
                voucher_key_hash: key_hash(&stranger),
                ..certificate.clone()
            },
            DeviceCertificate {
                device_key_hash: key_hash(&stranger),
                ..certificate.clone()
            },
        ];
        for broken in altered {
            assert!(broken.verify_ed25519_halves(WORKSPACE).is_err(), "{broken:?}");
            let carried = CarriedCertificate {
                certificate: broken,
                halves: carried.halves.clone(),
            };
            assert!(carried.verify(WORKSPACE).is_err(), "{carried:?}");
        }
    }

    #[test]
    fn an_acceptance_counts_only_for_its_workspace_and_person() {
        let keys = keys();
        let for_another_workspace = accept(&keys.device, "workspace-2", &keys.person.public()).unwrap();
        let for_another_person = accept(&keys.device, WORKSPACE, &SecretKey::generate().public()).unwrap();
        let by_another_key = accept(&SecretKey::generate(), WORKSPACE, &keys.person.public()).unwrap();
        let forged = SigningKeys::forged(&keys.device, &SecretKey::generate())
            .sign(
                Purpose::InviteAccepted,
                &acceptance_bytes(WORKSPACE, &keys.person.public(), &keys.device.public()).unwrap(),
            )
            .unwrap()
            .to_bytes()
            .unwrap();
        for acceptance in [
            for_another_workspace,
            for_another_person,
            by_another_key,
            forged,
            Vec::new(),
        ] {
            let vouched = DeviceCertificate::vouch(
                &keys.voucher,
                WORKSPACE,
                keys.person.public(),
                keys.device.public(),
                7,
                acceptance,
            );
            assert!(vouched.is_err());
        }
    }

    /// Whoever holds the device's Ed25519 key can accept under an ML-DSA key
    /// of their own; the certificate then names that key's hash, which is
    /// not the device's pin, and members refuse it there.
    #[test]
    fn a_forged_acceptance_names_the_forgers_key_hash() {
        let keys = keys();
        let forger = SecretKey::generate();
        let forged = SigningKeys::forged(&keys.device, &forger)
            .sign(
                Purpose::DeviceAcceptance,
                &acceptance_bytes(WORKSPACE, &keys.person.public(), &keys.device.public()).unwrap(),
            )
            .unwrap()
            .to_bytes()
            .unwrap();
        let carried = DeviceCertificate::vouch(
            &keys.voucher,
            WORKSPACE,
            keys.person.public(),
            keys.device.public(),
            7,
            forged,
        )
        .unwrap();
        assert_eq!(carried.certificate.device_key_hash, key_hash(&forger));
        assert_ne!(carried.certificate.device_key_hash, key_hash(&keys.device));
    }

    #[test]
    fn a_certificate_carrying_an_acceptance_for_another_person_fails() {
        let keys = keys();
        let other_person = SecretKey::generate().public();
        let acceptance_for_other =
            HybridSignature::from_bytes(&accept(&keys.device, WORKSPACE, &other_person).unwrap()).unwrap();
        let unsigned = DeviceCertificate {
            person: keys.person.public(),
            device: keys.device.public(),
            voucher: keys.voucher.public(),
            epoch: 7,
            voucher_key_hash: key_hash(&keys.voucher),
            device_key_hash: acceptance_for_other.key_hash(),
            voucher_signature: Vec::new(),
            device_signature: Vec::new(),
        };
        let (device_signature, device_half) = acceptance_for_other.into_halves();
        let (voucher_signature, voucher_half) =
            vouched_by(&SigningKeys::derive(&keys.voucher).unwrap(), &unsigned);
        let forged = CarriedCertificate {
            certificate: DeviceCertificate {
                voucher_signature,
                device_signature,
                ..unsigned
            },
            halves: CertificateHalves {
                voucher: voucher_half,
                device: device_half,
            },
        };
        assert!(forged.certificate.verify_ed25519_halves(WORKSPACE).is_err());
        assert!(forged.verify(WORKSPACE).is_err());
    }

    fn pin(byte: u8) -> SignerId {
        SigningKeys::derive(&SecretKey::from_bytes(&[byte; 32]))
            .unwrap()
            .signer_id()
    }

    #[test]
    fn the_map_digest_ignores_order_and_changes_with_every_part() {
        let record = DeviceRecord {
            certificate: certificate(&keys()).certificate,
            added_epoch: 8,
        };
        let other = DeviceRecord {
            certificate: certificate(&Keys {
                device: SecretKey::generate(),
                ..keys()
            })
            .certificate,
            added_epoch: 9,
        };
        let freeze = BoundFreeze {
            member: SecretKey::generate().public(),
            last_seq: 4,
            hybrid_count: 2,
            epoch: 9,
        };
        let history = [3; 32];
        let pins = [pin(1), pin(2)];
        let digest = map_digest(
            DEVICE_RULES,
            WORKSPACE,
            &[record.clone(), other.clone()],
            &[freeze],
            &pins,
            &history,
        )
        .unwrap();
        assert_eq!(
            map_digest(
                DEVICE_RULES,
                WORKSPACE,
                &[other.clone(), record.clone()],
                &[freeze],
                &[pins[1], pins[0]],
                &history
            )
            .unwrap(),
            digest
        );
        let other_hash = SignerId {
            key_hash: pin(3).key_hash,
            ..pins[1]
        };
        let later_epoch = DeviceRecord {
            added_epoch: 9,
            ..record.clone()
        };
        let later_freeze = BoundFreeze {
            last_seq: 5,
            ..freeze
        };
        let fewer_hybrid_ops = BoundFreeze {
            hybrid_count: 1,
            ..freeze
        };
        for changed in [
            map_digest(
                DEVICE_RULES,
                "workspace-2",
                &[record.clone(), other.clone()],
                &[freeze],
                &pins,
                &history,
            ),
            map_digest(
                DEVICE_RULES,
                WORKSPACE,
                std::slice::from_ref(&record),
                &[freeze],
                &pins,
                &history,
            ),
            map_digest(
                DEVICE_RULES,
                WORKSPACE,
                &[later_epoch, other.clone()],
                &[freeze],
                &pins,
                &history,
            ),
            map_digest(
                DEVICE_RULES,
                WORKSPACE,
                &[record.clone(), other.clone()],
                &[],
                &pins,
                &history,
            ),
            map_digest(
                DEVICE_RULES,
                WORKSPACE,
                &[record.clone(), other.clone()],
                &[freeze],
                &pins[..1],
                &history,
            ),
            map_digest(
                DEVICE_RULES,
                WORKSPACE,
                &[record.clone(), other.clone()],
                &[freeze],
                &[pins[0], other_hash],
                &history,
            ),
            map_digest(
                DEVICE_RULES,
                WORKSPACE,
                &[record.clone(), other.clone()],
                &[later_freeze],
                &pins,
                &history,
            ),
            map_digest(
                DEVICE_RULES,
                WORKSPACE,
                &[record.clone(), other.clone()],
                &[fewer_hybrid_ops],
                &pins,
                &history,
            ),
            map_digest(
                DEVICE_RULES,
                WORKSPACE,
                &[record, other],
                &[freeze],
                &pins,
                &[4; 32],
            ),
        ] {
            assert_ne!(changed.unwrap(), digest);
        }
    }

    /// 0.1.7 made commits under rules 1.
    #[test]
    fn the_map_is_digested_only_under_rules_this_version_follows() {
        let pins = [pin(1)];
        for rules in [1, OLDEST_DEVICE_RULES - 1, DEVICE_RULES + 1] {
            let error = map_digest(rules, WORKSPACE, &[], &[], &pins, &[3; 32]).unwrap_err();
            assert!(
                error.to_string().contains("aren't ones this version follows"),
                "{error:#}"
            );
        }
        map_digest(OLDEST_DEVICE_RULES, WORKSPACE, &[], &[], &pins, &[3; 32]).unwrap();
    }

    #[test]
    fn a_certificate_naming_the_voucher_or_the_person_as_the_device_fails() {
        let keys = Keys {
            voucher: SecretKey::generate(),
            ..keys()
        };
        for device in [&keys.voucher, &keys.person] {
            let acceptance = accept(device, WORKSPACE, &keys.person.public()).unwrap();
            let vouched = DeviceCertificate::vouch(
                &keys.voucher,
                WORKSPACE,
                keys.person.public(),
                device.public(),
                7,
                acceptance.clone(),
            );
            assert!(vouched.is_err(), "vouching refuses it");

            // Built by hand, with valid signatures, it still fails to verify.
            let acceptance = HybridSignature::from_bytes(&acceptance).unwrap();
            let unsigned = DeviceCertificate {
                person: keys.person.public(),
                device: device.public(),
                voucher: keys.voucher.public(),
                epoch: 7,
                voucher_key_hash: key_hash(&keys.voucher),
                device_key_hash: acceptance.key_hash(),
                voucher_signature: Vec::new(),
                device_signature: Vec::new(),
            };
            let (device_signature, device_half) = acceptance.into_halves();
            let (voucher_signature, voucher_half) =
                vouched_by(&SigningKeys::derive(&keys.voucher).unwrap(), &unsigned);
            let forged = CarriedCertificate {
                certificate: DeviceCertificate {
                    voucher_signature,
                    device_signature,
                    ..unsigned
                },
                halves: CertificateHalves {
                    voucher: voucher_half,
                    device: device_half,
                },
            };
            assert!(forged.certificate.verify_ed25519_halves(WORKSPACE).is_err());
            assert!(forged.verify(WORKSPACE).is_err());
        }
    }
}
