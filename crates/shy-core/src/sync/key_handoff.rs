//! Getting the storage settings from another member (#259). A device that
//! was offline while the admin changed the bucket key, and stayed away until
//! the old key was deleted, can't read the bucket to learn the new one. When
//! the bucket refuses its key, it asks members one at a time; each answers
//! from its own store with the admin's latest settings op and the admin's
//! commits needed to open it. The asker checks both as if they came from the
//! bucket, so a member can withhold or delay settings but never forge them.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use iroh::PublicKey;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use super::{
    key_rations::KeyRations,
    receive::{AuthorKey, author_epoch_key},
};
use crate::{
    config, crypto,
    membership::follow::CommitOutcome,
    ops::{Envelope, Op},
    storage::Store,
    transport::{
        gossip::Net,
        heads::is_refused,
        key_handoff::{KeyRequestIn, NotAMember},
    },
    views::{Change, PresenceState, member_id},
    workspace::Workspace,
};

/// The most admin commits a device may lack and still be handed them. A
/// device further behind needs a new invite.
pub const MAX_HANDOFF_COMMITS: usize = 64;
/// The most bytes of commits one answer carries, so it reaches a slow link
/// in time; an asker further behind asks again from where they end. As an
/// X-Wing commit carries about 1.2 KB per member, one commit fits for a
/// team of up to about 850.
pub const MAX_PAGE_COMMIT_BYTES: usize = 1024 * 1024;
/// Members asked per sync pass, so a pass never waits on everyone.
const ASKS_PER_PASS: usize = 4;
/// After asking everyone, how long before asking them all again.
const ROUND_EVERY: Duration = Duration::from_secs(10 * 60);

/// What the asker has: its epoch and when its settings were last changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyRequest {
    pub epoch: u64,
    pub settings_lamport: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyAnswer {
    /// The admin's commits from the asker's epoch (by the epoch each moves
    /// on from), then the admin's latest settings op as it was sealed.
    Settings {
        commits: Vec<(u64, Vec<u8>)>,
        settings: Envelope,
    },
    /// The first of the commits the asker lacks, as many as fit in one
    /// answer; it asks again from where they end.
    Commits(Vec<(u64, Vec<u8>)>),
    /// Nothing newer than what the asker has, or nothing this member can
    /// hand over (it lacks the commits or the op).
    NothingNewer,
    /// The asker is more commits behind than an answer carries.
    TooFarBehind,
}

/// Sizes only: the contents are sealed, but they needn't be in a log either.
impl std::fmt::Debug for KeyAnswer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Settings { commits, settings } => formatter
                .debug_struct("Settings")
                .field("commits", &commits.len())
                .field("settings_epoch", &settings.epoch)
                .finish_non_exhaustive(),
            Self::Commits(commits) => formatter.debug_tuple("Commits").field(&commits.len()).finish(),
            Self::NothingNewer => formatter.write_str("NothingNewer"),
            Self::TooFarBehind => formatter.write_str("TooFarBehind"),
        }
    }
}

/// The asking side's round since its key stopped working: who answered
/// (not asked again this round) and when each member was last tried, so
/// members who couldn't be reached take turns.
#[derive(Debug, Default)]
pub struct KeyRound {
    answered: HashSet<PublicKey>,
    last_tried: HashMap<PublicKey, tokio::time::Instant>,
    started: Option<tokio::time::Instant>,
    /// Members who said we're too far behind; believed only after a full
    /// round, and if every member who answered said so.
    too_far_behind: HashSet<PublicKey>,
    /// Whether the admin's device refused us as not a member. Only the
    /// admin changes membership, so its view is never behind; another
    /// member's refusal may be, or may be a lie, and counts for nothing.
    is_refused_by_admin: bool,
}

