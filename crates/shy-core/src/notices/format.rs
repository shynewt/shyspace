//! The notice: what it says, signed by the author device for one recipient
//! device in one workspace, padded to one size and sealed to the
//! recipient's notice key. Everything in it is the author's claim until the
//! phone syncs the message it names.

use anyhow::{Context, Result, bail, ensure};
use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};

use crate::{
    ops::{EntityId, MAX_ID_CHARS, MAX_STORED_NUMBER},
    private::crypto::{SealingKeyPair, WRAP_KEM_OUTPUT_LEN, Wrap, hpke_open, hpke_seal},
    sync::alerts::PREVIEW_CHARS,
};

const SIGNATURE_DOMAIN: &str = "shyspace notice v1";
const SEAL_DOMAIN: &str = "shyspace notice seal v1";
/// A new format changes both domains above too, so nothing signed or sealed
/// for one format can be read as another.
const FORMAT: u8 = 1;
/// 0.1.8's, for good: every later version reads a notice it sealed.
const OLDEST_FORMAT: u8 = 1;
const LENGTH_PREFIX_LEN: usize = 2;
/// Every notice is padded to this many bytes before sealing, so its size
/// says nothing about what it holds.
const PADDED_LEN: usize = 1536;
const AEAD_TAG_LEN: usize = 16;
pub const NOTICE_WIRE_LEN: usize = 1 + WRAP_KEM_OUTPUT_LEN + PADDED_LEN + AEAD_TAG_LEN;

/// Why the recipient is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reason {
    Dm,
    Mention,
    ThreadReply,
    GroupMention,
}

/// One message, as its author device announces it. It has no names (the
/// phone looks them up), and no workspace or recipient: both are bound in
/// by the signature and the seal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub author: PublicKey,
    /// The message op's seq in the author's log.
    pub seq: u64,
    pub channel: EntityId,
    pub message: EntityId,
    pub thread_root: Option<EntityId>,
    pub reason: Reason,
    /// The message op's `timestamp_ms`.
    pub sent_ms: i64,
    pub preview: String,
    /// How many more messages this notice stands for.
    pub more: u16,
}

/// Where a notice goes: one device, in one workspace.
#[derive(Debug, Clone, Copy)]
pub struct Recipient<'a> {
    pub workspace_id: &'a str,
    pub device: &'a PublicKey,
}

#[derive(Serialize, Deserialize)]
struct SignedNotice {
    notice: Notice,
    signature: Vec<u8>,
}

/// Signs `notice` as `author` and seals it to the recipient's notice key.
/// Always exactly [`NOTICE_WIRE_LEN`] bytes.
pub fn seal_notice(
    author: &SecretKey,
    recipient: Recipient<'_>,
    notice_key: &[u8],
    notice: &Notice,
) -> Result<Vec<u8>> {
    let padded = signed_and_padded(author, recipient, notice)?;
    let wrap =
        hpke_seal(&seal_info(recipient, notice_key)?, notice_key, &padded).context("sealing a notice")?;
    let mut wire = Vec::with_capacity(NOTICE_WIRE_LEN);
    wire.push(FORMAT);
    wire.extend_from_slice(&wrap.kem_output);
    wire.extend_from_slice(&wrap.ciphertext);
    ensure!(
        wire.len() == NOTICE_WIRE_LEN,
        "a sealed notice came out the wrong size"
    );
    Ok(wire)
}

