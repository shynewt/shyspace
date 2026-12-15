//! What a push endpoint and its keys must look like before this device
//! keeps them, or a member's address with them counts: an https URL on
//! port 443 at a DNS name, with no user info, at most 512 bytes, and an
//! RFC 8291 key and auth secret of the right shape. Where the name
//! resolves to is checked when sending.

use anyhow::{Context, Result, ensure};
use reqwest::Url;
use web_push_native::p256::PublicKey;

pub const MAX_ENDPOINT_BYTES: usize = 512;
const PUSH_KEY_BYTES: usize = 65;
const PUSH_AUTH_BYTES: usize = 16;

pub fn check_endpoint(endpoint: &str) -> Result<()> {
    ensure!(
        endpoint.len() <= MAX_ENDPOINT_BYTES,
        "a push endpoint longer than {MAX_ENDPOINT_BYTES} bytes"
    );
    let url = Url::parse(endpoint).context("a push endpoint that isn't a URL")?;
    ensure!(url.scheme() == "https", "a push endpoint that isn't https");
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "a push endpoint with user info"
    );
    // The parser drops the default port, so only 443 is left unnamed.
    ensure!(url.port().is_none(), "a push endpoint on a port other than 443");
    ensure!(
        url.domain().is_some(),
        "a push endpoint at an IP address, not a name"
    );
    Ok(())
}

/// The push service's key (an uncompressed P-256 point) and auth secret.
pub fn check_push_keys(key: &[u8], auth: &[u8]) -> Result<()> {
    ensure!(
        key.len() == PUSH_KEY_BYTES && key.first() == Some(&4),
        "a push key that isn't an uncompressed P-256 point"
    );
    PublicKey::from_sec1_bytes(key)
        .ok()
        .context("a push key that isn't on the P-256 curve")?;
    ensure!(
        auth.len() == PUSH_AUTH_BYTES,
        "a push auth secret that isn't 16 bytes"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_push_services_https_endpoint_is_kept() {
        for endpoint in [
            "https://fcm.googleapis.com/fcm/send/abc:APA91b-token",
            "https://ntfy.sh/upAbC123?up=1",
            "https://push.example:443/x",
        ] {
            check_endpoint(endpoint).unwrap();
        }
    }

    #[test]
    fn an_endpoint_anywhere_else_is_refused() {
        let too_long = format!("https://push.example/{}", "a".repeat(MAX_ENDPOINT_BYTES));
        for endpoint in [
            "http://push.example/x",
            "https://push.example:8443/x",
            "https://user:secret@push.example/x",
            "https://user@push.example/x",
            "https://127.0.0.1/x",
            "https://127.1/x",
            "https://[::1]/x",
            "https://[::ffff:10.0.0.1]/x",
            "file:///etc/passwd",
            "not a url",
            too_long.as_str(),
        ] {
            assert!(check_endpoint(endpoint).is_err(), "{endpoint}");
        }
    }
}
