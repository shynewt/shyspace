use anyhow::{Context, Result, anyhow, ensure};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, Generate, KeyInit, Payload},
};
use iroh::{PublicKey, Signature};
use serde::{Deserialize, Serialize};

use crate::{
    ops::{Envelope, MAX_STORED_NUMBER, Op, OpBody, SignatureKind, VerifiedOp},
    signing::{self, ED25519_SIGNATURE_LEN, HybridSignature, Purpose, Scheme, SigningKeys},
};

pub const EPOCH_KEY_LEN: usize = 32;
pub type EpochKey = [u8; EPOCH_KEY_LEN];

#[derive(Serialize, Deserialize)]
struct SignedBody {
    body: Vec<u8>,
    signature: OpSignature,
}

/// A hybrid signature also numbers the op among its author's hybrid ops,
/// and signs that number.
#[derive(Serialize, Deserialize)]
enum OpSignature {
    Ed25519(Vec<u8>),
    Hybrid { number: u64, signature: HybridSignature },
}

/// The format first, then who wrote the op, where in their log and in
/// which epoch: what the encryption binds, and both signatures cover.
pub(crate) fn header_bytes(format: u32, author: &PublicKey, seq: u64, epoch: u64) -> Vec<u8> {
    let mut header = Vec::with_capacity(52);
    header.extend_from_slice(&format.to_be_bytes());
    header.extend_from_slice(author.as_bytes());
    header.extend_from_slice(&seq.to_be_bytes());
    header.extend_from_slice(&epoch.to_be_bytes());
    header
}

/// The format ops are sealed in, first in an envelope's clear header so
/// any version can read it. Raised whenever how ops are encrypted, signed
/// or encoded changes. An envelope in a newer format is only a hint, since
/// nothing in it can be checked; one in a format older than this version
/// reads is refused, and so is a store holding them. A new kind of op
/// doesn't raise it: see "New kinds of op" in docs/decisions.md.
pub const OP_FORMAT: u32 = 3;

/// The oldest op format this version reads: 0.1.8's, for good, as stores
/// and the bucket keep ops for years. Older ones, and stores holding them,
/// are refused, never converted.
pub(crate) const OLDEST_OP_FORMAT: u32 = 3;

/// An envelope whose clear header names a newer format than this version's.
/// Nothing in it can be checked, so anyone holding the bucket's keys could
/// write one: it is only a hint that a teammate updated. It waits, bounded
/// like any parked op, but never takes its author's place in the log and
/// never counts toward a fork.
#[derive(Debug)]
pub struct NewerFormat;

impl std::fmt::Display for NewerFormat {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a teammate uses a newer version of shyspace; update to see all their changes")
    }
}

impl std::error::Error for NewerFormat {}

#[cfg(test)]
thread_local! {
    /// How many envelopes this thread has decrypted, to show which never are.
    pub(crate) static OPENED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A validly signed op in a format this version reads that never applies:
/// junk its author signed, a kind of op a newer version added, or one
/// signed the other way than its kind needs. All three are kept alike, so a
/// version that knows a kind and one from before it agree on the author's
/// log.
#[derive(Debug)]
pub struct Unreadable {
    /// Its hybrid number, if it is hybrid: its author never uses it again.
    /// One the store can't hold is kept as the nearest it can.
    pub hybrid_number: Option<u64>,
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a signed op this version of shyspace never applies")
    }
}

impl std::error::Error for Unreadable {}

/// Sign-then-encrypt. Both cover the clear header, so an envelope can't be
/// replayed under another format, author, sequence or epoch.
/// `hybrid_number` is the op's number among its author's hybrid ops, or
/// `None` to sign it with Ed25519 alone.
pub fn seal(
    keys: &SigningKeys,
    epoch_key: &EpochKey,
    epoch: u64,
    seq: u64,
    hybrid_number: Option<u64>,
    body: &OpBody,
) -> Result<Envelope> {
    seal_bytes(
        keys,
        epoch_key,
        epoch,
        seq,
        hybrid_number,
        postcard::to_stdvec(body)?,
    )
}