/// Opens a notice sealed for `recipient` to any of `notice_keys`, and
/// checks its shape and its author's signature. Whether the author is a
/// current device, and whether the message is new, are the caller's to check.
pub fn open_notice(recipient: Recipient<'_>, notice_keys: &[&SealingKeyPair], wire: &[u8]) -> Result<Notice> {
    ensure!(wire.len() == NOTICE_WIRE_LEN, "a notice of the wrong size");
    let format = wire[0];
    ensure!(format <= FORMAT, "a notice from a newer version of shyspace");
    ensure!(
        format >= OLDEST_FORMAT,
        "a notice from an older version of shyspace"
    );
    let (kem_output, ciphertext) = wire[1..].split_at(WRAP_KEM_OUTPUT_LEN);
    let wrap = Wrap {
        kem_output: kem_output.to_vec(),
        ciphertext: ciphertext.to_vec(),
    };
    let mut opened = None;
    for key in notice_keys {
        if let Ok(padded) = hpke_open(&seal_info(recipient, &key.public)?, key, &wrap) {
            opened = Some(padded);
            break;
        }
    }
    let padded = opened.context("opening a notice: it wasn't sealed to this device's notice keys")?;
    let signed = unpad(&padded)?;
    check_shape(&signed.notice)?;
    let signature: [u8; 64] = signed
        .signature
        .as_slice()
        .try_into()
        .context("malformed notice signature")?;
    signed
        .notice
        .author
        .verify(
            &signed_bytes(recipient, &signed.notice)?,
            &Signature::from_bytes(&signature),
        )
        .context("bad notice signature")?;
    Ok(Notice {
        preview: shown_preview(&signed.notice.preview),
        ..signed.notice
    })
}

/// A preview as a phone may show it before syncing the message: on one line,
/// without the characters that reorder the text after them (overrides,
/// embeddings, isolates). Everything else stays, as in chat previews:
/// direction marks and the zero-width non-joiner are part of honest
/// right-to-left and Persian text.
fn shown_preview(preview: &str) -> String {
    preview
        .chars()
        .filter_map(|character| match character {
            '\n' | '\r' | '\u{2028}' | '\u{2029}' => Some(' '),
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' => None,
            _ if character.is_control() => None,
            _ => Some(character),
        })
        .collect()
}

fn signed_and_padded(author: &SecretKey, recipient: Recipient<'_>, notice: &Notice) -> Result<Vec<u8>> {
    ensure!(
        notice.author == author.public(),
        "a notice is signed by its own author device"
    );
    check_shape(notice)?;
    let signature = author.sign(&signed_bytes(recipient, notice)?);
    let body = postcard::to_stdvec(&SignedNotice {
        notice: notice.clone(),
        signature: signature.to_bytes().to_vec(),
    })?;
    ensure!(
        body.len() <= PADDED_LEN - LENGTH_PREFIX_LEN,
        "a notice of {} bytes doesn't fit",
        body.len()
    );
    let length = u16::try_from(body.len()).context("a notice's length")?;
    let mut padded = Vec::with_capacity(PADDED_LEN);
    padded.extend_from_slice(&length.to_be_bytes());
    padded.extend_from_slice(&body);
    padded.resize(PADDED_LEN, 0);
    Ok(padded)
}

fn unpad(padded: &[u8]) -> Result<SignedNotice> {
    ensure!(padded.len() == PADDED_LEN, "a notice padded to the wrong size");
    let (length, rest) = padded.split_at(LENGTH_PREFIX_LEN);
    let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
    ensure!(length <= rest.len(), "a notice longer than its padding");
    let (body, padding) = rest.split_at(length);
    ensure!(
        padding.iter().all(|&byte| byte == 0),
        "a notice with filled padding"
    );
    let (signed, trailing) = postcard::take_from_bytes::<SignedNotice>(body).context("reading a notice")?;
    if !trailing.is_empty() {
        bail!("a notice with bytes after it");
    }
    Ok(signed)
}

fn check_shape(notice: &Notice) -> Result<()> {
    let ids = [
        Some(&notice.channel),
        Some(&notice.message),
        notice.thread_root.as_ref(),
    ];
    ensure!(
        ids.into_iter()
            .flatten()
            .all(|id| !id.is_empty() && id.len() <= MAX_ID_CHARS),
        "a notice names an id that can't be real"
    );
    ensure!(
        notice.preview.chars().count() <= PREVIEW_CHARS,
        "a notice's preview is too long"
    );
    ensure!(
        notice.seq <= MAX_STORED_NUMBER,
        "a notice names a place no log can hold"
    );
    Ok(())
}

