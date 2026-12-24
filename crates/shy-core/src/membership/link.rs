//! Linking a new device from one the person already uses: the link code the
//! voucher shows, the request the new device seals to it, and the check
//! code both screens show before the person confirms.
//!
//! Six digits are enough because neither side picks its randomness after
//! seeing the other's: the code's token is the hash of the voucher's nonce,
//! fixed before any request exists, and the new device's one-time key is
//! fresh for every request. The nonce and the request key live only in the
//! voucher's memory, so a code allows one try even across a restart.

use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use iroh::{PublicKey, SecretKey};
use openmls_rust_crypto::RustCrypto;
use openmls_traits::{crypto::OpenMlsCrypto, types::HpkeCiphertext};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{code_version::CodeKind, device::verify_signature};
use crate::{
    private::crypto::{HPKE, SealingKeyPair, is_valid_sealing_public_key, new_sealing_key_pair},
    signing::{HybridSignature, Purpose, Scheme, SignerId, SigningKeys},
};

/// The version of a link code to a workspace without write passes.
const WITHOUT_PASSES: u32 = 3;
const LINK_CODE: CodeKind = CodeKind {
    tag: "shyl",
    version: 4,
    oldest_accepted: 3,
    name: "link code",
    if_older: "Both devices need the same version.",
    unrecognised: "not a shyspace link code",
};
const NONCE_CONTEXT: &str = "shyspace link nonce v1";
const REQUEST_KEY_CONTEXT: &str = "shyspace link request key v1";
const REQUEST_INFO_DOMAIN: &str = "shyspace link request v1";
const HANDOVER_KEY_LABEL: &str = "shyspace link handover key v1";
const CHECK_LABEL: &str = "shyspace link check v1";
const CHECK_CODE_CONTEXT: &str = "shyspace link check code v2";
const LINKED_CONTEXT: &str = "shyspace linked device parts v1";
pub const LINK_CODE_LIFETIME_MS: i64 = 10 * 60 * 1000;
/// How long the new device can read the answer slot, from when the code was
/// made: long enough for a confirmation late in the code's life, and the
/// sync before vouching.
pub const ANSWER_LIFETIME_MS: i64 = 60 * 60 * 1000;

/// Names a link's bucket slots and commits the voucher to its nonce.
pub type Token = [u8; 16];

/// What the voucher keeps in memory for one code, and nowhere else.
pub struct LinkSecrets {
    nonce: Zeroizing<[u8; 32]>,
    request_key: SealingKeyPair,
}

impl LinkSecrets {
    pub fn new() -> Result<Self> {
        Ok(Self {
            nonce: Zeroizing::new(rand::random()),
            request_key: new_sealing_key_pair()?,
        })
    }

    pub fn token(&self) -> Token {
        token_of(&self.nonce)
    }

    pub fn request_public_key(&self) -> &[u8] {
        &self.request_key.public
    }
}

/// What a link code holds in place of the voucher's one-time key, which
/// would make the code too long for a QR code. The voucher posts the key in
/// the code's answer slot.
pub fn request_key_hash(key: &[u8]) -> [u8; 32] {
    blake3::derive_key(REQUEST_KEY_CONTEXT, key)
}

fn token_of(nonce: &[u8; 32]) -> Token {
    let digest = blake3::derive_key(NONCE_CONTEXT, nonce);
    digest[..16].try_into().expect("a 32-byte digest has 16 bytes")
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct LinkCode {
    pub workspace_id: String,
    pub admin: PublicKey,
    /// The hash of the admin's ML-DSA key, which the Welcome's admin must pin.
    pub admin_key_hash: [u8; 32],
    /// The admin's MLS signature key, so the device can tell the Welcome
    /// is the admin's.
    pub admin_mls_key: Vec<u8>,
    pub person: PublicKey,
    /// The device that made the code; it signs the check and the hand-over.
    pub voucher: PublicKey,
    /// The hash of the voucher's ML-DSA key, which its signatures must pin.
    pub voucher_key_hash: [u8; 32],
    pub token: Token,
    pub expires_ms: i64,
    pub request_url: String,
    pub answer_url: String,
    pub request_key_hash: [u8; 32],
    /// Bound into the request and found nowhere but the code, so someone
    /// who reads the posted key from the bucket can't send a request the
    /// voucher opens.
    pub request_secret: [u8; 16],
}

/// Never prints the presigned links, so a stray `{:?}` can't hand someone
/// the code's way into the bucket.
impl std::fmt::Debug for LinkCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LinkCode")
            .field("workspace_id", &self.workspace_id)
            .field("person", &self.person)
            .field("voucher", &self.voucher)
            .field("token", &hex::encode(self.token))
            .field("expires_ms", &self.expires_ms)
            .field("request_url", &"<hidden>")
            .field("answer_url", &"<hidden>")
            .finish()
    }
}

