//! Forked logs (#109): an author who signs two different versions of one op
//! could show each to different people. When both versions reach a device,
//! it records the fork, and neither version counts there; each sync pass
//! shares the proof through the bucket, so every device ends up the same.
//! Only the author's key can make a proof: the versions must differ in what
//! the author signed, not just in their encryption, which anyone holding the
//! epoch key could redo.

use std::collections::HashSet;

use anyhow::Result;
use bytes::Bytes;
use iroh::PublicKey;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::receive::{AuthorKey, MAX_PENDING_EPOCHS_AHEAD, author_epoch_key};
use crate::{
    crypto,
    ops::{Envelope, now_ms},
    storage::CheckedFork,
    transport::bucket::{ListedProof, MAX_FORK_PROOF_BYTES},
    views::Change,
    workspace::{State, Workspace},
};

/// New fork proof objects fetched a pass, oldest first, and at least one.
/// Each is fetched once, ever, so this only spreads out the work junk
/// listed under many names costs; oldest first, junk put after a proof
/// can't hold it back.
const PROOF_FETCHES_PER_PASS: usize = 1_000;
const PROOF_BYTES_PER_PASS: u64 = MAX_FORK_PROOF_BYTES;
/// Objects whose downloads failed before, tried again a pass, once their
/// wait is over, fewest failures first. A failure is never taken as an
/// answer: the network may be to blame.
const PROOF_RETRIES_PER_PASS: usize = 20;

enum Fetched {
    Bytes(Bytes),
    Gone,
    Failed,
}

/// Two versions of one op, each one byte-for-byte as it arrived.
#[derive(Serialize, Deserialize)]
struct ForkProof {
    first: Envelope,
    second: Envelope,
}

enum Verdict {
    Forked,
    /// The same op twice, or not a proof at all.
    Refused(String),
    /// It needs this epoch's key, which hasn't arrived yet.
    NotYet(u64),
}

/// What another copy of an op we already have came to.
pub(super) enum SecondLook {
    Settled(Vec<Change>),
    /// It needs an epoch key that hasn't arrived yet; keep it until then.
    NotYet,
    /// It proves nothing, like any op that doesn't check out.
    Refused(String),
}

impl Workspace {
    /// Looks at another copy of an op whose place in its author's log is
    /// already filled.
    pub(super) fn check_for_fork(&self, state: &State, envelope: &Envelope) -> Result<SecondLook> {
        let (author, seq) = (envelope.author, envelope.seq);
        if state.store.is_forked(&author, seq)? {
            return Ok(SecondLook::Settled(Vec::new()));
        }
        let Some(stored) = state.store.applied_envelope(&author, seq)? else {
            return Ok(SecondLook::Settled(Vec::new()));
        };
        // The usual case is the same op again. One refused for its size (or
        // junk too big to keep) has only its header: nothing to compare.
        if stored == *envelope || stored.ciphertext.is_empty() {
            return Ok(SecondLook::Settled(Vec::new()));
        }
        let proof = postcard::to_stdvec(&ForkProof {
            first: stored,
            second: envelope.clone(),
        })?;
        match judge(state, &author, seq, &proof)? {
            Verdict::Forked => {
                let fork = CheckedFork { author, seq, proof };
                Ok(SecondLook::Settled(self.record_forks(state, &[fork])?))
            }
            Verdict::Refused(reason) => Ok(SecondLook::Refused(format!(
                "another copy of {author}'s op {seq}: {reason}"
            ))),
            Verdict::NotYet(_) => Ok(SecondLook::NotYet),
        }
    }

