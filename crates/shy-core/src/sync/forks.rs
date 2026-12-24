//! Forked logs (#109): an author who signs two different versions of one op
//! could show each to different people. When both versions reach a device,
//! it records the proof; each sync pass shares it through the bucket, so
//! every device ends up the same. Two versions of one signature kind are a
//! fork. One signed with Ed25519 alone and one signed hybrid are kept side
//! by side, and `storage::slots` chooses which counts: someone who can forge
//! Ed25519 must not be able to block a hybrid op by forking it. Only the
//! author's keys can make a proof: the versions must differ in what the
//! author signed, not just in their encryption, which anyone holding the
//! epoch key could redo.

use std::collections::{HashMap, HashSet};

use anyhow::{Result, bail};
use bytes::Bytes;
use iroh::PublicKey;
use tracing::warn;

pub(crate) use self::proof::encode_fork_proof;
use self::proof::{ForkProof, Read};
use super::receive::{AuthorKey, MAX_PENDING_EPOCHS_AHEAD, author_epoch_key, open_with, park};
use crate::{
    crypto::{self, SignedContent, Unreadable},
    ops::{Envelope, MAX_PAGE_UPDATE_BYTES, SignatureKind, now_ms},
    signing::NotPinned,
    storage::{CheckedFork, NewerClaim, ProofKind, Store, Version},
    transport::bucket::{
        ListedProof, MAX_FORK_PROOF_BYTES, fork_proof_name_hash, is_in_a_devices_folder, login::Reach,
    },
    views::Change,
    workspace::{State, Workspace},
};

mod proof;

/// Fork proof objects fetched a pass, oldest first: never-tried ones up
/// to these limits, and as many again that failed before and whose wait
/// is over, fewest failures first. Each object is fetched once, ever (by
/// each version, if a newer one wrote it), so
/// this only spreads out the work junk listed under many names costs;
/// oldest first, junk put after a proof can't hold it back. No object over
/// the byte limit is fetched at all.
const PROOF_FETCHES_PER_PASS: usize = 1_000;
const PROOF_BYTES_PER_PASS: u64 = MAX_FORK_PROOF_BYTES;

/// Proof objects for a place further than this past the highest seq we
/// hold of its author wait, unfetched, until our copy of that log gets
/// this close: anyone who can forge Ed25519 could plant proofs at every
/// place ahead.
const PROOF_LEAD: u64 = 1_000;

pub const SIGNED_AS_THIS_DEVICE: &str = "Someone signed a change as this device that it never made. Messages you sent may not have arrived: check, and send again any that are missing. Membership and key changes are still safe.";

enum Fetched {
    Bytes(Bytes),
    Gone,
    Failed,
}

enum Verdict {
    /// Two different versions, both signed by the author.
    Proved(ProofKind),
    /// The same op twice, or not a proof at all.
    Refused(String),
    /// It needs something that hasn't arrived yet.
    NotYet(Awaited),
    /// A newer version wrote it, or an op in it: nothing can be checked.
    Newer(NewerClaim),
}

/// What one version of an op shows once looked at.
enum Look {
    Signed(SignedContent),
    Refused(String),
    NotYet(Awaited),
    Newer(NewerClaim),
}

