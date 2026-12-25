//! A stand-in for Cloudflare R2 in tests. It has keys that may write or
//! only read, checks write passes the way R2 was seen to (their signature,
//! that they are at most a week old, and that they stay in their places),
//! and signs links. It shares no code with what makes the passes.

use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use aws_lc_rs::{
    digest::{SHA256, digest},
    hmac,
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use futures_lite::stream::{self, StreamExt};
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, ObjectStoreExt,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, memory::InMemory, path::Path,
    prefix::PrefixStore, signer::Signer,
};

use crate::{
    ops::now_ms,
    tests::support::TEST_WORKSPACE_ID,
    transport::{
        bucket::{
            Bucket, BucketConfig, Connector,
            login::{Credentials, Login, SignedIn},
        },
        passes::StorageKey,
    },
};

const HOST: &str = "0123abc.eu.r2.cloudflarestorage.com";
const BUCKET: &str = "acme";
const WEEK_SECONDS: i64 = 7 * 24 * 60 * 60;

#[derive(Debug)]
struct Key {
    secret: String,
    can_write: bool,
}

#[derive(Debug)]
struct Rules {
    host: String,
    bucket: String,
    keys: HashMap<String, Key>,
    /// How far R2's clock runs ahead of the devices', as if time had passed.
    ahead_ms: i64,
    /// Folders the network fails to write in.
    cut_off: Vec<String>,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            host: HOST.into(),
            bucket: BUCKET.into(),
            keys: HashMap::new(),
            ahead_ms: 0,
            cut_off: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct R2 {
    objects: Arc<InMemory>,
    rules: Arc<Mutex<Rules>>,
}

impl R2 {
    pub fn new() -> Self {
        Self {
            objects: Arc::new(InMemory::new()),
            rules: Arc::default(),
        }
    }

    /// Makes a key as the dashboard does: “Object Read & Write” or “Object
    /// Read only”.
    pub fn make_key(&self, name: &str, can_write: bool) -> StorageKey {
        let secret = format!("{name}-secret");
        self.rules.lock().unwrap().keys.insert(
            name.to_owned(),
            Key {
                secret: secret.clone(),
                can_write,
            },
        );
        StorageKey {
            access_key_id: name.to_owned(),
            secret_access_key: secret,
        }
    }

    /// Takes a key Cloudflare's API made.
    pub fn add_key(&self, id: &str, secret: String, can_write: bool) {
        let key = Key { secret, can_write };
        self.rules.lock().unwrap().keys.insert(id.to_owned(), key);
    }

    /// Reached at another address, as a bucket Cloudflare's API made is.
    pub fn move_to(&self, host: String, bucket: String) {
        let mut rules = self.rules.lock().unwrap();
        (rules.host, rules.bucket) = (host, bucket);
    }

    /// Gives a key a new secret, as “Roll” does: its id stays, and what was
    /// signed with the old secret stops working.
    pub fn roll_key(&self, name: &str) -> StorageKey {
        let mut rules = self.rules.lock().unwrap();
        let key = rules.keys.get_mut(name).unwrap();
        key.secret = format!("{name}-rolled");
        StorageKey {
            access_key_id: name.to_owned(),
            secret_access_key: key.secret.clone(),
        }
    }

    pub fn delete_key(&self, name: &str) {
        self.rules.lock().unwrap().keys.remove(name);
    }

    pub fn let_time_pass(&self, ms: i64) {
        self.rules.lock().unwrap().ahead_ms += ms;
    }

    /// Has every write in the workspace's `folders` fail as a bad network
    /// does, until this is called without them.
    pub fn cut_off_writes_in(&self, folders: &[&str]) {
        let folders = folders
            .iter()
            .map(|folder| format!("{TEST_WORKSPACE_ID}/{folder}/"));
        self.rules.lock().unwrap().cut_off = folders.collect();
    }

    pub fn settings(&self, key: &StorageKey) -> BucketConfig {
        BucketConfig {
            endpoint: format!("https://{HOST}"),
            region: "auto".into(),
            bucket: BUCKET.into(),
            access_key_id: key.access_key_id.clone(),
            secret_access_key: key.secret_access_key.clone(),
        }
    }

    /// The test workspace's part of the bucket, with no key asked for.
    pub fn bucket(&self) -> Bucket {
        Bucket::without_signing(Arc::new(PrefixStore::new(
            self.objects.clone(),
            TEST_WORKSPACE_ID,
        )))
    }

    pub async fn put_object(&self, key: &str, bytes: Vec<u8>) {
        self.objects.put(&Path::from(key), bytes.into()).await.unwrap();
    }

    /// Every object's key and bytes, whatever wrote it.
    pub async fn everything(&self) -> Vec<(String, Vec<u8>)> {
        let listed: Vec<_> = self.objects.list(None).collect().await;
        let mut found = Vec::new();
        for object in listed {
            let path = object.unwrap().location;
            let bytes = self.objects.get(&path).await.unwrap().bytes().await.unwrap();
            found.push((path.to_string(), bytes.to_vec()));
        }
        found
    }

