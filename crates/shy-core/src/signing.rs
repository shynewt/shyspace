//! Hybrid signatures for what everything else rests on: membership, devices
//! and keys. A device signs with its Ed25519 identity and an ML-DSA-65 key
//! derived from it, both over one message that names the scheme and both
//! keys, and a signature counts only if both halves verify. The ML-DSA key
//! travels in the signature; only its hash is pinned, so a verifier is
//! always given the pin and never trusts a key the signature brings.

use anyhow::{Context, Result, anyhow, bail, ensure};
use aws_lc_rs::signature::{KeyPair, ML_DSA_65, ML_DSA_65_SIGNING, PqdsaKeyPair, UnparsedPublicKey};
use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const SIGNATURE_LABEL: &str = "shyspace hybrid signature v1";
const SEED_CONTEXT: &str = "shyspace ml-dsa-65 seed v1";
const KEY_HASH_CONTEXT: &str = "shyspace ml-dsa-65 public key v1";

pub const ED25519_SIGNATURE_LEN: usize = 64;
pub const ML_DSA_65_PUBLIC_KEY_LEN: usize = 1952;
pub const ML_DSA_65_SIGNATURE_LEN: usize = 3309;
/// An Ed25519 key, a scheme number and a key hash.
pub const SIGNER_ID_LEN: usize = 65;

/// Which pair of algorithms a signature uses. A pin names one, and only a
/// signature in the pinned scheme is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Ed25519MlDsa65,
}

impl Scheme {
    /// The number the signed message carries; never reused for another scheme.
    pub fn number(self) -> u8 {
        match self {
            Self::Ed25519MlDsa65 => 1,
        }
    }

    pub fn from_number(number: u8) -> Result<Self> {
        match number {
            1 => Ok(Self::Ed25519MlDsa65),
            _ => bail!("unknown signature scheme {number}"),
        }
    }
}

/// Who a hybrid signature must come from: an Ed25519 identity and the hash
/// of the key it pairs with in `scheme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignerId {
    pub ed25519: PublicKey,
    pub scheme: Scheme,
    pub key_hash: [u8; 32],
}

impl SignerId {
    /// The Ed25519 key, the scheme's number, then the key hash: what an MLS
    /// credential names, so the tree pins every member's key.
    pub fn to_bytes(&self) -> [u8; SIGNER_ID_LEN] {
        let mut bytes = [0; SIGNER_ID_LEN];
        bytes[..32].copy_from_slice(self.ed25519.as_bytes());
        bytes[32] = self.scheme.number();
        bytes[33..].copy_from_slice(&self.key_hash);
        bytes
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let bytes: &[u8; SIGNER_ID_LEN] = bytes.try_into().context("a signer must be 65 bytes")?;
        let ed25519: &[u8; 32] = bytes[..32].try_into().expect("32 of 65 bytes");
        Ok(Self {
            ed25519: PublicKey::from_bytes(ed25519).context("a signer's Ed25519 key isn't valid")?,
            scheme: Scheme::from_number(bytes[32])?,
            key_hash: bytes[33..].try_into().expect("the last 32 of 65 bytes"),
        })
    }

    /// Checks that this signer, with exactly this pin, signed `message`.
    pub fn verify(&self, purpose: Purpose, message: &[u8], signature: &HybridSignature) -> Result<()> {
        verify(purpose, message, &self.ed25519, signature, |signer, scheme| {
            Ok((*signer == self.ed25519 && scheme == self.scheme).then_some(self.key_hash))
        })
    }

    /// Checks only the Ed25519 half of this signer's hybrid signature over
    /// `message`: proof of nothing against someone who can forge Ed25519.
    /// Only for a record whose whole signature was checked when it was
    /// first counted, and which something else vouches for since.
    pub fn verify_ed25519_half(&self, purpose: Purpose, message: &[u8], ed25519: &[u8]) -> Result<()> {
        let ed25519: [u8; ED25519_SIGNATURE_LEN] = ed25519
            .try_into()
            .map_err(|_| BadSignature("malformed Ed25519 half"))?;
        let framed = signed_message(purpose, self, message)?;
        self.ed25519
            .verify(&framed, &Signature::from_bytes(&ed25519))
            .map_err(|_| BadSignature("the Ed25519 half doesn't verify"))?;
        Ok(())
    }
}

/// A device's two signing keys. The ML-DSA key is derived from the Ed25519
/// seed, so the identity seed stays the only secret stored. Breaking
/// Ed25519 reveals its scalar, a hash of the seed, never the seed itself.
pub struct SigningKeys {
    ed25519: SecretKey,
    ml_dsa: PqdsaKeyPair,
}

