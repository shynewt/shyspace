//! Write passes: Cloudflare R2 temporary credentials, signed on a device
//! that holds the bucket's main key, with no request to Cloudflare. A pass
//! can only do what it names (here: write and delete in some folders), and
//! R2 refuses it seven days after its `iat`, whatever its `exp` says.
//!
//! A pass is a JWT signed with the main key's secret. Its S3 credentials
//! follow from it: the main key's id, the JWT's SHA-256 as the secret, and
//! the JWT itself as the session token.

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use aws_lc_rs::{
    digest::{SHA256, digest},
    hmac,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde::{Deserialize, Serialize};

use super::bucket::BucketConfig;

/// How long after its date R2 takes a pass.
pub const PASS_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// R2 refuses a pass dated ahead of its clock, so each is dated a little
/// back: a device whose clock runs this far ahead still signs good ones.
const DATED_BACK_MS: i64 = 15 * 60 * 1000;
const R2_HOST: &str = ".r2.cloudflarestorage.com";
const WRITE_ACTIONS: [&str; 2] = ["PutObject", "DeleteObject"];
const JWT_HEADER: &str = r#"{"alg":"HS256","typ":"JWT"}"#;

/// What a pass says, in R2's words.
#[derive(Serialize)]
struct Claims<'a> {
    bucket: &'a str,
    sub: &'a str,
    iss: &'a str,
    aud: &'a str,
    iat: i64,
    exp: i64,
    actions: [&'a str; 2],
    paths: Paths<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Paths<'a> {
    prefix_paths: &'a [String],
    object_paths: &'a [String],
}

/// A key made at the storage provider.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageKey {
    pub access_key_id: String,
    pub secret_access_key: String,
}

/// Never prints the secret, so a stray `{:?}` can't leak it.
impl std::fmt::Debug for StorageKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StorageKey")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<hidden>")
            .finish()
    }
}

/// The credentials of a write pass.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WritePass {
    pub key: StorageKey,
    pub session_token: String,
    /// The date in it, which its lifetime counts from.
    pub dated_ms: i64,
}

impl std::fmt::Debug for WritePass {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WritePass")
            .field("key", &self.key)
            .field("dated_ms", &self.dated_ms)
            .finish_non_exhaustive()
    }
}

/// Where a pass may write, as full object keys in the bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Places {
    /// Folders, each ending in a slash.
    pub folders: Vec<String>,
    pub objects: Vec<String>,
}

fn lifetime_ms() -> i64 {
    i64::try_from(PASS_LIFETIME.as_millis()).expect("a week in milliseconds fits")
}

/// Whether the bucket is in a Cloudflare R2 account, the one provider whose
/// passes this app can sign.
pub fn can_have_passes(settings: &BucketConfig) -> bool {
    r2_host(settings).is_ok()
}

/// The endpoint's host, `<account>[.<jurisdiction>].r2.cloudflarestorage.com`.
fn r2_host(settings: &BucketConfig) -> Result<String> {
    let url = reqwest::Url::parse(&settings.endpoint_url()?).context("reading the bucket endpoint")?;
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let is_r2 = url.scheme() == "https"
        && host
            .strip_suffix(R2_HOST)
            .is_some_and(|account| !account.is_empty());
    ensure!(is_r2, "write passes work with Cloudflare R2 only");
    Ok(host)
}

