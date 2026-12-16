//! Which version counts at each place in an author's log. A place keeps at
//! most one version signed with Ed25519 alone and one signed hybrid: the
//! one in `ops.envelope` counts, unless the place is dropped, and the other
//! waits as its rival. Each author numbers their hybrid ops 1, 2, 3, … in
//! log order. A hybrid version counts only at one above the highest number
//! taken earlier in that log, and a removed member's only up to the count
//! their freeze recorded; a number taken twice drops both places. All of
//! it is worked out again from the log, the known forks and the freezes,
//! from the earliest place a change can reach.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use iroh::PublicKey;
use rusqlite::{OptionalExtension, params};

use super::{ApplyContext, Store, private::read_key};
use crate::ops::{Envelope, SignatureKind};

/// One version kept at a place, with its hybrid number if it has one.
pub(crate) struct Version {
    pub envelope: Envelope,
    pub hybrid_number: Option<u64>,
}

impl Version {
    pub(crate) fn signature_kind(&self) -> SignatureKind {
        match self.hybrid_number {
            Some(_) => SignatureKind::Hybrid,
            None => SignatureKind::Ed25519,
        }
    }
}

/// A place in an author's log, as far as choosing its version goes.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Place {
    pub seq: u64,
    /// The number of its hybrid version, if it has one.
    pub hybrid_number: Option<u64>,
    pub has_ed25519: bool,
    /// Its author signed two Ed25519 versions of it.
    pub is_ed25519_forked: bool,
    /// Its author signed two hybrid versions of it.
    pub is_hybrid_forked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Choice {
    Hybrid,
    Ed25519,
    Nothing,
}

/// What choosing from a place on needs of the places before it.
#[derive(Debug, Default)]
pub(super) struct Before {
    /// The highest number taken before.
    pub highest: u64,
    /// The numbers counted before that a place from here on carries too.
    pub counted_numbers: HashSet<u64>,
    /// Whether two hybrid versions forked a place before.
    pub has_hybrid_fork: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Choices {
    /// For each place, in order.
    pub choices: Vec<Choice>,
    /// Each number taken, with the place that took it.
    pub numbers: Vec<(u64, u64)>,
}

/// Chooses what counts at each of an author's places from some place on,
/// in log order. `hybrid_count` is the count a removed member's freeze
/// recorded.
///
/// A place forked by two hybrid versions takes the next number whatever
/// they carry: which versions a device learns of differs, the number it
/// takes can't. In a removed member's log, such a fork could hide the place
/// that took a number, so a late op could take it again unseen; there a
/// place holding versions of both kinds drops both.
pub(super) fn choose(before: &Before, places: &[Place], hybrid_count: Option<u64>) -> Choices {
    let is_frozen_and_forked = hybrid_count.is_some()
        && (before.has_hybrid_fork || places.iter().any(|place| place.is_hybrid_forked));
    let mut highest = before.highest;
    let mut taken_by = HashMap::new();
    let mut numbers = Vec::new();
    let mut counted = HashSet::new();
    let mut reused = HashSet::new();
    for (index, place) in places.iter().enumerate() {
        if place.is_hybrid_forked {
            highest += 1;
            numbers.push((highest, place.seq));
            continue;
        }
        let Some(number) = place.hybrid_number else {
            continue;
        };
        let is_within_freeze = hybrid_count.is_none_or(|count| number <= count);
        if number == highest + 1 && is_within_freeze {
            highest = number;
            taken_by.insert(number, index);
            numbers.push((number, place.seq));
            counted.insert(index);
        } else if let Some(&earlier) = taken_by.get(&number) {
            reused.insert(earlier);
            reused.insert(index);
        } else if before.counted_numbers.contains(&number) {
            reused.insert(index);
        }
    }
    let choices = places
        .iter()
        .enumerate()
        .map(|(index, place)| {
            let is_contested = place.hybrid_number.is_some() && place.has_ed25519;
            if place.is_hybrid_forked || reused.contains(&index) || (is_frozen_and_forked && is_contested) {
                Choice::Nothing
            } else if counted.contains(&index) {
                Choice::Hybrid
            } else if place.has_ed25519 && !place.is_ed25519_forked {
                Choice::Ed25519
            } else {
                Choice::Nothing
            }
        })
        .collect();
    Choices { choices, numbers }
}

/// Whether a new op at the end of its author's log counts, and whether
/// settling it changed what counts at an earlier place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NewPlace {
    pub counts: bool,
    pub has_changed_earlier: bool,
}

