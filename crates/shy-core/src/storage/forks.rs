//! Proofs that an author signed two different versions of one op (#109),
//! and the pairs of an Ed25519 and a hybrid version that `slots` chooses
//! between. Each kind of proof is kept once per place, so every device ends
//! up alike whichever versions it saw. Rebuilds keep these rows; the
//! bucket's proofs give them back.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use iroh::PublicKey;
use rusqlite::{OptionalExtension, params};

use super::{ApplyContext, Store, private::read_key};
use crate::crypto::OP_FORMAT;

/// The format of the fork proofs this version writes and judges. A proof
/// leads with it, read before anything else.
pub(crate) const FORK_PROOF_FORMAT: u32 = 1;

const FIRST_RETRY_MS: i64 = 10 * 60 * 1000;
const LONGEST_RETRY_MS: i64 = 24 * 60 * 60 * 1000;

/// Failed downloads of one fork proof object.
pub(crate) struct ProofFailures {
    pub count: u32,
    pub retry_after_ms: i64,
}

/// A format a fork proof object claimed that this version doesn't read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NewerClaim {
    /// The proof's own.
    Proof(u32),
    /// An op's in it.
    Op(u32),
}

/// What a proof that checked out shows about a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ProofKind {
    /// Two versions signed with Ed25519 alone: neither counts.
    Ed25519,
    /// Two hybrid versions: nothing at the place counts.
    Hybrid,
    /// One version of each: the rules in `slots` choose.
    Pair,
}

impl ProofKind {
    fn as_str(self) -> &'static str {
        match self {
            ProofKind::Ed25519 => "ed25519",
            ProofKind::Hybrid => "hybrid",
            ProofKind::Pair => "pair",
        }
    }

    fn parse(kind: &str) -> Result<Self> {
        Ok(match kind {
            "ed25519" => ProofKind::Ed25519,
            "hybrid" => ProofKind::Hybrid,
            "pair" => ProofKind::Pair,
            other => anyhow::bail!("an unknown kind of fork proof in the store: {other}"),
        })
    }
}

/// A proof that checked out, or one we hold.
pub(crate) struct CheckedFork {
    pub author: PublicKey,
    pub seq: u64,
    pub kind: ProofKind,
    pub proof: Vec<u8>,
    /// What a copy of the proof is named after: the hash of the proof, and
    /// that of its versions the other way round.
    pub name_hashes: [String; 2],
}

/// Set once a proof shows someone else signing as this device.
const SIGNED_AS_THIS_DEVICE_META: &str = "signed_as_this_device";

impl Store {
    /// Notes, for good, that a proof showed someone signing as this device.
    pub(crate) fn note_signed_as_this_device(&self) -> Result<()> {
        self.set_meta(SIGNED_AS_THIS_DEVICE_META, &[1])
    }

    pub(crate) fn is_signed_as_this_device(&self) -> Result<bool> {
        Ok(self.meta(SIGNED_AS_THIS_DEVICE_META)?.is_some())
    }

