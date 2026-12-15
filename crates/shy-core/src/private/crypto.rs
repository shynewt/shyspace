//! Encryption for private channels and DMs. Content is sealed under a
//! channel key and opens only in the op slot it was written for. Channel keys
//! reach members in grants: sealed once under a fresh key, which is wrapped
//! with HPKE to each recipient's sealing key, bound to the workspace, the
//! granter and the recipient. Sealing keys are X-Wing keys (ML-KEM-768 with
//! X25519), so a wrap stays secret unless both are broken.

use anyhow::{Context, Result, anyhow, ensure};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, Generate, KeyInit, Payload},
};
use iroh::PublicKey;
use openmls_rust_crypto::RustCrypto;
use openmls_traits::{
    crypto::OpenMlsCrypto,
    types::{HpkeAeadType, HpkeCiphertext, HpkeConfig, HpkeKdfType, HpkeKemType},
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub const CHANNEL_KEY_LEN: usize = 32;
pub type ChannelKey = [u8; CHANNEL_KEY_LEN];
pub type KeyHint = [u8; 8];
/// A fingerprint of a channel key, which owners publish to the channel so
/// nobody can hand out a different key under the same generation.
pub type Commitment = [u8; 32];
/// A sealing key's name: a hash of its public half, which a post-quantum
/// key makes too large to list in the clear.
pub type KeyName = [u8; 32];
/// The size of a wrap's KEM output: one X-Wing ciphertext.
pub const WRAP_KEM_OUTPUT_LEN: usize = x_wing::CIPHERTEXT_SIZE;

const CONTENT_KEY_CONTEXT: &str = "shyspace private content v1";
const HINT_KEY_CONTEXT: &str = "shyspace private hint v1";
const COMMITMENT_CONTEXT: &str = "shyspace channel key commitment v1";
const GRANT_INFO_DOMAIN: &str = "shyspace key grant v2";
const GRANT_KEYS_DOMAIN: &str = "shyspace key grant keys v1";
const PERSON_SECRETS_INFO_DOMAIN: &str = "shyspace person secrets v1";
const KEY_NAME_CONTEXT: &str = "shyspace sealing key name v1";
pub(crate) const HPKE: HpkeConfig = HpkeConfig(
    HpkeKemType::XWingKemDraft6,
    HpkeKdfType::HkdfSha256,
    HpkeAeadType::ChaCha20Poly1305,
);

/// The op a payload is sealed into: its workspace, author and sequence.
#[derive(Clone, Copy)]
pub struct Slot<'a> {
    pub workspace_id: &'a str,
    pub author: &'a PublicKey,
    pub seq: u64,
}

impl Slot<'_> {
    fn bytes(&self) -> Result<Vec<u8>> {
        Ok(postcard::to_stdvec(&(
            CONTENT_KEY_CONTEXT,
            self.workspace_id,
            self.author.as_bytes(),
            self.seq,
        ))?)
    }
}

/// Content only a channel's members can read. The hint tells members which
/// of their keys to try; it differs for every slot, so outsiders can't tell
/// which payloads belong to the same channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SealedPayload {
    pub hint: KeyHint,
    pub nonce: [u8; 24],
    pub ciphertext: Vec<u8>,
}

/// A channel key with the channel and generation it was made for. Content
/// and hints derive from all three, so a key handed out under another label
/// opens nothing.
#[derive(Clone, Copy)]
pub struct LabeledKey<'a> {
    pub key: &'a ChannelKey,
    pub channel: &'a str,
    pub generation: u64,
}

impl LabeledKey<'_> {
    fn derive(&self, context: &str) -> Result<[u8; 32]> {
        let mut hasher = blake3::Hasher::new_derive_key(context);
        hasher.update(self.key);
        hasher.update(&postcard::to_stdvec(&(self.channel, self.generation))?);
        Ok(*hasher.finalize().as_bytes())
    }
}

pub fn new_channel_key() -> ChannelKey {
    rand::random()
}

pub fn commitment(key: &ChannelKey) -> Commitment {
    blake3::derive_key(COMMITMENT_CONTEXT, key)
}

pub fn key_hint(key: LabeledKey<'_>, slot: Slot<'_>) -> Result<KeyHint> {
    let hint_key = key.derive(HINT_KEY_CONTEXT)?;
    let hash = blake3::keyed_hash(&hint_key, &slot.bytes()?);
    let mut hint = KeyHint::default();
    let length = hint.len();
    hint.copy_from_slice(&hash.as_bytes()[..length]);
    Ok(hint)
}