/// What a version that can't be checked yet waits for.
#[derive(Clone, Copy)]
enum Awaited {
    EpochKey(u64),
    /// Its author's pin, missing only from a damaged store.
    Pin,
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
    /// already filled: the same op again, a fork, or a version of the other
    /// signature kind, kept beside the one there.
    pub(super) fn check_for_fork(&self, state: &State, envelope: &Envelope) -> Result<SecondLook> {
        let (author, seq) = (envelope.author, envelope.seq);
        // Nothing counts there any more, whatever else comes.
        if state.store.has_proof(&author, seq, ProofKind::Hybrid)? {
            return Ok(SecondLook::Settled(Vec::new()));
        }
        let versions = state.store.versions_at(&author, seq)?;
        // The usual case is the same op again.
        if versions.is_empty() || versions.iter().any(|version| version.envelope == *envelope) {
            return Ok(SecondLook::Settled(Vec::new()));
        }
        let refused = |reason: String| {
            Ok(SecondLook::Refused(format!(
                "another copy of {author}'s op {seq}: {reason}"
            )))
        };
        // The new copy is looked at first, so junk fails before a stored op
        // (as large as an op gets, and signed hybrid maybe) is opened.
        let kind = match look_at(state, envelope)? {
            Look::Signed(content) => content.signature_kind(),
            Look::Refused(reason) => return refused(reason),
            Look::NotYet(_) => return Ok(SecondLook::NotYet),
            Look::Newer(_) => return refused("in a newer format: only a hint".into()),
        };
        let Some(same_kind) = versions.iter().find(|version| version.signature_kind() == kind) else {
            return self.keep_rival(state, envelope, &versions[0]);
        };
        // One refused for its size (or junk too big to keep) has only its
        // header: nothing to compare.
        if same_kind.envelope.ciphertext.is_empty() || state.store.has_proof(&author, seq, fork_of(kind))? {
            return Ok(SecondLook::Settled(Vec::new()));
        }
        let proof = encode_fork_proof(envelope, &same_kind.envelope)?;
        match judge(state, &author, seq, &proof)? {
            Verdict::Proved(kind) => {
                let fork = checked_fork(author, seq, kind, proof)?;
                Ok(SecondLook::Settled(self.record_forks(state, &[fork])?))
            }
            Verdict::Refused(reason) => refused(reason),
            Verdict::NotYet(_) => Ok(SecondLook::NotYet),
            Verdict::Newer(_) => refused("in a newer format: only a hint".into()),
        }
    }

    /// Whether a copy of an op at a filled place adds nothing to what we
    /// hold there: a version we keep, in the same bytes or signing the same
    /// thing (anyone with the epoch key can encrypt an op again), or one of
    /// a kind there's nothing left to compare with: only a header kept, or
    /// already proved forked.
    pub(super) fn is_known_copy(&self, state: &State, envelope: &Envelope) -> Result<bool> {
        let (author, seq) = (envelope.author, envelope.seq);
        if state.store.has_proof(&author, seq, ProofKind::Hybrid)? {
            return Ok(true);
        }
        let versions = state.store.versions_at(&author, seq)?;
        if versions.iter().any(|version| version.envelope == *envelope) {
            return Ok(true);
        }
        let Look::Signed(content) = look_at(state, envelope)? else {
            return Ok(false);
        };
        let kind = content.signature_kind();
        let Some(same_kind) = versions.iter().find(|version| version.signature_kind() == kind) else {
            return Ok(false);
        };
        if same_kind.envelope.ciphertext.is_empty() || state.store.has_proof(&author, seq, fork_of(kind))? {
            return Ok(true);
        }
        Ok(matches!(look_at(state, &same_kind.envelope)?, Look::Signed(held) if held == content))
    }

    /// Keeps `envelope`, of the other signature kind than `other`, beside
    /// it, and shares the pair. Only its exact encoding is kept, as for any
    /// op stored; one too large for its kind keeps only its header.
    fn keep_rival(&self, state: &State, envelope: &Envelope, other: &Version) -> Result<SecondLook> {
        let refused = |reason: String| {
            SecondLook::Refused(format!(
                "another version of {}'s op {}: {reason}",
                envelope.author, envelope.seq
            ))
        };
        // Read apart from checking the version, so a store that fails here
        // fails the step instead of passing the version over for good.
        let key = match author_epoch_key(state, envelope)? {
            AuthorKey::Ready(key) => key,
            AuthorKey::NotYet => return Ok(SecondLook::NotYet),
            AuthorKey::Refused(reason) => return Ok(refused(reason)),
        };
        let (number, is_kept_whole) = match open_with(state, envelope, &key) {
            Ok(Some(verified)) => (
                verified.hybrid_number,
                envelope.fits_size_limit(&verified.body.op),
            ),
            Ok(None) => return Ok(SecondLook::NotYet),
            Err(error) => match error.downcast_ref::<Unreadable>() {
                Some(unreadable) => (
                    unreadable.hybrid_number,
                    envelope.ciphertext.len() <= MAX_PAGE_UPDATE_BYTES,
                ),
                None => return Ok(refused(format!("{error:#}"))),
            },
        };
        let kept = match is_kept_whole {
            true => envelope.clone(),
            false => envelope.header_only(),
        };
        let mut pair = Vec::new();
        if !other.envelope.ciphertext.is_empty() {
            let proof = encode_fork_proof(envelope, &other.envelope)?;
            pair.push(checked_fork(
                envelope.author,
                envelope.seq,
                ProofKind::Pair,
                proof,
            )?);
        }
        // What this device keeps at its own place is its own, so a version
        // beside it is someone else's, unless a restore can explain it.
        if envelope.author == self.me() && !self.is_admin() {
            note_signed_as_us(state, envelope.seq)?;
        }
        warn!(
            "{}'s op {} has a version signed with Ed25519 alone and a hybrid one; the rules choose",
            envelope.author, envelope.seq
        );
        let changed = state.store.atomically(|store| {
            store.put_rival(&kept, number)?;
            store.record_proofs(&pair)?;
            store.settle_and_rebuild(
                &HashMap::from([(envelope.author, envelope.seq)]),
                self.apply_context(),
            )
        })?;
        Ok(SecondLook::Settled(match changed {
            true => state.store.all_view_changes()?,
            false => Vec::new(),
        }))
    }