    /// What the holder of a presigned link can do.
    /// The keys of what members relayed.
    /// What someone does at Cloudflare's page.
    pub async fn delete_folder(&self, folder: &str) {
        for (key, _) in self.everything().await {
            if key.starts_with(&format!("{folder}/")) {
                self.objects.delete(&Path::from(key)).await.unwrap();
            }
        }
    }

    pub async fn relayed_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.everything().await.into_iter().map(|(key, _)| key).collect();
        keys.retain(|key| key.contains("/relays/by/"));
        keys
    }

    pub async fn put_through(&self, link: &str, bytes: Vec<u8>) -> Result<()> {
        let path = self.linked(link, "PUT")?;
        self.objects.put(&path, bytes.into()).await?;
        Ok(())
    }

    pub async fn get_through(&self, link: &str) -> Result<Option<Vec<u8>>> {
        let path = self.linked(link, "GET")?;
        match self.objects.get(&path).await {
            Ok(found) => Ok(Some(found.bytes().await?.to_vec())),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// The object a link signed here is for, while its key and time last.
    fn linked(&self, link: &str, method: &str) -> Result<Path> {
        let link: reqwest::Url = link.parse()?;
        let rules = self.rules.lock().unwrap();
        let parameter = |name: &str| {
            let found = link.query_pairs().find(|(key, _)| key == name);
            found.map(|(_, value)| value.into_owned()).unwrap_or_default()
        };
        let now = (now_ms()? + rules.ahead_ms) / 1000;
        ensure!(rules.keys.contains_key(&parameter("key")), "InvalidAccessKeyId");
        ensure!(parameter("method") == method, "SignatureDoesNotMatch");
        ensure!(now < parameter("until").parse::<i64>()?, "the link has expired");
        let path = link.path().trim_start_matches('/');
        let object = path.strip_prefix(BUCKET).and_then(|path| path.strip_prefix('/'));
        Ok(Path::from(object.context("another bucket's link")?))
    }

    pub fn connector(&self) -> Connector {
        let r2 = self.clone();
        Arc::new(move |workspace_id: &str, login: &Login| {
            login.connect_with(|credentials| {
                let guarded = Arc::new(Guarded {
                    objects: r2.objects.clone(),
                    rules: r2.rules.clone(),
                    key: OwnedCredentials::from(credentials),
                });
                Ok(SignedIn::new(guarded.clone(), guarded, workspace_id))
            })
        })
    }
}

#[derive(Debug, Clone)]
struct OwnedCredentials {
    access_key_id: String,
    secret_access_key: String,
    session_token: Option<String>,
}

impl From<Credentials<'_>> for OwnedCredentials {
    fn from(credentials: Credentials<'_>) -> Self {
        Self {
            access_key_id: credentials.access_key_id.to_owned(),
            secret_access_key: credentials.secret_access_key.to_owned(),
            session_token: credentials.session_token.map(str::to_owned),
        }
    }
}

#[derive(Debug)]
struct Guarded {
    objects: Arc<InMemory>,
    rules: Arc<Mutex<Rules>>,
    key: OwnedCredentials,
}

enum Access<'a> {
    Read,
    Write(&'a Path),
}

impl fmt::Display for Guarded {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("stand-in for R2")
    }
}

impl Guarded {
    fn check(&self, access: Access<'_>) -> object_store::Result<()> {
        let path = match &access {
            Access::Read => String::new(),
            Access::Write(path) => path.to_string(),
        };
        let is_cut_off = {
            let rules = self.rules.lock().unwrap();
            rules.cut_off.iter().any(|folder| path.starts_with(folder))
        };
        if is_cut_off {
            return Err(object_store::Error::Generic {
                store: "stand-in for R2",
                source: "the connection broke".into(),
            });
        }
        self.why_refused(access).map_or(Ok(()), |reason| {
            Err(object_store::Error::PermissionDenied {
                path,
                source: reason.into(),
            })
        })
    }

    fn why_refused(&self, access: Access<'_>) -> Option<String> {
        let rules = self.rules.lock().unwrap();
        let Some(key) = rules.keys.get(&self.key.access_key_id) else {
            return Some("InvalidAccessKeyId".into());
        };
        let Some(token) = &self.key.session_token else {
            if key.secret != self.key.secret_access_key {
                return Some("SignatureDoesNotMatch".into());
            }
            let is_allowed = key.can_write || matches!(access, Access::Read);
            return (!is_allowed).then(|| "AccessDenied: the key only reads".into());
        };
        self.why_pass_refused(token, key, &rules, access)
    }

