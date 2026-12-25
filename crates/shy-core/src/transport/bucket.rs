//! The durable mailbox: any S3-compatible bucket. It only ever holds
//! ciphertext (op envelopes, MLS messages) plus public ids.
//!
//! Layout under the workspace prefix:
//!   ops/<author>/<last seq>-<first seq>-<nonce>-<hash>   segments of envelopes
//!   ops/forks/<author>/<seq>/<hash>-<random> two versions of one op signed as its author
//!   ops/forks/by/<device>/<author>/…      the same, put there by a device with a write pass
//!   mls/commit/<from epoch>               admin-signed commits, one per epoch
//!   invites/<token>/request               a joiner's request (via presigned link)
//!   invites/<token>/answer                the admin's answer (via presigned link)
//!   links/…                               a new device's request and the answers to it
//!   relays/by/<device>/<author>/…         others' segments, put there by a device with a write pass
//!   passes/<device>                       what a device writes with, sealed to it
//!   peers/<endpoint id>                   gossip bootstrap hints
//!   recovery/snapshot                     the admin's encrypted recovery snapshot
//!   recovery/outgrown                     a sealed note that a later snapshot outgrew restore
//!   files/<author>/<blob id>/<piece>      a shared file's encrypted pieces (see `blobs`)

use std::{collections::VecDeque, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow, ensure};
use bytes::Bytes;
use futures_lite::StreamExt;
use iroh::PublicKey;
use object_store::{
    GetOptions, ObjectStore, ObjectStoreExt, PutPayload,
    aws::AmazonS3Builder,
    client::{HttpConnector, ReqwestConnector},
    path::Path,
    signer::{Method, Signer},
};
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

pub use login::Login;
use login::{Credentials, Reach, SignedIn};

use crate::{
    ops::Envelope,
    transport::read_failures::status_of,
    views::{StorageProtection, member_id, parse_member_id},
};

const RECOVERY_SNAPSHOT: &str = "recovery/snapshot";
/// Left beside the last snapshot that fit once a later one outgrew what
/// restore reads, so restore can say why the kit stopped working.
const RECOVERY_OUTGROWN: &str = "recovery/outgrown";
const ACCESS_CHECK: &str = "access-check";
const VERSIONING_PROBE: &str = "health/versioning-probe";
const NOT_IMPLEMENTED: u16 = 501;
/// Beside the authors' logs, never inside one, so no log listing sees it.
/// One per member: a locked bucket keeps every probe for good.
const LOCK_PROBE_PREFIX: &str = "ops/lock-probe-";

/// Objects larger than this are ignored, so a hostile writer can't make us
/// load arbitrary amounts of data into memory.
pub(crate) const MAX_OBJECT_SIZE: u64 = 32 * 1024 * 1024;
/// Far more than a sealed join request needs (a key package, a hybrid
/// signature and a name: at most about 9.5 KB).
pub(crate) const MAX_INVITE_REQUEST_BYTES: u64 = 64 * 1024;

/// The largest recovery snapshot restore reads.
pub const MAX_RECOVERY_SNAPSHOT_BYTES: u64 = MAX_OBJECT_SIZE;
/// Far more than the sealed outgrown note needs.
const MAX_RECOVERY_OUTGROWN_BYTES: u64 = 1024;

/// How many segments one pull fetches at once: a newcomer reads a log's
/// whole history, and each fetch takes a round trip to the bucket.
const PARALLEL_SEGMENT_FETCHES: usize = 8;

/// An author's segments, fetched ahead a few at a time.
pub struct SegmentFetch {
    bucket: Bucket,
    author: PublicKey,
    listed: std::vec::IntoIter<ListedObject>,
    in_flight: VecDeque<(ListedObject, JoinHandle<Result<Option<Versioned>>>)>,
}

/// An object's bytes and the version they were read at.
type Versioned = (Bytes, String);

/// An object's key and version, as a listing showed it.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ListedObject {
    pub key: String,
    /// Changes whenever the object is replaced.
    pub version: String,
}

pub struct FetchedSegment {
    pub listed: ListedObject,
    pub envelopes: Vec<Envelope>,
    /// The object couldn't be fetched this time, so it may still hold ops.
    pub is_unfetched: bool,
    /// It claims a newer version of shyspace wrote it, so it may hold ops
    /// this one can't read.
    pub is_newer: bool,
}

impl SegmentFetch {
    /// The next segment, in order. One that can't be fetched or read, or
    /// whose bytes don't match the hash in its name, comes back empty, so one
    /// bad object can't block everything after it: anyone with the bucket
    /// keys can put one a plain GET is refused (a customer-keyed or archived
    /// object).
    pub async fn next(&mut self) -> Result<Option<FetchedSegment>> {
        while self.in_flight.len() < PARALLEL_SEGMENT_FETCHES {
            let Some(listed) = self.listed.next() else {
                break;
            };
            let bucket = self.bucket.clone();
            let path = Path::from(listed.key.as_str());
            let fetching = tokio::spawn(async move { bucket.get_versioned(&path, MAX_OBJECT_SIZE).await });
            self.in_flight.push_back((listed, fetching));
        }
        let Some((mut listed, fetching)) = self.in_flight.pop_front() else {
            return Ok(None);
        };
        let path = &listed.key;
        let named = parse_segment_name(&self.author, path).map(|name| (name.nonce, name.hash));
        let fetched = match fetching.await.context("fetching a segment")? {
            Ok(fetched) => fetched,
            Err(error) => {
                warn!("passing over segment {path} for now: it can't be fetched: {error:#}");
                return Ok(Some(FetchedSegment {
                    listed,
                    envelopes: Vec::new(),
                    is_unfetched: true,
                    is_newer: false,
                }));
            }
        };
        if let Some((_, version)) = &fetched {
            // Name exactly what was read, which may be newer than the listing.
            listed.version = version.clone();
        }
        let mut is_newer = false;
        let envelopes = match fetched.map(|(bytes, _)| bytes) {
            Some(bytes) if named.is_some_and(|(nonce, hash)| segment_hash(&nonce, &bytes) != hash) => {
                warn!("skipping segment {path}: its bytes don't match its name");
                Vec::new()
            }
            Some(bytes) => decode_segment(&bytes).unwrap_or_else(|error| {
                is_newer = error.is::<NewerSegment>();
                warn!("skipping segment {path}: {error:#}");
                Vec::new()
            }),
            None => Vec::new(),
        };
        Ok(Some(FetchedSegment {
            listed,
            envelopes,
            is_unfetched: false,
            is_newer,
        }))
    }
}

impl Drop for SegmentFetch {
    /// A pull that stops early leaves nothing fetching in the background.
    fn drop(&mut self) {
        for (_, fetching) in &self.in_flight {
            fetching.abort();
        }
    }
}

/// The layout of a segment's bytes, written first so a later layout reads
/// as newer rather than as junk.
pub const SEGMENT_FORMAT: u32 = 1;
/// The oldest segment layout this version reads: 0.1.8's, for good, as the
/// bucket keeps segments for years.
const OLDEST_SEGMENT_FORMAT: u32 = 1;

/// A segment from a newer version of shyspace. Its format number isn't
/// signed, so it is only a hint: the segment is passed over like junk,
/// except by a restore reading back its own log.
#[derive(Debug)]
pub struct NewerSegment;

impl std::fmt::Display for NewerSegment {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a newer version of shyspace wrote it")
    }
}

impl std::error::Error for NewerSegment {}

/// A segment's bytes: its format, then the envelopes.
pub fn encode_segment(envelopes: &[Envelope]) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(&(SEGMENT_FORMAT, envelopes))?)
}

fn decode_segment(bytes: &[u8]) -> Result<Vec<Envelope>> {
    let (format, rest) = postcard::take_from_bytes::<u32>(bytes).context("it is unreadable")?;
    ensure!(format <= SEGMENT_FORMAT, NewerSegment);
    ensure!(
        format >= OLDEST_SEGMENT_FORMAT,
        "it is in format {format}, older than any this version reads"
    );
    let (envelopes, rest) = postcard::take_from_bytes(rest).context("it is unreadable")?;
    ensure!(rest.is_empty(), "it has bytes after its ops");
    Ok(envelopes)
}