/// Where a device stands with its bucket key after trying to recover it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyState {
    /// The bucket takes it, or refused for another reason than the key.
    Working,
    /// It works again, with settings another member handed over.
    Recovered,
    /// Refused, and nobody asked so far could help.
    Refused,
    /// Refused, and members said this device is too far behind.
    TooFarBehind,
    /// Refused, and the admin's device refused this device as not a
    /// member: most likely it was removed while away. It stopped asking.
    LikelyRemoved,
}

/// Asks one member for the storage settings.
pub(crate) trait KeyAsker {
    async fn ask(&self, member: PublicKey, request: KeyRequest) -> Result<KeyAnswer>;
}

impl Workspace {
    #[cfg(test)]
    pub(crate) fn key_answer_for(&self, asker: &PublicKey, request: &KeyRequest) -> Result<KeyAnswer> {
        self.key_answer_within(asker, request, MAX_HANDOFF_COMMITS, MAX_PAGE_COMMIT_BYTES)
    }

    /// The answer for `asker`, a current member whose key stopped working.
    /// Fails for anyone else: membership is read now, not when they
    /// connected, so someone removed since gets nothing.
    pub(crate) fn key_answer_within(
        &self,
        asker: &PublicKey,
        request: &KeyRequest,
        max_commits: usize,
        max_page_bytes: usize,
    ) -> Result<KeyAnswer> {
        self.ensure_answerable(asker)?;
        let answer = self.answer_from_store(request, max_commits, max_page_bytes)?;
        // Again: a commit removing the asker may have applied meanwhile.
        self.ensure_answerable(asker)?;
        Ok(answer)
    }

    /// The answer for `asker`, if their person's ration allows one now
    /// (see `key_rations.rs`); `None` when it doesn't.
    pub(crate) fn rationed_key_answer(
        &self,
        asker: &PublicKey,
        request: &KeyRequest,
    ) -> Result<Option<KeyAnswer>> {
        self.rationed_key_answer_within(asker, request, MAX_PAGE_COMMIT_BYTES)
    }

    pub(crate) fn rationed_key_answer_within(
        &self,
        asker: &PublicKey,
        request: &KeyRequest,
        max_page_bytes: usize,
    ) -> Result<Option<KeyAnswer>> {
        self.ensure_answerable(asker)?;
        let person = self.state().store.person_of(asker)?;
        if !self
            .key_rations()
            .may_answer(person, request.epoch, tokio::time::Instant::now())
        {
            return Ok(None);
        }
        let answer = self.key_answer_within(asker, request, MAX_HANDOFF_COMMITS, max_page_bytes)?;
        Ok(self
            .key_rations()
            .may_hand_over(person, &answer)
            .then_some(answer))
    }

    fn ensure_answerable(&self, asker: &PublicKey) -> Result<()> {
        ensure!(
            *asker != self.me() && self.current_members()?.contains(asker),
            "only a current member is handed the storage settings"
        );
        Ok(())
    }

    fn answer_from_store(
        &self,
        request: &KeyRequest,
        max_commits: usize,
        max_page_bytes: usize,
    ) -> Result<KeyAnswer> {
        let state = self.state();
        let lamport = config::bucket_lamport(&state.store)?;
        if lamport <= request.settings_lamport {
            return Ok(KeyAnswer::NothingNewer);
        }
        let Some(settings) = settings_envelope(&state.store, &self.inner.config.admin, lamport)? else {
            return Ok(KeyAnswer::NothingNewer);
        };
        let needed = settings.epoch.saturating_sub(request.epoch);
        if needed > max_commits as u64 {
            return Ok(KeyAnswer::TooFarBehind);
        }
        let sizes = state.store.commit_sizes_between(request.epoch, settings.epoch)?;
        if sizes.len() as u64 != needed {
            return Ok(KeyAnswer::NothingNewer);
        }
        let mut page_bytes = 0;
        let fitting = sizes
            .iter()
            .take_while(|size| {
                page_bytes += **size;
                page_bytes <= max_page_bytes
            })
            .count();
        if fitting == 0 && needed > 0 {
            return Ok(KeyAnswer::TooFarBehind);
        }
        let commits = state
            .store
            .commit_records_between(request.epoch, request.epoch + fitting as u64)?;
        match fitting as u64 == needed {
            true => Ok(KeyAnswer::Settings { commits, settings }),
            false => Ok(KeyAnswer::Commits(commits)),
        }
    }