impl LinkCode {
    pub fn encode(&self) -> Result<String> {
        self.encode_after(&LINK_CODE.prefix_of(WITHOUT_PASSES))
    }

    /// As [`Invite::encode_where_passes_are_on`](super::invite::Invite::encode_where_passes_are_on).
    pub fn encode_where_passes_are_on(&self) -> Result<String> {
        self.encode_after(&LINK_CODE.prefix())
    }

    fn encode_after(&self, prefix: &str) -> Result<String> {
        Ok(format!(
            "{prefix}{}",
            URL_SAFE_NO_PAD.encode(postcard::to_stdvec(self)?)
        ))
    }

    /// Reads a code as pasted: whitespace anywhere (a wrapped line, an
    /// email's line breaks) is dropped, as a code never holds any.
    pub fn decode(code: &str) -> Result<Self> {
        let compact: String = code
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        let (_, payload) = LINK_CODE.payload(&compact)?;
        let bytes = URL_SAFE_NO_PAD.decode(payload).context("link code is damaged")?;
        postcard::from_bytes(&bytes).context("link code is damaged")
    }

    pub fn is_expired(&self, now_ms: i64) -> bool {
        now_ms >= self.expires_ms
    }

    /// Who the code's check, hand-over and stop must be signed by.
    pub fn voucher_signer(&self) -> SignerId {
        SignerId {
            ed25519: self.voucher,
            scheme: Scheme::Ed25519MlDsa65,
            key_hash: self.voucher_key_hash,
        }
    }

    /// Who the welcome and the outcome for the code's device must be signed by.
    pub fn admin_signer(&self) -> SignerId {
        SignerId {
            ed25519: self.admin,
            scheme: Scheme::Ed25519MlDsa65,
            key_hash: self.admin_key_hash,
        }
    }

    /// When the link to read the answer slot stops working; from then on
    /// nobody can use the code's slots.
    pub fn answer_until_ms(&self) -> i64 {
        self.expires_ms - LINK_CODE_LIFETIME_MS + ANSWER_LIFETIME_MS
    }

    fn request_info(&self) -> Result<Vec<u8>> {
        Ok(postcard::to_stdvec(&(
            REQUEST_INFO_DOMAIN,
            &self.workspace_id,
            self.token,
            self.voucher.as_bytes(),
            self.request_secret,
        ))?)
    }
}

/// Only for the person's own screens ("Pixel, linked 3 Dec").
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
pub enum Platform {
    Linux,
    MacOs,
    Windows,
    Android,
    Ios,
}

/// What the admin needs to add the device: phase A's request, without the
/// key it names (that is [`LinkRequest::device`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LinkedDevice {
    pub key_package: Vec<u8>,
    /// The device's hybrid signature over its whole key package
    /// (`mls::identity_binding`).
    pub binding: Vec<u8>,
    /// The device's signature agreeing to belong to the person.
    pub acceptance: Vec<u8>,
}

