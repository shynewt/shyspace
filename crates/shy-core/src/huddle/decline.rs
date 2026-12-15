//! The signed "I declined this call" a device sends straight to its person's
//! other devices, so they stop ringing too. Kept in memory only, and never
//! sent to the caller.

use anyhow::{Context, Result, ensure};
use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};

use super::ring::Call;
use crate::ops::MAX_ID_CHARS;

const SIGNATURE_DOMAIN: &str = "shyspace huddle decline v1";

/// What a decline says, before it is signed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclineBody {
    /// The device that declined.
    pub device: PublicKey,
    pub call: Call,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decline {
    pub body: DeclineBody,
    pub signature: Vec<u8>,
}

impl Decline {
    /// Signs the decline of `call` by the device `identity`, for this
    /// workspace only.
    pub fn sign(identity: &SecretKey, workspace_id: &str, call: Call) -> Result<Self> {
        let body = DeclineBody {
            device: identity.public(),
            call,
        };
        let bytes = signed_bytes(workspace_id, &body)?;
        Ok(Self {
            signature: identity.sign(&bytes).to_bytes().to_vec(),
            body,
        })
    }

    /// Checks the signature and the shape. Whose device sent it, and whether
    /// its call is ringing, are the receiver's to check.
    pub fn verify(&self, workspace_id: &str) -> Result<()> {
        let channel = &self.body.call.channel;
        ensure!(
            !channel.is_empty() && channel.len() <= MAX_ID_CHARS,
            "a decline names no real channel"
        );
        let signature: [u8; 64] = self
            .signature
            .as_slice()
            .try_into()
            .context("malformed decline signature")?;
        self.body
            .device
            .verify(
                &signed_bytes(workspace_id, &self.body)?,
                &Signature::from_bytes(&signature),
            )
            .context("bad decline signature")
    }
}

fn signed_bytes(workspace_id: &str, body: &DeclineBody) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(SIGNATURE_DOMAIN, workspace_id, body))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::huddle::beacon::MAX_BEACON_BYTES;

    fn call(caller: &SecretKey) -> Call {
        Call {
            channel: "dm".into(),
            caller: caller.public(),
            session: [1; 16],
        }
    }

    #[test]
    fn a_signed_decline_verifies_for_its_workspace_only() {
        let (ada, bob) = (SecretKey::generate(), SecretKey::generate());
        let decline = Decline::sign(&bob, "w1", call(&ada)).unwrap();
        decline.verify("w1").unwrap();
        assert!(decline.verify("w2").is_err());
    }

    #[test]
    fn a_changed_field_breaks_the_signature() {
        let (ada, bob, carol) = (
            SecretKey::generate(),
            SecretKey::generate(),
            SecretKey::generate(),
        );
        let decline = Decline::sign(&bob, "w1", call(&ada)).unwrap();
        let mut borrowed = decline.clone();
        borrowed.body.device = carol.public();
        assert!(borrowed.verify("w1").is_err());
        let mut later_call = decline.clone();
        later_call.body.call.session = [2; 16];
        assert!(later_call.verify("w1").is_err());
        let mut other_caller = decline;
        other_caller.body.call.caller = carol.public();
        assert!(other_caller.verify("w1").is_err());
    }

    #[test]
    fn a_decline_fits_where_a_beacon_does() {
        let (ada, bob) = (SecretKey::generate(), SecretKey::generate());
        let longest = Call {
            channel: "c".repeat(MAX_ID_CHARS),
            ..call(&ada)
        };
        let decline = Decline::sign(&bob, "w1", longest).unwrap();
        assert!(postcard::to_stdvec(&decline).unwrap().len() < MAX_BEACON_BYTES / 2);
    }
}