pub fn seal(key: LabeledKey<'_>, slot: Slot<'_>, plaintext: &[u8]) -> Result<SealedPayload> {
    let content_key = key.derive(CONTENT_KEY_CONTEXT)?;
    let nonce = XNonce::generate();
    let ciphertext = XChaCha20Poly1305::new(&content_key.into())
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad: &slot.bytes()?,
            },
        )
        .map_err(|_| anyhow!("encryption failed"))?;
    Ok(SealedPayload {
        hint: key_hint(key, slot)?,
        nonce: nonce.into(),
        ciphertext,
    })
}

/// Fails for the wrong key or label, or a payload copied from another slot.
pub fn open(key: LabeledKey<'_>, slot: Slot<'_>, payload: &SealedPayload) -> Result<Vec<u8>> {
    let content_key = key.derive(CONTENT_KEY_CONTEXT)?;
    XChaCha20Poly1305::new(&content_key.into())
        .decrypt(
            &payload.nonce.into(),
            Payload {
                msg: &payload.ciphertext,
                aad: &slot.bytes()?,
            },
        )
        .map_err(|_| anyhow!("sealed payload doesn't open with this key here"))
}

/// A member's key for receiving channel keys. Separate from their identity
/// and MLS keys, so no key does two jobs.
pub struct SealingKeyPair {
    pub secret: Zeroizing<Vec<u8>>,
    pub public: Vec<u8>,
}

pub fn new_sealing_key_pair() -> Result<SealingKeyPair> {
    let seed = Zeroizing::new(rand::random::<[u8; 32]>());
    let pair = RustCrypto::default()
        .derive_hpke_keypair(HPKE, seed.as_slice())
        .map_err(|error| anyhow!("making a sealing key: {error:?}"))?;
    Ok(SealingKeyPair {
        secret: Zeroizing::new(pair.private.to_vec()),
        public: pair.public,
    })
}

/// Whether `public` parses as an X-Wing key, its ML-KEM half checked as
/// FIPS 203 requires: sealing to any key that passes succeeds.
pub fn is_valid_sealing_public_key(public: &[u8]) -> bool {
    x_wing::EncapsulationKey::try_from(public).is_ok()
}

pub fn sealing_key_name(public: &[u8]) -> KeyName {
    blake3::derive_key(KEY_NAME_CONTEXT, public)
}

/// A grant's key wrapped for one recipient.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Wrap {
    pub kem_output: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

/// Who hands out a wrap, in which workspace.
#[derive(Clone, Copy)]
pub struct Granting<'a> {
    pub workspace_id: &'a str,
    pub granter: &'a PublicKey,
}

impl Granting<'_> {
    fn info(&self, recipient_public: &[u8]) -> Result<Vec<u8>> {
        Ok(postcard::to_stdvec(&(
            GRANT_INFO_DOMAIN,
            self.workspace_id,
            self.granter.as_bytes(),
            recipient_public,
        ))?)
    }

    fn keys_aad(&self) -> Result<Vec<u8>> {
        Ok(postcard::to_stdvec(&(
            GRANT_KEYS_DOMAIN,
            self.workspace_id,
            self.granter.as_bytes(),
        ))?)
    }
}

/// Channel keys sealed once, with the key that opens them wrapped for each
/// recipient, so a grant grows by one wrap per person, not per key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SealedGrant {
    pub nonce: [u8; 24],
    pub ciphertext: Vec<u8>,
    pub wraps: Vec<Wrap>,
}

/// Seals `plaintext` under a fresh key and wraps that key for each of the
/// `recipients`' sealing keys.
pub fn seal_grant(granting: Granting<'_>, recipients: &[Vec<u8>], plaintext: &[u8]) -> Result<SealedGrant> {
    let grant_key = Zeroizing::new(rand::random::<[u8; 32]>());
    let nonce = XNonce::generate();
    let ciphertext = XChaCha20Poly1305::new(&(*grant_key).into())
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad: &granting.keys_aad()?,
            },
        )
        .map_err(|_| anyhow!("sealing a key grant failed"))?;
    let wraps = recipients
        .iter()
        .map(|public| wrap_key(granting, public, grant_key.as_slice()))
        .collect::<Result<_>>()?;
    Ok(SealedGrant {
        nonce: nonce.into(),
        ciphertext,
        wraps,
    })
}

