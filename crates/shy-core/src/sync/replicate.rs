//! Moving envelopes between the local log and the bucket.

use anyhow::Result;
use iroh::PublicKey;
use tracing::warn;

use super::receive::SegmentRead;
use crate::{
    ops::{Envelope, now_ms},
    transport::bucket::{
        FetchedSegment, ListedObject, MAX_OBJECT_SIZE, SegmentName, encode_segment, listing_after,
        parse_segment_name, segment_hash, split_into_segments,
    },
    views::member_id,
    workspace::Workspace,
};

/// At most this many skipped objects are remembered; past it, the rest are
/// fetched again each pass rather than using unbounded memory.
pub(super) const MAX_SKIPPED_SEGMENTS: usize = 10_000;
/// Failed downloads of one object before it's skipped for the run: enough
/// to ride out a network blip, few enough that objects a key holder made
/// unreadable cost little.
const MAX_FETCH_FAILURES: u32 = 3;
/// Reads of a member's log before their removal freezes it: as many as it
/// takes to give up an object that keeps failing.
pub(super) const REMOVAL_READS: u32 = MAX_FETCH_FAILURES;
pub(super) const REMOVAL_RETRY_PAUSE: std::time::Duration = std::time::Duration::from_secs(1);

/// A read left out an object that couldn't be downloaded and may hold ops
/// we lack.
#[derive(Debug)]
struct Unfetched {
    key: String,
}

impl std::fmt::Display for Unfetched {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "couldn't download {}, which may hold ops we lack",
            self.key
        )
    }
}

impl std::error::Error for Unfetched {}

pub(super) fn is_unfetched(error: &anyhow::Error) -> bool {
    error.is::<Unfetched>()
}

#[derive(Debug)]
pub(super) struct NewerOwnSegment {
    key: String,
}

impl NewerOwnSegment {
    pub(super) fn at(key: &str) -> Self {
        Self { key: key.to_owned() }
    }
}

impl std::fmt::Display for NewerOwnSegment {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} says a newer version of shyspace wrote it; update shyspace, then restore",
            self.key
        )
    }
}

impl std::error::Error for NewerOwnSegment {}

/// How often a sweep reads every author past what we hold, at most.
const SWEEP_EVERY_MS: i64 = 60 * 60 * 1000;
const LAST_SWEEP_META: &str = "last_sweep_ms";
/// Followed by an author's id: how far their log is checked against the bucket.
const CHECKED_AGAINST_BUCKET_META: &str = "checked_against_bucket/";

#[derive(Default)]
pub(super) struct SegmentsRead {
    /// The first op that failed locally.
    pub local_failure: Option<anyhow::Error>,
    /// The (first, last) ranges of segments read that hold exactly our log.
    pub matching: Vec<(u64, u64)>,
    /// An op couldn't even be kept, so reading stopped for this author.
    pub is_stopped: bool,
    /// Objects that couldn't be downloaded, with the last seq their names
    /// claim.
    pub unfetched: Vec<(String, u64)>,
    /// Segments of our own log that claim a newer format, met while a
    /// restore reads it back, with the last seq their names claim.
    pub newer: Vec<(String, u64)>,
}

impl SegmentsRead {
    pub(super) fn absorb(&mut self, other: SegmentsRead) {
        self.matching.extend(other.matching);
        self.unfetched.extend(other.unfetched);
        self.newer.extend(other.newer);
        if let Some(error) = other.local_failure {
            self.local_failure.get_or_insert(error);
        }
        self.is_stopped |= other.is_stopped;
    }
}

fn checked_meta(author: &PublicKey) -> String {
    format!("{CHECKED_AGAINST_BUCKET_META}{}", member_id(author))
}

/// How far a log is checked against the bucket once `ranges` are: the
/// furthest point reachable from `checked` through ranges that each start
/// no later than right after it. Only ranges whose envelopes are exactly
/// ours count, so junk can't push it on.
fn checked_through(checked: u64, mut ranges: Vec<(u64, u64)>) -> u64 {
    ranges.sort_unstable();
    ranges.into_iter().fold(checked, |reached, (first, last)| {
        if first <= reached.saturating_add(1) {
            reached.max(last)
        } else {
            reached
        }
    })
}