    /// Takes in the versions of a pair learned before the op at its place
    /// arrived, now that one has.
    pub(super) fn take_in_known_pair(
        &self,
        state: &State,
        author: &PublicKey,
        seq: u64,
    ) -> Result<Vec<Change>> {
        let Some(proof) = state.store.pair_proof(author, seq)? else {
            return Ok(Vec::new());
        };
        let mut changes = Vec::new();
        self.take_in_versions(state, &proof, &mut changes)?;
        Ok(changes)
    }

    /// Looks at each version in a proof as a copy arriving, so one of a
    /// kind the place lacks is kept, adding what that changes to `changes`.
    /// Before the op at its place arrives, the pair is taken in again then;
    /// one waiting for an epoch key is parked like any copy.
    fn take_in_versions(&self, state: &State, proof: &[u8], changes: &mut Vec<Change>) -> Result<()> {
        let Read::Proof(proof) = proof::read(proof) else {
            return Ok(());
        };
        for version in [&proof.first, &proof.second] {
            if !state.store.is_applied(&version.author, version.seq)? {
                continue;
            }
            match self.check_for_fork(state, version)? {
                SecondLook::Settled(more) => changes.extend(more),
                SecondLook::NotYet => park(state, version)?,
                SecondLook::Refused(reason) => warn!("passing over a version in a proof: {reason}"),
            }
        }
        Ok(())
    }

    /// Learns the forks proved in the bucket, and makes sure each fork we
    /// know of has a proof there, even when learning fails.
    pub(super) async fn share_forks(&self) -> Result<()> {
        let listed = self.bucket().fork_proofs().await?;
        let learned = self.learn_forks(&listed).await;
        let put_up = self.put_up_missing_fork_proofs(&listed).await;
        learned.and(put_up)
    }