    /// Learns the forks proved in the bucket, and makes sure each fork we
    /// know of has a proof there. Objects of forks we already know are
    /// never fetched, so junk named after a proof we hold costs us nothing.
    pub(super) async fn share_forks(&self) -> Result<()> {
        let listed = self.bucket().fork_proofs().await?;
        let mut proved = Vec::new();
        let mut proved_slots = HashSet::new();
        for listing in self.proof_objects_to_fetch(&listed)? {
            let ListedProof {
                author, seq, path, ..
            } = listing;
            if proved_slots.contains(&(*author, *seq)) {
                continue;
            }
            let Fetched::Bytes(proof) = self.fetch_fork_proof(listing).await? else {
                continue;
            };
            let state = self.state();
            match judge(&state, author, *seq, &proof)? {
                Verdict::Forked => {
                    proved_slots.insert((*author, *seq));
                    state
                        .store
                        .put_fork_proof_copy(author, *seq, path, Some(&listing.version))?;
                    proved.push(CheckedFork {
                        author: *author,
                        seq: *seq,
                        proof: proof.to_vec(),
                    });
                }
                Verdict::Refused(reason) => {
                    warn!("ignoring the fork proof {path}: {reason}");
                    state.store.mark_fork_proof_checked(path, None)?;
                }
                Verdict::NotYet(epoch) => state.store.mark_fork_proof_checked(path, Some(epoch))?,
            }
        }
        if !proved.is_empty() {
            let changes = self.record_forks(&self.state(), &proved)?;
            for change in changes {
                self.emit(change);
            }
        }
        self.put_up_missing_fork_proofs(&listed).await
    }

    /// This pass's share of the objects that might prove a fork we don't
    /// know yet: never-tried ones oldest first, up to a count and a size,
    /// then a few that failed before and whose wait is over.
    fn proof_objects_to_fetch<'a>(&self, listed: &'a [ListedProof]) -> Result<Vec<&'a ListedProof>> {
        let now = now_ms()?;
        let store = &self.state().store;
        let failures = store.fork_proof_failures()?;
        let mut untried = Vec::new();
        let mut retries = Vec::new();
        for listing in listed {
            if store.is_forked(&listing.author, listing.seq)?
                || !store.should_fetch_fork_proof(&listing.path)?
            {
                continue;
            }
            if listing.size > MAX_FORK_PROOF_BYTES {
                store.mark_fork_proof_checked(&listing.path, None)?;
                continue;
            }
            match failures.get(&listing.path) {
                None => untried.push(listing),
                Some(failed) if failed.retry_after_ms <= now => retries.push((failed.count, listing)),
                Some(_) => {}
            }
        }
        untried.sort_by(|one, other| (one.modified_ms, &one.path).cmp(&(other.modified_ms, &other.path)));
        retries.sort_by(|(one_count, one), (other_count, other)| {
            (one_count, one.modified_ms, &one.path).cmp(&(other_count, other.modified_ms, &other.path))
        });
        let mut picked = Vec::new();
        let mut bytes_left = PROOF_BYTES_PER_PASS;
        for listing in untried {
            if picked.len() == PROOF_FETCHES_PER_PASS || (!picked.is_empty() && listing.size > bytes_left) {
                break;
            }
            bytes_left = bytes_left.saturating_sub(listing.size);
            picked.push(listing);
        }
        picked.extend(
            retries
                .into_iter()
                .take(PROOF_RETRIES_PER_PASS)
                .map(|(_, listing)| listing),
        );
        Ok(picked)
    }

    /// Puts up a new copy of each fork's proof unless the object last known
    /// to hold one still does: listed at the version we knew, or, listed at
    /// another, found holding a proof when fetched. One that can't be put
    /// doesn't stop the others; the first error is returned at the end.
    async fn put_up_missing_fork_proofs(&self, listed: &[ListedProof]) -> Result<()> {
        let known = self.state().store.fork_proofs()?;
        let mut first_failure = None;
        for (author, seq, proof) in known {
            let is_up = match self.is_fork_proof_up(listed, &author, seq).await {
                Ok(is_up) => is_up,
                Err(error) => {
                    first_failure.get_or_insert(error);
                    continue;
                }
            };
            if is_up {
                continue;
            }
            match self.bucket().put_fork_proof(&author, seq, proof).await {
                Ok((path, version)) => {
                    self.state()
                        .store
                        .put_fork_proof_copy(&author, seq, &path, version.as_deref())?;
                }
                Err(error) => {
                    first_failure.get_or_insert(error);
                }
            }
        }
        first_failure.map_or(Ok(()), Err)
    }

    async fn is_fork_proof_up(&self, listed: &[ListedProof], author: &PublicKey, seq: u64) -> Result<bool> {
        let Some((path, version)) = self.state().store.fork_proof_copy(author, seq)? else {
            return Ok(false);
        };
        let Some(listing) = listed.iter().find(|listing| listing.path == path) else {
            return Ok(false);
        };
        if version.as_ref() == Some(&listing.version) {
            return Ok(true);
        }
        // Written again since (never by us: each copy we put has a new
        // name), or the bucket names versions differently when listing than
        // when putting: what it holds now decides, and if that can't be
        // read, a new copy goes up.
        let Fetched::Bytes(stored) = self.fetch_fork_proof(listing).await? else {
            return Ok(false);
        };
        let state = self.state();
        let holds_a_proof = matches!(judge(&state, author, seq, &stored)?, Verdict::Forked);
        if holds_a_proof {
            state
                .store
                .put_fork_proof_copy(author, seq, &path, Some(&listing.version))?;
        }
        Ok(holds_a_proof)
    }

    /// Downloads a proof object. One that's gone is remembered for good, as
    /// names are never reused; a failure is counted in the store, to be
    /// tried again later.
    async fn fetch_fork_proof(&self, listing: &ListedProof) -> Result<Fetched> {
        match self.bucket().fork_proof(&listing.path).await {
            Ok(Some(proof)) => {
                self.state().store.forget_fork_proof_failures(&listing.path)?;
                Ok(Fetched::Bytes(proof))
            }
            Ok(None) => {
                let store = &self.state().store;
                store.forget_fork_proof_failures(&listing.path)?;
                store.mark_fork_proof_checked(&listing.path, None)?;
                Ok(Fetched::Gone)
            }
            // Anyone with the bucket keys can put one a plain GET is
            // refused; it waits longer after each failure.
            Err(error) => {
                warn!(
                    "passing over the fork proof {} for now: it can't be fetched: {error:#}",
                    listing.path
                );
                self.state()
                    .store
                    .note_fork_proof_failure(&listing.path, now_ms()?)?;
                Ok(Fetched::Failed)
            }
        }
    }

    fn record_forks(&self, state: &State, forks: &[CheckedFork]) -> Result<Vec<Change>> {
        for fork in forks {
            warn!(
                "{} signed two versions of their op {}; neither counts",
                fork.author, fork.seq
            );
        }
        if !state.store.record_forks(forks, self.apply_context())? {
            return Ok(Vec::new());
        }
        state.store.all_view_changes()
    }
}