impl SigningKeys {
    pub fn derive(identity: &SecretKey) -> Result<Self> {
        let identity_seed = Zeroizing::new(identity.to_bytes());
        let ml_dsa_seed = Zeroizing::new(blake3::derive_key(SEED_CONTEXT, identity_seed.as_slice()));
        let ml_dsa = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, ml_dsa_seed.as_slice())
            .map_err(|error| anyhow!("making the ML-DSA key: {error:?}"))?;
        Ok(Self {
            ed25519: identity.clone(),
            ml_dsa,
        })
    }

    pub fn public(&self) -> PublicKey {
        self.ed25519.public()
    }

    pub fn signer_id(&self) -> SignerId {
        SignerId {
            ed25519: self.ed25519.public(),
            scheme: Scheme::Ed25519MlDsa65,
            key_hash: key_hash(self.ml_dsa_public()),
        }
    }

    fn ml_dsa_public(&self) -> &[u8] {
        self.ml_dsa.public_key().as_ref()
    }

    /// Signs `message` with the Ed25519 key alone, as the ops written many
    /// times a day are: no proof against someone who can forge Ed25519.
    pub fn sign_ed25519_alone(&self, message: &[u8]) -> Signature {
        self.ed25519.sign(message)
    }

    /// Signs `message` for `purpose`, the place it is checked.
    pub fn sign(&self, purpose: Purpose, message: &[u8]) -> Result<HybridSignature> {
        let signer = self.signer_id();
        let framed = signed_message(purpose, &signer, message)?;
        let mut ml_dsa = vec![0; ML_DSA_65_SIGNATURE_LEN];
        let written = self
            .ml_dsa
            .sign(&framed, &mut ml_dsa)
            .map_err(|_| anyhow!("ML-DSA signing failed"))?;
        ensure!(
            written == ML_DSA_65_SIGNATURE_LEN,
            "ML-DSA made a signature of an unexpected size"
        );
        Ok(HybridSignature::Ed25519MlDsa65 {
            ed25519: self.ed25519.sign(&framed).to_bytes().to_vec(),
            ml_dsa_public: self.ml_dsa_public().to_vec(),
            ml_dsa,
        })
    }
}

/// A signer travels as its [`SignerId::to_bytes`], so its scheme has one
/// number everywhere.
impl Serialize for SignerId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.to_bytes())
    }
}

impl<'de> Deserialize<'de> for SignerId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let bytes = <Vec<u8>>::deserialize(deserializer)?;
        Self::from_bytes(&bytes).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
impl SigningKeys {
    /// What someone who broke Ed25519 holds: the victim's Ed25519 key, but
    /// an ML-DSA key of their own, from `forger`'s identity.
    pub(crate) fn forged(victim: &SecretKey, forger: &SecretKey) -> Self {
        Self {
            ed25519: victim.clone(),
            ml_dsa: Self::derive(forger).expect("a test key derives").ml_dsa,
        }
    }
}

/// The hash a pin holds for an ML-DSA-65 public key.
pub fn key_hash(ml_dsa_public: &[u8]) -> [u8; 32] {
    blake3::derive_key(KEY_HASH_CONTEXT, ml_dsa_public)
}

/// Both halves of a hybrid signature. The variant is the scheme; lengths
/// are checked when it is verified, wherever it was decoded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HybridSignature {
    Ed25519MlDsa65 {
        ed25519: Vec<u8>,
        ml_dsa_public: Vec<u8>,
        ml_dsa: Vec<u8>,
    },
}

/// The part of an ML-DSA-65 hybrid signature beside its Ed25519 half, kept
/// apart where only the Ed25519 half is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MlDsaHalf {
    pub ml_dsa_public: Vec<u8>,
    pub ml_dsa: Vec<u8>,
}

impl HybridSignature {
    pub fn into_halves(self) -> (Vec<u8>, MlDsaHalf) {
        let Self::Ed25519MlDsa65 {
            ed25519,
            ml_dsa_public,
            ml_dsa,
        } = self;
        (
            ed25519,
            MlDsaHalf {
                ml_dsa_public,
                ml_dsa,
            },
        )
    }

    pub fn from_halves(ed25519: Vec<u8>, half: MlDsaHalf) -> Self {
        Self::Ed25519MlDsa65 {
            ed25519,
            ml_dsa_public: half.ml_dsa_public,
            ml_dsa: half.ml_dsa,
        }
    }

    pub fn scheme(&self) -> Scheme {
        match self {
            Self::Ed25519MlDsa65 { .. } => Scheme::Ed25519MlDsa65,
        }
    }

    /// The hash of the key this signature says it was made with; only a
    /// pin says whether that key is the signer's.
    pub fn key_hash(&self) -> [u8; 32] {
        let Self::Ed25519MlDsa65 { ml_dsa_public, .. } = self;
        key_hash(ml_dsa_public)
    }

    /// Fails unless each part has its scheme's length.
    pub fn check_lengths(&self) -> Result<()> {
        let Self::Ed25519MlDsa65 {
            ed25519,
            ml_dsa_public,
            ml_dsa,
        } = self;
        ensure!(
            ed25519.len() == ED25519_SIGNATURE_LEN,
            BadSignature("malformed Ed25519 half")
        );
        ensure!(
            ml_dsa_public.len() == ML_DSA_65_PUBLIC_KEY_LEN,
            BadSignature("malformed ML-DSA key")
        );
        ensure!(
            ml_dsa.len() == ML_DSA_65_SIGNATURE_LEN,
            BadSignature("malformed ML-DSA half")
        );
        Ok(())
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        Ok(postcard::to_stdvec(self)?)
    }

