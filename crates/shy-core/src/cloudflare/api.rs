//! The few calls to Cloudflare's API that setting up a bucket needs. The
//! code that allows them is held only here, in memory, and never part of an
//! error.

use std::{
    fmt,
    sync::atomic::{AtomicI64, Ordering},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use reqwest::{
    Method,
    header::{AUTHORIZATION, CONTENT_TYPE, DATE, HeaderValue},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tracing::warn;
use zeroize::Zeroizing;

use crate::transport::{passes::StorageKey, server_text::printable};

use super::{Place, dates::http_date};

const API: &str = "https://api.cloudflare.com/client/v4";
const ANSWER_LIMIT: Duration = Duration::from_secs(30);
/// The list of permissions, the longest answer, is a few hundred kilobytes.
const MAX_ANSWER_SIZE: usize = 4 * 1024 * 1024;
const MAX_REASON_CHARS: usize = 200;
const TOKENS_PER_PAGE: usize = 50;
const MAX_TOKEN_PAGES: usize = 40;
const R2_IS_OFF: i64 = 10_042;
const UNEXPECTED: &str = "Cloudflare's answer wasn't what shyspace expected.";
const NO_ANSWER: &str = "Cloudflare didn't answer. Check your internet connection and try again.";
const CODE_REFUSED: &str = "Cloudflare doesn't accept this code. Cancel, make a new one and paste it.";
const TURN_ON_R2: &str = "R2 isn't turned on in your Cloudflare account. Turn it on, then try again.";

/// Cloudflare refusing a call, as the person should read it.
#[derive(Debug)]
pub(super) struct Refusal {
    status: u16,
    code: Option<i64>,
    reason: String,
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.code == Some(R2_IS_OFF) {
            return formatter.write_str(TURN_ON_R2);
        }
        if self.status == 401 {
            return formatter.write_str(CODE_REFUSED);
        }
        write!(
            formatter,
            "Cloudflare refused with error {}: {}",
            self.status, self.reason
        )
    }
}

impl std::error::Error for Refusal {}

/// Whether Cloudflare refused with this HTTP status.
pub(super) fn has_status(error: &anyhow::Error, status: u16) -> bool {
    error
        .downcast_ref::<Refusal>()
        .is_some_and(|refusal| refusal.status == status)
}

#[derive(Deserialize)]
struct Answer<T> {
    result: Option<T>,
}

#[derive(Deserialize)]
struct Refused {
    #[serde(default)]
    errors: Vec<Reason>,
}

#[derive(Deserialize)]
struct Reason {
    code: Option<i64>,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct HasId {
    id: String,
}

#[derive(Deserialize)]
struct Named {
    id: String,
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct MadeToken {
    id: String,
    value: String,
}

#[derive(Deserialize)]
pub(super) struct Token {
    name: String,
    expires_on: Option<String>,
    not_before: Option<String>,
    /// Addresses it may be used from.
    condition: Option<Value>,
    policies: Vec<Policy>,
}

#[derive(Deserialize)]
struct Policy {
    effect: String,
    permission_groups: Vec<Named>,
    resources: Value,
}

impl Token {
    pub(super) fn has_right(&self, name: &str) -> bool {
        self.policies.iter().any(|policy| {
            policy.effect == "allow" && policy.permission_groups.iter().any(|group| group.name == name)
        })
    }

    /// Whether it stops working by `time` already.
    pub(super) fn expires_by(&self, time: &str) -> bool {
        // Both are UTC dates in the same format, whose order is their text's.
        self.expires_on.as_deref().is_some_and(|expiry| expiry <= time)
    }
}

/// What a new key may do with the objects of one bucket.
#[derive(Clone, Copy)]
pub(super) enum Right {
    ReadAndWrite,
    Read,
}

impl Right {
    /// The name of Cloudflare's permission.
    fn permission(self) -> &'static str {
        match self {
            Self::ReadAndWrite => "Workers R2 Storage Bucket Item Write",
            Self::Read => "Workers R2 Storage Bucket Item Read",
        }
    }
}

/// The API, called with the code.
pub(super) struct Api {
    http: reqwest::Client,
    base: String,
    authorization: Zeroizing<String>,
    /// When Cloudflare last answered, by its own clock; 0 before it has.
    answered_at: AtomicI64,
}

impl Api {
    pub(super) fn new(code: &str) -> Result<Self> {
        Self::at(API, code)
    }

    pub(super) fn at(base: &str, code: &str) -> Result<Self> {
        Ok(Self {
            // A redirect could take the code somewhere else.
            http: reqwest::Client::builder()
                .timeout(ANSWER_LIMIT)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .context("preparing the connection to Cloudflare")?,
            base: base.to_owned(),
            authorization: Zeroizing::new(format!("Bearer {code}")),
            answered_at: AtomicI64::new(0),
        })
    }

    async fn call(&self, method: Method, path: &str, place: Place, body: Option<Value>) -> Result<Vec<u8>> {
        let mut authorization =
            HeaderValue::from_str(&self.authorization).map_err(|_| anyhow!(CODE_REFUSED))?;
        authorization.set_sensitive(true);
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header(AUTHORIZATION, authorization);
        if let Some(jurisdiction) = place.jurisdiction() {
            request = request.header("cf-r2-jurisdiction", jurisdiction);
        }
        if let Some(body) = body {
            request = request
                .header(CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(&body)?);
        }
        let unanswered = |error: reqwest::Error| {
            warn!("no answer from Cloudflare: {}", error.without_url());
            anyhow!(NO_ANSWER)
        };
        let mut response = request.send().await.map_err(unanswered)?;
        let status = response.status();
        let date = response.headers().get(DATE).and_then(|date| date.to_str().ok());
        if let Some(seconds) = date.and_then(http_date) {
            self.answered_at.store(seconds, Ordering::Relaxed);
        }
        let mut answer = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(unanswered)? {
            ensure!(
                answer.len() + chunk.len() <= MAX_ANSWER_SIZE,
                "Cloudflare's answer is too large"
            );
            answer.extend_from_slice(&chunk);
        }
        if status.is_success() {
            return Ok(answer);
        }
        let reason = serde_json::from_slice::<Refused>(&answer)
            .ok()
            .and_then(|refused| refused.errors.into_iter().next());
        bail!(Refusal {
            status: status.as_u16(),
            code: reason.as_ref().and_then(|reason| reason.code),
            reason: reason.map_or_else(
                || "it gave no reason".to_owned(),
                |reason| printable(&reason.message, MAX_REASON_CHARS)
            ),
        })
    }

    /// Seconds since 1970 by Cloudflare's clock, at its last answer.
    pub(super) fn answered_at(&self) -> Result<i64> {
        let seconds = self.answered_at.load(Ordering::Relaxed);
        ensure!(seconds > 0, UNEXPECTED);
        Ok(seconds)
    }

    async fn ask<T: DeserializeOwned>(&self, method: Method, path: &str, body: Option<Value>) -> Result<T> {
        let answer = self.call(method, path, Place::Anywhere, body).await?;
        // The parser's own message can quote the answer, which may hold a key.
        serde_json::from_slice::<Answer<T>>(&answer)
            .ok()
            .and_then(|answer| answer.result)
            .ok_or_else(|| anyhow!(UNEXPECTED))
    }

    /// The one account the code is for.
    pub(super) async fn account(&self) -> Result<String> {
        let accounts: Vec<HasId> = self.ask(Method::GET, "/accounts", None).await?;
        let [account] = accounts.as_slice() else {
            bail!(
                "This code isn't for one account. Cancel, and make a new one with the page shyspace opens."
            );
        };
        // It becomes part of the bucket's address.
        checked_id(&account.id)
    }

    pub(super) async fn own_id(&self, account: &str) -> Result<String> {
        let own: HasId = self
            .ask(Method::GET, &format!("/accounts/{account}/tokens/verify"), None)
            .await?;
        checked_id(&own.id)
    }

    pub(super) async fn token(&self, account: &str, id: &str) -> Result<Token> {
        self.ask(Method::GET, &format!("/accounts/{account}/tokens/{id}"), None)
            .await
    }

    /// Makes `token` stop working at `time`, keeping its other limits.
    pub(super) async fn expire_at(&self, account: &str, id: &str, token: &Token, time: &str) -> Result<()> {
        let policies: Vec<Value> = token
            .policies
            .iter()
            .map(|policy| {
                let groups: Vec<Value> = policy
                    .permission_groups
                    .iter()
                    .map(|group| json!({ "id": group.id }))
                    .collect();
                json!({ "effect": policy.effect, "permission_groups": groups, "resources": policy.resources })
            })
            .collect();
        let mut body = json!({ "name": token.name, "policies": policies, "expires_on": time });
        if let Some(condition) = &token.condition {
            body["condition"] = condition.clone();
        }
        if let Some(not_before) = &token.not_before {
            body["not_before"] = json!(not_before);
        }
        let path = format!("/accounts/{account}/tokens/{id}");
        self.call(Method::PUT, &path, Place::Anywhere, Some(body)).await?;
        ensure!(
            self.token(account, id).await?.expires_by(time),
            "Cloudflare didn't limit how long the code works. Try again."
        );
        Ok(())
    }

    /// Makes the bucket; one already there under this random name is ours,
    /// from a try whose answer got lost.
    pub(super) async fn make_bucket(&self, account: &str, bucket: &str, place: Place) -> Result<()> {
        let path = format!("/accounts/{account}/r2/buckets");
        match self
            .call(Method::POST, &path, place, Some(json!({ "name": bucket })))
            .await
        {
            Err(error) if !has_status(&error, 409) => Err(error),
            _ => Ok(()),
        }
    }

    /// Keeps everything in `folders` from being deleted or replaced; with
    /// none, nothing is kept any more.
    pub(super) async fn lock(
        &self,
        account: &str,
        bucket: &str,
        place: Place,
        folders: &[String],
    ) -> Result<()> {
        let rules: Vec<Value> = folders
            .iter()
            .map(|folder| {
                json!({
                    "id": "shyspace messages",
                    "enabled": true,
                    "prefix": folder,
                    "condition": { "type": "Indefinite" },
                })
            })
            .collect();
        let path = format!("/accounts/{account}/r2/buckets/{bucket}/lock");
        self.call(Method::PUT, &path, place, Some(json!({ "rules": rules })))
            .await?;
        Ok(())
    }

    pub(super) async fn delete_bucket(&self, account: &str, bucket: &str, place: Place) -> Result<()> {
        let path = format!("/accounts/{account}/r2/buckets/{bucket}");
        gone(self.call(Method::DELETE, &path, place, None).await)
    }

    /// Makes a key for the objects of one bucket and nothing else.
    pub(super) async fn make_key(
        &self,
        account: &str,
        name: &str,
        bucket: &str,
        place: Place,
        right: Right,
    ) -> Result<StorageKey> {
        let groups: Vec<Named> = self
            .ask(
                Method::GET,
                &format!("/accounts/{account}/tokens/permission_groups"),
                None,
            )
            .await?;
        let group = groups
            .iter()
            .find(|group| group.name == right.permission())
            .context("Cloudflare doesn't offer the permission the keys need.")?;
        let jurisdiction = place.jurisdiction().unwrap_or("default");
        let resource = format!("com.cloudflare.edge.r2.bucket.{account}_{jurisdiction}_{bucket}");
        let body = json!({
            "name": name,
            "policies": [{
                "effect": "allow",
                "permission_groups": [{ "id": group.id }],
                "resources": { resource: "*" },
            }],
        });
        let made: MadeToken = self
            .ask(Method::POST, &format!("/accounts/{account}/tokens"), Some(body))
            .await?;
        let value = Zeroizing::new(made.value);
        Ok(StorageKey {
            access_key_id: checked_id(&made.id)?,
            secret_access_key: hex::encode(aws_lc_rs::digest::digest(
                &aws_lc_rs::digest::SHA256,
                value.as_bytes(),
            )),
        })
    }

    /// Deletes every key called one of `names`, also those whose answer got lost.
    pub(super) async fn delete_keys_named(&self, account: &str, names: &[String]) -> Result<()> {
        let mut found = Vec::new();
        for page in 1..=MAX_TOKEN_PAGES {
            let path = format!("/accounts/{account}/tokens?per_page={TOKENS_PER_PAGE}&page={page}");
            let tokens: Vec<Named> = self.ask(Method::GET, &path, None).await?;
            let is_last = tokens.len() < TOKENS_PER_PAGE;
            found.extend(tokens.into_iter().filter(|token| names.contains(&token.name)));
            if is_last {
                break;
            }
        }
        for token in found {
            self.delete_token(account, &checked_id(&token.id)?).await?;
        }
        Ok(())
    }

    pub(super) async fn delete_token(&self, account: &str, id: &str) -> Result<()> {
        let path = format!("/accounts/{account}/tokens/{id}");
        gone(self.call(Method::DELETE, &path, Place::Anywhere, None).await)
    }
}

/// A delete that finds nothing has nothing left to do.
fn gone(deleted: Result<Vec<u8>>) -> Result<()> {
    match deleted {
        Err(error) if !has_status(&error, 404) => Err(error),
        _ => Ok(()),
    }
}

/// An id from Cloudflare, which goes into addresses: 32 hex digits.
fn checked_id(id: &str) -> Result<String> {
    ensure!(
        id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
        UNEXPECTED
    );
    Ok(id.to_owned())
}
