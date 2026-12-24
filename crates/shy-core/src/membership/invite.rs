//! Invites. A code is single-use, expires, and carries no credentials: only
//! two presigned links, one to post a join request and one to fetch the
//! admin's answer. Bucket credentials reach the newcomer inside the encrypted
//! answer, after the admin approves.

use std::future::Future;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use iroh::PublicKey;
use serde::{Deserialize, Serialize};

use super::{
    code_version::CodeKind,
    device::{BoundFreeze, DeviceRecord},
    keyring::KeyHistory,
};
use crate::{
    signing::{Scheme, SignerId},
    transport::bucket::BucketConfig,
};

/// The version of an invite to a workspace without write passes.
const WITHOUT_PASSES: u32 = 5;
const INVITE: CodeKind = CodeKind {
    tag: "shy",
    version: 6,
    oldest_accepted: 5,
    name: "invite",
    if_older: "Ask for an invite from a workspace set up with this version.",
    unrecognised: "not a shyspace invite code",
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Invite {
    pub workspace_id: String,
    pub workspace_name: String,
    pub admin: PublicKey,
    /// The hash of the admin's ML-DSA key: the answer must be signed with
    /// it, and the Welcome's admin must pin it.
    pub admin_key_hash: [u8; 32],
    /// The admin's MLS signature key, so a joiner can tell a genuine Welcome
    /// from one forged by someone else with bucket access.
    pub admin_mls_key: Vec<u8>,
    pub token: String,
    pub expires_ms: i64,
    pub request_url: String,
    pub answer_url: String,
    /// The admin's key for this invite's join request (see `request_seal`).
    pub request_key: Vec<u8>,
}

impl Invite {
    pub fn admin_signer(&self) -> SignerId {
        SignerId {
            ed25519: self.admin,
            scheme: Scheme::Ed25519MlDsa65,
            key_hash: self.admin_key_hash,
        }
    }

    pub fn encode(&self) -> Result<String> {
        self.encode_after(&INVITE.prefix_of(WITHOUT_PASSES))
    }

    /// The code to a workspace with write passes, where an app from before
    /// them would join and then have no way to upload.
    pub fn encode_where_passes_are_on(&self) -> Result<String> {
        self.encode_after(&INVITE.prefix())
    }

    fn encode_after(&self, prefix: &str) -> Result<String> {
        Ok(format!(
            "{prefix}{}",
            URL_SAFE_NO_PAD.encode(postcard::to_stdvec(self)?)
        ))
    }

    pub fn decode(code: &str) -> Result<Self> {
        let (_, payload) = INVITE.payload(code.trim())?;
        let bytes = URL_SAFE_NO_PAD
            .decode(payload)
            .context("invite code is damaged")?;
        postcard::from_bytes(&bytes).context("invite code is damaged")
    }
}

/// What a joiner posts through the request link.
#[derive(Debug, Serialize, Deserialize)]
pub struct JoinRequest {
    pub key_package: Vec<u8>,
    /// The joiner's hybrid signature over their whole key package
    /// (`mls::identity_binding`).
    pub binding: Vec<u8>,
    /// Shown to the admin when deciding; the joiner's profile op sets it for real.
    pub name: String,
    pub is_bot: bool,
}

impl JoinRequest {
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        Ok(postcard::from_bytes(bytes)?)
    }
}

/// The admin's answer to a join request. Both kinds carry the admin's
/// hybrid signature, made with the key the invite pins: someone with the
/// bucket keys could otherwise strip or change an acceptance and spend the
/// joiner's key, or have a joiner throw away the key the admin is about to
/// approve.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Answer {
    /// See [`declined_bytes`].
    Rejected { signature: Vec<u8> },
    /// An MLS Welcome, and the grant encrypted for the group (the newcomer
    /// can decrypt it once the Welcome has made them a member), signed with
    /// [`accepted_bytes`]. The Welcome needs the device map's digest as a
    /// pre-shared key, so the answer carries it.
    Accepted {
        welcome: Vec<u8>,
        sealed_grant: Vec<u8>,
        map_digest: [u8; 32],
        signature: Vec<u8>,
    },
}

/// What the admin signs to accept `requester`'s request. Checked before the
/// Welcome is used: MLS deletes the joiner's key as it reads the Welcome, so
/// a swapped digest or grant would leave the real answer nothing to open.
pub(crate) fn accepted_bytes(
    workspace_id: &str,
    token: &str,
    requester: &PublicKey,
    map_digest: &[u8; 32],
    welcome: &[u8],
    sealed_grant: &[u8],
) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(
        "shyspace join answer v1",
        workspace_id,
        token,
        requester.as_bytes(),
        map_digest,
        blake3::hash(welcome).as_bytes(),
        blake3::hash(sealed_grant).as_bytes(),
    ))?)
}

/// What the admin signs to decline `requester`'s request to join with `token`.
pub(crate) fn declined_bytes(workspace_id: &str, token: &str, requester: &PublicKey) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(
        "shyspace join declined v1",
        workspace_id,
        token,
        requester.as_bytes(),
    ))?)
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Grant {
    pub history: KeyHistory,
    pub bucket: BucketConfig,
    /// When `bucket` was last changed, so older changes replayed later
    /// can't overwrite it.
    pub bucket_lamport: u64,
}