    /// Decodes a signature, refusing any bytes but its one encoding.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let (signature, rest) =
            postcard::take_from_bytes::<Self>(bytes).context("unreadable hybrid signature")?;
        ensure!(rest.is_empty(), "hybrid signature followed by extra bytes");
        ensure!(
            signature.to_bytes()? == bytes,
            "hybrid signature not in its one encoding"
        );
        Ok(signature)
    }
}

/// What both halves sign: the scheme and both keys come first, so neither
/// half can be moved under another signer or scheme. `purpose` keeps the
/// places that check signatures apart.
fn signed_message(purpose: Purpose, signer: &SignerId, message: &[u8]) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(
        SIGNATURE_LABEL,
        signer.scheme.number(),
        purpose.label(),
        signer.ed25519.as_bytes(),
        signer.key_hash,
        message,
    ))?)
}

/// Where a hybrid signature is checked. Each place signs under a label of
/// its own, so a signature made for one is refused at every other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    MlsKeyBinding,
    InviteAccepted,
    InviteDeclined,
    Commit,
    DeviceAcceptance,
    DeviceVoucher,
    Op,
    LinkCheck,
    LinkHandover,
    LinkStopped,
    LinkOutcome,
    LinkWelcome,
    StorageGrant,
    #[cfg(test)]
    Test,
    #[cfg(test)]
    OtherTest,
}

impl Purpose {
    fn label(self) -> &'static str {
        match self {
            Self::MlsKeyBinding => "shyspace mls key binding v2",
            Self::InviteAccepted => "shyspace invite accepted v1",
            Self::InviteDeclined => "shyspace invite declined v1",
            Self::Commit => "shyspace commit signature v1",
            Self::DeviceAcceptance => "shyspace device acceptance signature v1",
            Self::DeviceVoucher => "shyspace device voucher signature v1",
            Self::Op => "shyspace op signature v1",
            Self::LinkCheck => "shyspace link check signature v1",
            Self::LinkHandover => "shyspace sealed link handover v1",
            Self::LinkStopped => "shyspace link stopped signature v1",
            Self::LinkOutcome => "shyspace link outcome signature v1",
            Self::LinkWelcome => "shyspace link welcome signature v1",
            Self::StorageGrant => "shyspace storage grant signature v1",
            #[cfg(test)]
            Self::Test => "test purpose",
            #[cfg(test)]
            Self::OtherTest => "other test purpose",
        }
    }
}

/// No key is pinned for the signer in the signature's scheme: the pin may
/// not have arrived yet, so this is no proof of a forgery.
#[derive(Debug)]
pub struct NotPinned;

impl std::fmt::Display for NotPinned {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("no key pinned for this signer in this scheme")
    }
}

impl std::error::Error for NotPinned {}