/// Splits a log's run of envelopes, in order, into segments that each stay
/// under the size readers accept. A segment holds its format (at most 5
/// bytes), a count (at most 10) and then the envelopes back to back.
pub fn split_into_segments(envelopes: &[Envelope]) -> Result<Vec<&[Envelope]>> {
    const COUNT_BYTES: usize = 15;
    let limit = usize::try_from(MAX_OBJECT_SIZE)?;
    let mut segments = Vec::new();
    let (mut start, mut size) = (0, COUNT_BYTES);
    for (index, envelope) in envelopes.iter().enumerate() {
        let envelope_size = postcard::to_stdvec(envelope)?.len();
        ensure!(
            COUNT_BYTES + envelope_size <= limit,
            "op {} is too large to upload",
            envelope.seq
        );
        if size + envelope_size > limit {
            segments.push(&envelopes[start..index]);
            (start, size) = (index, COUNT_BYTES);
        }
        size += envelope_size;
    }
    if start < envelopes.len() {
        segments.push(&envelopes[start..]);
    }
    Ok(segments)
}

fn parse_member_path(name: &str) -> Option<PublicKey> {
    let bytes: [u8; 32] = hex::decode(name).ok()?.try_into().ok()?;
    PublicKey::from_bytes(&bytes).ok()
}

/// The longest settings allowed. Every link in a link code carries the
/// endpoint, bucket, region and access key, and with these the longest code
/// still fits a QR code.
pub const MAX_ENDPOINT_CHARS: usize = 270;
pub const MAX_BUCKET_CHARS: usize = 63;
pub const MAX_REGION_CHARS: usize = 32;
pub const MAX_ACCESS_KEY_ID_CHARS: usize = 128;

/// Recovery kits, invites, hand-overs and the `StorageSettings` op carry
/// these fields in this order, and a kit is kept for years: a new setting
/// needs a new format of each of them, not a new field here.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct BucketConfig {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
}

/// Never prints the secret key, so a stray `{:?}` can't leak it.
impl std::fmt::Debug for BucketConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BucketConfig")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("bucket", &self.bucket)
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<hidden>")
            .finish()
    }
}

/// Plain http is only for servers on this machine or the local network;
/// anywhere else the keys would cross the internet readable.
fn is_local_host(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    match host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
    {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Ok(std::net::IpAddr::V6(ip)) => ip.is_loopback(),
        Err(_) => host == "localhost" || host.ends_with(".local") || !host.contains('.'),
    }
}

impl BucketConfig {
    /// The endpoint as a full URL. People often paste just the host (as
    /// providers show it), so a missing scheme means https.
    pub fn endpoint_url(&self) -> Result<String> {
        let trimmed = self.endpoint.trim();
        ensure!(!trimmed.is_empty(), "the bucket endpoint is empty");
        let with_scheme = if trimmed.contains("://") {
            trimmed.to_owned()
        } else {
            format!("https://{trimmed}")
        };
        let url = reqwest::Url::parse(&with_scheme)
            .with_context(|| format!("the bucket endpoint {:?} isn't a valid address", self.endpoint))?;
        ensure!(
            url.scheme() == "https" || (url.scheme() == "http" && is_local_host(&url)),
            "the bucket endpoint must use https:// (plain http:// only works for a server on your own network)"
        );
        ensure!(
            url.host_str().is_some_and(|host| !host.is_empty()),
            "the bucket endpoint has no host"
        );
        Ok(with_scheme.trim_end_matches('/').to_owned())
    }

    /// Fails unless every setting is within its limit as it appears in a
    /// link, where each byte of a character the link must escape takes three.
    pub fn check_limits(&self) -> Result<()> {
        let endpoint = reqwest::Url::parse(&self.endpoint_url()?).context("reading the bucket endpoint")?;
        ensure!(
            endpoint.as_str().trim_end_matches('/').len() <= MAX_ENDPOINT_CHARS,
            "the bucket endpoint is too long: it can have at most {MAX_ENDPOINT_CHARS} characters"
        );
        for (setting, value, limit) in [
            ("bucket name", &self.bucket, MAX_BUCKET_CHARS),
            ("region", &self.region, MAX_REGION_CHARS),
            ("access key", &self.access_key_id, MAX_ACCESS_KEY_ID_CHARS),
        ] {
            ensure!(
                length_in_a_link(value) <= limit,
                "the {setting} is too long: it can have at most {limit} characters \
                 (any but a-z, A-Z, 0-9 and - . _ count as several)"
            );
        }
        Ok(())
    }

    /// Checks the settings work (write, read back, delete) without creating
    /// anything that stays in the bucket.
    pub async fn check(&self) -> Result<()> {
        self.check_limits()?;
        let scratch = format!("access-check-{}", hex::encode(rand::random::<[u8; 8]>()));
        self.connect(&scratch)?.check_access().await
    }

    /// The bucket reached with the key in these settings alone.
    pub fn connect(&self, workspace_id: &str) -> Result<Bucket> {
        Login::shared(self.clone()).connect(workspace_id)
    }

    fn sign_in(&self, workspace_id: &str, credentials: Credentials<'_>) -> Result<SignedIn> {
        self.sign_in_through(workspace_id, credentials, ReqwestConnector::default())
    }

    fn sign_in_through(
        &self,
        workspace_id: &str,
        credentials: Credentials<'_>,
        connector: impl HttpConnector,
    ) -> Result<SignedIn> {
        let endpoint = self.endpoint_url()?;
        let mut builder = AmazonS3Builder::new()
            .with_endpoint(&endpoint)
            .with_allow_http(endpoint.starts_with("http://"))
            .with_region(&self.region)
            .with_bucket_name(&self.bucket)
            .with_access_key_id(credentials.access_key_id)
            .with_secret_access_key(credentials.secret_access_key)
            // A bulk delete's reply reports a key the bucket couldn't delete
            // yet inside a success, which the client never tries again.
            .with_disable_bulk_delete(true)
            .with_http_connector(readable_listings::ReadableListings(connector));
        if let Some(token) = credentials.session_token {
            builder = builder.with_token(token);
        }
        let s3 = Arc::new(builder.build().context("invalid bucket settings")?);
        Ok(SignedIn::new(s3.clone(), s3, workspace_id))
    }
}

/// Characters every part of a link leaves as they are count one; the rest
/// are written as `%XX` for each of their bytes. The query escapes `~`,
/// which a path keeps.
fn length_in_a_link(value: &str) -> usize {
    value
        .chars()
        .map(|character| match character {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '.' | '_' => 1,
            other => 3 * other.len_utf8(),
        })
        .sum()
}

/// Presigns links for people without credentials (invitees). The signer sees
/// full paths, so it needs the workspace prefix the store adds implicitly.
#[derive(Clone)]
struct Signing {
    signer: Arc<dyn Signer>,
    prefix: String,
}

#[derive(Clone)]
pub struct Bucket {
    store: Arc<dyn ObjectStore>,
    signing: Option<Signing>,
    reach: Reach,
}

/// Turns what a device signs in with into a connected bucket for a
/// workspace. The app uses S3 ([`s3_connector`]); tests use an in-memory
/// bucket.
pub type Connector = Arc<dyn Fn(&str, &Login) -> Result<Bucket> + Send + Sync>;

pub fn s3_connector() -> Connector {
    Arc::new(|workspace_id: &str, login: &Login| login.connect(workspace_id))
}

/// Presigned links to one invite's request and answer slots.
pub struct InviteLinks {
    pub request_url: String,
    pub answer_url: String,
}

fn invite_path(token: &str, slot: &str) -> Path {
    Path::from(format!("invites/{token}/{slot}"))
}

/// A slot the admin's app answers one device in (`welcome`, `outcome`):
/// named by device as well, since a Link op names any token it likes.
fn link_reply_path(token: &crate::membership::link::Token, device: &PublicKey, slot: &str) -> Path {
    Path::from(format!(
        "links/{}/{}/{slot}",
        hex::encode(token),
        member_id(device)
    ))
}

fn padded(number: u64) -> String {
    format!("{number:020}")
}

const FORKS_PREFIX: &str = "ops/forks";

fn segments_folder_of(author: &PublicKey) -> String {
    format!("ops/{}/", member_id(author))
}

fn peer_path(peer: &PublicKey) -> Path {
    Path::from(format!("peers/{}", member_id(peer)))
}

/// A fork proof object in the bucket, as listed.
pub struct ListedProof {
    pub author: PublicKey,
    pub seq: u64,
    pub path: String,
    /// Changes whenever the object is written again.
    pub version: String,
    pub size: u64,
    /// When the bucket dates it, by the bucket's clock. An uploader can make
    /// it earlier only by starting the upload earlier.
    pub modified_ms: i64,
    /// The hash its name starts with, as a copy's name starts with its
    /// proof's.
    pub named_hash: String,
}
/// Two versions as large as a segment may hold, and their framing.
pub const MAX_FORK_PROOF_BYTES: u64 = 2 * MAX_OBJECT_SIZE + 4096;