/// The grant every newcomer gets: also the device map, the freezes and the
/// pinned signing keys its digest covers, which the newcomer checks against
/// the digest in the answer before storing anything.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct GrantWithDevices {
    pub grant: Grant,
    pub devices: Vec<DeviceRecord>,
    pub bound_frozen: Vec<BoundFreeze>,
    /// Every pin as the add left them: the digest's, and the newcomer's own.
    pub signing_keys: Vec<SignerId>,
}

impl GrantWithDevices {
    /// The pins the digest binds: the grant's, but the newcomer's own,
    /// which its add brought. Refuses a list naming a member twice or
    /// pinning the newcomer to another key, and one that disagrees with any
    /// credential in the group the newcomer joined (`tree`).
    pub fn pins_before_join(&self, me: &SignerId, tree: &[SignerId]) -> Result<Vec<SignerId>> {
        let mut named: Vec<_> = self
            .signing_keys
            .iter()
            .map(|pin| (*pin.ed25519.as_bytes(), pin.scheme.number()))
            .collect();
        named.sort_unstable();
        ensure!(
            named.windows(2).all(|pair| pair[0] != pair[1]),
            "the grant pins a member's key twice"
        );
        let is_mine = |pin: &SignerId| pin.ed25519 == me.ed25519 && pin.scheme == me.scheme;
        ensure!(
            self.signing_keys.iter().all(|pin| !is_mine(pin) || pin == me),
            "the grant pins this device to another key"
        );
        let pins_before: Vec<SignerId> = self
            .signing_keys
            .iter()
            .filter(|pin| !is_mine(pin))
            .copied()
            .collect();
        for signer in tree {
            ensure!(
                signer == me || pins_before.contains(signer),
                "the grant's pins don't match the group's credentials"
            );
        }
        Ok(pins_before)
    }
}

/// How a joiner reaches the admin before having bucket credentials.
pub trait JoinMailbox: Send + Sync {
    fn post_request(&self, request: Vec<u8>) -> impl Future<Output = Result<()>> + Send;
    /// The admin's answer, once there is one.
    fn fetch_answer(&self) -> impl Future<Output = Result<Option<Vec<u8>>>> + Send;
}

pub(crate) fn ensure_not_expired(invite: &Invite, now_ms: i64) -> Result<()> {
    ensure!(
        now_ms < invite.expires_ms,
        "this invite has expired; ask for a new one"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let invite = Invite {
            workspace_id: "abc".into(),
            workspace_name: "Team".into(),
            admin: iroh::SecretKey::generate().public(),
            admin_key_hash: [3; 32],
            admin_mls_key: vec![1; 32],
            token: "t".into(),
            expires_ms: 10,
            request_url: "https://bucket.example/request?sig".into(),
            answer_url: "https://bucket.example/answer?sig".into(),
            request_key: vec![2; 32],
        };
        assert_eq!(Invite::decode(&invite.encode().unwrap()).unwrap(), invite);
        assert!(Invite::decode("hello").is_err());
        assert!(ensure_not_expired(&invite, 9).is_ok());
        assert!(ensure_not_expired(&invite, 10).is_err());
    }

    fn signer(byte: u8) -> SignerId {
        crate::signing::SigningKeys::derive(&iroh::SecretKey::from_bytes(&[byte; 32]))
            .unwrap()
            .signer_id()
    }

    fn granting(signing_keys: Vec<SignerId>) -> GrantWithDevices {
        GrantWithDevices {
            grant: Grant {
                history: KeyHistory { epochs: Vec::new() },
                bucket: BucketConfig {
                    endpoint: "https://s3.example".into(),
                    region: "eu".into(),
                    bucket: "acme".into(),
                    access_key_id: "id".into(),
                    secret_access_key: "secret".into(),
                },
                bucket_lamport: 0,
            },
            devices: Vec::new(),
            bound_frozen: Vec::new(),
            signing_keys,
        }
    }

    #[test]
    fn a_newcomer_takes_every_pin_but_its_own_from_a_grant_matching_its_group() {
        let (me, ada, bob, gone) = (signer(1), signer(2), signer(3), signer(4));
        let tree = [ada, bob, me];
        let pins = granting(vec![gone, bob, me, ada])
            .pins_before_join(&me, &tree)
            .unwrap();
        assert_eq!(pins, vec![gone, bob, ada]);
        let without_mine = granting(vec![ada, bob]).pins_before_join(&me, &tree).unwrap();
        assert_eq!(without_mine, vec![ada, bob]);
    }

    #[test]
    fn a_grant_whose_pins_disagree_with_the_group_is_refused() {
        let (me, ada, bob) = (signer(1), signer(2), signer(3));
        let tree = [ada, bob, me];
        let bob_elsewhere = SignerId {
            key_hash: signer(9).key_hash,
            ..bob
        };
        let me_elsewhere = SignerId {
            key_hash: signer(9).key_hash,
            ..me
        };
        for refused in [
            vec![ada],
            vec![ada, bob_elsewhere],
            vec![ada, bob, bob_elsewhere],
            vec![ada, bob, bob],
            vec![ada, bob, me_elsewhere],
        ] {
            assert!(
                granting(refused.clone()).pins_before_join(&me, &tree).is_err(),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn an_invite_from_an_older_version_says_to_ask_for_a_new_one() {
        let error = Invite::decode("shy2_AAAA").unwrap_err().to_string();
        assert!(error.contains("older version"), "{error}");
    }
}