/// The signature is malformed, made with a key other than the pinned one,
/// or doesn't verify: whoever sent it, it never will.
#[derive(Debug)]
pub struct BadSignature(&'static str);

impl std::fmt::Display for BadSignature {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for BadSignature {}

/// Checks that `signer` signed `message` for `purpose`. `pinned` gives the
/// key hash pinned for a signer in a scheme, and its own errors pass
/// through untouched. A signature in a scheme with no pin fails with
/// [`NotPinned`]; one that is malformed, whose key isn't the pinned one, or
/// where either half doesn't verify fails with [`BadSignature`]. The pin is
/// compared before any signature is checked.
pub fn verify(
    purpose: Purpose,
    message: &[u8],
    signer: &PublicKey,
    signature: &HybridSignature,
    pinned: impl Fn(&PublicKey, Scheme) -> Result<Option<[u8; 32]>>,
) -> Result<()> {
    signature.check_lengths()?;
    let HybridSignature::Ed25519MlDsa65 {
        ed25519,
        ml_dsa_public,
        ml_dsa,
    } = signature;
    let ed25519: [u8; ED25519_SIGNATURE_LEN] = ed25519
        .as_slice()
        .try_into()
        .map_err(|_| BadSignature("malformed Ed25519 half"))?;
    let scheme = signature.scheme();
    let pinned_hash = pinned(signer, scheme)?.ok_or(NotPinned)?;
    let signer_id = SignerId {
        ed25519: *signer,
        scheme,
        key_hash: key_hash(ml_dsa_public),
    };
    ensure!(
        signer_id.key_hash == pinned_hash,
        BadSignature("signed with an ML-DSA key that isn't the signer's")
    );
    let framed = signed_message(purpose, &signer_id, message)?;
    signer
        .verify(&framed, &Signature::from_bytes(&ed25519))
        .map_err(|_| BadSignature("the Ed25519 half doesn't verify"))?;
    UnparsedPublicKey::new(&ML_DSA_65, ml_dsa_public)
        .verify(&framed, ml_dsa)
        .map_err(|_| BadSignature("the ML-DSA half doesn't verify"))?;
    Ok(())
}

#[cfg(test)]
mod vectors;

#[cfg(test)]
mod tests {
    use super::*;

    const PURPOSE: Purpose = Purpose::Test;
    const STORED_MESSAGE: &[u8] = b"a signature kept since the first version";
    const STORED_SIGNER_KEY_HASH: &str = "799fda351ee10c70b88e31470b4ba454f69238f5ff21ec956880a61964103eb3";

    fn keys(byte: u8) -> SigningKeys {
        SigningKeys::derive(&SecretKey::from_bytes(&[byte; 32])).unwrap()
    }

    fn pinned_to(signers: &[&SigningKeys]) -> impl Fn(&PublicKey, Scheme) -> Result<Option<[u8; 32]>> {
        let pins: Vec<SignerId> = signers.iter().map(|keys| keys.signer_id()).collect();
        move |signer, scheme| {
            Ok(pins
                .iter()
                .find(|pin| pin.ed25519 == *signer && pin.scheme == scheme)
                .map(|pin| pin.key_hash))
        }
    }

    fn is_bad_signature(error: &anyhow::Error) -> bool {
        error.downcast_ref::<BadSignature>().is_some()
    }

    fn halves(signature: &HybridSignature) -> (&Vec<u8>, &Vec<u8>, &Vec<u8>) {
        let HybridSignature::Ed25519MlDsa65 {
            ed25519,
            ml_dsa_public,
            ml_dsa,
        } = signature;
        (ed25519, ml_dsa_public, ml_dsa)
    }

    #[test]
    fn a_signature_verifies_against_its_signers_pin() {
        let alice = keys(1);
        let signature = alice.sign(PURPOSE, b"hello").unwrap();
        let alice_id = alice.signer_id().ed25519;
        verify(PURPOSE, b"hello", &alice_id, &signature, pinned_to(&[&alice])).unwrap();
        assert!(verify(PURPOSE, b"hellO", &alice_id, &signature, pinned_to(&[&alice])).is_err());
    }

    #[test]
    fn the_same_identity_always_derives_the_same_ml_dsa_key() {
        assert_eq!(keys(1).signer_id(), keys(1).signer_id());
        assert_ne!(keys(1).signer_id().key_hash, keys(2).signer_id().key_hash);
    }

    #[test]
    fn a_signature_for_another_purpose_is_refused() {
        let alice = keys(1);
        let signature = alice.sign(Purpose::Test, b"hello").unwrap();
        let refused = verify(
            Purpose::OtherTest,
            b"hello",
            &alice.signer_id().ed25519,
            &signature,
            pinned_to(&[&alice]),
        );
        assert!(refused.is_err());
    }

    #[test]
    fn an_ed25519_half_checks_its_signer_purpose_message_and_key_hash() {
        let alice = keys(1);
        let signer = alice.signer_id();
        let signature = alice.sign(PURPOSE, b"hello").unwrap();
        let (ed25519, half) = signature.clone().into_halves();
        signer.verify_ed25519_half(PURPOSE, b"hello", &ed25519).unwrap();
        assert_eq!(HybridSignature::from_halves(ed25519.clone(), half), signature);

        let other_key_hash = SignerId {
            key_hash: keys(2).signer_id().key_hash,
            ..signer
        };
        let mut corrupted = ed25519.clone();
        corrupted[0] ^= 1;
        assert!(
            signer
                .verify_ed25519_half(Purpose::OtherTest, b"hello", &ed25519)
                .is_err()
        );
        assert!(signer.verify_ed25519_half(PURPOSE, b"hullo", &ed25519).is_err());
        assert!(
            other_key_hash
                .verify_ed25519_half(PURPOSE, b"hello", &ed25519)
                .is_err()
        );
        assert!(
            keys(2)
                .signer_id()
                .verify_ed25519_half(PURPOSE, b"hello", &ed25519)
                .is_err()
        );
        assert!(signer.verify_ed25519_half(PURPOSE, b"hello", &corrupted).is_err());
        assert!(
            signer
                .verify_ed25519_half(PURPOSE, b"hello", &ed25519[..63])
                .is_err()
        );
    }

    #[test]
    fn a_forged_ed25519_half_is_refused() {
        let alice = keys(1);
        let signature = alice.sign(PURPOSE, b"hello").unwrap();
        let HybridSignature::Ed25519MlDsa65 {
            ml_dsa_public,
            ml_dsa,
            ..
        } = signature;
        let forged = HybridSignature::Ed25519MlDsa65 {
            ed25519: SecretKey::from_bytes(&[9; 32]).sign(b"hello").to_bytes().to_vec(),
            ml_dsa_public,
            ml_dsa,
        };
        let error = verify(
            PURPOSE,
            b"hello",
            &alice.signer_id().ed25519,
            &forged,
            pinned_to(&[&alice]),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("Ed25519 half"), "{error:#}");
        assert!(is_bad_signature(&error));
    }

    /// Someone who broke Alice's Ed25519 key signs with it and an ML-DSA
    /// key of their own: a signature that verifies in itself, but not with
    /// Alice's pin.
    #[test]
    fn a_broken_ed25519_key_with_another_ml_dsa_key_is_refused() {
        let alice = keys(1);
        let forger = SigningKeys {
            ed25519: SecretKey::from_bytes(&[1; 32]),
            ml_dsa: keys(9).ml_dsa,
        };
        let signature = forger.sign(PURPOSE, b"hello").unwrap();
        let alice_id = alice.signer_id().ed25519;
        verify(PURPOSE, b"hello", &alice_id, &signature, pinned_to(&[&forger])).unwrap();
        let error = verify(PURPOSE, b"hello", &alice_id, &signature, pinned_to(&[&alice])).unwrap_err();
        assert!(format!("{error:#}").contains("isn't the signer's"), "{error:#}");
        assert!(is_bad_signature(&error));
    }

    #[test]
    fn halves_of_two_signatures_dont_combine() {
        let alice = keys(1);
        let first = alice.sign(PURPOSE, b"first").unwrap();
        let second = alice.sign(PURPOSE, b"second").unwrap();
        let (ed25519, _, _) = halves(&first);
        let (_, ml_dsa_public, ml_dsa) = halves(&second);
        let mixed = HybridSignature::Ed25519MlDsa65 {
            ed25519: ed25519.clone(),
            ml_dsa_public: ml_dsa_public.clone(),
            ml_dsa: ml_dsa.clone(),
        };
        let alice_id = alice.signer_id().ed25519;
        for message in [b"first".as_slice(), b"second"] {
            assert!(verify(PURPOSE, message, &alice_id, &mixed, pinned_to(&[&alice])).is_err());
        }
    }

    /// Bob signs his Ed25519 half and borrows Alice's ML-DSA half. Even
    /// with a pin that accepts Alice's key for him, the ML-DSA half was made
    /// over a message naming Alice.
    #[test]
    fn an_ml_dsa_half_cant_move_to_another_ed25519_key() {
        let alice = keys(1);
        let bob = keys(2);
        let alice_signature = alice.sign(PURPOSE, b"hello").unwrap();
        let (_, ml_dsa_public, ml_dsa) = halves(&alice_signature);
        let bob_id = bob.signer_id().ed25519;
        let as_if_bob = SignerId {
            ed25519: bob_id,
            ..alice.signer_id()
        };
        let framed = signed_message(PURPOSE, &as_if_bob, b"hello").unwrap();
        let moved = HybridSignature::Ed25519MlDsa65 {
            ed25519: bob.ed25519.sign(&framed).to_bytes().to_vec(),
            ml_dsa_public: ml_dsa_public.clone(),
            ml_dsa: ml_dsa.clone(),
        };
        let alice_hash = alice.signer_id().key_hash;
        let error = verify(PURPOSE, b"hello", &bob_id, &moved, |_, _| Ok(Some(alice_hash))).unwrap_err();
        assert!(format!("{error:#}").contains("ML-DSA half"), "{error:#}");
        assert!(is_bad_signature(&error));
    }

    #[test]
    fn a_signer_with_no_pin_is_refused() {
        let alice = keys(1);
        let signature = alice.sign(PURPOSE, b"hello").unwrap();
        let error = verify(
            PURPOSE,
            b"hello",
            &alice.signer_id().ed25519,
            &signature,
            |_, _| Ok(None),
        )
        .unwrap_err();
        assert!(error.downcast_ref::<NotPinned>().is_some(), "{error:#}");
        assert!(!is_bad_signature(&error));
    }

    #[test]
    fn a_failed_pin_lookup_is_neither_a_missing_pin_nor_a_bad_signature() {
        let alice = keys(1);
        let signature = alice.sign(PURPOSE, b"hello").unwrap();
        let error = verify(
            PURPOSE,
            b"hello",
            &alice.signer_id().ed25519,
            &signature,
            |_, _| anyhow::bail!("the store can't be read"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("can't be read"), "{error:#}");
        assert!(error.downcast_ref::<NotPinned>().is_none());
        assert!(!is_bad_signature(&error));
    }

    /// Lax Ed25519 checks accept the identity point as a key with a
    /// signature of R = identity, S = 0, for any message. A strict check
    /// refuses it, so a pinned ML-DSA half can't carry it.
    #[test]
    fn a_small_order_ed25519_key_is_refused() {
        let mut identity_point = [0u8; 32];
        identity_point[0] = 1;
        let weak = PublicKey::from_bytes(&identity_point).unwrap();
        let forger = keys(9);
        let as_weak = SignerId {
            ed25519: weak,
            ..forger.signer_id()
        };
        let framed = signed_message(PURPOSE, &as_weak, b"hello").unwrap();
        let mut ml_dsa = vec![0; ML_DSA_65_SIGNATURE_LEN];
        forger.ml_dsa.sign(&framed, &mut ml_dsa).unwrap();
        let trivial: Vec<u8> = [identity_point, [0; 32]].concat();
        let signature = HybridSignature::Ed25519MlDsa65 {
            ed25519: trivial,
            ml_dsa_public: forger.ml_dsa_public().to_vec(),
            ml_dsa,
        };
        let forger_hash = forger.signer_id().key_hash;
        let error = verify(PURPOSE, b"hello", &weak, &signature, |_, _| Ok(Some(forger_hash))).unwrap_err();
        assert!(format!("{error:#}").contains("Ed25519 half"), "{error:#}");
    }

    /// An Ed25519 signature whose S has the group order added still checks
    /// out under lax rules; every device must refuse it alike.
    #[test]
    fn a_non_canonical_ed25519_half_is_refused() {
        const GROUP_ORDER: [u8; 32] = [
            0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
        ];
        let alice = keys(1);
        let signature = alice.sign(PURPOSE, b"hello").unwrap();
        let HybridSignature::Ed25519MlDsa65 {
            mut ed25519,
            ml_dsa_public,
            ml_dsa,
        } = signature;
        let mut carry = 0u16;
        for (byte, order_byte) in ed25519[32..].iter_mut().zip(GROUP_ORDER) {
            let sum = u16::from(*byte) + u16::from(order_byte) + carry;
            *byte = sum as u8;
            carry = sum >> 8;
        }
        assert_eq!(carry, 0);
        let stretched = HybridSignature::Ed25519MlDsa65 {
            ed25519,
            ml_dsa_public,
            ml_dsa,
        };
        let alice_id = alice.signer_id().ed25519;
        assert!(verify(PURPOSE, b"hello", &alice_id, &stretched, pinned_to(&[&alice])).is_err());
    }

    #[test]
    fn halves_of_the_wrong_length_are_refused() {
        let alice = keys(1);
        let signature = alice.sign(PURPOSE, b"hello").unwrap();
        let (ed25519, ml_dsa_public, ml_dsa) = halves(&signature);
        let resized = |vector: &Vec<u8>, length: usize| {
            let mut resized = vector.clone();
            resized.resize(length, 0);
            resized
        };
        let broken = [
            (resized(ed25519, 63), ml_dsa_public.clone(), ml_dsa.clone()),
            (resized(ed25519, 65), ml_dsa_public.clone(), ml_dsa.clone()),
            (ed25519.clone(), resized(ml_dsa_public, 1951), ml_dsa.clone()),
            (ed25519.clone(), resized(ml_dsa_public, 1953), ml_dsa.clone()),
            (ed25519.clone(), ml_dsa_public.clone(), resized(ml_dsa, 3308)),
            (ed25519.clone(), ml_dsa_public.clone(), resized(ml_dsa, 3310)),
        ];
        for (ed25519, ml_dsa_public, ml_dsa) in broken {
            let broken = HybridSignature::Ed25519MlDsa65 {
                ed25519,
                ml_dsa_public,
                ml_dsa,
            };
            let pinned = |_: &PublicKey, _| Ok(Some(key_hash(halves(&broken).1)));
            let error = verify(PURPOSE, b"hello", &alice.signer_id().ed25519, &broken, pinned).unwrap_err();
            assert!(is_bad_signature(&error), "{error:#}");
        }
    }

    /// aws-lc also reads a public key wrapped in DER; only the raw 1,952
    /// bytes may count, so a key has one form and one hash.
    #[test]
    fn a_der_wrapped_ml_dsa_key_is_refused() {
        use aws_lc_rs::encoding::AsDer;
        let alice = keys(1);
        let signature = alice.sign(PURPOSE, b"hello").unwrap();
        let (ed25519, _, ml_dsa) = halves(&signature);
        let der = alice.ml_dsa.public_key().as_der().unwrap().as_ref().to_vec();
        assert_ne!(der.len(), ML_DSA_65_PUBLIC_KEY_LEN);
        let wrapped = HybridSignature::Ed25519MlDsa65 {
            ed25519: ed25519.clone(),
            ml_dsa_public: der.clone(),
            ml_dsa: ml_dsa.clone(),
        };
        let pinned = |_: &PublicKey, _| Ok(Some(key_hash(&der)));
        assert!(verify(PURPOSE, b"hello", &alice.signer_id().ed25519, &wrapped, pinned).is_err());
    }

    /// Fixed, random-looking bytes, so the test runs the same every time.
    fn noise(seed: u64, length: usize) -> Vec<u8> {
        let mut bytes = vec![0; length];
        blake3::Hasher::new()
            .update(&seed.to_le_bytes())
            .finalize_xof()
            .fill(&mut bytes);
        bytes
    }

    #[test]
    fn noise_never_decodes_verifies_or_panics() {
        let alice = keys(1);
        let alice_id = alice.signer_id().ed25519;
        for (seed, length) in [0, 1, 7, 64, 2000, 5331, 5400].into_iter().enumerate() {
            assert!(HybridSignature::from_bytes(&noise(seed as u64, length)).is_err());
        }
        for seed in 0..20 {
            let signature = HybridSignature::Ed25519MlDsa65 {
                ed25519: noise(3 * seed, ED25519_SIGNATURE_LEN),
                ml_dsa_public: noise(3 * seed + 1, ML_DSA_65_PUBLIC_KEY_LEN),
                ml_dsa: noise(3 * seed + 2, ML_DSA_65_SIGNATURE_LEN),
            };
            let pinned = |_: &PublicKey, _| Ok(Some(key_hash(halves(&signature).1)));
            assert!(verify(PURPOSE, b"hello", &alice_id, &signature, pinned).is_err());
        }
    }

    /// A member chooses their own ML-DSA key and gets its hash pinned, so
    /// any 1,952 bytes may reach aws-lc as a key: with a valid Ed25519 half
    /// in front, noise keys and signatures get as far as ML-DSA, and are
    /// refused there without a panic.
    #[test]
    fn noise_reaching_ml_dsa_is_refused_there() {
        let alice = keys(1);
        for seed in 0..20 {
            let ml_dsa_public = noise(100 + 2 * seed, ML_DSA_65_PUBLIC_KEY_LEN);
            let as_pinned = SignerId {
                key_hash: key_hash(&ml_dsa_public),
                ..alice.signer_id()
            };
            let framed = signed_message(PURPOSE, &as_pinned, b"hello").unwrap();
            let signature = HybridSignature::Ed25519MlDsa65 {
                ed25519: alice.ed25519.sign(&framed).to_bytes().to_vec(),
                ml_dsa_public,
                ml_dsa: noise(101 + 2 * seed, ML_DSA_65_SIGNATURE_LEN),
            };
            let pin = as_pinned.key_hash;
            let error = verify(PURPOSE, b"hello", &as_pinned.ed25519, &signature, |_, _| {
                Ok(Some(pin))
            })
            .unwrap_err();
            assert!(format!("{error:#}").contains("ML-DSA half"), "{error:#}");
        }
    }

    /// A signature made once and kept: every later version must still
    /// accept it, as it must every signature stored before it.
    #[test]
    fn a_stored_signature_keeps_verifying() {
        let stored = include_bytes!("signing/hybrid_signature_v1.bin");
        assert_eq!(stored.len(), 5331);
        let signature = HybridSignature::from_bytes(stored).unwrap();
        let signer = keys(5);
        assert_eq!(hex::encode(signer.signer_id().key_hash), STORED_SIGNER_KEY_HASH,);
        let signer_id = signer.signer_id().ed25519;
        verify(
            PURPOSE,
            STORED_MESSAGE,
            &signer_id,
            &signature,
            pinned_to(&[&signer]),
        )
        .unwrap();
        assert!(
            verify(
                Purpose::OtherTest,
                STORED_MESSAGE,
                &signer_id,
                &signature,
                pinned_to(&[&signer])
            )
            .is_err()
        );
    }

    /// The bytes both halves sign, written out by hand: after 0.1.8 every
    /// stored signature depends on them staying exactly this.
    #[test]
    fn the_signed_message_is_framed_exactly() {
        let signer = SignerId {
            ed25519: SecretKey::from_bytes(&[3; 32]).public(),
            scheme: Scheme::Ed25519MlDsa65,
            key_hash: [4; 32],
        };
        let expected = [
            &[28][..],
            SIGNATURE_LABEL.as_bytes(),
            &[1, 12],
            b"test purpose",
            signer.ed25519.as_bytes(),
            &[4; 32],
            &[5],
            b"hello",
        ]
        .concat();
        assert_eq!(signed_message(PURPOSE, &signer, b"hello").unwrap(), expected);
    }

    #[test]
    fn a_signature_has_one_exact_encoding() {
        let signature = keys(1).sign(PURPOSE, b"hello").unwrap();
        let bytes = signature.to_bytes().unwrap();
        let (ed25519, ml_dsa_public, ml_dsa) = halves(&signature);
        let expected = [
            &[0, 64][..],
            ed25519,
            &[0xa0, 0x0f],
            ml_dsa_public,
            &[0xed, 0x19],
            ml_dsa,
        ]
        .concat();
        assert_eq!(bytes, expected);
        assert_eq!(bytes.len(), 5331);
        assert_eq!(HybridSignature::from_bytes(&bytes).unwrap(), signature);

        let trailing = [bytes.as_slice(), &[0]].concat();
        assert!(HybridSignature::from_bytes(&trailing).is_err());
        let overlong_length = [&[0, 0xc0, 0x00][..], &bytes[2..]].concat();
        assert!(HybridSignature::from_bytes(&overlong_length).is_err());
        let unknown_scheme = [&[1][..], &bytes[1..]].concat();
        assert!(HybridSignature::from_bytes(&unknown_scheme).is_err());
    }

    #[test]
    fn a_signer_id_is_its_key_then_scheme_then_hash() {
        let alice = keys(1).signer_id();
        let bytes = alice.to_bytes();
        assert_eq!(bytes.len(), SIGNER_ID_LEN);
        assert_eq!(&bytes[..32], alice.ed25519.as_bytes());
        assert_eq!(bytes[32], 1);
        assert_eq!(&bytes[33..], &alice.key_hash);
        assert_eq!(SignerId::from_bytes(&bytes).unwrap(), alice);
    }

    #[test]
    fn a_signer_id_travels_as_its_65_bytes() {
        let alice = keys(1).signer_id();
        let encoded = postcard::to_stdvec(&alice).unwrap();
        assert_eq!(encoded, [&[65][..], &alice.to_bytes()].concat());
        assert_eq!(postcard::from_bytes::<SignerId>(&encoded).unwrap(), alice);
        let mut other_scheme = encoded;
        other_scheme[33] = 2;
        assert!(postcard::from_bytes::<SignerId>(&other_scheme).is_err());
    }

    #[test]
    fn a_signer_id_of_another_length_or_scheme_is_refused() {
        let bytes = keys(1).signer_id().to_bytes();
        assert!(SignerId::from_bytes(&bytes[..64]).is_err());
        assert!(SignerId::from_bytes(&[bytes.as_slice(), &[0]].concat()).is_err());
        for unknown in [0, 2, 255] {
            let mut other_scheme = bytes;
            other_scheme[32] = unknown;
            assert!(SignerId::from_bytes(&other_scheme).is_err());
        }
    }

    #[test]
    fn a_signer_id_verifies_only_its_own_signatures() {
        let (alice, bob) = (keys(1), keys(2));
        let signature = alice.sign(PURPOSE, b"hello").unwrap();
        alice.signer_id().verify(PURPOSE, b"hello", &signature).unwrap();
        assert!(bob.signer_id().verify(PURPOSE, b"hello", &signature).is_err());
        let other_pin = SignerId {
            key_hash: bob.signer_id().key_hash,
            ..alice.signer_id()
        };
        assert!(other_pin.verify(PURPOSE, b"hello", &signature).is_err());
    }

    /// Every label a signature, hash or key derivation uses appears once in
    /// the code, and none can be mistaken for the hybrid frame: an Ed25519
    /// signature made alone can then never pass as half of a hybrid one.
    #[test]
    fn every_label_is_used_once_and_none_starts_with_the_hybrid_frame() {
        let mut labels = Vec::new();
        collect_labels(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut labels,
        );
        assert!(labels.len() > 40, "found only {} labels", labels.len());
        let mut sorted = labels.clone();
        sorted.sort();
        let repeated: Vec<_> = sorted.windows(2).filter(|pair| pair[0] == pair[1]).collect();
        assert!(repeated.is_empty(), "labels used twice: {repeated:?}");
        let hybrid_like: Vec<_> = labels
            .iter()
            .filter(|label| label.starts_with("shyspace hybrid") && *label != SIGNATURE_LABEL)
            .collect();
        assert!(hybrid_like.is_empty(), "{hybrid_like:?}");
    }

    /// The `"shyspace …"` literals of every source file but the test-only
    /// ones (`src/tests/` and inline test modules, wherever they sit).
    fn collect_labels(dir: &std::path::Path, labels: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                if path.file_name() != Some(std::ffi::OsStr::new("tests")) {
                    collect_labels(&path, labels);
                }
                continue;
            }
            if path.extension() != Some(std::ffi::OsStr::new("rs")) {
                continue;
            }
            let source = std::fs::read_to_string(&path).unwrap();
            for piece in without_test_modules(&source).split("\"shyspace ").skip(1) {
                let end = piece.find('"').unwrap();
                labels.push(format!("shyspace {}", &piece[..end]));
            }
        }
    }

    const OPEN: char = '{';
    const CLOSE: char = '}';

    /// `source` without its inline `#[cfg(test)] mod … { … }` blocks.
    fn without_test_modules(source: &str) -> String {
        let mut shipped = String::new();
        let mut rest = source;
        while let Some(start) = rest.find("#[cfg(test)]\nmod ") {
            let (before, from_module) = rest.split_at(start);
            shipped.push_str(before);
            let header_end = from_module.find([OPEN, ';']).unwrap();
            if from_module.as_bytes()[header_end] == b';' {
                shipped.push_str(&from_module[..=header_end]);
                rest = &from_module[header_end + 1..];
                continue;
            }
            let mut depth = 0;
            let mut end = header_end;
            for (offset, character) in from_module[header_end..].char_indices() {
                match character {
                    OPEN => depth += 1,
                    CLOSE => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    end = header_end + offset;
                    break;
                }
            }
            assert!(end > header_end, "an unclosed test module");
            rest = &from_module[end + 1..];
        }
        shipped.push_str(rest);
        shipped
    }

    #[test]
    fn the_label_scan_skips_test_modules_but_not_what_follows_them() {
        let source = "\"shyspace a\"\n#[cfg(test)]\nmod tests {\n    fn x() { \"shyspace b\"; }\n}\n\"shyspace c\"\n#[cfg(test)]\nmod vectors;\n";
        let shipped = without_test_modules(source);
        assert!(shipped.contains("shyspace a") && shipped.contains("shyspace c"));
        assert!(!shipped.contains("shyspace b"));
    }
}