    /// Takes what a member handed over: the admin's commits first, each
    /// checked as if read from the bucket, then their settings op, applied
    /// only if newer than ours. Returns whether the settings changed.
    pub(crate) fn take_key_answer(&self, answer: KeyAnswer) -> Result<bool> {
        let KeyAnswer::Settings { commits, settings } = answer else {
            return Ok(false);
        };
        ensure!(
            settings.author == self.inner.config.admin,
            "storage settings from someone other than the admin"
        );
        if self.take_handed_commits(commits)? == CommitOutcome::RemovedSelf {
            return Ok(false);
        }
        let verified = {
            let state = self.state();
            match author_epoch_key(&state, &settings)? {
                AuthorKey::Ready(key) => crypto::open(&settings, &key, state.store.pins())?,
                AuthorKey::NotYet => bail!("the storage settings are sealed for an epoch we haven't reached"),
                AuthorKey::Refused(reason) => bail!(reason),
            }
        };
        let Op::StorageSettings { bucket } = &verified.body.op else {
            bail!("handed an op that isn't storage settings");
        };
        let is_changed = self.state().store.atomically(|store| {
            config::check_settings_change(store, bucket)?;
            let is_changed = config::update_bucket(store, bucket, verified.body.lamport)?;
            // The op itself arrives through sync, and is recorded then.
            if is_changed {
                config::record_settings_op(store, config::NO_SETTINGS_OP)?;
            }
            Ok(is_changed)
        })?;
        if is_changed {
            self.emit(Change::Storage);
        }
        Ok(is_changed)
    }

    /// Applies the admin's commits a member handed over, in order, each
    /// checked as if read from the bucket; stops at one removing us.
    fn take_handed_commits(&self, mut commits: Vec<(u64, Vec<u8>)>) -> Result<CommitOutcome> {
        commits.sort_by_key(|(from_epoch, _)| *from_epoch);
        for (from_epoch, bytes) in commits {
            let epoch = self.state().mls.epoch()?;
            if from_epoch < epoch {
                continue;
            }
            ensure!(
                from_epoch == epoch,
                "a commit is missing before epoch {from_epoch}"
            );
            if self.apply_admin_commit(from_epoch, &bytes)? == CommitOutcome::RemovedSelf {
                return Ok(CommitOutcome::RemovedSelf);
            }
        }
        Ok(CommitOutcome::MovedOn)
    }

    /// Asks `member` for the settings, taking each page of commits it hands
    /// over and asking again from where the page ends, for at most the
    /// commits an answer may lead through. The member counts as answered
    /// once it answers at all; a commit removing us ends the asking with
    /// nothing to take.
    async fn ask_past_pages(&self, asker: &impl KeyAsker, member: PublicKey) -> Result<KeyAnswer> {
        let first_epoch = self.state().mls.epoch()?;
        loop {
            let request = self.key_request()?;
            ensure!(
                request.epoch.saturating_sub(first_epoch) <= MAX_HANDOFF_COMMITS as u64,
                "pages of commits past what an answer may lead through"
            );
            let answer = asker.ask(member, request).await?;
            self.key_round().answered.insert(member);
            let KeyAnswer::Commits(commits) = answer else {
                return Ok(answer);
            };
            let taken = self
                .take_handed_commits(commits)
                .inspect_err(|error| warn!("ignoring commits from {}: {error:#}", member_id(&member)))?;
            if taken == CommitOutcome::RemovedSelf {
                return Ok(KeyAnswer::NothingNewer);
            }
            ensure!(
                self.state().mls.epoch()? > request.epoch,
                "a page of commits that moves us nowhere"
            );
        }
    }