/// The grant's sealed plaintext, or `None` when no wrap in it opens with
/// one of `own` keys: devices try every grant, so that is normal. A wrap
/// that opens to a key the plaintext doesn't open with is an error.
pub fn open_grant(
    granting: Granting<'_>,
    own: &[SealingKeyPair],
    grant: &SealedGrant,
) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let Some(grant_key) = grant
        .wraps
        .iter()
        .find_map(|wrap| own.iter().find_map(|pair| unwrap_key(granting, pair, wrap).ok()))
    else {
        return Ok(None);
    };
    let grant_key: Zeroizing<[u8; 32]> = Zeroizing::new(
        grant_key
            .as_slice()
            .try_into()
            .context("the key wrapped in a grant has the wrong length")?,
    );
    let plaintext = XChaCha20Poly1305::new(&(*grant_key).into())
        .decrypt(
            &grant.nonce.into(),
            Payload {
                msg: &grant.ciphertext,
                aad: &granting.keys_aad()?,
            },
        )
        .map_err(|_| anyhow!("a grant's keys don't open with the key wrapped in it"))?;
    Ok(Some(Zeroizing::new(plaintext)))
}

fn wrap_key(granting: Granting<'_>, recipient_public: &[u8], grant_key: &[u8]) -> Result<Wrap> {
    hpke_seal(&granting.info(recipient_public)?, recipient_public, grant_key)
        .context("wrapping a grant's key")
}

/// Fails when the wrap is for someone else, or was made by another granter
/// or in another workspace.
fn unwrap_key(granting: Granting<'_>, own: &SealingKeyPair, wrap: &Wrap) -> Result<Zeroizing<Vec<u8>>> {
    hpke_open(&granting.info(&own.public)?, own, wrap).context("unwrapping a grant's key")
}

/// One of a person's devices handing that person's secrets to a sibling,
/// in one workspace.
#[derive(Clone, Copy)]
pub struct Handing<'a> {
    pub workspace_id: &'a str,
    pub writer: &'a PublicKey,
    pub person: &'a PublicKey,
}

impl Handing<'_> {
    fn info(&self, receiver_key: &[u8]) -> Result<Vec<u8>> {
        Ok(postcard::to_stdvec(&(
            PERSON_SECRETS_INFO_DOMAIN,
            self.workspace_id,
            self.writer.as_bytes(),
            receiver_key,
            self.person.as_bytes(),
        ))?)
    }
}

/// Seals a person's secrets to a sibling's device-only key. The wrap opens
/// only for that key, from that writer, for that person, in that workspace.
pub fn seal_person_secrets(handing: Handing<'_>, receiver_key: &[u8], plaintext: &[u8]) -> Result<Wrap> {
    hpke_seal(&handing.info(receiver_key)?, receiver_key, plaintext).context("handing a person's secrets")
}

pub fn open_person_secrets(
    handing: Handing<'_>,
    own: &SealingKeyPair,
    wrap: &Wrap,
) -> Result<Zeroizing<Vec<u8>>> {
    hpke_open(&handing.info(&own.public)?, own, wrap).context("opening a person's secrets")
}

/// Whether `secret` is the secret half of the sealing key `public`: a probe
/// sealed to `public` opens with it.
pub fn is_key_pair(public: &[u8], secret: &[u8]) -> bool {
    const PROBE_INFO: &[u8] = b"shyspace key pair probe v1";
    let Ok(probe) = hpke_seal(PROBE_INFO, public, b"probe") else {
        return false;
    };
    let pair = SealingKeyPair {
        secret: Zeroizing::new(secret.to_vec()),
        public: public.to_vec(),
    };
    hpke_open(PROBE_INFO, &pair, &probe).is_ok_and(|opened| opened.as_slice() == b"probe")
}

pub(crate) fn hpke_seal(info: &[u8], recipient_public: &[u8], plaintext: &[u8]) -> Result<Wrap> {
    ensure!(
        is_valid_sealing_public_key(recipient_public),
        "malformed sealing key"
    );
    let sealed = RustCrypto::default()
        .hpke_seal(HPKE, recipient_public, info, &[], plaintext)
        .map_err(|error| anyhow!("sealing with HPKE: {error:?}"))?;
    Ok(Wrap {
        kem_output: sealed.kem_output.as_slice().to_vec(),
        ciphertext: sealed.ciphertext.as_slice().to_vec(),
    })
}