impl Workspace {
    /// Reads new segments from everyone who was ever a member: a newcomer
    /// also needs the history of people removed before they joined. Our own
    /// log is included so a restored device learns what it already wrote.
    /// Each author is listed from what we hold of their log, never from a
    /// stored bucket key, so objects others put in the bucket can't make us
    /// skip any of it. An op that fails locally is parked and doesn't hold
    /// reading back, unless it couldn't even be parked; a log that fails to
    /// read doesn't hold back the others. The first error is returned at the
    /// end. Returns whether anything new came.
    pub(crate) async fn pull(&self) -> Result<bool> {
        let gaps = self.gaps_to_repair()?;
        let mut first_failure = None;
        let mut has_found_new = false;
        let authors = self.state().store.everyone_ever()?;
        for author in authors {
            let held = self.state().store.last_seq(&author)?;
            match self.sweep_author(&author).await {
                Ok(Some(error)) | Err(error) => {
                    first_failure.get_or_insert(error);
                }
                Ok(None) => {
                    for gap in gaps.iter().filter(|(gap_author, _)| *gap_author == author) {
                        self.mark_gap_repaired(*gap);
                    }
                }
            }
            has_found_new |= self.state().store.last_seq(&author)? > held;
        }
        // A sweep cut short by a failure isn't done; try again next pass.
        if first_failure.is_none() {
            let now = now_ms()?;
            self.state().store.set_meta(LAST_SWEEP_META, &now.to_le_bytes())?;
        }
        first_failure.map_or(Ok(has_found_new), Err)
    }

    /// Reads `author`'s segments that may hold ops past what we hold (names
    /// sort by their last seq, so listing past what we hold finds them all);
    /// returns why the read isn't complete, if it isn't (see
    /// `incomplete_read`). Only names that parse are
    /// fetched, so junk costs a line in a listing, never a download.
    pub(crate) async fn pull_author(&self, author: &PublicKey) -> Result<Option<anyhow::Error>> {
        let held = self.state().store.last_seq(author)?;
        let listed = self
            .bucket()
            .list_segments(author, Some(&listing_after(author, held)))
            .await?;
        let candidates = self.named_unskipped(author, listed);
        let mut chain = self.read_covering_chain(author, &candidates).await?;
        if chain.read.is_stopped {
            return self.incomplete_read(author, chain.read);
        }
        let held = self.state().store.last_seq(author)?;
        let rest = candidates
            .into_iter()
            .filter(|(object, name)| !chain.tried.contains(&object.key) && name.last > held)
            .collect();
        let (rest_read, _) = self.read_rest(author, rest).await?;
        chain.read.absorb(rest_read);
        self.incomplete_read(author, chain.read)
    }

    /// The listed objects whose names are `author`'s segments, with those
    /// names, leaving out those already found unsettled this run.
    fn named_unskipped(
        &self,
        author: &PublicKey,
        listed: Vec<ListedObject>,
    ) -> Vec<(ListedObject, SegmentName)> {
        let skipped = self.skipped_segments().clone();
        listed
            .into_iter()
            .filter(|object| !skipped.contains(object))
            .filter_map(|object| parse_segment_name(author, &object.key).map(|name| (object, name)))
            .collect()
    }

    /// Reads all of `member`'s log that can be read, before their removal
    /// freezes it there. What was given up earlier gets fresh tries, and a
    /// download that fails is tried again, so a network blip can't cut
    /// their last messages off on every device. One that still fails is
    /// left out: the member could plant a fresh one before every attempt.
    pub(crate) async fn collect_removed_log(&self, member: &PublicKey) -> Result<()> {
        self.read_whole_log_of(member).await?;
        self.read_relayed_ops_of(member).await
    }

    async fn read_whole_log_of(&self, member: &PublicKey) -> Result<()> {
        self.forget_given_up_segments_of(member);
        for read in 1..=REMOVAL_READS {
            let Some(error) = self.pull_author(member).await? else {
                return Ok(());
            };
            if !error.is::<Unfetched>() {
                return Err(error);
            }
            if read == REMOVAL_READS {
                warn!("removing a member without part of their log, which can't be downloaded: {error:#}");
                return Ok(());
            }
            tokio::time::sleep(REMOVAL_RETRY_PAUSE).await;
        }
        Ok(())
    }