/// Signs a pass with `main_key` that can write and delete in `places` of
/// the bucket in `settings`, and nothing else.
pub fn sign_write_pass(
    settings: &BucketConfig,
    main_key: &StorageKey,
    places: &Places,
    now_ms: i64,
) -> Result<WritePass> {
    ensure!(
        places.folders.iter().all(|folder| folder.ends_with('/')),
        "a folder in a pass must end in a slash, or it covers its look-alikes too"
    );
    let host = r2_host(settings)?;
    let account = host.split('.').next().unwrap_or_default();
    let dated_seconds = (now_ms - DATED_BACK_MS) / 1000;
    let claims = Claims {
        bucket: &settings.bucket,
        sub: account,
        iss: &main_key.access_key_id,
        aud: &host,
        iat: dated_seconds,
        exp: dated_seconds + lifetime_ms() / 1000,
        actions: WRITE_ACTIONS,
        paths: Paths {
            prefix_paths: &places.folders,
            object_paths: &places.objects,
        },
    };
    let signed = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(JWT_HEADER),
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?)
    );
    let key = hmac::Key::new(hmac::HMAC_SHA256, main_key.secret_access_key.as_bytes());
    let signature = hmac::sign(&key, signed.as_bytes());
    let jwt = format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature));
    Ok(WritePass {
        key: StorageKey {
            access_key_id: main_key.access_key_id.clone(),
            secret_access_key: hex::encode(digest(&SHA256, jwt.as_bytes())),
        },
        session_token: STANDARD.encode(format!("jwt/{jwt}")),
        dated_ms: dated_seconds * 1000,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(endpoint: &str) -> BucketConfig {
        BucketConfig {
            endpoint: endpoint.into(),
            region: "auto".into(),
            bucket: "acme".into(),
            access_key_id: "reading".into(),
            secret_access_key: "reading-secret".into(),
        }
    }

    fn main_key() -> StorageKey {
        StorageKey {
            access_key_id: "main".into(),
            secret_access_key: "main-secret".into(),
        }
    }

    fn places() -> Places {
        Places {
            folders: vec!["workspace/ops/ada/".into()],
            objects: vec!["workspace/heads/ada".into()],
        }
    }

    /// The secret comes from the Python script whose passes a real R2 bucket
    /// took and held to their limits, given the same made-up key and date.
    #[test]
    fn a_pass_is_what_r2_expects() {
        let now_ms = 1_800_000_900_000;
        let pass = sign_write_pass(
            &settings("https://0123abc.eu.r2.cloudflarestorage.com"),
            &main_key(),
            &places(),
            now_ms,
        )
        .unwrap();

        let token = String::from_utf8(STANDARD.decode(&pass.session_token).unwrap()).unwrap();
        let jwt = token.strip_prefix("jwt/").unwrap();
        let claims = URL_SAFE_NO_PAD.decode(jwt.split('.').nth(1).unwrap()).unwrap();
        assert_eq!(
            String::from_utf8(claims).unwrap(),
            concat!(
                r#"{"bucket":"acme","sub":"0123abc","iss":"main","#,
                r#""aud":"0123abc.eu.r2.cloudflarestorage.com","iat":1800000000,"exp":1800604800,"#,
                r#""actions":["PutObject","DeleteObject"],"#,
                r#""paths":{"prefixPaths":["workspace/ops/ada/"],"objectPaths":["workspace/heads/ada"]}}"#,
            )
        );
        assert_eq!(pass.key.access_key_id, "main");
        assert_eq!(
            pass.key.secret_access_key,
            "b83c3298122e66248373373e81cbeea8be5ad2a274dcb612e5341b92c42e9344"
        );
    }

    #[test]
    fn only_r2_over_https_can_have_passes() {
        for (endpoint, can) in [
            ("https://0123abc.r2.cloudflarestorage.com", true),
            ("0123abc.EU.r2.cloudflarestorage.com", true),
            ("https://r2.cloudflarestorage.com", false),
            ("https://0123abc.r2.cloudflarestorage.com.example.org", false),
            ("https://s3.fr-par.scw.cloud", false),
            ("http://localhost:9000", false),
        ] {
            assert_eq!(can_have_passes(&settings(endpoint)), can, "{endpoint}");
        }
    }

    /// `ops/ada` would cover `ops/adam` too.
    #[test]
    fn a_folder_without_its_slash_is_refused() {
        let places = Places {
            folders: vec!["workspace/ops/ada".into()],
            objects: Vec::new(),
        };
        let settings = settings("https://0123abc.r2.cloudflarestorage.com");
        assert!(sign_write_pass(&settings, &main_key(), &places, 0).is_err());
    }

    #[test]
    fn debug_output_shows_no_secret() {
        let settings = settings("https://0123abc.r2.cloudflarestorage.com");
        let pass = sign_write_pass(&settings, &main_key(), &places(), 0).unwrap();
        let shown = format!("{pass:?} {:?}", main_key());
        assert!(!shown.contains(&pass.session_token) && !shown.contains(&pass.key.secret_access_key));
        assert!(!shown.contains("main-secret"), "{shown}");
    }
}
