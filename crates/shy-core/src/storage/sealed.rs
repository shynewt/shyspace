//! Sealed ops still waiting to apply, and which ones did.

use anyhow::{Context, Result};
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

/// Channels this device owes a leave, written again under a chain key.
const OWED_LEAVES_META: &str = "owed_leaves";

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

    /// Records that `author`'s op `seq`, sealed with the key `sealed_with`
    /// as `generation`, counted in `channel`. `lost_position` is, for a key
    /// from a branch that lost, the position of the op that announced it.
    pub(crate) fn record_private_applied(
        &self,
        channel: &str,
        author: &PublicKey,
        seq: u64,
        generation: u64,
        sealed_with: &[u8; 32],
        lost_position: Option<u64>,
    ) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO private_applied (channel, author, seq, generation, key_commitment, lost_position)
             VALUES (?, ?, ?, ?, ?, ?)",
            params![channel, author.as_bytes(), seq, generation, sealed_with.as_slice(), lost_position],
        )?;
        Ok(())
    }

    /// Notes that this device owes `channel` a leave: one it wrote was
    /// sealed with a key that turned out lost.
    pub(crate) fn owe_leave(&self, channel: &str) -> Result<()> {
        let mut owed = self.owed_leaves()?;
        if !owed.iter().any(|owed| owed == channel) {
            owed.push(channel.to_owned());
            self.set_meta(OWED_LEAVES_META, &postcard::to_stdvec(&owed)?)?;
        }
        Ok(())
    }

    /// The channels this device owes a leave.
    pub(crate) fn owed_leaves(&self) -> Result<Vec<String>> {
        Ok(match self.meta(OWED_LEAVES_META)? {
            Some(bytes) => postcard::from_bytes(&bytes)?,
            None => Vec::new(),
        })
    }

    pub(crate) fn forget_owed_leave(&self, channel: &str) -> Result<()> {
        let owed: Vec<String> = self
            .owed_leaves()?
            .into_iter()
            .filter(|owed| owed != channel)
            .collect();
        match owed.is_empty() {
            true => self.delete_meta(OWED_LEAVES_META),
            false => self.set_meta(OWED_LEAVES_META, &postcard::to_stdvec(&owed)?),
        }
    }

    /// The key message `id` of `channel` was sealed with, and whether it
    /// came from a branch that lost.
    pub(crate) fn message_sealing(&self, channel: &str, id: &str) -> Result<Option<([u8; 32], bool)>> {
        self.sealing(
            "SELECT a.key_commitment, a.lost_position FROM messages m
                 JOIN private_applied a ON a.channel = m.channel AND a.author = m.author AND a.seq = m.seq
             WHERE m.channel = ? AND m.id = ?",
            channel,
            id,
        )
    }

    /// The key file `id` shared in `channel` was sealed with, and whether
    /// it came from a branch that lost.
    pub(crate) fn file_sealing(&self, channel: &str, id: &str) -> Result<Option<([u8; 32], bool)>> {
        self.sealing(
            "SELECT a.key_commitment, a.lost_position FROM files f
                 JOIN private_applied a ON a.channel = f.place AND a.author = f.author AND a.seq = f.seq
             WHERE f.place = ? AND f.id = ?",
            channel,
            id,
        )
    }

    fn sealing(&self, query: &str, channel: &str, id: &str) -> Result<Option<([u8; 32], bool)>> {
        let row: Option<(Option<Vec<u8>>, Option<u64>)> = self
            .db
            .query_row(query, params![channel, id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        let Some((Some(sealed_with), lost_position)) = row else {
            return Ok(None);
        };
        let sealed_with: [u8; 32] = sealed_with
            .try_into()
            .ok()
            .context("a stored key commitment of the wrong length")?;
        Ok(Some((sealed_with, lost_position.is_some())))
    }

    /// Whether an op `author` wrote before `seq` waits in `channel`.
    pub(crate) fn has_earlier_waiting_in(&self, channel: &str, author: &PublicKey, seq: u64) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM sealed_pending WHERE channel = ? AND author = ? AND seq < ?",
            params![channel, author.as_bytes(), seq],
        )
    }

    /// Whether `author` had an op count in `channel` after `seq`, sealed
    /// with a lost key whose op sits before `position`.
    pub(crate) fn used_a_lost_key_after(
        &self,
        channel: &str,
        author: &PublicKey,
        seq: u64,
        position: u64,
    ) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM private_applied
             WHERE channel = ? AND author = ? AND seq > ? AND lost_position IS NOT NULL AND lost_position < ?",
            params![channel, author.as_bytes(), seq, position],
        )
    }

    /// Whether `author` had an op count in `channel` before `seq`, sealed
    /// with a chosen chain key announced after `position`.
    pub(crate) fn used_a_later_chain_key_before(
        &self,
        channel: &str,
        author: &PublicKey,
        seq: u64,
        position: u64,
    ) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM private_applied a
                 JOIN private_generations g ON g.channel = a.channel AND g.commitment = a.key_commitment
                 JOIN private_positions p
                     ON p.channel = g.channel AND p.origin_author = g.origin_author AND p.origin_seq = g.origin_seq
             WHERE a.channel = ? AND a.author = ? AND a.seq < ? AND p.position > ?",
            params![channel, author.as_bytes(), seq, position],
        )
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
    /// leave can undo (content and joins; owner ops count by the tree) were
    /// applied here.
    pub(crate) fn has_applied_after(&self, channel: &str, member: &PublicKey, seq: u64) -> Result<bool> {
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM private_applied a WHERE a.channel = ? AND a.author = ? AND a.seq > ?
                     AND NOT EXISTS (SELECT 1 FROM private_owner_ops o WHERE o.author = a.author AND o.seq = a.seq)",
                params![channel, member.as_bytes(), seq],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }
}