impl LinkedDevice {
    fn hash(&self) -> Result<[u8; 32]> {
        Ok(blake3::derive_key(LINKED_CONTEXT, &postcard::to_stdvec(self)?))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LinkRequest {
    pub device: PublicKey,
    pub linked: LinkedDevice,
    /// The new device's one-time key the hand-over is sealed to.
    pub handover_key: Vec<u8>,
    /// The device's identity key over the one-time key, for this code.
    pub handover_signature: Vec<u8>,
    pub platform: Platform,
}

impl LinkRequest {
    /// The hash of the ML-DSA key the device's acceptance names, when it is
    /// a hybrid signature.
    pub(crate) fn acceptance_key_hash(&self) -> Option<[u8; 32]> {
        HybridSignature::from_bytes(&self.linked.acceptance)
            .ok()
            .map(|acceptance| acceptance.key_hash())
    }

    pub fn new(
        device: &SecretKey,
        code: &LinkCode,
        linked: LinkedDevice,
        handover_key: Vec<u8>,
        platform: Platform,
    ) -> Result<Self> {
        let signed = handover_key_bytes(code, &device.public(), &handover_key)?;
        Ok(Self {
            device: device.public(),
            linked,
            handover_signature: device.sign(&signed).to_bytes().to_vec(),
            handover_key,
            platform,
        })
    }
}

fn handover_key_bytes(code: &LinkCode, device: &PublicKey, handover_key: &[u8]) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(
        HANDOVER_KEY_LABEL,
        &code.workspace_id,
        code.token,
        device.as_bytes(),
        handover_key,
    ))?)
}

#[derive(Serialize, Deserialize)]
struct SealedRequest {
    kem_output: Vec<u8>,
    ciphertext: Vec<u8>,
}

/// Seals `request` to the one-time key posted for `code`, once the key is
/// the one the code names: someone with the bucket keys can't swap in theirs.
pub fn seal_link_request(code: &LinkCode, posted_key: &[u8], request: &LinkRequest) -> Result<Vec<u8>> {
    ensure!(
        request_key_hash(posted_key) == code.request_key_hash,
        "This code's key in storage isn't the one the code names. Show a new code on your other device."
    );
    let plaintext = Zeroizing::new(postcard::to_stdvec(request)?);
    let sealed = RustCrypto::default()
        .hpke_seal(HPKE, posted_key, &code.request_info()?, &[], &plaintext)
        .map_err(|error| anyhow!("sealing the link request: {error:?}"))?;
    Ok(postcard::to_stdvec(&SealedRequest {
        kem_output: sealed.kem_output.as_slice().to_vec(),
        ciphertext: sealed.ciphertext.as_slice().to_vec(),
    })?)
}

/// Opens a request sealed for this code, and checks that the device signed
/// its one-time key for it. Anything else in the slot is refused.
pub fn open_link_request(code: &LinkCode, secrets: &LinkSecrets, bytes: &[u8]) -> Result<LinkRequest> {
    let sealed: SealedRequest = postcard::from_bytes(bytes).context("not a link request")?;
    let ciphertext = HpkeCiphertext {
        kem_output: sealed.kem_output.into(),
        ciphertext: sealed.ciphertext.into(),
    };
    let plaintext = RustCrypto::default()
        .hpke_open(
            HPKE,
            &ciphertext,
            &secrets.request_key.secret,
            &code.request_info()?,
            &[],
        )
        .map(Zeroizing::new)
        .map_err(|_| anyhow!("not a link request sealed for this code"))?;
    let request: LinkRequest = postcard::from_bytes(&plaintext).context("reading a link request")?;
    ensure!(
        is_valid_sealing_public_key(&request.handover_key),
        "a link request with a malformed one-time key"
    );
    let signed = handover_key_bytes(code, &request.device, &request.handover_key)?;
    verify_signature(&request.device, &signed, &request.handover_signature)
        .context("a link request whose one-time key its device didn't sign")?;
    HybridSignature::from_bytes(&request.linked.acceptance)
        .context("a link request whose acceptance isn't a hybrid signature")?;
    Ok(request)
}

/// What a check names of the request it answers: the device, the one-time
/// key the hand-over is sealed to, and the parts the admin adds, whose
/// acceptance names the device's ML-DSA key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnsweredRequest {
    pub device: PublicKey,
    pub handover_key: Vec<u8>,
    pub linked_hash: [u8; 32],
}