/// Whether `proof` shows `author` signed two different versions of op `seq`,
/// each when they could write it.
fn judge(state: &State, author: &PublicKey, seq: u64, proof: &[u8]) -> Result<Verdict> {
    let refused = |reason: &str| Ok(Verdict::Refused(reason.to_owned()));
    if u64::try_from(proof.len())? > MAX_FORK_PROOF_BYTES {
        return refused("too large to be a proof");
    }
    let Ok(ForkProof { first, second }) = postcard::from_bytes(proof) else {
        return refused("unreadable");
    };
    let newest_epoch = state.mls.epoch()? + MAX_PENDING_EPOCHS_AHEAD;
    let mut signed = Vec::new();
    let mut missing_epoch = None;
    for version in [&first, &second] {
        if version.author != *author || version.seq != seq {
            return refused("about another op");
        }
        // Maybe we're far behind: wait for that epoch rather than refuse.
        if version.epoch > newest_epoch {
            return Ok(Verdict::NotYet(version.epoch));
        }
        match author_epoch_key(state, version)? {
            AuthorKey::Refused(reason) => return Ok(Verdict::Refused(reason)),
            AuthorKey::NotYet => missing_epoch = Some(version.epoch),
            AuthorKey::Ready(key) => match crypto::signed_body(version, &key) {
                // The header the author signed holds the epoch, so a
                // different epoch is a different version too.
                Ok(body) => signed.push((version.epoch, body)),
                Err(error) => return Ok(Verdict::Refused(format!("{error:#}"))),
            },
        }
    }
    Ok(match (missing_epoch, signed.as_slice()) {
        (Some(epoch), _) => Verdict::NotYet(epoch),
        (None, [first, second]) if first != second => Verdict::Forked,
        _ => Verdict::Refused("the same op twice".into()),
    })
}