    /// When the bucket refuses our key, asks members who haven't been asked
    /// this round for the current settings, until one works.
    pub(crate) async fn recover_storage_key(&self, asker: &impl KeyAsker) -> Result<KeyState> {
        if self.is_admin() || self.status().has_stopped() || self.is_key_working().await {
            self.key_round().take();
            return Ok(KeyState::Working);
        }
        let mut asked_this_pass = HashSet::new();
        for _ in 0..ASKS_PER_PASS {
            let Some((member, is_retry_while_offline)) = self.next_member_to_ask(&asked_this_pass)? else {
                break;
            };
            asked_this_pass.insert(member);
            let answer = match self.ask_past_pages(asker, member).await {
                Ok(answer) => answer,
                Err(error) => {
                    debug!(
                        "{} couldn't hand over the storage settings: {error:#}",
                        member_id(&member)
                    );
                    if member == self.inner.config.admin && error.downcast_ref::<NotAMember>().is_some() {
                        self.key_round().is_refused_by_admin = true;
                    }
                    // Everyone gets one try a round; after that, members who
                    // seem offline are retried one a pass, as each can take
                    // the whole timeout.
                    match is_retry_while_offline {
                        true => break,
                        false => continue,
                    }
                }
            };
            if answer == KeyAnswer::TooFarBehind {
                self.key_round().too_far_behind.insert(member);
                continue;
            }
            match self.take_key_answer(answer) {
                Ok(true) if self.is_key_working().await => {
                    self.key_round().take();
                    return Ok(KeyState::Recovered);
                }
                Ok(_) => {}
                Err(error) => warn!("ignoring storage settings from {}: {error:#}", member_id(&member)),
            }
            if self.status().has_stopped() {
                return Ok(KeyState::Working);
            }
        }
        let me = self.me();
        let others: Vec<PublicKey> = self
            .current_members()?
            .into_iter()
            .filter(|member| *member != me)
            .collect();
        let state = {
            let round = self.key_round();
            if round.is_refused_by_admin {
                KeyState::LikelyRemoved
            } else if round.says_too_far_behind(&others) {
                KeyState::TooFarBehind
            } else {
                KeyState::Refused
            }
        };
        if state == KeyState::LikelyRemoved {
            self.mark_likely_removed();
        }
        Ok(state)
    }

    pub(crate) fn key_request(&self) -> Result<KeyRequest> {
        let state = self.state();
        Ok(KeyRequest {
            epoch: state.mls.epoch()?,
            settings_lamport: config::bucket_lamport(&state.store)?,
        })
    }

    /// Whether the bucket takes our key; only a refusal (401 or 403) says
    /// it doesn't, never a network error.
    async fn is_key_working(&self) -> bool {
        match self.bucket().probe_access(&self.me()).await {
            Err(error) => !is_refused(&error),
            Ok(()) => true,
        }
    }

    /// The next member to ask: one who hasn't answered this round nor been
    /// asked this pass, those online first, then whoever was tried longest
    /// ago. Also says whether it is a retry of one who seems offline. A
    /// round ends after a while, and then everyone may be asked again.
    fn next_member_to_ask(&self, asked_this_pass: &HashSet<PublicKey>) -> Result<Option<(PublicKey, bool)>> {
        let me = self.me();
        let now = crate::ops::now_ms()?;
        let members: Vec<(PublicKey, bool)> = self
            .current_members()?
            .into_iter()
            .filter(|member| *member != me)
            .map(|member| (member, self.presence_of(&member, now) == PresenceState::Online))
            .collect();
        let mut round = self.key_round();
        let started = *round.started.get_or_insert_with(tokio::time::Instant::now);
        if started.elapsed() >= ROUND_EVERY {
            *round = KeyRound::default();
            round.started = Some(tokio::time::Instant::now());
        }
        let next = members
            .into_iter()
            .filter(|(member, _)| !round.answered.contains(member) && !asked_this_pass.contains(member))
            .min_by_key(|(member, is_online)| (!is_online, round.last_tried.get(member).copied()));
        Ok(next.map(|(member, is_online)| {
            let was_tried = round
                .last_tried
                .insert(member, tokio::time::Instant::now())
                .is_some();
            (member, was_tried && !is_online)
        }))
    }