pub(crate) fn seal_bytes(
    keys: &SigningKeys,
    epoch_key: &EpochKey,
    epoch: u64,
    seq: u64,
    hybrid_number: Option<u64>,
    body_bytes: Vec<u8>,
) -> Result<Envelope> {
    let author = keys.public();
    let header = header_bytes(OP_FORMAT, &author, seq, epoch);
    let signed_message = signed_message(&header, hybrid_number, &body_bytes);
    let signature = match hybrid_number {
        None => OpSignature::Ed25519(keys.sign_ed25519_alone(&signed_message).to_bytes().to_vec()),
        Some(number) => OpSignature::Hybrid {
            number,
            signature: keys.sign(Purpose::Op, &signed_message)?,
        },
    };
    let plaintext = postcard::to_stdvec(&SignedBody {
        body: body_bytes,
        signature,
    })?;

    let nonce = XNonce::generate();
    let ciphertext = XChaCha20Poly1305::new(epoch_key.into())
        .encrypt(
            &nonce,
            Payload {
                msg: &plaintext,
                aad: &header,
            },
        )
        .map_err(|_| anyhow!("encryption failed"))?;
    Ok(Envelope {
        format: OP_FORMAT,
        author,
        seq,
        epoch,
        nonce: nonce.into(),
        ciphertext,
    })
}

/// What an op's signature covers: its header, its hybrid number if it has
/// one, then its body.
fn signed_message(header: &[u8], hybrid_number: Option<u64>, body: &[u8]) -> Vec<u8> {
    let mut message = header.to_vec();
    if let Some(number) = hybrid_number {
        message.extend_from_slice(&number.to_be_bytes());
    }
    message.extend_from_slice(body);
    message
}

/// Opens an op, arriving or from our own log: only its exact encoding
/// counts. `pinned` gives the key hash pinned for a member in a scheme; a
/// hybrid signature must be made with that key, and with none pinned yet it
/// fails with [`signing::NotPinned`], so the op can wait for it.
pub fn open(
    envelope: &Envelope,
    epoch_key: &EpochKey,
    pinned: impl Fn(&PublicKey, Scheme) -> Result<Option<[u8; 32]>>,
) -> Result<VerifiedOp> {
    let signed = open_signed(envelope, epoch_key, pinned, Encoding::Exact)?;
    // Kept as hybrid, under a number the store holds that can never be
    // the next one.
    if let Some(number) = signed
        .hybrid_number
        .filter(|number| !(1..=MAX_STORED_NUMBER).contains(number))
    {
        return Err(anyhow::Error::new(Unreadable {
            hybrid_number: Some(number.min(MAX_STORED_NUMBER)),
        }));
    }
    // An Ed25519 signature alone on a hybrid kind is what someone who can
    // forge Ed25519 would make, and a hybrid one on a frequent kind could
    // stand in for what another op at its place says.
    let body = parse_body(&signed.body)
        .filter(|body| is_signed_as_its_kind_needs(&body.op, signed.hybrid_number))
        .ok_or(Unreadable {
            hybrid_number: signed.hybrid_number,
        })?;
    Ok(VerifiedOp {
        author: envelope.author,
        seq: envelope.seq,
        epoch: envelope.epoch,
        hybrid_number: signed.hybrid_number,
        body,
    })
}

/// What an op's author signed, beside its header's author and seq: two
/// versions are the same op exactly when these are equal. Never the
/// signature's bytes, which differ each time the same thing is signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedContent {
    /// The header holds the epoch, so another epoch is another version.
    pub epoch: u64,
    pub hybrid_number: Option<u64>,
    /// Unparsed, so ops of kinds a newer version added compare too.
    pub body: Vec<u8>,
}

impl SignedContent {
    pub fn signature_kind(&self) -> SignatureKind {
        SignatureKind::of(self.hybrid_number)
    }
}

/// What `envelope`'s author signed. Padding doesn't change it, and nor
/// does whether this version can read it: one signed the other way than
/// its kind needs compares as one of a kind no version knows.
pub fn signed_content(
    envelope: &Envelope,
    epoch_key: &EpochKey,
    pinned: impl Fn(&PublicKey, Scheme) -> Result<Option<[u8; 32]>>,
) -> Result<SignedContent> {
    let signed = open_signed(envelope, epoch_key, pinned, Encoding::Any)?;
    Ok(SignedContent {
        epoch: envelope.epoch,
        hybrid_number: signed.hybrid_number,
        body: signed.body,
    })
}