fn signed_bytes(recipient: Recipient<'_>, notice: &Notice) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(
        SIGNATURE_DOMAIN,
        recipient.workspace_id,
        recipient.device.as_bytes(),
        postcard::to_stdvec(notice)?,
    ))?)
}

fn seal_info(recipient: Recipient<'_>, notice_key: &[u8]) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(
        SEAL_DOMAIN,
        recipient.workspace_id,
        recipient.device.as_bytes(),
        notice_key,
    ))?)
}

#[cfg(test)]
mod tests {
    use openmls_rust_crypto::RustCrypto;
    use openmls_traits::crypto::OpenMlsCrypto;
    use zeroize::Zeroizing;

    use super::*;
    use crate::{crypto::header_bytes, private::crypto::HPKE};

    struct Sides {
        author: SecretKey,
        device: PublicKey,
        notice_key: SealingKeyPair,
    }

    fn notice_key_from_seed(seed: u8) -> SealingKeyPair {
        let pair = RustCrypto::default()
            .derive_hpke_keypair(HPKE, &[seed; 32])
            .unwrap();
        SealingKeyPair {
            secret: Zeroizing::new(pair.private.to_vec()),
            public: pair.public,
        }
    }

    fn sides() -> Sides {
        Sides {
            author: SecretKey::from_bytes(&[1; 32]),
            device: SecretKey::from_bytes(&[2; 32]).public(),
            notice_key: notice_key_from_seed(3),
        }
    }

    impl Sides {
        fn recipient(&self) -> Recipient<'_> {
            Recipient {
                workspace_id: "w1",
                device: &self.device,
            }
        }

        fn seal(&self, notice: &Notice) -> Result<Vec<u8>> {
            seal_notice(&self.author, self.recipient(), &self.notice_key.public, notice)
        }

        fn open(&self, wire: &[u8]) -> Result<Notice> {
            open_notice(self.recipient(), &[&self.notice_key], wire)
        }

        /// Seals `padded` as it stands, to forge what an honest sender won't.
        fn seal_padded(&self, padded: &[u8]) -> Vec<u8> {
            let wrap = hpke_seal(
                &seal_info(self.recipient(), &self.notice_key.public).unwrap(),
                &self.notice_key.public,
                padded,
            )
            .unwrap();
            [vec![FORMAT], wrap.kem_output, wrap.ciphertext].concat()
        }