    /// Copies of a proof we hold, named after it at its place, aren't
    /// fetched, nor any object at a place two hybrid versions forked, where
    /// nothing more can count. Each other object is fetched once, ever,
    /// unless the pass fails before recording what it proved, or keeping a
    /// pair's versions fails. One named after anything but what it holds is
    /// never kept as our copy, so a correctly named one goes up for devices
    /// that pass it over.
    async fn learn_forks(&self, listed: &[ListedProof]) -> Result<()> {
        let (to_fetch, mut held_names) = self.proof_objects_to_fetch(listed)?;
        let mut proved: Vec<CheckedFork> = Vec::new();
        let mut proving_objects = Vec::new();
        let mut pairs = Vec::new();
        let mut hybrid_forked = HashSet::new();
        for listing in to_fetch {
            let ListedProof {
                author, seq, path, ..
            } = listing;
            if hybrid_forked.contains(&(*author, *seq)) || is_named_after_one_held(&held_names, listing) {
                continue;
            }
            let Fetched::Bytes(proof) = self.fetch_fork_proof(listing).await? else {
                continue;
            };
            let state = self.state();
            match judge(&state, author, *seq, &proof)? {
                Verdict::Proved(kind) => {
                    let fork = checked_fork(*author, *seq, kind, proof.to_vec())?;
                    held_names
                        .entry((*author, *seq))
                        .or_default()
                        .extend(fork.name_hashes.iter().cloned());
                    if kind == ProofKind::Pair {
                        pairs.push((fork.proof.clone(), path.as_str()));
                    }
                    let is_known = state.store.has_proof(author, *seq, kind)?
                        || proved
                            .iter()
                            .any(|fork| (fork.author, fork.seq, fork.kind) == (*author, *seq, kind));
                    if is_known {
                        proving_objects.push(ProvingObject {
                            listing,
                            copy_of: None,
                        });
                        continue;
                    }
                    if kind == ProofKind::Hybrid {
                        hybrid_forked.insert((*author, *seq));
                    }
                    let is_our_copy = fork.name_hashes.contains(&listing.named_hash);
                    proving_objects.push(ProvingObject {
                        listing,
                        copy_of: is_our_copy.then_some(kind),
                    });
                    proved.push(fork);
                }
                Verdict::Refused(reason) => {
                    warn!("ignoring the fork proof {path}: {reason}");
                    state.store.mark_fork_proof_checked(path, None)?;
                }
                Verdict::NotYet(Awaited::EpochKey(epoch)) => {
                    state.store.mark_fork_proof_checked(path, Some(epoch))?
                }
                // No epoch key settles it, so it waits as a failed download
                // does rather than being fetched every pass.
                Verdict::NotYet(Awaited::Pin) => state.store.note_fork_proof_failure(path, now_ms()?)?,
                Verdict::Newer(claim) => state.store.mark_fork_proof_newer(path, claim)?,
            }
        }
        if proving_objects.is_empty() {
            return Ok(());
        }
        let state = self.state();
        let mut changes = Vec::new();
        let mut first_failure = None;
        state.store.atomically(|store| {
            let mut failed_pairs = Vec::new();
            for (pair, path) in &pairs {
                let taken_in = store.atomically(|_| {
                    let mut more = Vec::new();
                    self.take_in_versions(&state, pair, &mut more)?;
                    Ok(more)
                });
                match taken_in {
                    Ok(more) => changes.extend(more),
                    // SQLite gave up the whole transaction (a full disk, say),
                    // pairs kept before included: nothing may be marked now.
                    Err(error) if !store.is_in_transaction() => {
                        return Err(error.context("the database gave up keeping a fork's versions"));
                    }
                    Err(error) => {
                        failed_pairs.push((pair.as_slice(), *path));
                        first_failure.get_or_insert(error);
                    }
                }
            }
            proved.retain(|fork| !failed_pairs.iter().any(|(pair, _)| *pair == fork.proof));
            proving_objects
                .retain(|object| !failed_pairs.iter().any(|(_, path)| *path == object.listing.path));
            changes.extend(self.record_forks(&state, &proved)?);
            for object in &proving_objects {
                object.mark_settled(store)?;
            }
            Ok(())
        })?;
        drop(state);
        for change in changes {
            self.emit(change);
        }
        first_failure.map_or(Ok(()), Err)
    }