    /// Like `pull_author`, but lists past what we have checked against the
    /// bucket rather than past what we hold, so ops we got only over gossip
    /// are compared with the bucket's copy (#109): a segment whose range we
    /// hold is fetched only if its name's hash differs from our own copy's,
    /// and then the different version is proved forked.
    async fn sweep_author(&self, author: &PublicKey) -> Result<Option<anyhow::Error>> {
        let held = self.state().store.last_seq(author)?;
        // We can't have checked what we no longer hold (a restore leaves the
        // log out).
        let stored_checked = self.checked_against_bucket(author)?;
        let checked = stored_checked.min(held);
        if checked < stored_checked {
            self.save_checked(author, checked)?;
        }
        let listed = self
            .bucket()
            .list_segments(author, Some(&listing_after(author, checked)))
            .await?;
        let candidates = self.named_unskipped(author, listed);
        let chain = self.read_covering_chain(author, &candidates).await?;
        let mut read = chain.read;
        if !read.is_stopped {
            let held = self.state().store.last_seq(author)?;
            let mut differing = Vec::new();
            let mut past_held = Vec::new();
            for (object, name) in candidates {
                if chain.tried.contains(&object.key) {
                    continue;
                }
                if name.last > held {
                    past_held.push((object, name));
                } else if self.is_same_as_ours(author, &name)? {
                    read.matching.push((name.first, name.last));
                } else {
                    differing.push(object);
                }
            }
            read.absorb(self.read_segments(author, differing).await?);
            if !read.is_stopped {
                let (rest_read, unread) = self.read_rest(author, past_held).await?;
                read.absorb(rest_read);
                // A covered pack left unread may still hold a second version
                // of an op; compare it like any other object we hold.
                let mut differing = Vec::new();
                for (object, name) in unread {
                    if self.is_same_as_ours(author, &name)? {
                        read.matching.push((name.first, name.last));
                    } else {
                        differing.push(object);
                    }
                }
                read.absorb(self.read_segments(author, differing).await?);
            }
        }
        let checked_now = checked_through(checked, std::mem::take(&mut read.matching));
        if checked_now > checked {
            self.save_checked(author, checked_now)?;
        }
        self.incomplete_read(author, read)
    }

    /// Why a read of `author`'s log isn't complete, if it isn't: an op that
    /// failed locally, or an object whose name claims ops past what we now
    /// hold that couldn't be downloaded or, read back after a restore,
    /// claims a newer format. Callers count the read as done only without
    /// one, so it is tried again.
    fn incomplete_read(&self, author: &PublicKey, read: SegmentsRead) -> Result<Option<anyhow::Error>> {
        if read.local_failure.is_some() {
            return Ok(read.local_failure);
        }
        let held = self.state().store.last_seq(author)?;
        if let Some((key, _)) = read.newer.into_iter().find(|(_, last)| *last > held) {
            return Ok(Some(NewerOwnSegment::at(&key).into()));
        }
        Ok(read
            .unfetched
            .into_iter()
            .find(|(_, last)| *last > held)
            .map(|(key, _)| anyhow::Error::new(Unfetched { key })))
    }

    /// Whether our copy of `name`'s range encodes to exactly the bytes its
    /// hash names, as an honest upload of the same ops does. A range bigger
    /// than any segment can't be, so it isn't loaded.
    pub(super) fn is_same_as_ours(&self, author: &PublicKey, name: &SegmentName) -> Result<bool> {
        let size = self
            .state()
            .store
            .envelope_bytes_between(author, name.first, name.last)?;
        if size > MAX_OBJECT_SIZE {
            return Ok(false);
        }
        let ours = self
            .state()
            .store
            .envelopes_between(author, name.first, name.last)?;
        if u64::try_from(ours.len())? != name.last - name.first + 1 {
            return Ok(false);
        }
        Ok(segment_hash(&name.nonce, &encode_segment(&ours)?) == name.hash)
    }

