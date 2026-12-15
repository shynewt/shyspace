//! Known answers for ML-DSA-65 from NIST's ACVP vectors and Wycheproof's,
//! and cross-checks of aws-lc against RustCrypto's ml-dsa. Every device must
//! derive the same key from its identity and accept or refuse a signature
//! alike, for as long as stored signatures are kept.
//!
//! `mldsa_65_wycheproof_verify_vectors.json` holds the cases with an empty
//! context from C2SP/wycheproof's `testvectors_v1/mldsa_65_verify_test.json`
//! at commit cb2308fa39a7451e03405ef4796d62dc9924d82d, under the Apache
//! License 2.0 beside it.

use aws_lc_rs::signature::{KeyPair, ML_DSA_65, ML_DSA_65_SIGNING, PqdsaKeyPair, UnparsedPublicKey};
use iroh::SecretKey;
use ml_dsa::{EncodedSignature, EncodedVerifyingKey, Keypair, MlDsa65, Seed, SigningKey, VerifyingKey};
use serde::Deserialize;

use super::{ML_DSA_65_SIGNATURE_LEN, SEED_CONTEXT, SigningKeys, key_hash};

/// ML-DSA-65's signature: the challenge, then the response, then the
/// hint (at most 55 positions and 6 counts), where encodings most often go
/// wrong.
const HINT_LEN: usize = 55 + 6;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Vectors {
    key_gen: Vec<KeyGen>,
    sig_ver: Vec<SigVer>,
}