    /// This pass's share of the objects that might prove a fork we don't
    /// know yet, and what copies of proofs we hold are named after, by
    /// place. What the store knows is read once, so the state lock isn't
    /// held across a long listing.
    fn proof_objects_to_fetch<'a>(
        &self,
        listed: &'a [ListedProof],
    ) -> Result<(Vec<&'a ListedProof>, HeldNames)> {
        let now = now_ms()?;
        let listed_paths: HashSet<&str> = listed.iter().map(|listing| listing.path.as_str()).collect();
        let (heads, hybrid_forked, settled, failures, held_names) = {
            let store = &self.state().store;
            store.forget_fork_proofs_not_listed(&listed_paths)?;
            (
                store.last_seqs()?,
                store.hybrid_forked_slots()?,
                store.settled_fork_proofs()?,
                store.fork_proof_failures()?,
                store.fork_proof_names()?,
            )
        };
        let mut oversized = Vec::new();
        let mut untried = Vec::new();
        let mut retries = Vec::new();
        for listing in listed {
            let head = heads.get(&listing.author).copied().unwrap_or(0);
            if listing.seq > head.saturating_add(PROOF_LEAD) {
                continue;
            }
            if hybrid_forked.contains(&(listing.author, listing.seq))
                || settled.contains(&listing.path)
                || is_named_after_one_held(&held_names, listing)
            {
                continue;
            }
            if listing.size > MAX_FORK_PROOF_BYTES {
                oversized.push(&listing.path);
                continue;
            }
            match failures.get(&listing.path) {
                None => untried.push(listing),
                Some(failed) if failed.retry_after_ms <= now => retries.push((failed.count, listing)),
                Some(_) => {}
            }
        }
        self.state().store.atomically(|store| {
            for path in oversized {
                store.mark_fork_proof_checked(path, None)?;
            }
            Ok(())
        })?;
        untried.sort_by(|one, other| (one.modified_ms, &one.path).cmp(&(other.modified_ms, &other.path)));
        retries.sort_by(|(one_count, one), (other_count, other)| {
            (one_count, one.modified_ms, &one.path).cmp(&(other_count, other.modified_ms, &other.path))
        });
        let mut picked = within_a_pass(untried);
        picked.extend(within_a_pass(
            retries.into_iter().map(|(_, listing)| listing).collect(),
        ));
        Ok((picked, held_names))
    }

    /// Puts up a new copy of each fork's proof unless the object last known
    /// to hold one still does: listed at the version we knew, or, listed at
    /// another, found holding our proof when fetched. One that can't be put
    /// doesn't stop the others; the first error is returned at the end.
    async fn put_up_missing_fork_proofs(&self, listed: &[ListedProof]) -> Result<()> {
        let listed: HashMap<&str, &ListedProof> = listed
            .iter()
            .map(|listing| (listing.path.as_str(), listing))
            .collect();
        let known = self.state().store.fork_proofs()?;
        let mut first_failure = None;
        for known in known {
            let is_up = match self.is_fork_proof_up(&listed, &known).await {
                Ok(is_up) => is_up,
                Err(error) => {
                    first_failure.get_or_insert(error);
                    continue;
                }
            };
            if is_up {
                continue;
            }
            let CheckedFork {
                author,
                seq,
                kind,
                proof,
                ..
            } = known;
            match self.bucket().put_fork_proof(&author, seq, proof).await {
                Ok((path, version)) => {
                    self.state()
                        .store
                        .put_fork_proof_copy(&author, seq, kind, &path, version.as_deref())?;
                }
                Err(error) => {
                    first_failure.get_or_insert(error);
                }
            }
        }
        first_failure.map_or(Ok(()), Err)
    }

    async fn is_fork_proof_up(
        &self,
        listed: &HashMap<&str, &ListedProof>,
        known: &CheckedFork,
    ) -> Result<bool> {
        let CheckedFork {
            author,
            seq,
            kind,
            proof,
            name_hashes,
        } = known;
        let Some((path, version)) = self.state().store.fork_proof_copy(author, *seq, *kind)? else {
            return Ok(false);
        };
        // 0.1.8 doesn't look where devices with a write pass put theirs.
        if self.bucket().reach() == Reach::Everywhere && is_in_a_devices_folder(&path) {
            return Ok(false);
        }
        let Some(listing) = listed.get(path.as_str()) else {
            return Ok(false);
        };
        if version.as_ref() == Some(&listing.version) {
            return Ok(true);
        }
        // Written again since (never by us: each copy we put has a new
        // name), or the bucket names versions differently when listing than
        // when putting: it stays our copy only if it still holds our proof,
        // either way round, as its name says, and if it can't be read, a
        // new copy goes up. A copy of another size isn't ours.
        if usize::try_from(listing.size).ok() != Some(proof.len()) {
            return Ok(false);
        }
        let Fetched::Bytes(stored) = self.fetch_fork_proof(listing).await? else {
            return Ok(false);
        };
        let holds_our_proof = name_hashes.contains(&fork_proof_name_hash(&stored));
        if holds_our_proof {
            self.state()
                .store
                .put_fork_proof_copy(author, *seq, *kind, &path, Some(&listing.version))?;
        }
        Ok(holds_our_proof)
    }

    /// Downloads a proof object. One that's gone is remembered for good, as
    /// names are never reused; a failure is counted in the store, to be
    /// tried again later.
    async fn fetch_fork_proof(&self, listing: &ListedProof) -> Result<Fetched> {
        match self.bucket().fork_proof(&listing.path, listing.size).await {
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

    /// Records checked proofs, or settles again the place a rival was kept
    /// at when there is none to share.
    fn record_forks(&self, state: &State, forks: &[CheckedFork]) -> Result<Vec<Change>> {
        for fork in forks {
            if self.is_signed_as_us_by_someone_else(state, fork)? {
                note_signed_as_us(state, fork.seq)?;
            }
        }
        for fork in forks {
            match fork.kind {
                ProofKind::Pair => warn!(
                    "{}'s op {} has a version signed with Ed25519 alone and a hybrid one; the rules choose",
                    fork.author, fork.seq
                ),
                ProofKind::Ed25519 | ProofKind::Hybrid => warn!(
                    "{} signed two versions of their op {}; neither counts",
                    fork.author, fork.seq
                ),
            }
        }
        if !state.store.record_forks(forks, self.apply_context())? {
            return Ok(Vec::new());
        }
        state.store.all_view_changes()
    }
}

impl Workspace {
    /// Refuses an op signed as this device at a place it hasn't written:
    /// it keeps every op it writes, so someone else signed this one. A
    /// restored admin takes in its own ops like anyone's, while it reads its
    /// log back and after, as its lost device may have sent some only live.
    /// A refused one is noted only if validly signed, as anyone with the
    /// bucket keys can put junk under any name.
    pub(super) fn refuse_unwritten_op_of_ours(&self, state: &State, envelope: &Envelope) -> Result<()> {
        if envelope.author != self.me() || state.store.is_catching_up()? || state.store.is_restored()? {
            return Ok(());
        }
        if matches!(look_at(state, envelope)?, Look::Signed(_)) {
            note_signed_as_us(state, envelope.seq)?;
        }
        bail!(
            "refusing op {} signed as this device, which never wrote it",
            envelope.seq
        )
    }

    /// Whether a proof about one of our own places shows someone else
    /// signing as this device. This device signs one version of each op,
    /// so any proof does, except on the admin's device, which a restore
    /// that lost ops can make sign a second: there, only one neither of
    /// whose versions we keep.
    fn is_signed_as_us_by_someone_else(&self, state: &State, fork: &CheckedFork) -> Result<bool> {
        if fork.author != self.me() {
            return Ok(false);
        }
        if !self.is_admin() {
            return Ok(true);
        }
        let Read::Proof(proof) = proof::read(&fork.proof) else {
            return Ok(false);
        };
        let mut kept = Vec::new();
        for version in state.store.versions_at(&fork.author, fork.seq)? {
            if let Look::Signed(content) = look_at(state, &version.envelope)? {
                kept.push(content);
            }
        }
        for version in [&proof.first, &proof.second] {
            if let Look::Signed(content) = look_at(state, version)?
                && kept.contains(&content)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// An object that proved a fork in this pass. Settled only together with
/// the proofs recorded, so a pass cut short fetches it again.
struct ProvingObject<'a> {
    listing: &'a ListedProof,
    /// The kind of proof it is our copy of, when named after what it holds.
    copy_of: Option<ProofKind>,
}

impl ProvingObject<'_> {
    fn mark_settled(&self, store: &Store) -> Result<()> {
        let ListedProof {
            author,
            seq,
            path,
            version,
            ..
        } = self.listing;
        match self.copy_of {
            Some(kind) => store.put_fork_proof_copy(author, *seq, kind, path, Some(version)),
            None => store.mark_fork_proof_checked(path, None),
        }
    }
}

/// `listings`, in order, as far as a pass's limits go; one that doesn't
/// fit the bytes left waits for a later pass.
fn within_a_pass(listings: Vec<&ListedProof>) -> Vec<&ListedProof> {
    let mut bytes_left = PROOF_BYTES_PER_PASS;
    listings
        .into_iter()
        .filter(|listing| {
            let fits = listing.size <= bytes_left;
            if fits {
                bytes_left -= listing.size;
            }
            fits
        })
        .take(PROOF_FETCHES_PER_PASS)
        .collect()
}

/// Whether `proof` shows `author` signed two different versions of op
/// `seq`, each when they could write it, and of which kinds.
fn judge(state: &State, author: &PublicKey, seq: u64, proof: &[u8]) -> Result<Verdict> {
    let refused = |reason: &str| Ok(Verdict::Refused(reason.to_owned()));
    if u64::try_from(proof.len())? > MAX_FORK_PROOF_BYTES {
        return refused("too large to be a proof");
    }
    let ForkProof { first, second } = match proof::read(proof) {
        Read::Proof(proof) => *proof,
        Read::Newer(format) => return Ok(Verdict::Newer(NewerClaim::Proof(format))),
        Read::Older => return refused("in a format older than any this version reads"),
        Read::Unreadable => return refused("unreadable"),
    };
    let mut signed = Vec::new();
    let mut awaited = None;
    for version in [&first, &second] {
        if version.author != *author || version.seq != seq {
            return refused("about another op");
        }
        match look_at(state, version)? {
            Look::Signed(content) => signed.push(content),
            Look::NotYet(what) => awaited = Some(what),
            Look::Refused(reason) => return Ok(Verdict::Refused(reason)),
            Look::Newer(claim) => return Ok(Verdict::Newer(claim)),
        }
    }
    Ok(match (awaited, signed.as_slice()) {
        (Some(what), _) => Verdict::NotYet(what),
        (None, [first, second]) if first != second => {
            Verdict::Proved(match (first.signature_kind(), second.signature_kind()) {
                (SignatureKind::Ed25519, SignatureKind::Ed25519) => ProofKind::Ed25519,
                (SignatureKind::Hybrid, SignatureKind::Hybrid) => ProofKind::Hybrid,
                _ => ProofKind::Pair,
            })
        }
        _ => Verdict::Refused("the same op twice".into()),
    })
}

/// What `version`'s author signed, once we know they could write it.
fn look_at(state: &State, version: &Envelope) -> Result<Look> {
    // No workspace reaches an epoch the store can't hold.
    if i64::try_from(version.epoch).is_err() {
        return Ok(Look::Refused("an epoch out of range".into()));
    }
    // Maybe we're far behind: wait for that epoch rather than refuse.
    if version.epoch > state.mls.epoch()? + MAX_PENDING_EPOCHS_AHEAD {
        return Ok(Look::NotYet(Awaited::EpochKey(version.epoch)));
    }
    Ok(match author_epoch_key(state, version)? {
        AuthorKey::Refused(reason) => Look::Refused(reason),
        AuthorKey::NotYet => Look::NotYet(Awaited::EpochKey(version.epoch)),
        AuthorKey::Ready(key) => match crypto::signed_content(version, &key, state.store.pins()) {
            Ok(content) => Look::Signed(content),
            Err(error) if error.downcast_ref::<crypto::NewerFormat>().is_some() => {
                Look::Newer(NewerClaim::Op(version.format))
            }
            // Waits as an op does. Pins come with or before a member's epoch
            // keys, so only a damaged store waits here.
            Err(error) if error.downcast_ref::<NotPinned>().is_some() => Look::NotYet(Awaited::Pin),
            Err(error) => Look::Refused(format!("{error:#}")),
        },
    })
}

/// A proof that checked out, with what its copies are named after: its own
/// hash, and that of the proof with its versions the other way round, which
/// anyone can write.
fn checked_fork(author: PublicKey, seq: u64, kind: ProofKind, proof: Vec<u8>) -> Result<CheckedFork> {
    let Read::Proof(read) = proof::read(&proof) else {
        bail!("naming copies of something that isn't a fork proof");
    };
    let other_order = encode_fork_proof(&read.second, &read.first)?;
    let name_hashes = [fork_proof_name_hash(&proof), fork_proof_name_hash(&other_order)];
    Ok(CheckedFork {
        author,
        seq,
        kind,
        proof,
        name_hashes,
    })
}

/// What copies of the proofs we hold are named after, by place.
type HeldNames = HashMap<(PublicKey, u64), HashSet<String>>;

/// Whether `listing` is named after a proof we hold at its place. A name
/// counts only there: anyone can name an object after any proof.
fn is_named_after_one_held(held_names: &HeldNames, listing: &ListedProof) -> bool {
    held_names
        .get(&(listing.author, listing.seq))
        .is_some_and(|names| names.contains(&listing.named_hash))
}

/// Notes, for good, that someone signed our op at `seq`.
fn note_signed_as_us(state: &State, seq: u64) -> Result<()> {
    warn!("someone signed op {seq} as this device, which never made it");
    state.store.note_signed_as_this_device()
}

/// The proof that two versions of this signature kind make.
fn fork_of(kind: SignatureKind) -> ProofKind {
    match kind {
        SignatureKind::Ed25519 => ProofKind::Ed25519,
        SignatureKind::Hybrid => ProofKind::Hybrid,
    }
}
