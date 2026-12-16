//! Op slots an author signed two different versions of (#109). Neither
//! version counts on any device, so everyone ends up alike whichever one
//! they saw. Rebuilds keep these rows; the bucket's proofs give them back.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use iroh::PublicKey;
use rusqlite::{OptionalExtension, params};

use super::{ApplyContext, Store, private::read_key};
use crate::{crypto::OP_FORMAT, ops::Envelope};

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

/// A fork whose proof checked out.
pub(crate) struct CheckedFork {
    pub author: PublicKey,
    pub seq: u64,
    pub proof: Vec<u8>,
}

impl Store {
    pub fn is_forked(&self, author: &PublicKey, seq: u64) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM forks WHERE author = ? AND seq = ?",
            params![author.as_bytes(), seq],
        )
    }

    /// The envelope we applied for `author`'s op `seq`, if any.
    pub(crate) fn applied_envelope(&self, author: &PublicKey, seq: u64) -> Result<Option<Envelope>> {
        let bytes: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT envelope FROM ops WHERE author = ? AND seq = ?",
                params![author.as_bytes(), seq],
                |row| row.get(0),
            )
            .optional()?;
        Ok(bytes.map(|bytes| postcard::from_bytes(&bytes)).transpose()?)
    }

    /// Records checked forks and rebuilds the views once without their ops.
    /// Returns whether any was new.
    pub(crate) fn record_forks(&self, forks: &[CheckedFork], context: ApplyContext<'_>) -> Result<bool> {
        self.atomically(|store| {
            let mut is_new = false;
            for fork in forks {
                is_new |= store.db.execute(
                    "INSERT OR IGNORE INTO forks (author, seq, proof) VALUES (?, ?, ?)",
                    params![fork.author.as_bytes(), fork.seq, fork.proof],
                )? > 0;
            }
            if is_new {
                store.rebuild_views(context)?;
            }
            Ok(is_new)
        })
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

    /// Every op slot proved forked.
    pub(crate) fn forked_slots(&self) -> Result<HashSet<(PublicKey, u64)>> {
        let mut statement = self.db.prepare("SELECT author, seq FROM forks")?;
        let slots = statement
            .query_map([], |row| Ok((read_key(row.get(0)?)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(slots)
    }

    /// Proof objects not worth fetching again: they proved nothing, still
    /// wait for an epoch key we don't have, or claimed a format we don't
    /// read.
    pub(crate) fn settled_fork_proofs(&self) -> Result<HashSet<String>> {
        let mut statement = self.db.prepare(
            "SELECT path FROM fork_proofs_checked c
             WHERE (c.waiting_for_epoch IS NULL
                    OR NOT EXISTS (SELECT 1 FROM epoch_keys k WHERE k.epoch = c.waiting_for_epoch))
               AND (c.newer_proof_format IS NULL OR c.newer_proof_format > ?)
               AND (c.newer_op_format IS NULL OR c.newer_op_format > ?)",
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

    /// The object in the bucket last known to hold a proof of `author`'s
    /// fork at `seq`, and its version then (`None` when the bucket didn't
    /// give one).
    pub(crate) fn fork_proof_copy(
        &self,
        author: &PublicKey,
        seq: u64,
    ) -> Result<Option<(String, Option<String>)>> {
        Ok(self
            .db
            .query_row(
                "SELECT path, version FROM fork_proof_copies WHERE author = ? AND seq = ?",
                params![author.as_bytes(), seq],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    pub(crate) fn put_fork_proof_copy(
        &self,
        author: &PublicKey,
        seq: u64,
        path: &str,
        version: Option<&str>,
    ) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO fork_proof_copies (author, seq, path, version) VALUES (?, ?, ?, ?)",
            params![author.as_bytes(), seq, path, version],
        )?;
        Ok(())
    }

    /// Every fork we know of, with its proof.
    pub(crate) fn fork_proofs(&self) -> Result<Vec<(PublicKey, u64, Vec<u8>)>> {
        let mut statement = self
            .db
            .prepare("SELECT author, seq, proof FROM forks ORDER BY author, seq")?;
        let forks = statement
            .query_map([], |row| Ok((read_key(row.get(0)?)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(forks)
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