    /// Answers a member's request off the async threads, as it reads the
    /// store.
    pub(crate) fn answer_key_request(&self, asked: KeyRequestIn) {
        let workspace = self.clone();
        self.inner.runtime.spawn_blocking(move || {
            let answer = match workspace.rationed_key_answer(&asked.from, &asked.request) {
                Ok(answer) => answer,
                Err(error) => {
                    debug!(
                        "not handing the storage settings to {}: {error:#}",
                        member_id(&asked.from)
                    );
                    None
                }
            };
            let _ = asked.reply.send(answer);
        });
    }

    fn key_rations(&self) -> std::sync::MutexGuard<'_, KeyRations> {
        self.inner
            .key_rations
            .lock()
            .expect("key rations lock poisoned by an earlier panic")
    }

    fn key_round(&self) -> std::sync::MutexGuard<'_, KeyRound> {
        self.inner
            .key_round
            .lock()
            .expect("key round lock poisoned by an earlier panic")
    }
}

impl KeyAsker for Net {
    async fn ask(&self, member: PublicKey, request: KeyRequest) -> Result<KeyAnswer> {
        self.ask_for_storage_key(member, &request).await
    }
}

impl KeyRound {
    fn take(&mut self) {
        *self = Self::default();
    }

    /// Whether to tell the person they need a new invite: only once every
    /// other member was tried this round, and every one who answered said
    /// we're too far behind, so no single member can make them give up.
    fn says_too_far_behind(&self, others: &[PublicKey]) -> bool {
        let is_full_round = others.iter().all(|member| self.last_tried.contains_key(member));
        is_full_round && !self.too_far_behind.is_empty() && self.too_far_behind == self.answered
    }
}

/// The admin's op that set the settings in use (the one with their
/// `lamport`), if this device applied it; settings that came with an invite
/// or from another member have none until the op itself arrives.
fn settings_envelope(store: &Store, admin: &PublicKey, lamport: u64) -> Result<Option<Envelope>> {
    let seq = config::settings_op_seq(store)?;
    if seq == config::NO_SETTINGS_OP {
        return Ok(None);
    }
    let Some(envelope) = store.envelopes_between(admin, seq, seq)?.pop() else {
        return Ok(None);
    };
    let Some(key) = store.epoch_key(envelope.epoch)? else {
        return Ok(None);
    };
    let verified =
        crypto::open(&envelope, &key, store.pins()).context("opening our copy of the storage settings")?;
    let is_those_settings =
        matches!(verified.body.op, Op::StorageSettings { .. }) && verified.body.lamport == lamport;
    Ok(is_those_settings.then_some(envelope))
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    #[test]
    fn one_answer_isnt_believed_before_everyone_was_tried() {
        let [bob, carol] = [(); 2].map(|()| SecretKey::generate().public());
        let mut round = KeyRound::default();
        let now = tokio::time::Instant::now();
        round.last_tried.insert(bob, now);
        round.answered.insert(bob);
        round.too_far_behind.insert(bob);
        assert!(
            !round.says_too_far_behind(&[bob, carol]),
            "Carol wasn't tried yet"
        );

        round.last_tried.insert(carol, now);
        assert!(
            round.says_too_far_behind(&[bob, carol]),
            "Carol was tried and didn't answer"
        );

        round.answered.insert(carol);
        assert!(!round.says_too_far_behind(&[bob, carol]), "Carol disagreed");
    }
}