    /// Whether every one of these envelopes is a version in our log, or one
    /// with nothing left to learn from (see `is_known_copy`). Only then does
    /// a segment count as checked against the bucket: headers aren't
    /// signed, so junk with real headers must not count. A genuine segment's
    /// seqs run without gaps, so the two are compared pairwise.
    fn is_all_in_our_log(&self, author: &PublicKey, envelopes: &[Envelope]) -> Result<bool> {
        let (Some(first), Some(last)) = (envelopes.first(), envelopes.last()) else {
            return Ok(false);
        };
        let state = self.state();
        let ours = state.store.envelopes_between(author, first.seq, last.seq)?;
        if ours.len() != envelopes.len() {
            return Ok(false);
        }
        for (theirs, stored) in envelopes.iter().zip(&ours) {
            if stored.seq != theirs.seq || !self.is_known_copy(&state, theirs)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn save_checked(&self, author: &PublicKey, checked: u64) -> Result<()> {
        self.state()
            .store
            .set_meta(&checked_meta(author), &checked.to_le_bytes())
    }

    pub(crate) fn checked_against_bucket(&self, author: &PublicKey) -> Result<u64> {
        let Some(saved) = self.state().store.meta(&checked_meta(author))? else {
            return Ok(0);
        };
        let bytes = <[u8; 8]>::try_from(saved.as_slice())
            .map_err(|_| anyhow::anyhow!("unreadable bucket-checked mark for {author}"))?;
        Ok(u64::from_le_bytes(bytes))
    }

    /// Fetches and applies `listed` segments of `author`'s. Unsettled ones
    /// are skipped for the rest of the run.
    pub(super) async fn read_segments(
        &self,
        author: &PublicKey,
        listed: Vec<ListedObject>,
    ) -> Result<SegmentsRead> {
        let mut segments = self.bucket().fetch_segments(author, listed);
        let mut read_all = SegmentsRead::default();
        while let Some(segment) = segments.next().await? {
            if self.take_segment(author, segment, &mut read_all)?.is_stopped {
                read_all.is_stopped = true;
                break;
            }
        }
        Ok(read_all)
    }

    /// Applies one fetched segment of `author`'s, noting in `read_all` what
    /// it found; one that doesn't settle is skipped for the rest of the run.
    pub(super) fn take_segment(
        &self,
        author: &PublicKey,
        segment: FetchedSegment,
        read_all: &mut SegmentsRead,
    ) -> Result<SegmentRead> {
        if segment.is_unfetched {
            self.note_unfetched(author, segment.listed, read_all)?;
            return Ok(SegmentRead::default());
        }
        if segment.is_newer && self.is_reading_back_our_log(author)? {
            if let Some(name) = parse_segment_name(author, &segment.listed.key) {
                read_all.newer.push((segment.listed.key, name.last));
            }
            return Ok(SegmentRead::default());
        }
        self.fetch_failures().remove(&segment.listed);
        let mut read = self.receive_segment(author, &segment.listed.key, &segment.envelopes)?;
        let name = parse_segment_name(author, &segment.listed.key);
        let is_checked = read.is_settled && self.is_all_in_our_log(author, &segment.envelopes)?;
        if let Some(name) = &name
            && is_checked
        {
            self.note_found_in_bucket(author, name.first, name.last)?;
        }
        match name {
            Some(name) if is_checked => read_all.matching.push((name.first, name.last)),
            _ if !read.is_stopped => {
                let mut skipped = self.skipped_segments();
                if skipped.len() < MAX_SKIPPED_SEGMENTS {
                    skipped.insert(segment.listed);
                }
            }
            _ => {}
        }
        if let Some(error) = read.local_failure.take() {
            read_all.local_failure.get_or_insert(error);
        }
        Ok(read)
    }

    /// Notes an object that couldn't be downloaded: tried again at later
    /// reads, and given up for the run once it has failed too often, so it
    /// no longer keeps reads from finishing (one a gap repair puts back is
    /// still given up). Past the cap on what is counted, a failure is given
    /// up at once.
    fn note_unfetched(
        &self,
        author: &PublicKey,
        listed: ListedObject,
        read_all: &mut SegmentsRead,
    ) -> Result<()> {
        if self.is_reading_back_our_log(author)? || !self.is_given_up_after_failing(&listed) {
            if let Some(name) = parse_segment_name(author, &listed.key) {
                read_all.unfetched.push((listed.key, name.last));
            }
            return Ok(());
        }
        let mut skipped = self.skipped_segments();
        if skipped.len() < MAX_SKIPPED_SEGMENTS {
            skipped.insert(listed);
        }
        Ok(())
    }

    /// Whether a restore is reading `author`'s log back as ours. Nothing of
    /// it may be passed over then: a write could take its seqs.
    pub(super) fn is_reading_back_our_log(&self, author: &PublicKey) -> Result<bool> {
        Ok(*author == self.me() && self.state().store.is_catching_up()?)
    }

    /// Counts a failed download of `listed`, and says whether it has now
    /// failed too often to try again this run (also once the count is full).
    pub(super) fn is_given_up_after_failing(&self, listed: &ListedObject) -> bool {
        let mut failures = self.fetch_failures();
        let is_counted = failures.contains_key(listed) || failures.len() < MAX_SKIPPED_SEGMENTS;
        if !is_counted {
            return true;
        }
        let count = failures.entry(listed.clone()).or_insert(0);
        *count = count.saturating_add(1);
        *count >= MAX_FETCH_FAILURES
    }

    fn fetch_failures(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<ListedObject, u32>> {
        self.inner
            .fetch_failures
            .lock()
            .expect("fetch failures lock poisoned by an earlier panic")
    }

    /// Whether a sweep is due: the hourly net under heads and hints, which
    /// reads every author past what it has checked against the bucket. Timed by the wall clock, saved,
    /// so a restart or sleep doesn't put it off; a clock set back makes it
    /// due at once.
    pub(crate) fn is_sweep_due(&self) -> Result<bool> {
        let Some(saved) = self.state().store.meta(LAST_SWEEP_META)? else {
            return Ok(true);
        };
        let Ok(bytes) = <[u8; 8]>::try_from(saved.as_slice()) else {
            warn!("the time of the last sweep is unreadable; sweeping now");
            return Ok(true);
        };
        let last_ms = i64::from_le_bytes(bytes);
        let now = now_ms()?;
        Ok(now < last_ms || now.saturating_sub(last_ms) >= SWEEP_EVERY_MS)
    }

    /// As if the last sweep had been at `last_ms`.
    #[cfg(test)]
    pub(crate) fn set_last_sweep(&self, last_ms: i64) {
        self.state()
            .store
            .set_meta(LAST_SWEEP_META, &last_ms.to_le_bytes())
            .expect("the store is writable in tests");
    }
    /// Uploads our ops that aren't in the bucket yet, in as few segments as
    /// others can still read, then any packs due (see `packing`).
    pub(crate) async fn push(&self) -> Result<()> {
        let _guard = self.inner.push_lock.lock().await;
        let me = self.me();
        // Before uploading, so a store that never packed starts from here.
        let packed_through = self.packed_through()?;
        let unpushed = self.state().store.unpushed(&me)?;
        if !unpushed.is_empty() {
            for segment in split_into_segments(&unpushed)? {
                let last = segment
                    .last()
                    .expect("split_into_segments never makes an empty segment")
                    .seq;
                self.bucket().put_segment(segment).await?;
                self.state().store.mark_pushed(&me, last)?;
            }
            self.write_head().await?;
        }
        self.upload_due_packs(packed_through).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checked_mark_moves_only_through_ranges_that_join_up() {
        assert_eq!(checked_through(5, vec![(6, 9), (10, 12)]), 12);
        assert_eq!(
            checked_through(5, vec![(10, 12), (6, 9)]),
            12,
            "order doesn't matter"
        );
        assert_eq!(checked_through(5, vec![(3, 7)]), 7, "an overlap carries on");
        assert_eq!(checked_through(5, vec![(8, 20)]), 5, "a gap stops it");
        assert_eq!(checked_through(5, vec![(1, 4)]), 5, "it never moves back");
        assert_eq!(checked_through(0, vec![(1, u64::MAX)]), u64::MAX);
    }
}
