//! Segments of someone else's ops put up by a device that can't write in
//! their log: `relays/by/<relayer>/<author>/<segment name>`. A device that
//! can write anywhere files them where readers look and takes them away.

use anyhow::Result;
use futures_lite::StreamExt;
use iroh::PublicKey;
use object_store::path::Path;

use super::{
    Bucket, ListedObject, MAX_OBJECT_SIZE, NewerSegment, SegmentName, decode_segment, encode_segment,
    object_version, parse_segment_name, segment_hash, segment_path,
};
use crate::{
    ops::Envelope,
    views::{member_id, parse_member_id},
};

const RELAYS_PREFIX: &str = "relays/by";
/// How much of one relayer's folder is listed at a time: a page. An honest
/// one holds a few objects, so a padded one costs no more than that.
const LISTED_PER_RELAYER: usize = 1000;

/// Where `device` puts the segments it relays, once it writes with a pass.
pub(super) fn folder_of(device: &PublicKey) -> String {
    format!("{RELAYS_PREFIX}/{}/", member_id(device))
}

/// An object in a relayer's folder.
pub struct RelayedObject {
    path: Path,
    pub listed: ListedObject,
    pub size: u64,
    pub modified_ms: i64,
    /// Whose ops it says it holds; `None` if it isn't named as a segment.
    pub segment: Option<RelayedSegment>,
}

impl RelayedObject {
    /// The folder it is in: what one device put up of one author's.
    pub fn folder(&self) -> &str {
        let key = &self.listed.key;
        let end = key.match_indices('/').nth(3).map_or(key.len(), |(at, _)| at);
        &key[..end]
    }
}

pub struct RelayedSegment {
    pub author: PublicKey,
    pub name: SegmentName,
    /// The key it would have in its author's log.
    pub key_in_log: String,
}

impl Bucket {
    pub async fn put_relayed_segment(&self, relayer: &PublicKey, envelopes: &[Envelope]) -> Result<()> {
        let (Some(first), Some(last)) = (envelopes.first(), envelopes.last()) else {
            return Ok(());
        };
        let bytes = encode_segment(envelopes)?;
        let in_log = segment_path(&first.author, first.seq, last.seq, &rand::random(), &bytes);
        let name = in_log.as_ref().trim_start_matches("ops/");
        self.put_new(&Path::from(format!("{}{name}", folder_of(relayer))), bytes)
            .await
    }

    /// What each of `relayers` left, a list for each that left anything.
    pub async fn relayed(&self, relayers: &[PublicKey]) -> Result<Vec<Vec<RelayedObject>>> {
        self.relayed_in(relayers, |folder| folder).await
    }

    /// What each of `relayers` left of `author`'s log.
    pub async fn relayed_of(
        &self,
        author: &PublicKey,
        relayers: &[PublicKey],
    ) -> Result<Vec<Vec<RelayedObject>>> {
        self.relayed_in(relayers, |folder| format!("{folder}{}/", member_id(author)))
            .await
    }

    async fn relayed_in(
        &self,
        relayers: &[PublicKey],
        part_of: impl Fn(String) -> String,
    ) -> Result<Vec<Vec<RelayedObject>>> {
        let prefix = Path::from(RELAYS_PREFIX);
        let folders = self
            .store
            .list_with_delimiter(Some(&prefix))
            .await?
            .common_prefixes;
        let mut relayed = Vec::new();
        for relayer in relayers {
            let folder = folder_of(relayer);
            if !folders.contains(&Path::from(folder.as_str())) {
                continue;
            }
            let part = Path::from(part_of(folder));
            let mut listing = self.store.list(Some(&part)).take(LISTED_PER_RELAYER);
            let mut objects = Vec::new();
            while let Some(meta) = listing.next().await {
                let meta = meta?;
                let key = meta.location.to_string();
                objects.push(RelayedObject {
                    segment: named(&key),
                    listed: ListedObject {
                        key,
                        version: object_version(&meta),
                    },
                    size: meta.size,
                    modified_ms: meta.last_modified.timestamp_millis(),
                    path: meta.location,
                });
            }
            relayed.push(objects);
        }
        Ok(relayed)
    }

    /// The ops in `object`, named as `segment`; `None` once it is gone or if
    /// it isn't what its name says. Fails with [`NewerSegment`] on one that
    /// claims a newer format.
    pub async fn relayed_ops(
        &self,
        object: &RelayedObject,
        segment: &RelayedSegment,
    ) -> Result<Option<Vec<Envelope>>> {
        let Some(bytes) = self.get_at_most(&object.path, MAX_OBJECT_SIZE).await? else {
            return Ok(None);
        };
        if segment_hash(&segment.name.nonce, &bytes) != segment.name.hash {
            return Ok(None);
        }
        match decode_segment(&bytes) {
            Ok(envelopes) => Ok(Some(envelopes)),
            Err(error) if error.is::<NewerSegment>() => Err(error),
            Err(_) => Ok(None),
        }
    }

    pub async fn delete_relayed(&self, object: &RelayedObject) -> Result<()> {
        self.delete(&object.path).await
    }
}

fn named(key: &str) -> Option<RelayedSegment> {
    let (_relayer, rest) = key
        .strip_prefix(RELAYS_PREFIX)?
        .strip_prefix('/')?
        .split_once('/')?;
    let author = parse_member_id(rest.split_once('/')?.0).ok()?;
    let key_in_log = format!("ops/{rest}");
    let name = parse_segment_name(&author, &key_in_log)?;
    Some(RelayedSegment {
        author,
        name,
        key_in_log,
    })
}