#[derive(Deserialize)]
struct KeyGen {
    seed: String,
    pk: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SigVer {
    tc_id: u32,
    interface: String,
    passed: bool,
    pk: String,
    message: String,
    context: String,
    signature: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wycheproof {
    test_groups: Vec<WycheproofGroup>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WycheproofGroup {
    public_key: String,
    tests: Vec<WycheproofCase>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WycheproofCase {
    tc_id: u32,
    msg: String,
    sig: String,
    result: String,
    flags: Vec<String>,
}

fn vectors() -> Vectors {
    serde_json::from_str(include_str!("ml_dsa_65_acvp_vectors.json")).unwrap()
}

fn bytes(text: &str) -> Vec<u8> {
    hex::decode(text).unwrap()
}

fn rust_crypto_key(seed: &[u8]) -> SigningKey<MlDsa65> {
    SigningKey::from_seed(&Seed::try_from(seed).unwrap())
}

fn rust_crypto_public(seed: &[u8]) -> Vec<u8> {
    rust_crypto_key(seed).verifying_key().encode().to_vec()
}

/// FIPS 204's external interface with `context`, or its internal one.
fn rust_crypto_verifies(public: &[u8], message: &[u8], context: Option<&[u8]>, signature: &[u8]) -> bool {
    let Ok(encoded_key) = EncodedVerifyingKey::<MlDsa65>::try_from(public) else {
        return false;
    };
    let key = VerifyingKey::<MlDsa65>::decode(&encoded_key);
    let Ok(encoded) = EncodedSignature::<MlDsa65>::try_from(signature) else {
        return false;
    };
    let Some(signature) = ml_dsa::Signature::decode(&encoded) else {
        return false;
    };
    match context {
        Some(context) => key.verify_with_context(message, context, &signature),
        None => key.verify_internal(message, &signature),
    }
}

/// aws-lc's only interface: external, with an empty context.
fn aws_lc_verifies(public: &[u8], message: &[u8], signature: &[u8]) -> bool {
    UnparsedPublicKey::new(&ML_DSA_65, public)
        .verify(message, signature)
        .is_ok()
}

fn aws_lc_sign(seed: &[u8], message: &[u8]) -> Vec<u8> {
    let key = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, seed).unwrap();
    let mut signature = vec![0; ML_DSA_65_SIGNATURE_LEN];
    key.sign(message, &mut signature).unwrap();
    signature
}

#[test]
fn both_libraries_generate_nists_keys_from_a_seed() {
    let key_gen = vectors().key_gen;
    assert_eq!(key_gen.len(), 5);
    for vector in key_gen {
        let seed = bytes(&vector.seed);
        let aws_lc = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &seed).unwrap();
        assert_eq!(aws_lc.public_key().as_ref(), bytes(&vector.pk));
        assert_eq!(rust_crypto_public(&seed), bytes(&vector.pk));
    }
}

#[test]
fn rust_crypto_accepts_and_refuses_as_nist_does() {
    let sig_ver = vectors().sig_ver;
    assert_eq!(sig_ver.len(), 12);
    for vector in sig_ver {
        let context = bytes(&vector.context);
        let context = (vector.interface == "external").then_some(context.as_slice());
        let verified = rust_crypto_verifies(
            &bytes(&vector.pk),
            &bytes(&vector.message),
            context,
            &bytes(&vector.signature),
        );
        assert_eq!(verified, vector.passed, "case {}", vector.tc_id);
    }
}

/// aws-lc signs and verifies with an empty context only, which just one of
/// NIST's ML-DSA-65 verify cases uses (a refusal); Wycheproof's cases below
/// cover acceptances and the other refusals.
#[test]
fn aws_lc_accepts_and_refuses_as_nist_does_with_an_empty_context() {
    let cases: Vec<SigVer> = vectors()
        .sig_ver
        .into_iter()
        .filter(|vector| vector.interface == "external" && vector.context.is_empty())
        .collect();
    assert_eq!(cases.len(), 1);
    for vector in cases {
        let verified = aws_lc_verifies(
            &bytes(&vector.pk),
            &bytes(&vector.message),
            &bytes(&vector.signature),
        );
        assert_eq!(verified, vector.passed, "case {}", vector.tc_id);
    }
}

/// The key a device derives from its identity must never change, nor
/// depend on the library that makes it.
#[test]
fn both_libraries_derive_the_same_key_from_an_identity() {
    let identity = SecretKey::from_bytes(&[7; 32]);
    let ours = SigningKeys::derive(&identity).unwrap();
    let ml_dsa_seed = blake3::derive_key(SEED_CONTEXT, &identity.to_bytes());
    let rust_crypto = rust_crypto_public(&ml_dsa_seed);
    assert_eq!(ours.ml_dsa_public(), rust_crypto);
    assert_eq!(
        hex::encode(key_hash(&rust_crypto)),
        "1c5b4fc18368086ce1f863c967ab43663d8bb41c30275625d5f9ab9cb1cbf269"
    );
}

#[test]
fn each_library_verifies_the_others_signatures() {
    let message = b"signed by one library, checked by the other";
    for vector in vectors().key_gen {
        let seed = bytes(&vector.seed);
        let public = bytes(&vector.pk);

        let by_aws_lc = aws_lc_sign(&seed, message);
        assert!(rust_crypto_verifies(&public, message, Some(&[]), &by_aws_lc));

        let by_rust_crypto = rust_crypto_key(&seed)
            .expanded_key()
            .sign_deterministic(message, &[])
            .unwrap()
            .encode()
            .to_vec();
        assert!(aws_lc_verifies(&public, message, &by_rust_crypto));
    }
}

/// Flips one bit at a time in valid signatures, every byte of the hint and
/// a spread of the rest: both libraries must refuse each one alike.
#[test]
fn both_libraries_refuse_the_same_altered_signatures() {
    let message = b"altered after signing";
    let mut altered = 0;
    for vector in vectors().key_gen.iter().take(2) {
        let seed = bytes(&vector.seed);
        let public = bytes(&vector.pk);
        let signature = aws_lc_sign(&seed, message);
        let hint_start = ML_DSA_65_SIGNATURE_LEN - HINT_LEN;
        let positions = (0..hint_start)
            .step_by(41)
            .chain(hint_start..ML_DSA_65_SIGNATURE_LEN);
        for position in positions {
            let mut changed = signature.clone();
            changed[position] ^= 1 << (position % 8);
            let by_aws_lc = aws_lc_verifies(&public, message, &changed);
            let by_rust_crypto = rust_crypto_verifies(&public, message, Some(&[]), &changed);
            assert_eq!(by_aws_lc, by_rust_crypto, "byte {position}");
            assert!(!by_aws_lc, "byte {position} changed and still verified");
            altered += 1;
        }
    }
    assert!(altered > 200);
}

/// Wycheproof's cases with an empty context: valid signatures (many with
/// values at their bounds), and refusals for a response past its norm
/// bound, a badly encoded hint, altered signatures, and keys and
/// signatures of the wrong length. Both libraries must give every answer.
#[test]
fn both_libraries_accept_and_refuse_as_wycheproof_does() {
    let vectors: Wycheproof =
        serde_json::from_str(include_str!("mldsa_65_wycheproof_verify_vectors.json")).unwrap();
    let mut seen = std::collections::BTreeSet::new();
    let mut cases = 0;
    for group in vectors.test_groups {
        let public = bytes(&group.public_key);
        for case in group.tests {
            let expected = match case.result.as_str() {
                "valid" => true,
                "invalid" => false,
                other => panic!("case {}: unknown result {other}", case.tc_id),
            };
            let (message, signature) = (bytes(&case.msg), bytes(&case.sig));
            assert_eq!(
                aws_lc_verifies(&public, &message, &signature),
                expected,
                "aws-lc, case {} {:?}",
                case.tc_id,
                case.flags
            );
            assert_eq!(
                rust_crypto_verifies(&public, &message, Some(&[]), &signature),
                expected,
                "RustCrypto, case {} {:?}",
                case.tc_id,
                case.flags
            );
            seen.extend(case.flags);
            cases += 1;
        }
    }
    assert_eq!(cases, 203);
    for flag in [
        "ValidSignature",
        "InfinityNormViolation",
        "InvalidHintsEncoding",
        "ModifiedSignature",
        "IncorrectPublicKeyLength",
        "IncorrectSignatureLength",
    ] {
        assert!(seen.contains(flag), "no case flagged {flag}");
    }
}