impl AnsweredRequest {
    fn of(request: &LinkRequest) -> Result<Self> {
        Ok(Self {
            device: request.device,
            handover_key: request.handover_key.clone(),
            linked_hash: request.linked.hash()?,
        })
    }
}

/// What the voucher reveals once it has opened a request: its nonce, and
/// which request it is answering.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LinkCheck {
    pub token: Token,
    pub request: AnsweredRequest,
    pub nonce: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedCheck {
    check: LinkCheck,
    signature: Vec<u8>,
}

/// The voucher's check for `request`, signed, and the code its screen shows.
/// It takes the code's secrets: once the nonce is revealed, nothing is left
/// to reveal another, so a code allows one try.
pub fn make_check(
    voucher: &SigningKeys,
    code: &LinkCode,
    secrets: LinkSecrets,
    request: &LinkRequest,
) -> Result<(SignedCheck, String)> {
    ensure!(
        voucher.signer_id() == code.voucher_signer(),
        "only the code's own device can answer it"
    );
    let check = LinkCheck {
        token: code.token,
        request: AnsweredRequest::of(request)?,
        nonce: *secrets.nonce,
    };
    let signature = voucher
        .sign(Purpose::LinkCheck, &check_bytes(code, &check)?)?
        .to_bytes()?;
    let shown = check_code(code, &check.request, &check.nonce)?;
    Ok((SignedCheck { check, signature }, shown))
}

fn check_bytes(code: &LinkCode, check: &LinkCheck) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(CHECK_LABEL, BoundCode::of(code), check))?)
}

/// The fields of a code that say who is who, for the voucher to sign: a
/// copy with any of them changed on the way (the admin's keys above all)
/// fails the check and opens no hand-over. The rest of the code isn't
/// signed; the new device holds to it itself.
#[derive(Serialize)]
pub(crate) struct BoundCode<'a> {
    workspace_id: &'a str,
    admin: &'a [u8; 32],
    admin_key_hash: [u8; 32],
    admin_mls_key: &'a [u8],
    person: &'a [u8; 32],
    voucher: &'a [u8; 32],
    voucher_key_hash: [u8; 32],
    token: Token,
}

impl<'a> BoundCode<'a> {
    pub(crate) fn of(code: &'a LinkCode) -> Self {
        Self {
            workspace_id: &code.workspace_id,
            admin: code.admin.as_bytes(),
            admin_key_hash: code.admin_key_hash,
            admin_mls_key: &code.admin_mls_key,
            person: code.person.as_bytes(),
            voucher: code.voucher.as_bytes(),
            voucher_key_hash: code.voucher_key_hash,
            token: code.token,
        }
    }
}

/// What a check means on the new device.
#[derive(Debug, PartialEq)]
pub enum CheckReading {
    /// The code to show and compare.
    Code(String),
    /// The voucher answered another request: someone else used this code.
    SomeoneElse,
}

/// Reads the voucher's check on the new device, which sent `own`. A check
/// not signed by the code's voucher with the key the code pins, or whose
/// nonce isn't the one the token commits to, is refused. The code comes
/// from this device's own request, never from the check's.
pub fn read_check(code: &LinkCode, own: &LinkRequest, signed: &SignedCheck) -> Result<CheckReading> {
    let check = &signed.check;
    let signature = HybridSignature::from_bytes(&signed.signature)?;
    code.voucher_signer()
        .verify(Purpose::LinkCheck, &check_bytes(code, check)?, &signature)
        .context("a check not signed by the device that made the code")?;
    ensure!(check.token == code.token, "a check for another code");
    ensure!(
        token_of(&check.nonce) == code.token,
        "a check whose nonce isn't the code's"
    );
    let own = AnsweredRequest::of(own)?;
    if check.request != own {
        return Ok(CheckReading::SomeoneElse);
    }
    Ok(CheckReading::Code(check_code(code, &own, &check.nonce)?))
}