        fn pad(&self, body: &[u8]) -> Vec<u8> {
            let mut padded = u16::try_from(body.len()).unwrap().to_be_bytes().to_vec();
            padded.extend_from_slice(body);
            padded.resize(PADDED_LEN, 0);
            padded
        }
    }

    fn small_notice(author: &SecretKey) -> Notice {
        Notice {
            author: author.public(),
            seq: 7,
            channel: "general".into(),
            message: "m1".into(),
            thread_root: None,
            reason: Reason::Mention,
            sent_ms: 1_700_000_000_000,
            preview: "Lunch at noon?".into(),
            more: 0,
        }
    }

    /// Every field at its widest: ids at the limit, a preview of four-byte
    /// characters, numbers whose varints take the most bytes.
    fn largest_notice(author: &SecretKey) -> Notice {
        Notice {
            author: author.public(),
            seq: MAX_STORED_NUMBER,
            channel: "c".repeat(MAX_ID_CHARS),
            message: "m".repeat(MAX_ID_CHARS),
            thread_root: Some("t".repeat(MAX_ID_CHARS)),
            reason: Reason::GroupMention,
            sent_ms: i64::MIN,
            preview: "𝄞".repeat(PREVIEW_CHARS),
            more: u16::MAX,
        }
    }

    #[test]
    fn a_sealed_notice_opens_for_its_recipient() {
        let sides = sides();
        let notice = small_notice(&sides.author);
        assert_eq!(sides.open(&sides.seal(&notice).unwrap()).unwrap(), notice);
    }

    /// 0.1.7 sent no notices, so nothing older than format 1 is real.
    #[test]
    fn a_notice_in_another_format_says_whether_it_is_older_or_newer() {
        let sides = sides();
        let mut wire = sides.seal(&small_notice(&sides.author)).unwrap();
        for (format, expected) in [(FORMAT + 1, "newer"), (OLDEST_FORMAT - 1, "older"), (0, "older")] {
            wire[0] = format;
            let error = sides.open(&wire).unwrap_err().to_string();
            assert!(error.contains(expected), "format {format}: {error}");
        }
    }

    #[test]
    fn every_notice_seals_to_the_same_size() {
        let sides = sides();
        for notice in [small_notice(&sides.author), largest_notice(&sides.author)] {
            assert_eq!(sides.seal(&notice).unwrap().len(), NOTICE_WIRE_LEN);
        }
        assert_eq!(NOTICE_WIRE_LEN, 2673);
    }

    #[test]
    fn a_notice_opens_only_in_its_workspace_for_its_device_and_key() {
        let sides = sides();
        let wire = sides.seal(&small_notice(&sides.author)).unwrap();
        let other_device = SecretKey::from_bytes(&[9; 32]).public();
        let elsewhere = [
            Recipient {
                workspace_id: "w2",
                ..sides.recipient()
            },
            Recipient {
                device: &other_device,
                ..sides.recipient()
            },
        ];
        for recipient in elsewhere {
            let error = open_notice(recipient, &[&sides.notice_key], &wire).unwrap_err();
            assert!(format!("{error:#}").contains("opening a notice"), "{error:#}");
        }
        assert!(open_notice(sides.recipient(), &[&notice_key_from_seed(4)], &wire).is_err());
    }

    #[test]
    fn a_notice_opens_with_whichever_of_the_keys_it_was_sealed_to() {
        let sides = sides();
        let notice = small_notice(&sides.author);
        let wire = sides.seal(&notice).unwrap();
        let newer = notice_key_from_seed(4);

        let opened = open_notice(sides.recipient(), &[&newer, &sides.notice_key], &wire).unwrap();

        assert_eq!(opened, notice);
    }

    #[test]
    fn a_changed_or_resized_notice_is_refused() {
        let sides = sides();
        let wire = sides.seal(&small_notice(&sides.author)).unwrap();
        for at in [0, 1, WRAP_KEM_OUTPUT_LEN + 1, NOTICE_WIRE_LEN - 1] {
            let mut changed = wire.clone();
            changed[at] ^= 1;
            assert!(sides.open(&changed).is_err(), "byte {at} changed");
        }
        let longer = [wire.as_slice(), &[0]].concat();
        assert!(sides.open(&longer).is_err());
        assert!(sides.open(&wire[..NOTICE_WIRE_LEN - 1]).is_err());
    }

    /// Whoever can seal to the notice key (every member) still can't put
    /// words in another device's mouth.
    #[test]
    fn a_notice_signed_by_another_device_is_refused() {
        let sides = sides();
        let forger = SecretKey::from_bytes(&[5; 32]);
        let notice = small_notice(&sides.author);
        let body = postcard::to_stdvec(&SignedNotice {
            signature: forger
                .sign(&signed_bytes(sides.recipient(), &notice).unwrap())
                .to_bytes()
                .to_vec(),
            notice,
        })
        .unwrap();
        let error = sides.open(&sides.seal_padded(&sides.pad(&body))).unwrap_err();
        assert!(format!("{error:#}").contains("bad notice signature"), "{error:#}");
    }

    #[test]
    fn a_notice_signed_for_another_recipient_is_refused() {
        let sides = sides();
        let notice = small_notice(&sides.author);
        let other_device = SecretKey::from_bytes(&[9; 32]).public();
        let elsewhere = Recipient {
            device: &other_device,
            ..sides.recipient()
        };
        let resealed = sides.seal_padded(&signed_and_padded(&sides.author, elsewhere, &notice).unwrap());
        let error = sides.open(&resealed).unwrap_err();
        assert!(format!("{error:#}").contains("bad notice signature"), "{error:#}");
    }

    #[test]
    fn filled_padding_or_a_wrong_length_is_refused() {
        let sides = sides();
        let padded =
            signed_and_padded(&sides.author, sides.recipient(), &small_notice(&sides.author)).unwrap();
        let length = usize::from(u16::from_be_bytes([padded[0], padded[1]]));
        let mut filled = padded.clone();
        filled[PADDED_LEN - 1] = 1;
        let mut trailing = padded.clone();
        trailing[..2].copy_from_slice(&u16::try_from(length + 1).unwrap().to_be_bytes());
        let mut too_long = padded.clone();
        too_long[..2].copy_from_slice(&u16::try_from(PADDED_LEN - 1).unwrap().to_be_bytes());
        let mut cut = padded;
        cut[..2].copy_from_slice(&u16::try_from(length - 1).unwrap().to_be_bytes());
        for (name, padded) in [
            ("filled", filled),
            ("trailing", trailing),
            ("too long", too_long),
            ("cut", cut),
        ] {
            assert!(sides.open(&sides.seal_padded(&padded)).is_err(), "{name}");
        }
    }

    #[test]
    fn a_notice_that_cant_be_real_is_neither_sealed_nor_opened() {
        let sides = sides();
        let honest = small_notice(&sides.author);
        let out_of_shape = [
            Notice {
                preview: "a".repeat(PREVIEW_CHARS + 1),
                ..honest.clone()
            },
            Notice {
                channel: String::new(),
                ..honest.clone()
            },
            Notice {
                message: "m".repeat(MAX_ID_CHARS + 1),
                ..honest.clone()
            },
            Notice {
                thread_root: Some(String::new()),
                ..honest.clone()
            },
            Notice {
                seq: MAX_STORED_NUMBER + 1,
                ..honest.clone()
            },
        ];
        for notice in out_of_shape {
            assert!(sides.seal(&notice).is_err(), "{notice:?}");
            let signed = SignedNotice {
                signature: sides
                    .author
                    .sign(&signed_bytes(sides.recipient(), &notice).unwrap())
                    .to_bytes()
                    .to_vec(),
                notice,
            };
            let body = postcard::to_stdvec(&signed).unwrap();
            assert!(sides.open(&sides.seal_padded(&sides.pad(&body))).is_err());
        }
    }

    #[test]
    fn only_its_author_device_signs_a_notice() {
        let sides = sides();
        let notice = small_notice(&SecretKey::from_bytes(&[5; 32]));
        assert!(sides.seal(&notice).is_err());
    }

    /// An op's signed message starts with its author's key, a notice's with
    /// its label, so neither signature passes as the other.
    #[test]
    fn a_notice_signature_and_an_op_signature_sign_different_messages() {
        let sides = sides();
        let notice_message = signed_bytes(sides.recipient(), &small_notice(&sides.author)).unwrap();
        let label = postcard::to_stdvec(SIGNATURE_DOMAIN).unwrap();
        let op_message = header_bytes(crate::crypto::OP_FORMAT, &sides.author.public(), 7, 0);
        assert!(notice_message.starts_with(&label));
        assert!(!op_message.starts_with(&label));
        assert!(!notice_message.starts_with(sides.author.public().as_bytes()));
    }

    #[derive(Deserialize)]
    struct Vector {
        padded: String,
        wire: String,
    }

    /// The format is fixed: the largest notice pads to these exact bytes,
    /// and this sealed copy keeps opening to it.
    #[test]
    fn the_largest_notice_matches_its_vector() {
        let sides = sides();
        let notice = largest_notice(&sides.author);
        let vector: Vector = serde_json::from_str(include_str!("notice_vector.json")).unwrap();
        let padded = signed_and_padded(&sides.author, sides.recipient(), &notice).unwrap();
        assert_eq!(hex::encode(&padded), vector.padded);
        let wire = hex::decode(&vector.wire).unwrap();
        assert_eq!(wire.len(), NOTICE_WIRE_LEN);
        assert_eq!(sides.open(&wire).unwrap(), notice);
    }
}
