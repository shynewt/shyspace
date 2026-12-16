//! Sealed ops still waiting to apply, and which ones did.

use anyhow::Result;
use iroh::PublicKey;
use rusqlite::{OptionalExtension, params};

use super::{Store, private::read_key};
use crate::private::crypto::KeyHint;

/// A sealed op we couldn't apply yet. `channel` is set once one of our keys
/// matched its hint.
pub struct WaitingSealed {
    pub author: PublicKey,
    pub seq: u64,
    pub hint: KeyHint,
    pub channel: Option<String>,
}

impl Store {
    pub(crate) fn put_waiting_sealed(&self, waiting: &WaitingSealed) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO sealed_pending (author, seq, hint, channel) VALUES (?, ?, ?, ?)",
            params![
                waiting.author.as_bytes(),
                waiting.seq,
                waiting.hint.as_slice(),
                waiting.channel
            ],
        )?;
        Ok(())
    }

    pub(crate) fn match_waiting_sealed(&self, author: &PublicKey, seq: u64, channel: &str) -> Result<()> {
        self.db.execute(
            "UPDATE sealed_pending SET channel = ? WHERE author = ? AND seq = ?",
            params![channel, author.as_bytes(), seq],
        )?;
        self.waiting_matches.set(self.waiting_matches.get() + 1);
        Ok(())
    }

    /// Waiting sealed ops no key matched yet, oldest first.
    pub(crate) fn unmatched_sealed(&self) -> Result<Vec<WaitingSealed>> {
        self.waiting(
            "SELECT author, seq, hint, channel FROM sealed_pending WHERE channel IS NULL ORDER BY rowid",
            [],
        )
    }

    /// Waiting sealed ops of `channel`, in each author's order.
    pub(crate) fn waiting_in(&self, channel: &str) -> Result<Vec<WaitingSealed>> {
        self.waiting(
            "SELECT author, seq, hint, channel FROM sealed_pending WHERE channel = ? ORDER BY author, seq",
            [channel],
        )
    }

    fn waiting(&self, query: &str, parameters: impl rusqlite::Params) -> Result<Vec<WaitingSealed>> {
        let mut statement = self.db.prepare(query)?;
        let waiting = statement
            .query_map(parameters, |row| {
                let hint: Vec<u8> = row.get(2)?;
                Ok(WaitingSealed {
                    author: read_key(row.get(0)?)?,
                    seq: row.get(1)?,
                    hint: hint.try_into().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    channel: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(waiting)
    }

    /// Channels with sealed ops waiting.
    pub(crate) fn waiting_channels(&self) -> Result<std::collections::BTreeSet<String>> {
        let mut statement = self
            .db
            .prepare("SELECT DISTINCT channel FROM sealed_pending WHERE channel IS NOT NULL")?;
        let channels = statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(channels)
    }

    pub(crate) fn delete_waiting_sealed(&self, author: &PublicKey, seq: u64) -> Result<()> {
        self.db.execute(
            "DELETE FROM sealed_pending WHERE author = ? AND seq = ?",
            params![author.as_bytes(), seq],
        )?;
        Ok(())
    }

    /// Records that `author`'s op `seq`, sealed with a key of `generation`,
    /// counted in `channel`.
    pub(crate) fn record_private_applied(
        &self,
        channel: &str,
        author: &PublicKey,
        seq: u64,
        generation: u64,
    ) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO private_applied (channel, author, seq, generation) VALUES (?, ?, ?, ?)",
            params![channel, author.as_bytes(), seq, generation],
        )?;
        Ok(())
    }

    /// Whether `person` has shown they read `channel` since they were last
    /// added: an op from any device of theirs counted there, sealed with a
    /// key from then on.
    pub fn has_joined(&self, channel: &str, person: &PublicKey) -> Result<bool> {
        let Some(membership) = self.owner_membership(channel, person)? else {
            return Ok(false);
        };
        for device in self.devices_of(person)? {
            if self.exists(
                "SELECT 1 FROM private_applied WHERE channel = ? AND author = ? AND generation >= ?",
                params![channel, device.as_bytes(), membership.from_generation],
            )? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether `author`'s op at `seq` is sealed and waits for its key here.
    pub(crate) fn is_waiting_sealed(&self, author: &PublicKey, seq: u64) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM sealed_pending WHERE author = ? AND seq = ?",
            params![author.as_bytes().as_slice(), i64::try_from(seq)?],
        )
    }

    pub fn is_private_applied(&self, author: &PublicKey, seq: u64) -> Result<bool> {
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM private_applied WHERE author = ? AND seq = ?",
                params![author.as_bytes(), seq],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Whether ops of `member`'s after `seq` in `channel` that a removal or
    /// leave can undo (content and joins; owner ops count by their position)
    /// were applied here.
    pub(crate) fn has_applied_after(&self, channel: &str, member: &PublicKey, seq: u64) -> Result<bool> {
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM private_applied a WHERE a.channel = ? AND a.author = ? AND a.seq > ?
                     AND NOT EXISTS (SELECT 1 FROM private_positions p
                                     WHERE p.channel = a.channel AND p.origin_author = a.author AND p.origin_seq = a.seq)",
                params![channel, member.as_bytes(), seq],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }
}