/// Six digits, as "482 917".
fn check_code(code: &LinkCode, request: &AnsweredRequest, nonce: &[u8; 32]) -> Result<String> {
    let bytes = postcard::to_stdvec(&(BoundCode::of(code), request, nonce))?;
    let digest = blake3::derive_key(CHECK_CODE_CONTEXT, &bytes);
    let number = u64::from_be_bytes(digest[..8].try_into().expect("a 32-byte digest has 8 bytes"));
    Ok(six_digits(number))
}

fn six_digits(number: u64) -> String {
    let number = number % 1_000_000;
    format!("{:03} {:03}", number / 1000, number % 1000)
}

/// What the voucher shows the person to pick from: the check code and two
/// random decoys, all different, in random order. The person picks the one
/// the new device shows, so a tap without looking fails two times in three.
pub(crate) fn check_choices(check_code: &str) -> [String; 3] {
    let mut choices = vec![check_code.to_owned()];
    while choices.len() < 3 {
        let decoy = six_digits(rand::random());
        if !choices.contains(&decoy) {
            choices.push(decoy);
        }
    }
    let real_at = rand::random_range(0..3);
    choices.swap(0, real_at);
    choices.try_into().expect("three choices were made")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) struct Voucher {
        pub identity: SecretKey,
        pub keys: SigningKeys,
        pub secrets: LinkSecrets,
        pub code: LinkCode,
    }

    pub(crate) fn voucher() -> Voucher {
        let identity = SecretKey::generate();
        let keys = SigningKeys::derive(&identity).unwrap();
        let secrets = LinkSecrets::new().unwrap();
        let code = LinkCode {
            workspace_id: "acme".into(),
            admin: SecretKey::generate().public(),
            admin_key_hash: [4; 32],
            admin_mls_key: vec![1, 2, 3],
            person: identity.public(),
            voucher: identity.public(),
            voucher_key_hash: keys.signer_id().key_hash,
            token: secrets.token(),
            expires_ms: 1_000,
            request_url: "https://bucket/request".into(),
            answer_url: "https://bucket/answer".into(),
            request_key_hash: request_key_hash(secrets.request_public_key()),
            request_secret: rand::random(),
        };
        Voucher {
            identity,
            keys,
            secrets,
            code,
        }
    }

    pub(crate) struct NewDevice {
        pub identity: SecretKey,
        pub handover: SealingKeyPair,
        pub request: LinkRequest,
    }

    pub(crate) fn new_device(code: &LinkCode) -> NewDevice {
        let identity = SecretKey::generate();
        let handover = new_sealing_key_pair().unwrap();
        let linked = LinkedDevice {
            key_package: vec![4; 40],
            binding: vec![5; 64],
            acceptance: acceptance_by(&identity),
        };
        let request =
            LinkRequest::new(&identity, code, linked, handover.public.clone(), Platform::Linux).unwrap();
        NewDevice {
            identity,
            handover,
            request,
        }
    }

    fn acceptance_by(device: &SecretKey) -> Vec<u8> {
        SigningKeys::derive(device)
            .unwrap()
            .sign(Purpose::DeviceAcceptance, b"belongs to the person")
            .unwrap()
            .to_bytes()
            .unwrap()
    }

    /// A check for `voucher`'s code, of `device`'s request, signed by `keys`
    /// for `purpose`.
    fn check_signed_by(
        keys: &SigningKeys,
        purpose: Purpose,
        code: &LinkCode,
        check: &LinkCheck,
    ) -> SignedCheck {
        SignedCheck {
            signature: keys
                .sign(purpose, &check_bytes(code, check).unwrap())
                .unwrap()
                .to_bytes()
                .unwrap(),
            check: check.clone(),
        }
    }

    #[test]
    fn a_link_code_round_trips_and_runs_out() {
        let code = voucher().code;
        let encoded = code.encode().unwrap();
        assert!(encoded.starts_with("shyl3_"));
        assert_eq!(LinkCode::decode(&format!("  {encoded}\n")).unwrap(), code);
        assert!(LinkCode::decode("shy3_abc").is_err());
        assert!(LinkCode::decode("shyl1_!!").is_err());
        assert!(!code.is_expired(999));
        assert!(code.is_expired(1_000));
    }

    /// A code from the version before hybrid signatures names no ML-DSA
    /// keys to pin, so it is refused, saying what to do.
    #[test]
    fn a_link_code_from_the_version_before_is_refused_with_what_to_do() {
        let encoded = voucher().code.encode().unwrap();
        let older = encoded.replacen("shyl3_", "shyl2_", 1);

        let refused = LinkCode::decode(&older).unwrap_err();

        assert_eq!(
            refused.to_string(),
            "This link code was made by an older version of shyspace. Both devices need the same version."
        );
    }

    #[test]
    fn the_token_commits_to_the_nonce_and_each_code_has_its_own() {
        let first = LinkSecrets::new().unwrap();
        let second = LinkSecrets::new().unwrap();
        assert_eq!(first.token(), token_of(&first.nonce));
        assert_ne!(first.token(), second.token());
        assert_ne!(first.request_public_key(), second.request_public_key());
    }

    #[test]
    fn both_screens_show_the_same_code_for_the_request_the_voucher_opened() {
        let voucher = voucher();
        let device = new_device(&voucher.code);
        let sealed = seal_link_request(
            &voucher.code,
            voucher.secrets.request_public_key(),
            &device.request,
        )
        .unwrap();

        let opened = open_link_request(&voucher.code, &voucher.secrets, &sealed).unwrap();
        let (check, on_voucher) = make_check(&voucher.keys, &voucher.code, voucher.secrets, &opened).unwrap();
        let on_device = read_check(&voucher.code, &device.request, &check).unwrap();

        assert_eq!(opened, device.request);
        assert_eq!(on_device, CheckReading::Code(on_voucher.clone()));
        assert_eq!(on_voucher.len(), 7);
        assert!(
            on_voucher
                .chars()
                .enumerate()
                .all(|(index, character)| match index {
                    3 => character == ' ',
                    _ => character.is_ascii_digit(),
                })
        );
    }

    #[test]
    fn a_request_opens_only_for_its_code() {
        let voucher = voucher();
        let device = new_device(&voucher.code);
        let sealed = seal_link_request(
            &voucher.code,
            voucher.secrets.request_public_key(),
            &device.request,
        )
        .unwrap();

        let other_token = LinkCode {
            token: [9; 16],
            ..voucher.code.clone()
        };
        let other_workspace = LinkCode {
            workspace_id: "other".into(),
            ..voucher.code.clone()
        };
        let other_voucher = LinkCode {
            voucher: SecretKey::generate().public(),
            ..voucher.code.clone()
        };
        let other_secret = LinkCode {
            request_secret: rand::random(),
            ..voucher.code.clone()
        };
        for code in [other_token, other_workspace, other_voucher, other_secret] {
            assert!(open_link_request(&code, &voucher.secrets, &sealed).is_err());
        }
        let other_secrets = LinkSecrets::new().unwrap();
        assert!(open_link_request(&voucher.code, &other_secrets, &sealed).is_err());
        assert!(open_link_request(&voucher.code, &voucher.secrets, b"junk").is_err());
    }

    #[test]
    fn a_request_is_sealed_only_to_the_key_its_code_names() {
        let voucher = voucher();
        let device = new_device(&voucher.code);
        let swapped = LinkSecrets::new().unwrap();

        assert!(seal_link_request(&voucher.code, swapped.request_public_key(), &device.request).is_err());
        let sealed = seal_link_request(
            &voucher.code,
            voucher.secrets.request_public_key(),
            &device.request,
        )
        .unwrap();
        assert_eq!(
            open_link_request(&voucher.code, &voucher.secrets, &sealed).unwrap(),
            device.request
        );
    }

    #[test]
    fn a_request_whose_one_time_key_its_device_did_not_sign_is_refused() {
        let voucher = voucher();
        let mut device = new_device(&voucher.code);
        device.request.handover_key = new_sealing_key_pair().unwrap().public;
        let sealed = seal_link_request(
            &voucher.code,
            voucher.secrets.request_public_key(),
            &device.request,
        )
        .unwrap();

        assert!(open_link_request(&voucher.code, &voucher.secrets, &sealed).is_err());
    }

    /// The check names the device's ML-DSA key by the hash its acceptance
    /// carries, so a request without a hybrid acceptance has nothing to name.
    #[test]
    fn a_request_whose_acceptance_isnt_a_hybrid_signature_is_refused() {
        let voucher = voucher();
        let mut device = new_device(&voucher.code);
        device.request.linked.acceptance = device.identity.sign(b"belongs to the person").to_bytes().to_vec();
        let sealed = seal_link_request(
            &voucher.code,
            voucher.secrets.request_public_key(),
            &device.request,
        )
        .unwrap();

        assert!(open_link_request(&voucher.code, &voucher.secrets, &sealed).is_err());
    }

    #[test]
    fn a_check_is_refused_unless_the_codes_voucher_signed_it_with_the_committed_nonce() {
        let voucher = voucher();
        let device = new_device(&voucher.code);
        let (signed, _) = make_check(&voucher.keys, &voucher.code, voucher.secrets, &device.request).unwrap();
        let read = |signed: &SignedCheck| read_check(&voucher.code, &device.request, signed);

        // Someone else, someone who can forge the voucher's Ed25519
        // signatures (alone, or beside an ML-DSA key of their own), or the
        // voucher's signature made for another purpose.
        let forged_keys = SigningKeys::forged(&voucher.identity, &SecretKey::generate());
        let someone_else = SigningKeys::derive(&SecretKey::generate()).unwrap();
        let ed25519_alone = SignedCheck {
            signature: voucher
                .identity
                .sign(&check_bytes(&voucher.code, &signed.check).unwrap())
                .to_bytes()
                .to_vec(),
            check: signed.check.clone(),
        };
        let forgeries = [
            check_signed_by(&someone_else, Purpose::LinkCheck, &voucher.code, &signed.check),
            check_signed_by(&forged_keys, Purpose::LinkCheck, &voucher.code, &signed.check),
            check_signed_by(&voucher.keys, Purpose::LinkHandover, &voucher.code, &signed.check),
            ed25519_alone,
        ];
        for forged in &forgeries {
            assert!(read(forged).is_err());
        }

        // A fake voucher can't pick a nonce after seeing the device's keys:
        // any nonce but the committed one fails, even signed by the voucher.
        for check in [
            LinkCheck {
                nonce: [7; 32],
                ..signed.check.clone()
            },
            LinkCheck {
                token: [7; 16],
                ..signed.check.clone()
            },
        ] {
            let resigned = check_signed_by(&voucher.keys, Purpose::LinkCheck, &voucher.code, &check);
            assert!(read(&resigned).is_err());
        }
        assert!(matches!(read(&signed).unwrap(), CheckReading::Code(_)));
    }

    /// A copy of the code naming other admin keys or another voucher pin
    /// reads no check the voucher signed under the real one.
    #[test]
    fn a_check_is_refused_under_a_code_with_other_keys_than_the_vouchers() {
        let voucher = voucher();
        let device = new_device(&voucher.code);
        let (signed, _) = make_check(&voucher.keys, &voucher.code, voucher.secrets, &device.request).unwrap();
        let swapped = [
            LinkCode {
                admin: SecretKey::generate().public(),
                ..voucher.code.clone()
            },
            LinkCode {
                admin_key_hash: [9; 32],
                ..voucher.code.clone()
            },
            LinkCode {
                admin_mls_key: vec![7; 32],
                ..voucher.code.clone()
            },
            LinkCode {
                voucher_key_hash: [9; 32],
                ..voucher.code.clone()
            },
        ];

        for code in &swapped {
            assert!(read_check(code, &device.request, &signed).is_err());
        }
        assert!(read_check(&voucher.code, &device.request, &signed).is_ok());
    }

    /// What someone who changed the device's request on its way could make
    /// the voucher answer. Each case needs its own code: a code's check is
    /// made once.
    #[test]
    fn a_check_answering_another_request_says_someone_else_used_the_code() {
        let answered_for: [fn(&NewDevice, &NewDevice) -> LinkRequest; 5] = [
            |_, intruder| intruder.request.clone(),
            |device, intruder| LinkRequest {
                handover_key: intruder.handover.public.clone(),
                ..device.request.clone()
            },
            |device, _| with_linked(device, |linked| linked.key_package = vec![9; 40]),
            |device, _| with_linked(device, |linked| linked.binding = vec![9; 64]),
            |device, intruder| {
                with_linked(device, |linked| {
                    linked.acceptance = intruder.request.linked.acceptance.clone()
                })
            },
        ];
        for answer_for in answered_for {
            let voucher = voucher();
            let device = new_device(&voucher.code);
            let intruder = new_device(&voucher.code);
            let (check, _) = make_check(
                &voucher.keys,
                &voucher.code,
                voucher.secrets,
                &answer_for(&device, &intruder),
            )
            .unwrap();

            let reading = read_check(&voucher.code, &device.request, &check).unwrap();

            assert_eq!(reading, CheckReading::SomeoneElse);
        }
    }

    /// Fixed keys and nonce, so the numbers compared are always the same.
    #[test]
    fn the_check_code_changes_with_every_part_of_the_request() {
        let key = |byte: u8| SecretKey::from_bytes(&[byte; 32]).public();
        let code = LinkCode {
            workspace_id: "acme".into(),
            admin: key(1),
            admin_key_hash: [2; 32],
            admin_mls_key: vec![3; 32],
            person: key(4),
            voucher: key(4),
            voucher_key_hash: [5; 32],
            token: [6; 16],
            expires_ms: 1_000,
            request_url: "https://bucket/request".into(),
            answer_url: "https://bucket/answer".into(),
            request_key_hash: [7; 32],
            request_secret: [8; 16],
        };
        let request = AnsweredRequest {
            device: key(9),
            handover_key: vec![11; 32],
            linked_hash: [12; 32],
        };
        let nonce = [13; 32];
        let shown = check_code(&code, &request, &nonce).unwrap();

        for changed in [
            AnsweredRequest {
                device: key(14),
                ..request.clone()
            },
            AnsweredRequest {
                handover_key: vec![14; 32],
                ..request.clone()
            },
            AnsweredRequest {
                linked_hash: [14; 32],
                ..request.clone()
            },
        ] {
            assert_ne!(check_code(&code, &changed, &nonce).unwrap(), shown);
        }
    }

    fn with_linked(device: &NewDevice, change: impl FnOnce(&mut LinkedDevice)) -> LinkRequest {
        let mut request = device.request.clone();
        change(&mut request.linked);
        request
    }

    #[test]
    fn only_the_codes_own_device_can_make_its_check() {
        let voucher = voucher();
        let device = new_device(&voucher.code);
        let impostor = SigningKeys::derive(&SecretKey::generate()).unwrap();
        let forged = SigningKeys::forged(&voucher.identity, &SecretKey::generate());

        for keys in [impostor, forged] {
            let secrets = LinkSecrets::new().unwrap();
            assert!(make_check(&keys, &voucher.code, secrets, &device.request).is_err());
        }
    }

    #[test]
    fn the_decoys_never_match_the_check_code_or_each_other() {
        let mut real_at = [0; 3];
        for number in 0..3000 {
            let check_code = six_digits(number % 7);
            let choices = check_choices(&check_code);

            assert_eq!(choices.iter().filter(|choice| **choice == check_code).count(), 1);
            assert!(choices[0] != choices[1] && choices[1] != choices[2] && choices[0] != choices[2]);
            assert!(choices.iter().all(|choice| choice.len() == 7));
            real_at[choices.iter().position(|choice| *choice == check_code).unwrap()] += 1;
        }
        assert!(
            real_at.iter().all(|count| *count > 800),
            "the real code moves: {real_at:?}"
        );
    }
}