pub(crate) fn hpke_open(info: &[u8], own: &SealingKeyPair, wrap: &Wrap) -> Result<Zeroizing<Vec<u8>>> {
    let ciphertext = HpkeCiphertext {
        kem_output: wrap.kem_output.clone().into(),
        ciphertext: wrap.ciphertext.clone().into(),
    };
    RustCrypto::default()
        .hpke_open(HPKE, &ciphertext, &own.secret, info, &[])
        .map(Zeroizing::new)
        .map_err(|_| anyhow!("wrap isn't for this key"))
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    /// A person's secrets open only for the device-only key, writer, person
    /// and workspace they were sealed for.
    #[test]
    fn person_secrets_open_only_where_they_were_sealed_for() {
        let [writer, person, other] = [0, 1, 2].map(|_| SecretKey::generate().public());
        let receiver = new_sealing_key_pair().unwrap();
        let elsewhere = new_sealing_key_pair().unwrap();
        let handing = Handing {
            workspace_id: "w1",
            writer: &writer,
            person: &person,
        };
        let wrap = seal_person_secrets(handing, &receiver.public, b"secrets").unwrap();
        assert_eq!(
            open_person_secrets(handing, &receiver, &wrap).unwrap().as_slice(),
            b"secrets"
        );
        let moved = [
            Handing {
                workspace_id: "w2",
                ..handing
            },
            Handing {
                writer: &other,
                ..handing
            },
            Handing {
                person: &other,
                ..handing
            },
        ];
        for handing in moved {
            assert!(open_person_secrets(handing, &receiver, &wrap).is_err());
        }
        assert!(open_person_secrets(handing, &elsewhere, &wrap).is_err());
        // A channel key grant's label never opens it either.
        let granting = Granting {
            workspace_id: "w1",
            granter: &writer,
        };
        assert!(unwrap_key(granting, &receiver, &wrap).is_err());
    }

    /// Only a well-formed X-Wing key is a sealing key: a classical X25519
    /// key, a cut one, or one whose ML-KEM half is out of range is refused.
    #[test]
    fn only_a_well_formed_x_wing_key_is_a_sealing_key() {
        let pair = new_sealing_key_pair().unwrap();
        assert_eq!((pair.public.len(), pair.secret.len()), (1216, 32));
        assert!(is_valid_sealing_public_key(&pair.public));
        let classical = RustCrypto::default()
            .derive_hpke_keypair(CLASSICAL_HPKE, &[7; 32])
            .unwrap()
            .public;
        let out_of_range = vec![0xff; pair.public.len()];
        let cut = pair.public[..pair.public.len() - 1].to_vec();
        for malformed in [classical, out_of_range, cut] {
            assert!(!is_valid_sealing_public_key(&malformed));
        }
    }

    const CLASSICAL_HPKE: HpkeConfig = HpkeConfig(
        HpkeKemType::DhKem25519,
        HpkeKdfType::HkdfSha256,
        HpkeAeadType::ChaCha20Poly1305,
    );

    /// A wrap sealed with X25519 alone to a key's X25519 half, which a
    /// quantum computer could open or forge, opens nothing.
    #[test]
    fn a_wrap_sealed_to_only_the_classical_half_of_a_key_opens_nothing() {
        let granter = SecretKey::generate().public();
        let granting = Granting {
            workspace_id: "w",
            granter: &granter,
        };
        let bob = new_sealing_key_pair().unwrap();
        let classical_half = &bob.public[bob.public.len() - 32..];
        let sealed = RustCrypto::default()
            .hpke_seal(
                CLASSICAL_HPKE,
                classical_half,
                &granting.info(&bob.public).unwrap(),
                &[],
                &[9; 32],
            )
            .unwrap();
        let mut grant = seal_grant(granting, std::slice::from_ref(&bob.public), b"keys").unwrap();
        grant.wraps = vec![Wrap {
            kem_output: sealed.kem_output.as_slice().to_vec(),
            ciphertext: sealed.ciphertext.as_slice().to_vec(),
        }];

        assert!(unwrap_key(granting, &bob, &grant.wraps[0]).is_err());
        assert!(open_grant(granting, &[bob], &grant).unwrap().is_none());
    }

    #[test]
    fn a_key_pair_check_tells_halves_apart() {
        let pair = new_sealing_key_pair().unwrap();
        let other = new_sealing_key_pair().unwrap();
        assert!(is_key_pair(&pair.public, &pair.secret));
        assert!(!is_key_pair(&pair.public, &other.secret));
        assert!(!is_key_pair(&pair.public, &[]));
        assert!(!is_key_pair(&[1; 32], &pair.secret));
    }

    fn labeled(key: &ChannelKey) -> LabeledKey<'_> {
        LabeledKey {
            key,
            channel: "p:channel",
            generation: 1,
        }
    }

    #[test]
    fn a_payload_opens_only_with_its_key_in_its_slot() {
        let author = SecretKey::generate().public();
        let slot = Slot {
            workspace_id: "w",
            author: &author,
            seq: 7,
        };
        let key = new_channel_key();
        let sealed = seal(labeled(&key), slot, b"secret").unwrap();
        assert_eq!(open(labeled(&key), slot, &sealed).unwrap(), b"secret");
        assert_eq!(sealed.hint, key_hint(labeled(&key), slot).unwrap());

        assert!(open(labeled(&new_channel_key()), slot, &sealed).is_err());
        let other_author = SecretKey::generate().public();
        for copied_to in [
            Slot { seq: 8, ..slot },
            Slot {
                author: &other_author,
                ..slot
            },
            Slot {
                workspace_id: "other",
                ..slot
            },
        ] {
            assert!(open(labeled(&key), copied_to, &sealed).is_err());
        }
    }

    #[test]
    fn a_key_under_another_label_opens_nothing() {
        let author = SecretKey::generate().public();
        let slot = Slot {
            workspace_id: "w",
            author: &author,
            seq: 7,
        };
        let key = new_channel_key();
        let sealed = seal(labeled(&key), slot, b"secret").unwrap();
        for relabeled in [
            LabeledKey {
                channel: "dm:other",
                ..labeled(&key)
            },
            LabeledKey {
                generation: 2,
                ..labeled(&key)
            },
        ] {
            assert!(open(relabeled, slot, &sealed).is_err());
            assert_ne!(key_hint(relabeled, slot).unwrap(), sealed.hint);
        }
    }

    #[test]
    fn hints_differ_per_slot_so_payloads_cannot_be_grouped() {
        let author = SecretKey::generate().public();
        let key = new_channel_key();
        let hint = |seq| {
            key_hint(
                labeled(&key),
                Slot {
                    workspace_id: "w",
                    author: &author,
                    seq,
                },
            )
            .unwrap()
        };
        assert_ne!(hint(1), hint(2));
    }

    #[test]
    fn a_grant_opens_only_for_its_recipients_from_its_granter() {
        let granter = SecretKey::generate().public();
        let granting = Granting {
            workspace_id: "w",
            granter: &granter,
        };
        let [bob, carol, dave] = [0, 1, 2].map(|_| new_sealing_key_pair().unwrap());
        let grant = seal_grant(granting, &[bob.public.clone(), carol.public.clone()], b"keys").unwrap();
        assert_eq!(grant.wraps.len(), 2);
        for recipient in [bob, carol] {
            let opened = open_grant(granting, &[recipient], &grant).unwrap().unwrap();
            assert_eq!(opened.as_slice(), b"keys");
        }
        assert!(open_grant(granting, &[dave], &grant).unwrap().is_none());

        let bob = new_sealing_key_pair().unwrap();
        let grant = seal_grant(granting, std::slice::from_ref(&bob.public), b"keys").unwrap();
        let mallory = SecretKey::generate().public();
        let copied_by_mallory = Granting {
            granter: &mallory,
            ..granting
        };
        let other_workspace = Granting {
            workspace_id: "other",
            ..granting
        };
        for elsewhere in [copied_by_mallory, other_workspace] {
            assert!(
                open_grant(elsewhere, std::slice::from_ref(&bob), &grant)
                    .unwrap()
                    .is_none()
            );
        }
    }

    /// Keys sealed in one grant don't open with the key wrapped in another,
    /// even from the same granter to the same recipient.
    #[test]
    fn a_grants_keys_open_only_with_its_own_wrapped_key() {
        let granter = SecretKey::generate().public();
        let granting = Granting {
            workspace_id: "w",
            granter: &granter,
        };
        let bob = new_sealing_key_pair().unwrap();
        let first = seal_grant(granting, std::slice::from_ref(&bob.public), b"first").unwrap();
        let second = seal_grant(granting, std::slice::from_ref(&bob.public), b"second").unwrap();
        let mixed = SealedGrant {
            wraps: second.wraps,
            ..first
        };

        assert!(open_grant(granting, &[bob], &mixed).is_err());
    }

    #[test]
    fn malformed_sealing_keys_are_refused() {
        let granter = SecretKey::generate().public();
        let granting = Granting {
            workspace_id: "w",
            granter: &granter,
        };
        let out_of_range = vec![0xff; 1216];
        for malformed in [vec![1, 2, 3], out_of_range] {
            assert!(seal_grant(granting, &[malformed], b"keys").is_err());
        }
    }
}