/// A new name for a fork proof. The random part keeps the author who
/// forked, who could compute the proof too, from taking its name first
/// where a lock refuses overwrites. Readers judge a proof by its content;
/// its name only lets one holding that proof at that place pass over its
/// copies.
fn new_fork_proof_path(reach: Reach, author: &PublicKey, seq: u64, proof: &[u8]) -> String {
    let folder = match reach {
        Reach::Everywhere => format!("{FORKS_PREFIX}/"),
        Reach::OwnPlaces(owner) => forks_folder_of(&owner),
    };
    format!(
        "{folder}{}/{}/{}-{}",
        member_id(author),
        padded(seq),
        fork_proof_name_hash(proof),
        hex::encode(rand::random::<[u8; 16]>())
    )
}

/// Where a device with a write pass puts the fork proofs it finds.
fn forks_folder_of(device: &PublicKey) -> String {
    format!("{FORKS_PREFIX}/by/{}/", member_id(device))
}

/// Whether the fork proof at `path` was put there by a device with a write
/// pass, in its own folder.
pub fn is_in_a_devices_folder(path: &str) -> bool {
    path.strip_prefix(FORKS_PREFIX)
        .is_some_and(|place| place.starts_with("/by/"))
}

/// The hash a copy of `proof` is named after.
pub fn fork_proof_name_hash(proof: &[u8]) -> String {
    blake3::hash(proof).to_hex().to_string()
}

/// What a segment's name says.
#[derive(Debug, PartialEq)]
pub struct SegmentName {
    pub first: u64,
    pub last: u64,
    /// Picked at random when the segment was written, so nobody can know its
    /// name in advance and put something there first.
    pub nonce: [u8; 16],
    /// `segment_hash(nonce, bytes)`; bytes that don't match it are ignored.
    pub hash: blake3::Hash,
}

/// The name a segment of `author`'s holding `bytes` gets with `nonce`.
#[cfg(test)]
pub fn segment_name_for(author: &PublicKey, first: u64, last: u64, nonce: &[u8; 16], bytes: &[u8]) -> String {
    segment_path(author, first, last, nonce, bytes).to_string()
}

/// What a segment's name commits to: its nonce and its bytes.
pub fn segment_hash(nonce: &[u8; 16], bytes: &[u8]) -> blake3::Hash {
    blake3::Hasher::new().update(nonce).update(bytes).finalize()
}

/// Parses `key` if it is exactly a segment name of `author`'s:
/// `ops/<author>/<last>-<first>-<nonce>-<hash>`, numbers padded, the nonce 32
/// and the hash 64 lowercase hex digits. Leading with the last seq makes
/// names sort by it, so a reader can list everything past what it holds.
pub fn parse_segment_name(author: &PublicKey, key: &str) -> Option<SegmentName> {
    let name = key.strip_prefix(&format!("ops/{}/", member_id(author)))?;
    let mut parts = name.split('-');
    let (last, first) = (parse_padded(parts.next()?)?, parse_padded(parts.next()?)?);
    let mut nonce = [0; 16];
    nonce.copy_from_slice(&parse_lowercase_hex(parts.next()?, 16)?);
    let mut hash = [0; 32];
    hash.copy_from_slice(&parse_lowercase_hex(parts.next()?, 32)?);
    if parts.next().is_some() {
        return None;
    }
    (first <= last).then_some(SegmentName {
        first,
        last,
        nonce,
        hash: blake3::Hash::from_bytes(hash),
    })
}

fn parse_lowercase_hex(text: &str, length: usize) -> Option<Vec<u8>> {
    let is_lowercase_hex =
        text.len() == length * 2 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    is_lowercase_hex.then(|| hex::decode(text).ok()).flatten()
}

fn parse_padded(number: &str) -> Option<u64> {
    let is_padded = number.len() == padded(0).len() && number.bytes().all(|byte| byte.is_ascii_digit());
    is_padded.then(|| number.parse().ok()).flatten()
}

/// Where to list `author`'s segments from to find every op past `held`: a
/// newer name sorts by its last seq, so this skips exactly the ones holding
/// nothing past it. The `a` sorts after every digit, and unlike most
/// punctuation it isn't percent-encoded in a store path.
pub fn listing_after(author: &PublicKey, held: u64) -> String {
    format!("ops/{}/{}-a", member_id(author), padded(held))
}

/// Far more than any probe holds (16 bytes); a store sending more is
/// cut off rather than read.
const MAX_PROBE_BYTES: u64 = 1024;

/// An object's body, or `None` once it runs past `limit` bytes: the size a
/// store reports is only what it says, so the limit holds while reading.
async fn read_at_most(result: object_store::GetResult, limit: u64) -> Result<Option<Bytes>> {
    let mut body = Vec::new();
    let mut chunks = result.into_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        if u64::try_from(body.len() + chunk.len())? > limit {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(Bytes::from(body)))
}

/// Changes whenever the object is replaced: an overwrite always changes the
/// ETag, and stores without one still change the size or time.
pub(super) fn object_version(meta: &object_store::ObjectMeta) -> String {
    meta.e_tag
        .clone()
        .unwrap_or_else(|| format!("{}@{}", meta.size, meta.last_modified))
}

fn segment_path(author: &PublicKey, first: u64, last: u64, nonce: &[u8; 16], bytes: &[u8]) -> Path {
    Path::from(format!(
        "ops/{}/{}-{}-{}-{}",
        member_id(author),
        padded(last),
        padded(first),
        hex::encode(nonce),
        segment_hash(nonce, bytes).to_hex()
    ))
}

impl Bucket {
    /// A bucket that can't presign links (for example in-memory, in tests).
    pub fn without_signing(store: Arc<dyn ObjectStore>) -> Self {
        Self {
            store,
            signing: None,
            reach: Reach::Everywhere,
        }
    }

    /// Where this device's keys let it write.
    pub fn reach(&self) -> Reach {
        self.reach
    }

    async fn get(&self, path: &Path) -> Result<Option<Bytes>> {
        self.get_at_most(path, MAX_OBJECT_SIZE).await
    }

    pub(super) fn store(&self) -> &Arc<dyn ObjectStore> {
        &self.store
    }

    pub(super) async fn get_at_most(&self, path: &Path, limit: u64) -> Result<Option<Bytes>> {
        Ok(self.get_versioned(path, limit).await?.map(|(bytes, _)| bytes))
    }

