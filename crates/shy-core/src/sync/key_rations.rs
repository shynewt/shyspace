//! How much this device answers each person asking for the storage settings
//! (see `key_handoff.rs`). Anyone can claim an old epoch and have us read
//! and send pages of commits, so answers are rationed per person, not per
//! device: a person's linked devices share one ration, and a device only
//! spends the ration of the person it is authenticated as.

use std::{collections::HashMap, time::Duration};

use iroh::PublicKey;
use tokio::time::Instant;

use super::key_handoff::KeyAnswer;

/// How often a person is answered, unless they ask for the page after one
/// just handed over.
pub const ANSWER_EVERY: Duration = Duration::from_secs(60);
/// The most bytes of commits a person is handed a day: every one of the
/// 64 commits an asker may lack, for a team of up to about 210.
pub const MAX_COMMIT_BYTES_A_DAY: usize = 16 * 1024 * 1024;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Default)]
pub struct KeyRations {
    by_person: HashMap<PublicKey, Ration>,
}

#[derive(Debug)]
struct Ration {
    last_answered: Instant,
    /// The epoch the last page handed over ends at: one ask from there is
    /// answered at once.
    continues_at: Option<u64>,
    day_started: Instant,
    commit_bytes_today: usize,
}

impl KeyRations {
    /// Whether to answer `person` asking from `epoch` now. Counts as an
    /// answer whatever we then say.
    pub fn may_answer(&mut self, person: PublicKey, epoch: u64, now: Instant) -> bool {
        self.by_person
            .retain(|_, ration| now.duration_since(ration.last_answered) < DAY);
        let Some(ration) = self.by_person.get_mut(&person) else {
            self.by_person.insert(person, Ration::starting(now));
            return true;
        };
        if now.duration_since(ration.day_started) >= DAY {
            ration.day_started = now;
            ration.commit_bytes_today = 0;
        }
        let is_next_page = ration.continues_at.take() == Some(epoch);
        let is_due = now.duration_since(ration.last_answered) >= ANSWER_EVERY;
        if ration.commit_bytes_today >= MAX_COMMIT_BYTES_A_DAY || !(is_next_page || is_due) {
            return false;
        }
        ration.last_answered = now;
        true
    }

    /// Whether `answer`'s commits fit in what `person` may still be handed
    /// today; counts them if so.
    pub fn may_hand_over(&mut self, person: PublicKey, answer: &KeyAnswer) -> bool {
        let Some(ration) = self.by_person.get_mut(&person) else {
            return false;
        };
        let (commits, continues_at) = match answer {
            KeyAnswer::Commits(commits) => (commits.as_slice(), commits.last().map(|(epoch, _)| epoch + 1)),
            KeyAnswer::Settings { commits, .. } => (commits.as_slice(), None),
            KeyAnswer::NothingNewer | KeyAnswer::TooFarBehind => (&[][..], None),
        };
        let bytes: usize = commits.iter().map(|(_, commit)| commit.len()).sum();
        if ration.commit_bytes_today + bytes > MAX_COMMIT_BYTES_A_DAY {
            return false;
        }
        ration.commit_bytes_today += bytes;
        ration.continues_at = continues_at;
        true
    }
}

impl Ration {
    fn starting(now: Instant) -> Self {
        Self {
            last_answered: now,
            continues_at: None,
            day_started: now,
            commit_bytes_today: 0,
        }
    }
}