    fn why_pass_refused(&self, token: &str, key: &Key, rules: &Rules, access: Access<'_>) -> Option<String> {
        let decoded = STANDARD.decode(token).expect("a token R2 can read is in base64");
        let token = String::from_utf8(decoded).unwrap();
        let jwt = token.strip_prefix("jwt/").expect("a token R2 can read");
        if hex::encode(digest(&SHA256, jwt.as_bytes())) != self.key.secret_access_key {
            return Some("SignatureDoesNotMatch".into());
        }
        let (signed, signature) = jwt.rsplit_once('.').unwrap();
        let signing_key = hmac::Key::new(hmac::HMAC_SHA256, key.secret.as_bytes());
        let signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
        if hmac::verify(&signing_key, signed.as_bytes(), &signature).is_err() {
            return Some("the pass isn't signed with the key".into());
        }
        let claims = URL_SAFE_NO_PAD.decode(signed.split_once('.').unwrap().1).unwrap();
        let claims: serde_json::Value = serde_json::from_slice(&claims).unwrap();
        assert_eq!(claims["bucket"], rules.bucket);
        assert_eq!(claims["aud"], rules.host);
        assert_eq!(claims["sub"], rules.host.split('.').next().unwrap());
        assert_eq!(
            claims["actions"],
            serde_json::json!(["PutObject", "DeleteObject"])
        );
        let now = (now_ms().unwrap() + rules.ahead_ms) / 1000;
        let issued = claims["iat"].as_i64().unwrap();
        if now >= issued + WEEK_SECONDS || now < issued - 3600 {
            return Some("the pass is over".into());
        }
        let Access::Write(path) = access else {
            return Some("the pass doesn't read".into());
        };
        let paths =
            |kind: &str| -> Vec<String> { serde_json::from_value(claims["paths"][kind].clone()).unwrap() };
        let is_in_its_places = paths("prefixPaths")
            .iter()
            .any(|folder| path.as_ref().starts_with(folder.as_str()))
            || paths("objectPaths").iter().any(|object| object == path.as_ref());
        (!is_in_its_places).then(|| "outside the pass's places".into())
    }

    /// As the S3 client reports a refused listing: a plain error, not a
    /// refusal (only single-object requests carry the status).
    fn check_listing(&self) -> object_store::Result<()> {
        self.check(Access::Read)
            .map_err(|error| object_store::Error::Generic {
                store: "stand-in for R2",
                source: error.into(),
            })
    }
}

#[async_trait]
impl Signer for Guarded {
    /// Its links name the object, for a test's mailbox to read.
    async fn signed_url(
        &self,
        method: reqwest::Method,
        path: &Path,
        expires_in: Duration,
    ) -> object_store::Result<reqwest::Url> {
        let now = (now_ms().unwrap() + self.rules.lock().unwrap().ahead_ms) / 1000;
        let link = format!(
            "https://{HOST}/{BUCKET}/{path}?key={}&method={method}&until={}",
            self.key.access_key_id,
            now + i64::try_from(expires_in.as_secs()).unwrap()
        );
        Ok(link.parse().unwrap())
    }
}

#[async_trait]
impl ObjectStore for Guarded {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.check(Access::Write(location))?;
        self.objects.put_opts(location, payload, opts).await
    }
    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.check(Access::Write(location))?;
        self.objects.put_multipart_opts(location, opts).await
    }
    async fn get_opts(&self, location: &Path, options: GetOptions) -> object_store::Result<GetResult> {
        self.check(Access::Read)?;
        self.objects.get_opts(location, options).await
    }
    fn delete_stream(
        &self,
        locations: stream::Boxed<object_store::Result<Path>>,
    ) -> stream::Boxed<object_store::Result<Path>> {
        let guard = Self {
            objects: self.objects.clone(),
            rules: self.rules.clone(),
            key: self.key.clone(),
        };
        let allowed = locations.map(move |location| -> object_store::Result<Path> {
            let location = location?;
            guard.check(Access::Write(&location))?;
            Ok(location)
        });
        let objects = self.objects.clone();
        Box::pin(allowed.then(move |location| {
            let objects = objects.clone();
            async move {
                let location = location?;
                objects.delete(&location).await?;
                Ok(location)
            }
        }))
    }
    fn list(&self, prefix: Option<&Path>) -> stream::Boxed<object_store::Result<ObjectMeta>> {
        match self.check_listing() {
            Ok(()) => self.objects.list(prefix),
            Err(error) => Box::pin(stream::once(Err(error))),
        }
    }
    fn list_with_offset(
        &self,
        prefix: Option<&Path>,
        offset: &Path,
    ) -> stream::Boxed<object_store::Result<ObjectMeta>> {
        match self.check_listing() {
            Ok(()) => self.objects.list_with_offset(prefix, offset),
            Err(error) => Box::pin(stream::once(Err(error))),
        }
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.check_listing()?;
        self.objects.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> object_store::Result<()> {
        self.check(Access::Write(to))?;
        self.objects.copy_opts(from, to, options).await
    }
}