    /// An object's bytes and the version they were read at.
    async fn get_versioned(&self, path: &Path, limit: u64) -> Result<Option<Versioned>> {
        match self.store.get(path).await {
            Ok(result) if result.meta.size > limit => {
                warn!("ignoring oversized object {path} ({} bytes)", result.meta.size);
                Ok(None)
            }
            Ok(result) => {
                let version = object_version(&result.meta);
                match read_at_most(result, limit).await? {
                    Some(bytes) => Ok(Some((bytes, version))),
                    None => {
                        warn!("ignoring oversized object {path}: it ran past what its size said");
                        Ok(None)
                    }
                }
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) async fn put(&self, path: &Path, bytes: Vec<u8>) -> Result<()> {
        self.store.put(path, PutPayload::from(bytes)).await?;
        Ok(())
    }

    pub(super) async fn list(&self, prefix: &str, after: Option<&str>) -> Result<Vec<Path>> {
        let prefix = Path::from(prefix);
        let mut stream = match after {
            Some(offset) => self.store.list_with_offset(Some(&prefix), &Path::from(offset)),
            None => self.store.list(Some(&prefix)),
        };
        let mut paths = Vec::new();
        while let Some(meta) = stream.next().await {
            paths.push(meta?.location);
        }
        paths.sort();
        Ok(paths)
    }

    /// Writes `envelopes` as a new segment (see [`split_into_segments`] for
    /// keeping it readable), never over an existing object:
    /// with a bucket policy refusing overwrites, nothing honest can be
    /// replaced. Its name holds a fresh random nonce, so nobody can put
    /// something there first.
    pub async fn put_segment(&self, envelopes: &[Envelope]) -> Result<()> {
        self.put_segment_with_nonce(envelopes, rand::random()).await
    }

    async fn put_segment_with_nonce(&self, envelopes: &[Envelope], nonce: [u8; 16]) -> Result<()> {
        let (Some(first), Some(last)) = (envelopes.first(), envelopes.last()) else {
            return Ok(());
        };
        let bytes = encode_segment(envelopes)?;
        let path = segment_path(&first.author, first.seq, last.seq, &nonce, &bytes);
        self.put_new(&path, bytes)
            .await
            .with_context(|| format!("writing segment {path}"))
    }

    /// Writes an object that must not exist yet (If-None-Match: *).
    async fn put_new(&self, path: &Path, bytes: Vec<u8>) -> Result<()> {
        let options = object_store::PutOptions {
            mode: object_store::PutMode::Create,
            ..object_store::PutOptions::default()
        };
        self.store
            .put_opts(path, PutPayload::from(bytes), options)
            .await?;
        Ok(())
    }

    /// Objects under `author`'s segments, all of them or those whose keys
    /// sort after `offset`, in key order.
    pub async fn list_segments(&self, author: &PublicKey, offset: Option<&str>) -> Result<Vec<ListedObject>> {
        let prefix = Path::from(format!("ops/{}", member_id(author)));
        let mut stream = match offset {
            Some(offset) => self.store.list_with_offset(Some(&prefix), &Path::from(offset)),
            None => self.store.list(Some(&prefix)),
        };
        let mut listed = Vec::new();
        while let Some(meta) = stream.next().await {
            let meta = meta?;
            listed.push(ListedObject {
                key: meta.location.to_string(),
                version: object_version(&meta),
            });
        }
        listed.sort_by(|one, other| one.key.cmp(&other.key));
        Ok(listed)
    }

    /// Fetches `listed` objects of `author`'s a few at a time, handing them
    /// over in order.
    pub fn fetch_segments(&self, author: &PublicKey, listed: Vec<ListedObject>) -> SegmentFetch {
        SegmentFetch {
            bucket: self.clone(),
            author: *author,
            listed: listed.into_iter(),
            in_flight: VecDeque::new(),
        }
    }

    /// Stores proof that `author` signed two versions of op `seq`, under a
    /// new name; the proof checks itself. Returns the name and, when the
    /// store gives one, the version a listing will show.
    pub async fn put_fork_proof(
        &self,
        author: &PublicKey,
        seq: u64,
        proof: Vec<u8>,
    ) -> Result<(String, Option<String>)> {
        let path = new_fork_proof_path(self.reach, author, seq, &proof);
        let written = self
            .store
            .put(&Path::from(path.as_str()), PutPayload::from(proof))
            .await
            .context("putting a fork proof")?;
        Ok((path, written.e_tag))
    }

    /// Every fork proof in the bucket. Names that don't parse are skipped.
    pub async fn fork_proofs(&self) -> Result<Vec<ListedProof>> {
        let prefix = Path::from(FORKS_PREFIX);
        let mut stream = self.store.list(Some(&prefix));
        let mut proofs = Vec::new();
        while let Some(meta) = stream.next().await {
            let meta = meta?;
            let parts: Vec<_> = meta
                .location
                .parts()
                .map(|part| part.as_ref().to_owned())
                .collect();
            let [_, _, place @ ..] = parts.as_slice() else {
                continue;
            };
            let place = match place {
                [by, _, rest @ ..] if by == "by" => rest,
                place => place,
            };
            let [author, seq, name] = place else {
                continue;
            };
            // A seq past what the store can hold names no op anyone wrote.
            if let (Ok(author), Ok(seq)) = (parse_member_id(author), seq.parse::<u64>())
                && i64::try_from(seq).is_ok()
            {
                let version = object_version(&meta);
                proofs.push(ListedProof {
                    author,
                    seq,
                    path: meta.location.to_string(),
                    version,
                    size: meta.size,
                    modified_ms: meta.last_modified.timestamp_millis(),
                    named_hash: name
                        .split_once('-')
                        .map_or(name.as_str(), |(hash, _)| hash)
                        .to_owned(),
                });
            }
        }
        Ok(proofs)
    }

    /// Writes `bytes` at `path` whatever they are, as anyone holding the
    /// bucket keys could.
    #[cfg(test)]
    pub async fn put_raw(&self, path: &str, bytes: Vec<u8>) -> Result<()> {
        self.put(&Path::from(path), bytes).await
    }

    #[cfg(test)]
    pub async fn get_raw(&self, path: &str) -> Result<Option<Bytes>> {
        self.get(&Path::from(path)).await
    }

    #[cfg(test)]
    pub async fn delete_raw(&self, path: &str) -> Result<()> {
        self.delete(&Path::from(path)).await
    }

    /// A fork proof object's bytes, if it holds at most `size` of them:
    /// the size its listing gave, so one that grew since costs nothing.
    pub async fn fork_proof(&self, path: &str, size: u64) -> Result<Option<Bytes>> {
        self.get_at_most(&Path::from(path), size.min(MAX_FORK_PROOF_BYTES))
            .await
    }

    /// Commits are signed by the admin (checked by readers), so a plain put
    /// is enough: every member puts a commit back if its slot goes missing
    /// or holds something else (`republish_commits`). Not create-only: the
    /// slot's name is predictable, so someone could otherwise take it first.
    pub async fn put_commit(&self, from_epoch: u64, signed_commit: Vec<u8>) -> Result<()> {
        self.put(
            &Path::from(format!("mls/commit/{}", padded(from_epoch))),
            signed_commit,
        )
        .await
    }

    pub async fn delete_commit(&self, from_epoch: u64) -> Result<()> {
        self.delete(&Path::from(format!("mls/commit/{}", padded(from_epoch))))
            .await
    }

    /// Commit slots in the bucket, valid or not, with their versions.
    pub async fn listed_commits(&self) -> Result<Vec<(u64, String)>> {
        let mut listing = self.store.list(Some(&Path::from("mls/commit")));
        let mut listed = Vec::new();
        while let Some(meta) = listing.next().await {
            let meta = meta?;
            if let Some(epoch) = meta.location.filename().and_then(|name| name.parse().ok()) {
                listed.push((epoch, object_version(&meta)));
            }
        }
        Ok(listed)
    }

    /// Epochs that have a commit slot in the bucket, valid or not.
    pub async fn commit_epochs(&self) -> Result<Vec<u64>> {
        let paths = self.list("mls/commit", None).await?;
        Ok(paths
            .iter()
            .filter_map(|path| path.filename()?.parse().ok())
            .collect())
    }

    /// A commit slot's bytes and the version they were read at.
    pub async fn commit_versioned(&self, from_epoch: u64) -> Result<Option<(Bytes, String)>> {
        self.get_versioned(
            &Path::from(format!("mls/commit/{}", padded(from_epoch))),
            MAX_OBJECT_SIZE,
        )
        .await
    }

    pub async fn commit(&self, from_epoch: u64) -> Result<Option<Bytes>> {
        self.get(&Path::from(format!("mls/commit/{}", padded(from_epoch))))
            .await
    }

    /// Links an invitee can use without credentials, valid for `valid_for`.
    pub async fn presign_invite(&self, token: &str, valid_for: Duration) -> Result<InviteLinks> {
        let signing = self.signing.as_ref().context("this bucket can't presign links")?;
        let full_path = |slot| Path::from(format!("{}/invites/{token}/{slot}", signing.prefix));
        let request = signing
            .signer
            .signed_url(Method::PUT, &full_path("request"), valid_for)
            .await?;
        let answer = signing
            .signer
            .signed_url(Method::GET, &full_path("answer"), valid_for)
            .await?;
        Ok(InviteLinks {
            request_url: request.to_string(),
            answer_url: answer.to_string(),
        })
    }

    /// A join request, unless it is larger than any genuine one. Such an
    /// object is skipped quietly, as it is read at every check while the
    /// invite is open.
    pub async fn invite_request(&self, token: &str) -> Result<Option<Bytes>> {
        match self.store.get(&invite_path(token, "request")).await {
            Ok(result) if result.meta.size > MAX_INVITE_REQUEST_BYTES => {
                debug!("ignoring an oversized join request ({} bytes)", result.meta.size);
                Ok(None)
            }
            Ok(result) => read_at_most(result, MAX_INVITE_REQUEST_BYTES).await,
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn delete_invite_request(&self, token: &str) -> Result<()> {
        self.delete(&invite_path(token, "request")).await
    }

    pub async fn delete_invite_answer(&self, token: &str) -> Result<()> {
        self.delete(&invite_path(token, "answer")).await
    }

    pub async fn put_invite_answer(&self, token: &str, answer: Vec<u8>) -> Result<()> {
        self.put(&invite_path(token, "answer"), answer).await
    }

    pub async fn put_link_reply(
        &self,
        token: &crate::membership::link::Token,
        device: &PublicKey,
        slot: &str,
        bytes: Vec<u8>,
    ) -> Result<()> {
        self.put(&link_reply_path(token, device, slot), bytes).await
    }

    pub async fn link_reply(
        &self,
        token: &crate::membership::link::Token,
        device: &PublicKey,
        slot: &str,
    ) -> Result<Option<Bytes>> {
        self.get(&link_reply_path(token, device, slot)).await
    }

    pub async fn delete_link_reply(
        &self,
        token: &crate::membership::link::Token,
        device: &PublicKey,
        slot: &str,
    ) -> Result<()> {
        self.delete(&link_reply_path(token, device, slot)).await
    }

    pub(super) async fn delete(&self, path: &Path) -> Result<()> {
        match self.store.delete(path).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Refuses a snapshot larger than restore would read, so the admin
    /// learns now rather than when they need the kit.
    pub async fn put_recovery_snapshot(&self, sealed: Vec<u8>) -> Result<()> {
        let size = sealed.len() as u64;
        ensure!(
            size <= MAX_RECOVERY_SNAPSHOT_BYTES,
            "the recovery snapshot is too large ({} MB; restore reads at most {} MB), so the recovery kit can't restore this workspace",
            size.div_ceil(1024 * 1024),
            MAX_RECOVERY_SNAPSHOT_BYTES / (1024 * 1024)
        );
        self.put(&Path::from(RECOVERY_SNAPSHOT), sealed).await
    }

    /// Refuses a snapshot larger than restore reads, rather than cutting it
    /// short or taking it for a missing one.
    pub async fn recovery_snapshot(&self) -> Result<Option<Bytes>> {
        let result = match self.store.get(&Path::from(RECOVERY_SNAPSHOT)).await {
            Ok(result) => result,
            Err(object_store::Error::NotFound { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let too_large = || {
            anyhow!(
                "the recovery snapshot in the bucket is too large to restore (restore reads at most {} MB)",
                MAX_RECOVERY_SNAPSHOT_BYTES / (1024 * 1024)
            )
        };
        if result.meta.size > MAX_RECOVERY_SNAPSHOT_BYTES {
            return Err(too_large());
        }
        let bytes = read_at_most(result, MAX_RECOVERY_SNAPSHOT_BYTES)
            .await?
            .ok_or_else(too_large)?;
        Ok(Some(bytes))
    }

    pub async fn put_recovery_outgrown(&self, sealed: Vec<u8>) -> Result<()> {
        self.put(&Path::from(RECOVERY_OUTGROWN), sealed).await
    }

    pub async fn recovery_outgrown(&self) -> Result<Option<Bytes>> {
        self.get_at_most(&Path::from(RECOVERY_OUTGROWN), MAX_RECOVERY_OUTGROWN_BYTES)
            .await
    }

    pub async fn delete_recovery_outgrown(&self) -> Result<()> {
        self.delete(&Path::from(RECOVERY_OUTGROWN)).await
    }

    /// Writes, reads back and deletes a small object, then writes and
    /// deletes one create-only, as messages are written, so wrong
    /// credentials, bucket names, endpoints or a provider without
    /// create-only writes fail now with a clear error rather than later in
    /// the middle of something else.
    pub async fn check_access(&self) -> Result<()> {
        let path = Path::from(ACCESS_CHECK);
        let probe = rand::random::<[u8; 16]>().to_vec();
        self.put(&path, probe.clone())
            .await
            .context("can't write to the bucket")?;
        let read = self.get(&path).await.context("can't read from the bucket")?;
        ensure!(
            read.as_deref() == Some(probe.as_slice()),
            "the bucket didn't return what was written"
        );
        self.delete(&path).await.context("can't delete from the bucket")?;
        let created = Path::from(format!(
            "{ACCESS_CHECK}-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        self.put_new(&created, probe).await.context(
            "the bucket refuses create-only writes (If-None-Match), which messages are written with",
        )?;
        self.delete(&created)
            .await
            .context("can't delete from the bucket")
    }

    /// Writes a small object in `folder` and deletes it again. Only a refused
    /// write counts as refused: a delete that is comes as another failure.
    pub async fn try_writing_in(&self, folder: &str) -> Result<()> {
        let path = Path::from(format!("{folder}/{}", hex::encode(rand::random::<[u8; 8]>())));
        self.put(&path, Vec::new()).await?;
        self.delete(&path)
            .await
            .map_err(|error| anyhow!("wrote to the bucket, but can't delete from it: {error:#}"))
    }

    /// Whether deleted or overwritten data can be brought back, proved
    /// rather than asked. Locked: the bucket refuses to delete this member's
    /// probe among the ops (a retention lock on the write-once `ops/` and
    /// `mls/`), which stops even someone with the keys. Versioned: an
    /// overwritten probe's first version still reads back, which undoes
    /// accidents but not someone with the keys, who can delete old versions.
    pub async fn check_protection(&self, member: &PublicKey) -> Result<StorageProtection> {
        if self.refuses_deleting_ops(member).await? {
            return Ok(StorageProtection::Locked);
        }
        Ok(match self.keeps_versions().await? {
            OldVersions::Kept => StorageProtection::Versioned,
            OldVersions::NotKept => StorageProtection::Unprotected,
            OldVersions::Refused => StorageProtection::OldVersionsUnreadable,
        })
    }

    async fn refuses_deleting_ops(&self, member: &PublicKey) -> Result<bool> {
        let path = Path::from(format!("{LOCK_PROBE_PREFIX}{}", member_id(member)));
        let wrote = self.put(&path, rand::random::<[u8; 16]>().to_vec()).await;
        let exists = || async { self.get(&path).await.context("can't read from the bucket") };
        if wrote.is_err() {
            // A lock also refuses overwriting the probe left by the last check.
            return match exists().await?.is_some() {
                true => Ok(true),
                false => wrote.map(|()| false).context("can't write to the bucket"),
            };
        }
        // Only two refusals in a row with the probe still there prove a lock;
        // one failed delete could be the network.
        for _ in 0..2 {
            if self.store.delete(&path).await.is_ok() {
                return Ok(false);
            }
        }
        Ok(exists().await?.is_some())
    }

    async fn keeps_versions(&self) -> Result<OldVersions> {
        let path = Path::from(VERSIONING_PROBE);
        let first_bytes = rand::random::<[u8; 16]>();
        let first = self
            .store
            .put(&path, PutPayload::from(first_bytes.to_vec()))
            .await
            .context("can't write to the bucket")?;
        self.put(&path, rand::random::<[u8; 16]>().to_vec())
            .await
            .context("can't write to the bucket")?;
        let Some(version) = first.version.filter(|version| version != "null") else {
            return Ok(OldVersions::NotKept);
        };
        let options = GetOptions {
            version: Some(version),
            ..GetOptions::default()
        };
        match self.store.get_opts(&path, options).await {
            Ok(earlier) => match read_at_most(earlier, MAX_PROBE_BYTES).await? {
                Some(bytes) if bytes.as_ref() == first_bytes => Ok(OldVersions::Kept),
                _ => Ok(OldVersions::NotKept),
            },
            Err(object_store::Error::NotFound { .. } | object_store::Error::NotImplemented { .. }) => {
                Ok(OldVersions::NotKept)
            }
            // Reading an old version needs its own permission
            // (`s3:GetObjectVersion`), which a key can lack.
            Err(
                object_store::Error::PermissionDenied { .. } | object_store::Error::Unauthenticated { .. },
            ) => Ok(OldVersions::Refused),
            Err(error) => {
                let error = anyhow::Error::new(error);
                // R2 gives every upload a version id, yet can't read one back.
                if error
                    .chain()
                    .any(|cause| status_of(cause) == Some(NOT_IMPLEMENTED))
                {
                    return Ok(OldVersions::NotKept);
                }
                Err(error.context("can't read from the bucket"))
            }
        }
    }

    pub async fn announce_peer(&self, peer: &PublicKey) -> Result<()> {
        self.put(&peer_path(peer), Vec::new()).await
    }

    /// Who announced themselves for gossip, and when they last did.
    pub async fn peers(&self) -> Result<Vec<PeerAnnouncement>> {
        let mut stream = self.store.list(Some(&Path::from("peers")));
        let mut announcements = Vec::new();
        while let Some(meta) = stream.next().await {
            let meta = meta?;
            if let Some(peer) = meta.location.filename().and_then(parse_member_path) {
                announcements.push(PeerAnnouncement {
                    peer,
                    announced_ms: meta.last_modified.timestamp_millis(),
                });
            }
        }
        Ok(announcements)
    }
}

/// What reading an overwritten object's first version found.
enum OldVersions {
    Kept,
    NotKept,
    /// The key may not read old versions.
    Refused,
}

/// A member's gossip address hint, rewritten each time they start and every
/// few hours while they stay online.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerAnnouncement {
    pub peer: PublicKey,
    pub announced_ms: i64,
}

/// What an invitee does through presigned links, done directly in tests
/// where the in-memory bucket can't presign.
#[cfg(test)]
impl Bucket {
    pub async fn put_invite_request(&self, token: &str, request: Vec<u8>) -> Result<()> {
        self.put(&invite_path(token, "request"), request).await
    }

    pub async fn invite_answer(&self, token: &str) -> Result<Option<Bytes>> {
        self.get(&invite_path(token, "answer")).await
    }
}

mod grants;
pub mod links;
pub mod login;
pub mod places;
pub mod read_only;
pub mod relays;
mod split;

#[cfg(any(test, feature = "memory-bucket"))]
pub mod memory;

mod readable_listings;

#[cfg(test)]
pub(crate) mod probe;

#[cfg(test)]
mod brief_outages;

#[cfg(test)]
impl Bucket {
    /// The same bucket with its store wrapped, say to count requests.
    pub fn wrapped(self, wrap: impl FnOnce(Arc<dyn ObjectStore>) -> Arc<dyn ObjectStore>) -> Self {
        Self {
            store: wrap(self.store),
            signing: self.signing,
            reach: self.reach,
        }
    }

    /// Deletes every object under this bucket's prefix; returns how many.
    pub async fn delete_everything(&self) -> Result<usize> {
        let paths: Vec<Path> = self.list("", None).await?;
        for path in &paths {
            self.delete(path).await?;
        }
        Ok(paths.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exact_segment_names_of_the_author_parse() {
        let alice = iroh::SecretKey::generate().public();
        let bob = iroh::SecretKey::generate().public();
        let nonce = [0xab; 16];
        let written = segment_path(&alice, 3, 5, &nonce, b"segment bytes").to_string();
        let named = parse_segment_name(&alice, &written).unwrap();
        assert_eq!((named.first, named.last, named.nonce), (3, 5, nonce));
        assert_eq!(named.hash, segment_hash(&nonce, b"segment bytes"));
        assert_eq!(parse_segment_name(&bob, &written), None, "someone else's prefix");

        let alice_ops = format!("ops/{}", member_id(&alice));
        let hash = segment_hash(&nonce, b"segment bytes").to_hex();
        let nonce = hex::encode(nonce);
        let max = padded(u64::MAX);
        let highest = parse_segment_name(&alice, &format!("{alice_ops}/{max}-{max}-{nonce}-{hash}")).unwrap();
        assert_eq!((highest.first, highest.last), (u64::MAX, u64::MAX));
        let (three, five) = (padded(3), padded(5));
        for junk in [
            "z".to_owned(),
            format!("{five}-{three}"),
            format!("{five}-{three}-{hash}"),
            format!("{three}-{five}-{nonce}-{hash}"),
            format!("{}-{}-{nonce}-{hash}", "9".repeat(20), "9".repeat(20)),
            format!("5-3-{nonce}-{hash}"),
            format!("{five}-{three}-{}-{hash}", nonce.to_uppercase()),
            format!("{five}-{three}-{}-{hash}", &nonce[..31]),
            format!("{five}-{three}-{nonce}-{}", hash.to_uppercase()),
            format!("{five}-{three}-{nonce}-{}", &hash[..63]),
            format!("{five}-{three}-{nonce}-{hash}-more"),
            format!("+{}-{three}-{nonce}-{hash}", &five[1..]),
        ] {
            assert_eq!(
                parse_segment_name(&alice, &format!("{alice_ops}/{junk}")),
                None,
                "{junk}"
            );
        }
    }

    /// Nobody can tell a segment's name from its ops before it's written,
    /// and a write never replaces an object already there.
    #[tokio::test]
    async fn segment_names_cannot_be_guessed_and_writes_never_replace() {
        let store = Arc::new(object_store::memory::InMemory::new());
        let bucket = Bucket::without_signing(store);
        let author = iroh::SecretKey::generate().public();
        let envelopes = vec![Envelope {
            format: crate::crypto::OP_FORMAT,
            author,
            seq: 1,
            epoch: 1,
            nonce: [0; 24],
            ciphertext: vec![1, 2, 3],
        }];
        bucket.put_segment(&envelopes).await.unwrap();
        bucket.put_segment(&envelopes).await.unwrap();
        assert_eq!(
            bucket.list_segments(&author, None).await.unwrap().len(),
            2,
            "two names"
        );

        let nonce = [9; 16];
        let bytes = encode_segment(&envelopes).unwrap();
        let taken = segment_path(&author, 1, 1, &nonce, &bytes);
        bucket.put(&taken, b"there first".to_vec()).await.unwrap();
        assert!(bucket.put_segment_with_nonce(&envelopes, nonce).await.is_err());
        assert_eq!(
            bucket.get(&taken).await.unwrap().unwrap().as_ref(),
            b"there first"
        );
    }

    /// Listing past what a reader holds keeps every newer name that holds
    /// more, and none that doesn't.
    #[test]
    fn listing_after_what_is_held_skips_exactly_the_names_holding_nothing_more() {
        let alice = iroh::SecretKey::generate().public();
        let offset = Path::from(listing_after(&alice, 7)).to_string();
        let name = |first, last| segment_path(&alice, first, last, &[7; 16], b"bytes").to_string();
        assert!(name(8, 8) > offset && name(6, 8) > offset && name(8, 1000) > offset);
        assert!(name(7, 7) < offset && name(1, 7) < offset && name(3, 5) < offset);
    }

    #[test]
    fn endpoints_get_a_scheme_and_bad_ones_are_refused() {
        let endpoint = |value: &str| {
            BucketConfig {
                endpoint: value.into(),
                ..test_config()
            }
            .endpoint_url()
        };
        assert_eq!(
            endpoint("s3.us-west-000.backblazeb2.com").unwrap(),
            "https://s3.us-west-000.backblazeb2.com"
        );
        assert_eq!(
            endpoint(" https://s3.example.com/ ").unwrap(),
            "https://s3.example.com"
        );
        assert_eq!(
            endpoint("http://localhost:9000").unwrap(),
            "http://localhost:9000"
        );
        assert!(endpoint("").is_err());
        assert!(endpoint("ftp://files.example.com").is_err());
        assert!(
            endpoint("http://s3.example.com").is_err(),
            "keys would cross the internet in the clear"
        );
        assert!(endpoint("http://192.168.1.20:9000").is_ok());
        assert!(endpoint("http://minio:9000").is_ok());
        assert!(endpoint("https://").is_err());
    }

    /// An https endpoint of exactly `length` characters, ending in `after_host`.
    fn endpoint_of(length: usize, after_host: &str) -> String {
        let start = "https://";
        let host: String = (0..length - start.len() - after_host.len())
            .map(|index| if index % 64 == 63 { '.' } else { 'a' })
            .collect();
        format!("{start}{host}{after_host}")
    }

    #[test]
    fn settings_past_their_limits_are_refused() {
        let at_limits = BucketConfig {
            endpoint: endpoint_of(MAX_ENDPOINT_CHARS, ":65535/x"),
            bucket: "b".repeat(MAX_BUCKET_CHARS),
            region: "r".repeat(MAX_REGION_CHARS),
            access_key_id: "K".repeat(MAX_ACCESS_KEY_ID_CHARS),
            ..test_config()
        };
        at_limits.check_limits().unwrap();
        for (endpoint, why) in [
            (
                endpoint_of(MAX_ENDPOINT_CHARS, ""),
                "a bare host gets no slash added",
            ),
            (
                endpoint_of(MAX_ENDPOINT_CHARS + 1, "/"),
                "a trailing slash is dropped",
            ),
        ] {
            let config = BucketConfig {
                endpoint,
                ..at_limits.clone()
            };
            assert!(config.check_limits().is_ok(), "{why}");
        }

        let past = |change: fn(&mut BucketConfig)| {
            let mut config = at_limits.clone();
            change(&mut config);
            format!("{:#}", config.check_limits().unwrap_err())
        };
        assert!(
            past(|config| config.endpoint = endpoint_of(MAX_ENDPOINT_CHARS + 1, ":65535/x"))
                .contains("endpoint"),
            "one character too many"
        );
        assert!(
            past(|config| {
                let typed = &endpoint_of(MAX_ENDPOINT_CHARS + "https://".len(), "")["https://".len()..];
                config.endpoint = typed.to_owned();
            })
            .contains("endpoint"),
            "https:// counts, though left out"
        );
        assert!(past(|config| config.bucket.push('b')).contains("bucket"));
        assert!(past(|config| config.region.push('r')).contains("region"));
        assert!(past(|config| config.access_key_id.push('K')).contains("access key"));
        assert!(
            past(|config| config.bucket = "é".repeat(11)).contains("bucket"),
            "each of its two bytes is three characters in a link"
        );
        assert!(
            past(|config| config.access_key_id = "@".repeat(43)).contains("access key"),
            "a link escapes @ as three characters"
        );
        assert!(
            past(|config| config.region = "~".repeat(11)).contains("region"),
            "a link's query escapes ~ as three characters"
        );
        BucketConfig {
            bucket: "é".repeat(10),
            region: "~".repeat(10),
            access_key_id: "@".repeat(42),
            ..at_limits
        }
        .check_limits()
        .unwrap();
    }

    #[tokio::test]
    async fn checking_settings_past_their_limits_fails_before_reaching_the_bucket() {
        let config = BucketConfig {
            region: "r".repeat(MAX_REGION_CHARS + 1),
            ..test_config()
        };
        let error = config.check().await.unwrap_err();
        assert!(format!("{error:#}").contains("region"), "{error:#}");
    }

    #[test]
    fn debug_output_hides_the_secret() {
        let printed = format!("{:?}", test_config());
        assert!(!printed.contains("very-secret-key"), "{printed}");
        assert!(printed.contains("AKIDEXAMPLE"));
    }

    /// Counts GETs in flight; each waits a little, so overlapping ones show.
    #[derive(Debug, Default)]
    struct SlowStore {
        inner: object_store::memory::InMemory,
        in_flight: std::sync::atomic::AtomicUsize,
        most_in_flight: std::sync::atomic::AtomicUsize,
        started: std::sync::atomic::AtomicUsize,
    }

    impl std::fmt::Display for SlowStore {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("slow test store")
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for SlowStore {
        async fn put_opts(
            &self,
            location: &Path,
            payload: PutPayload,
            opts: object_store::PutOptions,
        ) -> object_store::Result<object_store::PutResult> {
            self.inner.put_opts(location, payload, opts).await
        }

        async fn put_multipart_opts(
            &self,
            location: &Path,
            opts: object_store::PutMultipartOptions,
        ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
            self.inner.put_multipart_opts(location, opts).await
        }

        async fn get_opts(
            &self,
            location: &Path,
            options: object_store::GetOptions,
        ) -> object_store::Result<object_store::GetResult> {
            use std::sync::atomic::Ordering;
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.most_in_flight.fetch_max(now, Ordering::SeqCst);
            // Earlier requests finish later, so handing them over in order
            // can't come from the order they finish in.
            let started = self.started.fetch_add(1, Ordering::SeqCst) as u64;
            tokio::time::sleep(std::time::Duration::from_millis(
                60u64.saturating_sub(started * 2),
            ))
            .await;
            let got = self.inner.get_opts(location, options).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            got
        }

        fn delete_stream(
            &self,
            locations: futures_lite::stream::Boxed<object_store::Result<Path>>,
        ) -> futures_lite::stream::Boxed<object_store::Result<Path>> {
            self.inner.delete_stream(locations)
        }

        fn list(
            &self,
            prefix: Option<&Path>,
        ) -> futures_lite::stream::Boxed<object_store::Result<object_store::ObjectMeta>> {
            self.inner.list(prefix)
        }

        async fn list_with_delimiter(
            &self,
            prefix: Option<&Path>,
        ) -> object_store::Result<object_store::ListResult> {
            self.inner.list_with_delimiter(prefix).await
        }

        async fn copy_opts(
            &self,
            from: &Path,
            to: &Path,
            options: object_store::CopyOptions,
        ) -> object_store::Result<()> {
            self.inner.copy_opts(from, to, options).await
        }
    }

    fn test_envelope(author: PublicKey, seq: u64) -> Envelope {
        Envelope {
            format: crate::crypto::OP_FORMAT,
            author,
            seq,
            epoch: 1,
            nonce: [0; 24],
            ciphertext: vec![7; 16],
        }
    }

    async fn fetch_one(bucket: &Bucket, author: &PublicKey) -> FetchedSegment {
        let listed = bucket.list_segments(author, None).await.unwrap();
        bucket
            .fetch_segments(author, listed)
            .next()
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn a_segment_says_its_format_first() {
        let bucket = Bucket::without_signing(Arc::new(object_store::memory::InMemory::new()));
        let author = iroh::SecretKey::generate().public();
        let envelopes = vec![test_envelope(author, 1), test_envelope(author, 2)];
        bucket.put_segment(&envelopes).await.unwrap();

        let listed = bucket.list_segments(&author, None).await.unwrap();
        let bytes = bucket
            .get(&Path::from(listed[0].key.as_str()))
            .await
            .unwrap()
            .unwrap();
        let (format, _) = postcard::take_from_bytes::<u32>(&bytes).unwrap();

        assert_eq!(format, SEGMENT_FORMAT);
        assert_eq!(fetch_one(&bucket, &author).await.envelopes, envelopes);
    }

    /// Format 1 is the first: 0.1.7 wrote no segment format at all.
    #[test]
    fn a_segment_older_than_any_this_version_reads_is_refused_as_older() {
        let author = iroh::SecretKey::generate().public();
        let older = postcard::to_stdvec(&(0u32, vec![test_envelope(author, 1)])).unwrap();

        let error = decode_segment(&older).unwrap_err();

        assert!(
            error.to_string().contains("older than any this version reads"),
            "{error:#}"
        );
        assert!(error.downcast_ref::<NewerSegment>().is_none(), "{error:#}");
    }

    /// Its format number isn't signed, so a newer one is only a hint: the
    /// segment is passed over as read, like junk, and never keeps a read
    /// from finishing.
    #[tokio::test]
    async fn a_segment_in_a_newer_format_is_passed_over_as_read() {
        let bucket = Bucket::without_signing(Arc::new(object_store::memory::InMemory::new()));
        let author = iroh::SecretKey::generate().public();
        let newer = postcard::to_stdvec(&(SEGMENT_FORMAT + 1, vec![test_envelope(author, 1)])).unwrap();
        let path = segment_path(&author, 1, 1, &[7; 16], &newer);
        bucket.put(&path, newer).await.unwrap();

        let fetched = fetch_one(&bucket, &author).await;

        assert!(fetched.envelopes.is_empty());
        assert!(!fetched.is_unfetched);
        assert!(fetched.is_newer);
        let error =
            decode_segment(&postcard::to_stdvec(&(SEGMENT_FORMAT + 1, "later")).unwrap()).unwrap_err();
        assert!(error.downcast_ref::<NewerSegment>().is_some(), "{error:#}");
    }

    fn stored_envelopes() -> Vec<Envelope> {
        [
            include_bytes!("../crypto/envelope_v3_ed25519.bin").as_slice(),
            include_bytes!("../crypto/envelope_v3_hybrid.bin").as_slice(),
        ]
        .into_iter()
        .map(|bytes| postcard::from_bytes(bytes).unwrap())
        .collect()
    }

    /// A segment written once and kept, of the two stored envelopes: every
    /// later version must read it the same way, as the bucket holds
    /// segments for good.
    #[test]
    fn a_stored_segment_keeps_reading() {
        let stored = include_bytes!("bucket/segment_v1.bin");

        assert_eq!(postcard::take_from_bytes::<u32>(stored).unwrap().0, 1);
        assert_eq!(decode_segment(stored).unwrap(), stored_envelopes());
    }

    /// While segments are in format 1, this version writes the stored one
    /// byte for byte; raising the format keeps a sample of the new one and
    /// moves this test to it.
    #[test]
    fn this_version_writes_segments_as_the_stored_one() {
        assert_eq!(SEGMENT_FORMAT, 1);
        assert_eq!(
            encode_segment(&stored_envelopes()).unwrap(),
            include_bytes!("bucket/segment_v1.bin")
        );
    }

    /// Writes the stored segment's file. Run by hand only, once per format.
    #[test]
    #[ignore = "writes the stored segment's file"]
    fn write_the_stored_segment() {
        crate::tests::samples::write_new_sample(
            concat!(env!("CARGO_MANIFEST_DIR"), "/src/transport/bucket/segment_v1.bin"),
            &encode_segment(&stored_envelopes()).unwrap(),
        );
    }

    #[test]
    fn a_segment_with_bytes_after_its_ops_is_refused() {
        let author = iroh::SecretKey::generate().public();
        let mut bytes = encode_segment(&[test_envelope(author, 1)]).unwrap();
        assert!(decode_segment(&bytes).is_ok());
        bytes.push(0);

        let refused = decode_segment(&bytes).unwrap_err();

        assert!(refused.to_string().contains("bytes after its ops"), "{refused:#}");
    }

    /// The skip list must name exactly what was read: a fetch reports the
    /// version it got, which may be newer than the listing's.
    #[tokio::test]
    async fn a_fetched_segment_carries_the_version_it_was_read_at() {
        let store = Arc::new(object_store::memory::InMemory::new());
        let bucket = Bucket::without_signing(store.clone());
        let author = iroh::SecretKey::generate().public();
        let empty = encode_segment(&[]).unwrap();
        let path = segment_path(&author, 1, 1, &[7; 16], &empty);
        bucket.put(&path, empty.clone()).await.unwrap();
        let listed = bucket.list_segments(&author, None).await.unwrap();
        bucket.put(&path, empty).await.unwrap();

        let mut fetching = bucket.fetch_segments(&author, listed.clone());
        let fetched = fetching.next().await.unwrap().unwrap();

        assert_eq!(fetched.listed.key, listed[0].key);
        assert_ne!(
            fetched.listed.version, listed[0].version,
            "the version read, not the one listed"
        );
    }

    /// A newcomer reads an author's history segment by segment: several at
    /// once, still handed over in order.
    #[tokio::test]
    async fn segments_are_fetched_several_at_a_time_in_order() {
        let store = Arc::new(SlowStore::default());
        let bucket = Bucket::without_signing(store.clone());
        let author = iroh::SecretKey::generate().public();
        let empty = encode_segment(&[]).unwrap();
        let mut written = Vec::new();
        for segment in 0..20 {
            let path = segment_path(&author, segment * 10 + 1, segment * 10 + 10, &[7; 16], &empty);
            bucket.put(&path, empty.clone()).await.unwrap();
            written.push(path.to_string());
        }

        let listed = bucket.list_segments(&author, None).await.unwrap();
        let mut fetching = bucket.fetch_segments(&author, listed);
        let mut fetched = Vec::new();
        while let Some(segment) = fetching.next().await.unwrap() {
            fetched.push(segment.listed.key);
        }

        assert_eq!(fetched, written);
        let most = store.most_in_flight.load(std::sync::atomic::Ordering::SeqCst);
        assert!((2..=PARALLEL_SEGMENT_FETCHES).contains(&most), "{most} at once");
    }

    #[tokio::test]
    async fn a_recovery_snapshot_too_large_to_read_back_is_refused() {
        let bucket = Bucket::without_signing(Arc::new(object_store::memory::InMemory::new()));
        let largest = MAX_RECOVERY_SNAPSHOT_BYTES as usize;
        bucket.put_recovery_snapshot(vec![7; largest]).await.unwrap();
        let stored = bucket.recovery_snapshot().await.unwrap().map(|bytes| bytes.len());
        assert_eq!(stored, Some(largest));

        let refused = bucket
            .put_recovery_snapshot(vec![7; largest + 1])
            .await
            .unwrap_err();
        assert!(format!("{refused:#}").contains("too large"), "{refused:#}");
        let stored = bucket.recovery_snapshot().await.unwrap().map(|bytes| bytes.len());
        assert_eq!(stored, Some(largest), "the last good snapshot stays");
    }

    #[tokio::test]
    async fn a_recovery_snapshot_over_the_limit_is_refused_rather_than_missing() {
        let store = Arc::new(object_store::memory::InMemory::new());
        let bucket = Bucket::without_signing(store.clone());
        let too_large = vec![7; MAX_RECOVERY_SNAPSHOT_BYTES as usize + 1];
        store
            .put(&Path::from(RECOVERY_SNAPSHOT), PutPayload::from(too_large))
            .await
            .unwrap();

        let refused = bucket.recovery_snapshot().await.unwrap_err();
        assert!(format!("{refused:#}").contains("too large"), "{refused:#}");
    }

    #[tokio::test]
    async fn access_check_round_trips_through_the_bucket() {
        let bucket = Bucket::without_signing(Arc::new(object_store::memory::InMemory::new()));
        bucket.check_access().await.unwrap();
    }

    /// A provider that doesn't support create-only writes (If-None-Match).
    #[derive(Debug, Default)]
    struct CreateRefusingStore(object_store::memory::InMemory);

    impl std::fmt::Display for CreateRefusingStore {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("create-refusing store")
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for CreateRefusingStore {
        async fn put_opts(
            &self,
            location: &Path,
            payload: PutPayload,
            opts: object_store::PutOptions,
        ) -> object_store::Result<object_store::PutResult> {
            if matches!(opts.mode, object_store::PutMode::Create) {
                return Err(object_store::Error::Generic {
                    store: "create-refusing",
                    source: "501 Not Implemented: If-None-Match".into(),
                });
            }
            self.0.put_opts(location, payload, opts).await
        }
        async fn put_multipart_opts(
            &self,
            location: &Path,
            opts: object_store::PutMultipartOptions,
        ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
            self.0.put_multipart_opts(location, opts).await
        }
        async fn get_opts(
            &self,
            location: &Path,
            options: object_store::GetOptions,
        ) -> object_store::Result<object_store::GetResult> {
            self.0.get_opts(location, options).await
        }
        fn delete_stream(
            &self,
            locations: futures_lite::stream::Boxed<object_store::Result<Path>>,
        ) -> futures_lite::stream::Boxed<object_store::Result<Path>> {
            self.0.delete_stream(locations)
        }
        fn list(
            &self,
            prefix: Option<&Path>,
        ) -> futures_lite::stream::Boxed<object_store::Result<object_store::ObjectMeta>> {
            self.0.list(prefix)
        }
        fn list_with_offset(
            &self,
            prefix: Option<&Path>,
            offset: &Path,
        ) -> futures_lite::stream::Boxed<object_store::Result<object_store::ObjectMeta>> {
            self.0.list_with_offset(prefix, offset)
        }
        async fn list_with_delimiter(
            &self,
            prefix: Option<&Path>,
        ) -> object_store::Result<object_store::ListResult> {
            self.0.list_with_delimiter(prefix).await
        }
        async fn copy_opts(
            &self,
            from: &Path,
            to: &Path,
            options: object_store::CopyOptions,
        ) -> object_store::Result<()> {
            self.0.copy_opts(from, to, options).await
        }
    }

    /// Messages are written create-only, so a bucket that can't do that
    /// fails the check at setup, not at the first message.
    #[tokio::test]
    async fn access_check_fails_on_a_bucket_without_create_only_writes() {
        let bucket = Bucket::without_signing(Arc::new(CreateRefusingStore::default()));
        let error = bucket.check_access().await.unwrap_err();
        assert!(format!("{error:#}").contains("create-only"), "{error:#}");
    }

    fn test_config() -> BucketConfig {
        BucketConfig {
            endpoint: "http://localhost:9".into(),
            region: "us-east-1".into(),
            bucket: "team".into(),
            access_key_id: "AKIDEXAMPLE".into(),
            secret_access_key: "very-secret-key".into(),
        }
    }

    #[tokio::test]
    async fn presigned_invite_links_carry_no_secret() {
        let config = BucketConfig {
            endpoint: "http://localhost:9".into(),
            region: "us-east-1".into(),
            bucket: "team".into(),
            access_key_id: "AKIDEXAMPLE".into(),
            secret_access_key: "very-secret-key".into(),
        };
        let bucket = config.connect("workspace").unwrap();
        let links = bucket
            .presign_invite("token123", Duration::from_secs(60))
            .await
            .unwrap();
        for url in [&links.request_url, &links.answer_url] {
            assert!(url.contains("/team/workspace/invites/token123/"), "{url}");
            assert!(url.contains("X-Amz-Signature="), "{url}");
            assert!(!url.contains("very-secret-key"), "{url}");
        }
    }

    #[test]
    fn a_long_run_splits_into_readable_segments_in_order() {
        let author = iroh::SecretKey::generate().public();
        let envelope = |seq| Envelope {
            format: crate::crypto::OP_FORMAT,
            author,
            seq,
            epoch: 1,
            nonce: [0; 24],
            ciphertext: vec![0; 3 * 1024 * 1024],
        };
        let run: Vec<_> = (1..=25).map(envelope).collect();

        let segments = split_into_segments(&run).unwrap();

        assert!(segments.len() > 1);
        for segment in &segments {
            let size = encode_segment(segment).unwrap().len();
            assert!(size as u64 <= MAX_OBJECT_SIZE, "a segment of {size} bytes");
        }
        let seqs: Vec<u64> = segments.concat().iter().map(|envelope| envelope.seq).collect();
        assert_eq!(seqs, (1..=25).collect::<Vec<_>>());
        assert_eq!(split_into_segments(&run[..2]).unwrap().len(), 1);
    }
}