    pub(crate) fn has_proof(&self, author: &PublicKey, seq: u64, kind: ProofKind) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM forks WHERE author = ? AND seq = ? AND kind = ?",
            params![author.as_bytes(), seq, kind.as_str()],
        )
    }

    /// The pair of an Ed25519 and a hybrid version known for `author`'s
    /// place `seq`, if any.
    pub(crate) fn pair_proof(&self, author: &PublicKey, seq: u64) -> Result<Option<Vec<u8>>> {
        Ok(self
            .db
            .query_row(
                "SELECT proof FROM forks WHERE author = ? AND seq = ? AND kind = 'pair'",
                params![author.as_bytes(), seq],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Records checked proofs, settles their authors' places again, and
    /// rebuilds the views once if what counts changed. Returns whether it
    /// did.
    pub(crate) fn record_forks(&self, forks: &[CheckedFork], context: ApplyContext<'_>) -> Result<bool> {
        self.atomically(|store| {
            let changed_from = store.record_proofs(forks)?;
            store.settle_and_rebuild(&changed_from, context)
        })
    }

    /// Keeps proofs, each kind once per place. Returns the authors of the
    /// new ones, each with the earliest place they name.
    pub(crate) fn record_proofs(&self, forks: &[CheckedFork]) -> Result<HashMap<PublicKey, u64>> {
        let mut changed_from = HashMap::new();
        for fork in forks {
            let is_new = self.db.execute(
                "INSERT OR IGNORE INTO forks (author, seq, kind, proof, name_hash, other_order_name_hash)
                 VALUES (?, ?, ?, ?, ?, ?)",
                params![
                    fork.author.as_bytes(),
                    fork.seq,
                    fork.kind.as_str(),
                    fork.proof,
                    fork.name_hashes[0],
                    fork.name_hashes[1]
                ],
            )? > 0;
            if is_new {
                changed_from
                    .entry(fork.author)
                    .and_modify(|earliest: &mut u64| *earliest = (*earliest).min(fork.seq))
                    .or_insert(fork.seq);
            }
        }
        Ok(changed_from)
    }

    /// Remembers a fork proof that proved nothing (`waiting_for_epoch` is
    /// `None`) or that needs that epoch's key first.
    pub(crate) fn mark_fork_proof_checked(&self, path: &str, waiting_for_epoch: Option<u64>) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO fork_proofs_checked (path, waiting_for_epoch) VALUES (?, ?)",
            params![path, waiting_for_epoch],
        )?;
        Ok(())
    }

    /// Remembers a proof object in a format this version doesn't read: it
    /// is fetched again only by an app that reads the format it claimed, so
    /// junk that seems to claim one far ahead is fetched once, like other
    /// junk.
    pub(crate) fn mark_fork_proof_newer(&self, path: &str, claim: NewerClaim) -> Result<()> {
        let (proof_format, op_format) = match claim {
            NewerClaim::Proof(format) => (Some(format), None),
            NewerClaim::Op(format) => (None, Some(format)),
        };
        self.db.execute(
            "INSERT OR REPLACE INTO fork_proofs_checked (path, newer_proof_format, newer_op_format)
             VALUES (?, ?, ?)",
            params![path, proof_format, op_format],
        )?;
        Ok(())
    }

    /// Forgets what was learned about proof objects the bucket no longer
    /// lists: names are never reused, so it can't matter again, and the
    /// store then holds no more of them than the listing does.
    pub(crate) fn forget_fork_proofs_not_listed(&self, listed: &HashSet<&str>) -> Result<()> {
        let mut gone = Vec::new();
        for table in ["fork_proofs_checked", "fork_proof_failures"] {
            let mut statement = self.db.prepare(&format!("SELECT path FROM {table}"))?;
            let paths = statement.query_map([], |row| row.get::<_, String>(0))?;
            for path in paths {
                let path = path?;
                if !listed.contains(path.as_str()) {
                    gone.push((table, path));
                }
            }
        }
        if gone.is_empty() {
            return Ok(());
        }
        self.atomically(|store| {
            for (table, path) in &gone {
                store
                    .db
                    .execute(&format!("DELETE FROM {table} WHERE path = ?"), [path])?;
            }
            Ok(())
        })
    }

    /// What copies of the proofs we hold are named after, by place.
    pub(crate) fn fork_proof_names(&self) -> Result<HashMap<(PublicKey, u64), HashSet<String>>> {
        let mut statement = self
            .db
            .prepare("SELECT author, seq, name_hash, other_order_name_hash FROM forks")?;
        let mut rows = statement.query([])?;
        let mut names: HashMap<(PublicKey, u64), HashSet<String>> = HashMap::new();
        while let Some(row) = rows.next()? {
            let place = (read_key(row.get(0)?)?, row.get(1)?);
            names.entry(place).or_default().extend([row.get(2)?, row.get(3)?]);
        }
        Ok(names)
    }

    /// Places proved forked by two hybrid versions: nothing counts there,
    /// whatever else is learned, so their proof objects aren't searched.
    pub(crate) fn hybrid_forked_slots(&self) -> Result<HashSet<(PublicKey, u64)>> {
        let mut statement = self
            .db
            .prepare("SELECT author, seq FROM forks WHERE kind = 'hybrid'")?;
        let slots = statement
            .query_map([], |row| Ok((read_key(row.get(0)?)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(slots)
    }

    /// Proof objects not worth fetching again: they proved nothing or
    /// nothing new, hold a proof we put up or learned, still wait for an
    /// epoch key we don't have, or claimed a format we don't read.
    pub(crate) fn settled_fork_proofs(&self) -> Result<HashSet<String>> {
        let mut statement = self.db.prepare(
            "SELECT path FROM fork_proofs_checked c
             WHERE (c.waiting_for_epoch IS NULL
                    OR NOT EXISTS (SELECT 1 FROM epoch_keys k WHERE k.epoch = c.waiting_for_epoch))
               AND (c.newer_proof_format IS NULL OR c.newer_proof_format > ?)
               AND (c.newer_op_format IS NULL OR c.newer_op_format > ?)
             UNION SELECT path FROM fork_proof_copies",
        )?;
        let paths = statement
            .query_map([FORK_PROOF_FORMAT, OP_FORMAT], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(paths)
    }

    /// Proof objects whose downloads failed, by path: how often, and when
    /// one may be tried again.
    pub(crate) fn fork_proof_failures(&self) -> Result<HashMap<String, ProofFailures>> {
        let mut statement = self
            .db
            .prepare("SELECT path, failures, retry_after_ms FROM fork_proof_failures")?;
        let failures = statement
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    ProofFailures {
                        count: row.get(1)?,
                        retry_after_ms: row.get(2)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(failures)
    }

    /// Counts a failed download of the proof object at `path`; the next try
    /// waits ten minutes, twice as long after each failure, up to a day.
    pub(crate) fn note_fork_proof_failure(&self, path: &str, now_ms: i64) -> Result<()> {
        let failures: u32 = self.db.query_row(
            "INSERT INTO fork_proof_failures (path, failures, retry_after_ms) VALUES (?1, 1, 0)
             ON CONFLICT (path) DO UPDATE SET failures = failures + 1
             RETURNING failures",
            [path],
            |row| row.get(0),
        )?;
        let wait_ms = (FIRST_RETRY_MS << failures.saturating_sub(1).min(16)).min(LONGEST_RETRY_MS);
        self.db.execute(
            "UPDATE fork_proof_failures SET retry_after_ms = ? WHERE path = ?",
            params![now_ms.saturating_add(wait_ms), path],
        )?;
        Ok(())
    }

    pub(crate) fn forget_fork_proof_failures(&self, path: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM fork_proof_failures WHERE path = ?", [path])?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn make_fork_proof_retries_due(&self) -> Result<()> {
        self.db
            .execute("UPDATE fork_proof_failures SET retry_after_ms = 0", [])?;
        Ok(())
    }

    /// The object in the bucket last known to hold a proof of this kind
    /// about `author`'s place `seq`, and its version then (`None` when the
    /// bucket didn't give one).
    pub(crate) fn fork_proof_copy(
        &self,
        author: &PublicKey,
        seq: u64,
        kind: ProofKind,
    ) -> Result<Option<(String, Option<String>)>> {
        Ok(self
            .db
            .query_row(
                "SELECT path, version FROM fork_proof_copies WHERE author = ? AND seq = ? AND kind = ?",
                params![author.as_bytes(), seq, kind.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    pub(crate) fn put_fork_proof_copy(
        &self,
        author: &PublicKey,
        seq: u64,
        kind: ProofKind,
        path: &str,
        version: Option<&str>,
    ) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO fork_proof_copies (author, seq, kind, path, version) VALUES (?, ?, ?, ?, ?)",
            params![author.as_bytes(), seq, kind.as_str(), path, version],
        )?;
        Ok(())
    }

    /// Every proof we hold.
    pub(crate) fn fork_proofs(&self) -> Result<Vec<CheckedFork>> {
        let mut statement = self.db.prepare(
            "SELECT author, seq, kind, proof, name_hash, other_order_name_hash FROM forks
                 ORDER BY author, seq, kind",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                read_key(row.get(0)?)?,
                row.get(1)?,
                row.get::<_, String>(2)?,
                row.get(3)?,
                [row.get(4)?, row.get(5)?],
            ))
        })?;
        rows.map(|row| {
            let (author, seq, kind, proof, name_hashes) = row?;
            Ok(CheckedFork {
                author,
                seq,
                kind: ProofKind::parse(&kind)?,
                proof,
                name_hashes,
            })
        })
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::TEST_DB_KEY;

    /// A proof object marked as newer is fetched again by an app that reads
    /// the format it claimed, as this one would after an update.
    #[test]
    fn a_proof_in_a_format_the_app_reads_is_fetched_again() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), TEST_DB_KEY).unwrap();
        let claims = [
            ("proof ahead", NewerClaim::Proof(FORK_PROOF_FORMAT + 1), true),
            ("op ahead", NewerClaim::Op(OP_FORMAT + 1), true),
            ("proof read now", NewerClaim::Proof(FORK_PROOF_FORMAT), false),
            ("op read now", NewerClaim::Op(OP_FORMAT), false),
        ];
        for (path, claim, _) in claims {
            store.mark_fork_proof_newer(path, claim).unwrap();
        }

        let settled = store.settled_fork_proofs().unwrap();

        for (path, _, is_settled) in claims {
            assert_eq!(settled.contains(path), is_settled, "{path}");
        }
        store.mark_fork_proof_checked("proof read now", None).unwrap();
        assert!(
            store.settled_fork_proofs().unwrap().contains("proof read now"),
            "judged since"
        );
    }
}