fn parse_body(body_bytes: &[u8]) -> Option<OpBody> {
    match postcard::take_from_bytes::<OpBody>(body_bytes) {
        // A clock starts at 1; only junk has none.
        Ok((body, [])) if body.lamport != 0 => Some(body),
        _ => None,
    }
}

/// Sealed ops and deletes take either kind here: the private op inside, or
/// whose item goes, decides when they apply.
fn is_signed_as_its_kind_needs(op: &Op, hybrid_number: Option<u64>) -> bool {
    op.signature_kind()
        .is_none_or(|required| required == SignatureKind::of(hybrid_number))
}

enum Encoding {
    /// Only the exact encoding of what the author signed. The encryption
    /// isn't signed, so otherwise anyone with the epoch key could pad an op
    /// past its size limit to get it refused.
    Exact,
    Any,
}

struct Signed {
    body: Vec<u8>,
    hybrid_number: Option<u64>,
}

/// Decrypts `envelope` and checks its signature, returning what was
/// signed. Its format is read first, before anything is checked.
fn open_signed(
    envelope: &Envelope,
    epoch_key: &EpochKey,
    pinned: impl Fn(&PublicKey, Scheme) -> Result<Option<[u8; 32]>>,
    encoding: Encoding,
) -> Result<Signed> {
    if envelope.format > OP_FORMAT {
        return Err(anyhow::Error::new(NewerFormat));
    }
    ensure!(
        envelope.format >= OLDEST_OP_FORMAT,
        "an op in format {}, older than any this version reads",
        envelope.format
    );
    let header = header_bytes(envelope.format, &envelope.author, envelope.seq, envelope.epoch);
    #[cfg(test)]
    OPENED.with(|opened| opened.set(opened.get() + 1));
    let plaintext = XChaCha20Poly1305::new(epoch_key.into())
        .decrypt(
            &envelope.nonce.into(),
            Payload {
                msg: &envelope.ciphertext,
                aad: &header,
            },
        )
        .map_err(|_| anyhow!("decryption failed for {}:{}", envelope.author, envelope.seq))?;
    let signed: SignedBody = postcard::from_bytes(&plaintext)?;
    if matches!(encoding, Encoding::Exact) {
        ensure!(
            postcard::to_stdvec(&signed)? == plaintext,
            "padded op from {}:{}",
            envelope.author,
            envelope.seq
        );
    }
    match signed.signature {
        OpSignature::Ed25519(signature) => {
            let signature: [u8; ED25519_SIGNATURE_LEN] =
                signature.as_slice().try_into().context("malformed signature")?;
            envelope
                .author
                .verify(
                    &signed_message(&header, None, &signed.body),
                    &Signature::from_bytes(&signature),
                )
                .context("bad signature")?;
            Ok(Signed {
                body: signed.body,
                hybrid_number: None,
            })
        }
        OpSignature::Hybrid { number, signature } => {
            signing::verify(
                Purpose::Op,
                &signed_message(&header, Some(number), &signed.body),
                &envelope.author,
                &signature,
                pinned,
            )?;
            Ok(Signed {
                body: signed.body,
                hybrid_number: Some(number),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;
    use crate::{
        private::crypto::SealedPayload,
        signing::{BadSignature, NotPinned, SignerId},
    };

    const KEY: EpochKey = [7; 32];

    fn keys(byte: u8) -> SigningKeys {
        SigningKeys::derive(&SecretKey::from_bytes(&[byte; 32])).unwrap()
    }

    fn pinned_to(signers: &[SignerId]) -> impl Fn(&PublicKey, Scheme) -> Result<Option<[u8; 32]>> + '_ {
        |member, scheme| {
            Ok(signers
                .iter()
                .find(|signer| signer.ed25519 == *member && signer.scheme == scheme)
                .map(|signer| signer.key_hash))
        }
    }

    fn body(op: Op) -> OpBody {
        OpBody {
            lamport: 1,
            timestamp_ms: 0,
            op,
        }
    }

    fn profile() -> Op {
        Op::Profile {
            name: "Ada".into(),
            is_bot: false,
        }
    }

    fn message() -> Op {
        Op::Message {
            id: "a message".into(),
            channel: "general".into(),
            text: "hello".into(),
            reply_to: None,
        }
    }

    fn sealed() -> Op {
        Op::Sealed {
            payload: SealedPayload {
                hint: [1; 8],
                nonce: [2; 24],
                ciphertext: vec![3; 40],
            },
        }
    }

    /// `envelope` opened with [`KEY`], changed by `change`, and encrypted
    /// again, as anyone holding the epoch key could.
    fn encrypted_again(envelope: &Envelope, change: impl FnOnce(&mut SignedBody)) -> Envelope {
        let header = header_bytes(envelope.format, &envelope.author, envelope.seq, envelope.epoch);
        let cipher = XChaCha20Poly1305::new((&KEY).into());
        let plaintext = cipher
            .decrypt(
                &envelope.nonce.into(),
                Payload {
                    msg: &envelope.ciphertext,
                    aad: &header,
                },
            )
            .unwrap();
        let mut signed: SignedBody = postcard::from_bytes(&plaintext).unwrap();
        change(&mut signed);
        let plaintext = postcard::to_stdvec(&signed).unwrap();
        let ciphertext = cipher
            .encrypt(
                &envelope.nonce.into(),
                Payload {
                    msg: &plaintext,
                    aad: &header,
                },
            )
            .unwrap();
        Envelope {
            ciphertext,
            ..envelope.clone()
        }
    }

    #[test]
    fn a_frequent_op_round_trips_signed_with_ed25519_alone() {
        let ada = keys(1);
        let envelope = seal(&ada, &KEY, 3, 1, None, &body(message())).unwrap();

        let opened = open(&envelope, &KEY, pinned_to(&[])).unwrap();

        assert_eq!(envelope.format, OP_FORMAT);
        assert_eq!(opened.author, ada.public());
        assert_eq!(opened.hybrid_number, None);
        assert_eq!(opened.body.op, message());
    }

    #[test]
    fn a_hybrid_op_round_trips_with_its_number() {
        let ada = keys(1);
        let envelope = seal(&ada, &KEY, 3, 1, Some(4), &body(profile())).unwrap();

        let opened = open(&envelope, &KEY, pinned_to(&[ada.signer_id()])).unwrap();

        assert_eq!(opened.author, ada.public());
        assert_eq!(opened.hybrid_number, Some(4));
        assert_eq!(opened.body.op, profile());
    }

    /// The pin decides whose ML-DSA key counts: a hybrid op waits while its
    /// author has none, and is refused when made with another key.
    #[test]
    fn a_hybrid_op_needs_its_authors_pinned_key() {
        let ada = keys(1);
        let forged = SigningKeys::forged(&SecretKey::from_bytes(&[1; 32]), &SecretKey::from_bytes(&[2; 32]));
        let real = seal(&ada, &KEY, 3, 1, Some(1), &body(profile())).unwrap();
        let by_forger = seal(&forged, &KEY, 3, 1, Some(1), &body(profile())).unwrap();

        let unpinned = open(&real, &KEY, pinned_to(&[])).unwrap_err();
        let not_the_pin = open(&by_forger, &KEY, pinned_to(&[ada.signer_id()])).unwrap_err();

        assert!(unpinned.is::<NotPinned>(), "{unpinned:#}");
        assert!(not_the_pin.is::<BadSignature>(), "{not_the_pin:#}");
        let compared = signed_content(&by_forger, &KEY, pinned_to(&[ada.signer_id()])).unwrap_err();
        assert!(compared.is::<BadSignature>(), "{compared:#}");
    }

    /// Hybrid unless frequent, both ways: an op of a kind that needs the
    /// other signature never opens as an op. It is unreadable, keeping the
    /// number it was signed with, and compares as one of a kind no version
    /// knows, so every version handles it alike. A sealed op and a delete
    /// take either here; they are judged when they apply.
    #[test]
    fn each_kind_must_carry_the_signature_it_needs() {
        let ada = keys(1);
        let pins = [ada.signer_id()];
        let stripped = seal(&ada, &KEY, 3, 1, None, &body(profile())).unwrap();
        let hybrid_message = seal(&ada, &KEY, 3, 1, Some(1), &body(message())).unwrap();

        for (wrong, number) in [(&stripped, None), (&hybrid_message, Some(1))] {
            let opened = open(wrong, &KEY, pinned_to(&pins)).unwrap_err();
            let compared = signed_content(wrong, &KEY, pinned_to(&pins)).unwrap();
            let unreadable = opened.downcast_ref::<Unreadable>();
            assert_eq!(
                unreadable.map(|kept| kept.hybrid_number),
                Some(number),
                "{opened:#}"
            );
            assert_eq!(compared.hybrid_number, number);
        }
        let delete = Op::Delete {
            id: "a message".into(),
        };
        for op in [delete, sealed()] {
            for hybrid_number in [None, Some(1)] {
                let envelope = seal(&ada, &KEY, 3, 1, hybrid_number, &body(op.clone())).unwrap();
                let opened = open(&envelope, &KEY, pinned_to(&pins)).unwrap();
                assert_eq!(opened.hybrid_number, hybrid_number);
            }
        }
    }

    /// A kind a newer version added can't be judged by its kind, so it
    /// compares under either signature.
    #[test]
    fn an_unknown_kind_compares_under_either_signature() {
        let ada = keys(1);
        let unknown = postcard::to_stdvec(&(1u64, 0i64, 200u32, "a new kind")).unwrap();
        for hybrid_number in [None, Some(1)] {
            let envelope = seal_bytes(&ada, &KEY, 3, 1, hybrid_number, unknown.clone()).unwrap();

            let opened = open(&envelope, &KEY, pinned_to(&[ada.signer_id()])).unwrap_err();

            assert!(opened.is::<Unreadable>(), "{opened:#}");
            assert_eq!(
                signed_content(&envelope, &KEY, pinned_to(&[ada.signer_id()]))
                    .unwrap()
                    .body,
                unknown
            );
        }
    }

    /// Two versions are the same op only when the author signed the same
    /// thing: the same body under the same kind of signature and number. A
    /// second signature over it (ML-DSA signs with fresh randomness each
    /// time) changes nothing.
    #[test]
    fn what_was_signed_covers_the_kind_and_the_number() {
        let ada = keys(1);
        let pins = [ada.signer_id()];
        let signed = |hybrid_number| {
            let envelope = seal(&ada, &KEY, 3, 1, hybrid_number, &body(sealed())).unwrap();
            signed_content(&envelope, &KEY, pinned_to(&pins)).unwrap()
        };

        assert_ne!(signed(None), signed(Some(1)));
        assert_ne!(signed(Some(1)), signed(Some(2)));
        assert_eq!(signed(Some(1)), signed(Some(1)));
        assert_eq!(signed(Some(1)).signature_kind(), SignatureKind::Hybrid);
        assert_eq!(signed(None).signature_kind(), SignatureKind::Ed25519);
    }

    /// Anyone holding the epoch key can encrypt again; the number is signed,
    /// so changing it breaks the signature.
    #[test]
    fn the_hybrid_number_is_signed() {
        let ada = keys(1);
        let envelope = seal(&ada, &KEY, 3, 1, Some(4), &body(profile())).unwrap();
        let renumbered = encrypted_again(&envelope, |signed| {
            let OpSignature::Hybrid { number, .. } = &mut signed.signature else {
                panic!("a hybrid op");
            };
            *number = 5;
        });

        let refused = open(&renumbered, &KEY, pinned_to(&[ada.signer_id()])).unwrap_err();

        assert!(refused.is::<BadSignature>(), "{refused:#}");
    }

    /// Only its author can sign a hybrid number, so one the store can't
    /// hold is junk they signed, like an op with no clock. It stays hybrid.
    #[test]
    fn a_hybrid_number_the_store_cant_hold_is_unreadable() {
        let ada = keys(1);
        for (number, kept) in [(0, 0), (MAX_STORED_NUMBER + 1, MAX_STORED_NUMBER)] {
            let envelope = seal(&ada, &KEY, 3, 1, Some(number), &body(profile())).unwrap();

            let refused = open(&envelope, &KEY, pinned_to(&[ada.signer_id()])).unwrap_err();

            let unreadable = refused.downcast_ref::<Unreadable>();
            assert_eq!(
                unreadable.map(|junk| junk.hybrid_number),
                Some(Some(kept)),
                "{number}: {refused:#}"
            );
        }
    }

    /// The format is read before anything is checked. A newer one is only a
    /// hint, whatever follows it; an older one, such as 0.1.7's format 2, is
    /// refused, and isn't junk its author signed, which would take their
    /// place in the log.
    #[test]
    fn a_newer_format_is_only_a_hint_and_an_older_one_is_refused() {
        let ada = keys(1);
        let pins = [ada.signer_id()];
        let envelope = seal(&ada, &KEY, 3, 1, Some(1), &body(profile())).unwrap();
        let newer = Envelope {
            format: OP_FORMAT + 1,
            ciphertext: b"anything at all".to_vec(),
            ..envelope.clone()
        };

        let opened = open(&newer, &KEY, pinned_to(&pins)).unwrap_err();
        let compared = signed_content(&newer, &KEY, pinned_to(&pins)).unwrap_err();
        assert!(opened.is::<NewerFormat>(), "{opened:#}");
        assert!(compared.is::<NewerFormat>(), "{compared:#}");
        for format in [2, OLDEST_OP_FORMAT - 1] {
            let older = Envelope {
                format,
                ..envelope.clone()
            };
            let refused = open(&older, &KEY, pinned_to(&pins)).unwrap_err();
            assert!(
                !refused.is::<Unreadable>() && !refused.is::<NewerFormat>(),
                "{refused:#}"
            );
            assert!(refused.to_string().contains("older than any"), "{refused:#}");
        }
    }

    #[test]
    fn rejects_wrong_key_and_tampered_header() {
        let ada = keys(1);
        let envelope = seal(&ada, &KEY, 3, 1, None, &body(message())).unwrap();
        assert!(open(&envelope, &[8u8; 32], pinned_to(&[])).is_err());

        let mut replayed = envelope.clone();
        replayed.seq = 2;
        assert!(open(&replayed, &KEY, pinned_to(&[])).is_err());

        let mut moved = envelope.clone();
        moved.epoch = 4;
        assert!(open(&moved, &KEY, pinned_to(&[])).is_err());

        let mut impersonated = envelope;
        impersonated.author = SecretKey::generate().public();
        assert!(open(&impersonated, &KEY, pinned_to(&[])).is_err());
    }

    const STORED_EPOCH_KEY: EpochKey = [5; 32];

    fn stored_ops() -> [(Option<u64>, OpBody); 2] {
        let body = |op| OpBody {
            lamport: 2,
            timestamp_ms: 1_700_000_000_000,
            op,
        };
        [(None, body(message())), (Some(1), body(profile()))]
    }

    /// Ops sealed once and kept, one with each signature: every later
    /// version must open them the same way, as an old log or bucket holds
    /// them.
    #[test]
    fn stored_envelopes_keep_opening() {
        let stored: [&[u8]; 2] = [
            include_bytes!("crypto/envelope_v3_ed25519.bin"),
            include_bytes!("crypto/envelope_v3_hybrid.bin"),
        ];
        let author = keys(3);
        for (bytes, (hybrid_number, body)) in stored.into_iter().zip(stored_ops()) {
            let envelope: Envelope = postcard::from_bytes(bytes).unwrap();
            assert_eq!(postcard::to_stdvec(&envelope).unwrap(), bytes, "one encoding");

            let opened = open(&envelope, &STORED_EPOCH_KEY, pinned_to(&[author.signer_id()])).unwrap();

            assert_eq!(envelope.format, 3);
            assert_eq!((opened.author, opened.seq, opened.epoch), (author.public(), 9, 4));
            assert_eq!(opened.hybrid_number, hybrid_number);
            assert_eq!(
                (opened.body.lamport, opened.body.timestamp_ms, opened.body.op),
                (body.lamport, body.timestamp_ms, body.op)
            );
        }
    }

    /// Writes the stored envelopes' files. Run by hand only, once per format.
    #[test]
    #[ignore = "writes the stored envelopes' files"]
    fn write_the_stored_envelopes() {
        let author = keys(3);
        let names = ["envelope_v3_ed25519.bin", "envelope_v3_hybrid.bin"];
        for (name, (hybrid_number, body)) in names.into_iter().zip(stored_ops()) {
            let envelope = seal(&author, &STORED_EPOCH_KEY, 4, 9, hybrid_number, &body).unwrap();
            crate::tests::samples::write_new_sample(
                &format!("{}/src/crypto/{name}", env!("CARGO_MANIFEST_DIR")),
                &postcard::to_stdvec(&envelope).unwrap(),
            );
        }
    }
}