/// What a place's row holds, as read for choosing.
struct PlaceRow {
    place: Place,
    is_hybrid_in_envelope: bool,
}

impl Store {
    /// Whether nothing counts at `author`'s place `seq`: it is forked, its
    /// number is void, or it lost to a rival.
    pub(crate) fn is_dropped(&self, author: &PublicKey, seq: u64) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM dropped_slots WHERE author = ? AND seq = ?",
            params![author.as_bytes(), seq],
        )
    }

    /// Whether a new op at the end of `author`'s log simply counts: no
    /// proof names its place, and its number, if it has one, is the next
    /// (and within the freeze, if any).
    pub(crate) fn is_next_in_order(
        &self,
        author: &PublicKey,
        seq: u64,
        hybrid_number: Option<u64>,
    ) -> Result<bool> {
        let has_proofs = self.exists(
            "SELECT 1 FROM forks WHERE author = ? AND seq = ?",
            params![author.as_bytes(), seq],
        )?;
        if has_proofs {
            return Ok(false);
        }
        let Some(number) = hybrid_number else {
            return Ok(true);
        };
        let count = self.frozen_hybrid_count(author)?;
        Ok(number == self.highest_hybrid_number(author)? + 1 && count.is_none_or(|count| number <= count))
    }

    /// Gives an op just stored at the end of `author`'s log its place: in
    /// order, it takes its number; otherwise its author's log is settled
    /// again from there.
    pub(crate) fn place_new_op(
        &self,
        author: &PublicKey,
        seq: u64,
        hybrid_number: Option<u64>,
    ) -> Result<NewPlace> {
        if self.is_next_in_order(author, seq, hybrid_number)? {
            if let Some(number) = hybrid_number {
                self.db.execute(
                    "INSERT INTO hybrid_numbers (author, number, seq) VALUES (?, ?, ?)",
                    params![author.as_bytes(), number, seq],
                )?;
            }
            return Ok(NewPlace {
                counts: true,
                has_changed_earlier: false,
            });
        }
        let changed = self.settle_places_from(author, seq)?;
        Ok(NewPlace {
            counts: !self.is_dropped(author, seq)?,
            has_changed_earlier: changed.iter().any(|changed_seq| *changed_seq != seq),
        })
    }

    /// Works out again what counts at each of `author`'s places, putting
    /// the chosen version in `ops.envelope`. Returns the places where that
    /// changed.
    pub(crate) fn settle_places(&self, author: &PublicKey) -> Result<Vec<u64>> {
        self.settle_places_from(author, 0)
    }

    /// Settles `author`'s places again after a change at `seq`, from the
    /// earliest place it can reach. Returns the places where what counts
    /// changed.
    pub(crate) fn settle_places_from(&self, author: &PublicKey, seq: u64) -> Result<Vec<u64>> {
        let hybrid_count = self.frozen_hybrid_count(author)?;
        let start = self.settling_start(author, seq, hybrid_count.is_some())?;
        let before = self.before_place(author, start, hybrid_count.is_some())?;
        let rows = self.place_rows_from(author, start)?;
        let places: Vec<Place> = rows.iter().map(|row| row.place).collect();
        let settled = choose(&before, &places, hybrid_count);
        let was_dropped: HashSet<u64> = self.dropped_places_from(author, start)?;
        let mut changed = Vec::new();
        // Numbers rise along the log, so the ones taken from `start` on are
        // those above the highest taken before it.
        self.db.execute(
            "DELETE FROM hybrid_numbers WHERE author = ? AND number > ?",
            params![author.as_bytes(), before.highest],
        )?;
        self.db.execute(
            "DELETE FROM dropped_slots WHERE author = ? AND seq >= ?",
            params![author.as_bytes(), start],
        )?;
        for (number, seq) in &settled.numbers {
            self.db.execute(
                "INSERT INTO hybrid_numbers (author, number, seq) VALUES (?, ?, ?)",
                params![author.as_bytes(), number, seq],
            )?;
        }
        for (row, choice) in rows.iter().zip(&settled.choices) {
            let seq = row.place.seq;
            let is_dropped = *choice == Choice::Nothing;
            if is_dropped {
                self.db.execute(
                    "INSERT INTO dropped_slots (author, seq) VALUES (?, ?)",
                    params![author.as_bytes(), seq],
                )?;
            }
            let wants_swap = match choice {
                Choice::Hybrid => !row.is_hybrid_in_envelope,
                Choice::Ed25519 => row.is_hybrid_in_envelope,
                Choice::Nothing => false,
            };
            if wants_swap {
                self.swap_rival(author, seq)?;
            }
            if wants_swap || is_dropped != was_dropped.contains(&seq) {
                changed.push(seq);
            }
        }
        Ok(changed)
    }

    /// The earliest place of `author`'s a change at `seq` can reach. A
    /// place counted earlier drops if a place from `seq` on takes its
    /// number again. In a removed member's log, the first fork by two
    /// hybrid versions drops every place holding versions of both kinds.
    fn settling_start(&self, author: &PublicKey, seq: u64, is_frozen: bool) -> Result<u64> {
        if is_frozen {
            let first_hybrid_fork: Option<u64> = self.db.query_row(
                "SELECT MIN(seq) FROM forks WHERE author = ? AND kind = 'hybrid'",
                [author.as_bytes()],
                |row| row.get(0),
            )?;
            if first_hybrid_fork.is_some_and(|first| first >= seq) {
                return Ok(0);
            }
        }
        let earliest_sharing_a_number: Option<u64> = self.db.query_row(
            "SELECT MIN(h.seq) FROM ops o
             JOIN hybrid_numbers h ON h.author = o.author AND h.number IN (o.hybrid_number, o.rival_number)
             WHERE o.author = ?1 AND o.seq >= ?2 AND h.seq < ?2",
            params![author.as_bytes(), seq],
            |row| row.get(0),
        )?;
        Ok(earliest_sharing_a_number.map_or(seq, |earliest| earliest.min(seq)))
    }

    /// What choosing from `author`'s place `start` on needs of the places
    /// before it.
    fn before_place(&self, author: &PublicKey, start: u64, is_frozen: bool) -> Result<Before> {
        // Numbers rise along the log: the highest before `start` is the
        // first found going down that was taken before it.
        let highest: Option<u64> = self
            .db
            .query_row(
                "SELECT number FROM hybrid_numbers WHERE author = ? AND seq < ?
                 ORDER BY number DESC LIMIT 1",
                params![author.as_bytes(), start],
                |row| row.get(0),
            )
            .optional()?;
        let mut statement = self.db.prepare(
            "SELECT h.number FROM ops o
             JOIN hybrid_numbers h ON h.author = o.author AND h.number IN (o.hybrid_number, o.rival_number)
             WHERE o.author = ?1 AND o.seq >= ?2 AND h.seq < ?2
               AND NOT EXISTS (SELECT 1 FROM forks f
                               WHERE f.author = h.author AND f.seq = h.seq AND f.kind = 'hybrid')",
        )?;
        let counted_numbers = statement
            .query_map(params![author.as_bytes(), start], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let has_hybrid_fork = is_frozen
            && self.exists(
                "SELECT 1 FROM forks WHERE author = ? AND seq < ? AND kind = 'hybrid'",
                params![author.as_bytes(), start],
            )?;
        Ok(Before {
            highest: highest.unwrap_or(0),
            counted_numbers,
            has_hybrid_fork,
        })
    }

    /// Settles each author's places again from the earliest place that
    /// changed, and rebuilds the views once if what counts changed. Returns
    /// whether it did.
    pub(crate) fn settle_and_rebuild(
        &self,
        changed_from: &HashMap<PublicKey, u64>,
        context: ApplyContext<'_>,
    ) -> Result<bool> {
        self.atomically(|store| {
            let mut changed = false;
            for (author, seq) in changed_from {
                changed |= !store.settle_places_from(author, *seq)?.is_empty();
            }
            if changed {
                store.rebuild_views(context)?;
            }
            Ok(changed)
        })
    }

    /// Settles every author's places, as a rebuild starts.
    pub(crate) fn settle_all_places(&self) -> Result<()> {
        let authors: Vec<PublicKey> = self
            .db
            .prepare(
                "SELECT author FROM ops WHERE hybrid_number IS NOT NULL OR rival IS NOT NULL
                 UNION SELECT author FROM forks UNION SELECT author FROM dropped_slots",
            )?
            .query_map([], |row| read_key(row.get(0)?))?
            .collect::<rusqlite::Result<_>>()?;
        for author in authors {
            self.settle_places(&author)?;
        }
        Ok(())
    }

    /// Keeps `rival` beside the version at its place, if that place has
    /// none yet.
    pub(crate) fn put_rival(&self, rival: &Envelope, hybrid_number: Option<u64>) -> Result<()> {
        self.db.execute(
            "UPDATE ops SET rival = ?, rival_number = ? WHERE author = ? AND seq = ? AND rival IS NULL",
            params![
                postcard::to_stdvec(rival)?,
                hybrid_number,
                rival.author.as_bytes(),
                rival.seq
            ],
        )?;
        Ok(())
    }

    /// The versions kept at `author`'s place `seq`: the one that counts or
    /// was there first, then its rival.
    pub(crate) fn versions_at(&self, author: &PublicKey, seq: u64) -> Result<Vec<Version>> {
        let mut statement = self.db.prepare(
            "SELECT envelope, hybrid_number, rival, rival_number FROM ops WHERE author = ? AND seq = ?",
        )?;
        let mut rows = statement.query(params![author.as_bytes(), seq])?;
        let Some(row) = rows.next()? else {
            return Ok(Vec::new());
        };
        let mut versions = vec![Version {
            envelope: postcard::from_bytes(&row.get::<_, Vec<u8>>(0)?)?,
            hybrid_number: row.get(1)?,
        }];
        if let Some(rival) = row.get::<_, Option<Vec<u8>>>(2)? {
            versions.push(Version {
                envelope: postcard::from_bytes(&rival)?,
                hybrid_number: row.get(3)?,
            });
        }
        Ok(versions)
    }

    /// The version kept beside the one at `author`'s place `seq`, if any.
    pub(crate) fn rival(&self, author: &PublicKey, seq: u64) -> Result<Option<Envelope>> {
        let bytes: Option<Option<Vec<u8>>> = self
            .db
            .query_row(
                "SELECT rival FROM ops WHERE author = ? AND seq = ?",
                params![author.as_bytes(), seq],
                |row| row.get(0),
            )
            .optional()?;
        Ok(bytes
            .flatten()
            .map(|bytes| postcard::from_bytes(&bytes))
            .transpose()?)
    }

    fn swap_rival(&self, author: &PublicKey, seq: u64) -> Result<()> {
        let rival = self
            .rival(author, seq)?
            .context("choosing a place's rival it doesn't have")?;
        self.db.execute(
            "UPDATE ops SET envelope = rival, rival = envelope,
                hybrid_number = rival_number, rival_number = hybrid_number, epoch = ?
             WHERE author = ? AND seq = ?",
            params![rival.epoch, author.as_bytes(), seq],
        )?;
        Ok(())
    }

    /// The highest number taken in `author`'s log: as numbers count only
    /// in order, how many their log takes.
    pub(crate) fn highest_hybrid_number(&self, author: &PublicKey) -> Result<u64> {
        let highest: Option<u64> = self.db.query_row(
            "SELECT MAX(number) FROM hybrid_numbers WHERE author = ?",
            [author.as_bytes()],
            |row| row.get(0),
        )?;
        Ok(highest.unwrap_or(0))
    }

    fn dropped_places_from(&self, author: &PublicKey, start: u64) -> Result<HashSet<u64>> {
        let mut statement = self
            .db
            .prepare("SELECT seq FROM dropped_slots WHERE author = ? AND seq >= ?")?;
        let seqs = statement
            .query_map(params![author.as_bytes(), start], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(seqs)
    }

    /// The places of `author`'s from `start` on that choosing can touch:
    /// ones with a hybrid version, a rival or a proof. Any other holds one
    /// Ed25519 version, which counts and takes no number.
    fn place_rows_from(&self, author: &PublicKey, start: u64) -> Result<Vec<PlaceRow>> {
        let mut statement = self.db.prepare(
            "SELECT o.seq, o.hybrid_number, o.rival IS NOT NULL, o.rival_number,
                    EXISTS (SELECT 1 FROM forks f WHERE f.author = o.author AND f.seq = o.seq AND f.kind = 'ed25519'),
                    EXISTS (SELECT 1 FROM forks f WHERE f.author = o.author AND f.seq = o.seq AND f.kind = 'hybrid')
             FROM ops o
             WHERE o.author = ?1 AND o.seq >= ?2
               AND (o.hybrid_number IS NOT NULL OR o.rival IS NOT NULL
                    OR EXISTS (SELECT 1 FROM forks f WHERE f.author = o.author AND f.seq = o.seq))
             ORDER BY o.seq",
        )?;
        let rows = statement.query_map(params![author.as_bytes(), start], |row| {
            let envelope_number: Option<u64> = row.get(1)?;
            let has_rival: bool = row.get(2)?;
            let rival_number: Option<u64> = row.get(3)?;
            Ok(PlaceRow {
                place: Place {
                    seq: row.get(0)?,
                    hybrid_number: envelope_number.or(rival_number),
                    has_ed25519: envelope_number.is_none() || (has_rival && rival_number.is_none()),
                    is_ed25519_forked: row.get(4)?,
                    is_hybrid_forked: row.get(5)?,
                },
                is_hybrid_in_envelope: envelope_number.is_some(),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        crypto::OP_FORMAT,
        storage::{CheckedFork, ProofKind, TEST_DB_KEY},
    };

    fn hybrid(seq: u64, number: u64) -> Place {
        Place {
            seq,
            hybrid_number: Some(number),
            ..Place::default()
        }
    }

    fn ed25519(seq: u64) -> Place {
        Place {
            seq,
            has_ed25519: true,
            ..Place::default()
        }
    }

    fn contested(seq: u64, number: u64) -> Place {
        Place {
            has_ed25519: true,
            ..hybrid(seq, number)
        }
    }

    fn choices(places: &[Place], hybrid_count: Option<u64>) -> Vec<Choice> {
        choose(&Before::default(), places, hybrid_count).choices
    }

    use Choice::{Ed25519, Hybrid, Nothing};

    #[test]
    fn numbers_count_only_one_above_the_highest_before() {
        let places = [hybrid(1, 1), hybrid(2, 3), hybrid(3, 2), hybrid(4, 3)];

        let settled = choose(&Before::default(), &places, None);

        assert_eq!(settled.choices, [Hybrid, Nothing, Hybrid, Hybrid]);
        assert_eq!(settled.numbers, [(1, 1), (2, 3), (3, 4)]);
    }

    /// A late op written back into a place, with the number of a real op
    /// after it, drops both: whichever came first, neither can be trusted.
    #[test]
    fn a_number_taken_twice_drops_both_places() {
        let places = [hybrid(1, 1), contested(2, 2), hybrid(3, 2), hybrid(4, 3)];

        assert_eq!(choices(&places, None), [Hybrid, Nothing, Nothing, Hybrid]);
    }

    #[test]
    fn a_valid_hybrid_version_wins_over_ed25519_ones() {
        let forked_ed25519 = Place {
            is_ed25519_forked: true,
            ..contested(2, 2)
        };
        let places = [contested(1, 1), forked_ed25519, ed25519(3)];

        assert_eq!(choices(&places, None), [Hybrid, Hybrid, Ed25519]);
    }

    /// A hybrid version whose number is void counts for nothing, so the
    /// Ed25519 version counts, unless it is forked too.
    #[test]
    fn a_void_number_leaves_the_ed25519_version() {
        let forked_ed25519 = Place {
            is_ed25519_forked: true,
            ..contested(3, 9)
        };
        let places = [contested(1, 5), hybrid(2, 1), forked_ed25519];

        assert_eq!(choices(&places, None), [Ed25519, Hybrid, Nothing]);
    }

    #[test]
    fn a_freeze_cuts_numbers_past_its_count() {
        let places = [hybrid(1, 1), contested(2, 2), hybrid(3, 3)];

        assert_eq!(choices(&places, Some(1)), [Hybrid, Ed25519, Nothing]);
        assert_eq!(choices(&places, None), [Hybrid, Hybrid, Hybrid]);
    }

    /// A place forked by two hybrid versions takes the next number, so the
    /// author's later ops still count.
    #[test]
    fn a_hybrid_fork_takes_one_number_whatever_its_versions_carry() {
        let forked = Place {
            is_hybrid_forked: true,
            ..hybrid(2, 9)
        };
        let places = [hybrid(1, 1), forked, hybrid(3, 3), hybrid(4, 2)];

        let settled = choose(&Before::default(), &places, None);

        assert_eq!(settled.choices, [Hybrid, Nothing, Hybrid, Nothing]);
        assert_eq!(settled.numbers, [(1, 1), (2, 2), (3, 3)]);
    }

    /// A removed member forks the place of their real number 2 and writes a
    /// late op with that number into an older place: only both kinds there
    /// dropping keeps it from counting.
    #[test]
    fn in_a_frozen_log_with_a_hybrid_fork_contested_places_drop() {
        let forked = Place {
            is_hybrid_forked: true,
            ..hybrid(3, 2)
        };
        let places = [hybrid(1, 1), contested(2, 2), forked, hybrid(4, 3)];

        assert_eq!(choices(&places, Some(3)), [Hybrid, Nothing, Nothing, Nothing]);
        assert_eq!(choices(&places, None), [Hybrid, Hybrid, Nothing, Nothing]);
    }

    /// A log changed at random, a step at a time: the end grows, a place
    /// gains a version of the other kind, or a proof names a place.
    struct ChangingLog {
        store: Store,
        author: PublicKey,
        random: u64,
        _dir: tempfile::TempDir,
    }

    impl ChangingLog {
        fn new(seed: u64, frozen_hybrid_count: Option<u64>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(&dir.path().join("db"), TEST_DB_KEY).unwrap();
            let author = iroh::SecretKey::from_bytes(&[7; 32]).public();
            if let Some(count) = frozen_hybrid_count {
                store
                    .db
                    .execute(
                        "INSERT INTO frozen_authors (member, last_seq, hybrid_count) VALUES (?, ?, ?)",
                        params![author.as_bytes(), u64::MAX >> 1, count],
                    )
                    .unwrap();
            }
            Self {
                store,
                author,
                random: seed,
                _dir: dir,
            }
        }

        fn below(&mut self, bound: u64) -> u64 {
            self.random ^= self.random << 13;
            self.random ^= self.random >> 7;
            self.random ^= self.random << 17;
            self.random % bound
        }

        fn envelope(&self, seq: u64, tag: u8) -> Envelope {
            Envelope {
                format: OP_FORMAT,
                author: self.author,
                seq,
                epoch: 0,
                nonce: [tag; 24],
                ciphertext: vec![tag],
            }
        }

        /// A number like the ones an author signs: mostly the next, now
        /// and then one taken before or skipped ahead.
        fn number_near(&mut self) -> u64 {
            let next = self.store.highest_hybrid_number(&self.author).unwrap() + 1;
            match self.below(4) {
                0 => 1 + self.below(next + 1),
                _ => next,
            }
        }

        /// Makes one change and settles from where it can reach, as syncing
        /// does: half the time an op at the end, otherwise mostly a version
        /// of the other kind, and now and then proofs learned together,
        /// some about places ahead of the log. Returns the earliest place
        /// changed.
        fn change(&mut self) -> u64 {
            let end = self.store.last_seq(&self.author).unwrap();
            let roll = self.below(12);
            if end == 0 || roll < 6 {
                let seq = end + 1;
                let number = match self.below(2) {
                    0 => None,
                    _ => Some(self.number_near()),
                };
                self.store
                    .insert_applied(&self.envelope(seq, 1), number, false)
                    .unwrap();
                self.store.place_new_op(&self.author, seq, number).unwrap();
                return seq;
            }
            if roll < 9 {
                let seq = 1 + self.below(end);
                let is_hybrid_held = self.store.versions_at(&self.author, seq).unwrap()[0]
                    .hybrid_number
                    .is_some();
                let number = match is_hybrid_held {
                    true => None,
                    false => Some(self.number_near()),
                };
                self.store.put_rival(&self.envelope(seq, 2), number).unwrap();
                self.store.settle_places_from(&self.author, seq).unwrap();
                return seq;
            }
            let count = 1 + self.below(3);
            let forks: Vec<CheckedFork> = (0..count)
                .map(|_| CheckedFork {
                    author: self.author,
                    seq: 1 + self.below(end + 3),
                    kind: match self.below(4) {
                        0 | 1 => ProofKind::Ed25519,
                        2 => ProofKind::Pair,
                        _ => ProofKind::Hybrid,
                    },
                    proof: Vec::new(),
                    name_hashes: Default::default(),
                })
                .collect();
            let changed_from = self.store.record_proofs(&forks).unwrap();
            for (author, seq) in &changed_from {
                self.store.settle_places_from(author, *seq).unwrap();
            }
            changed_from.into_values().min().unwrap_or(end)
        }

        /// What settling leaves: the numbers taken, the places dropped and
        /// which version each place keeps in front.
        fn settled(&self) -> Vec<(String, u64, u64)> {
            let mut statement = self
                .store
                .db
                .prepare(
                    "SELECT 'number', number, seq FROM hybrid_numbers WHERE author = ?1
                     UNION ALL SELECT 'dropped', seq, 0 FROM dropped_slots WHERE author = ?1
                     UNION ALL SELECT 'front', seq, hybrid_number IS NOT NULL FROM ops WHERE author = ?1
                     ORDER BY 1, 2, 3",
                )
                .unwrap();
            statement
                .query_map([self.author.as_bytes()], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        }
    }

    #[test]
    fn settling_from_a_changed_place_leaves_what_settling_everything_would() {
        for seed in 1..=40 {
            let frozen_hybrid_count = (seed % 2 == 0).then_some(3 + seed % 7);
            let mut log = ChangingLog::new(0x9E37_79B9_7F4A_7C15 ^ seed, frozen_hybrid_count);
            for step in 0..60 {
                let seq = log.change();
                let settled = log.settled();

                let changed = log.store.settle_places(&log.author).unwrap();

                assert!(
                    changed.is_empty(),
                    "seed {seed}, step {step} at {seq}: {changed:?} changed"
                );
                assert_eq!(log.settled(), settled, "seed {seed}, step {step} at {seq}");
            }
        }
    }
}
