//! The notices this device showed: so a replayed one never shows twice, an
//! author's notices can be counted for the rate limits, and a conversation
//! sounds at most once in a burst. Bounded by age and count.

use anyhow::{Result, ensure};
use iroh::PublicKey;
use rusqlite::{OptionalExtension, params};

use super::{Store, to_public_key};
use crate::notices::format::Reason;

/// As long as a notice can be shown at all.
pub(crate) const SEEN_NOTICE_LIFETIME_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_SEEN_NOTICES: u32 = 2_000;
/// When notices last asked for a sync on account of an author unknown here.
const UNKNOWN_AUTHOR_SYNCS_META: &str = "unknown_author_notice_syncs";

/// A notice this device showed.
pub(crate) struct SeenNotice<'a> {
    pub author: &'a PublicKey,
    pub seq: u64,
    pub message: &'a str,
    pub channel: &'a str,
    pub reason: Reason,
    pub is_sounded: bool,
    pub shown_ms: i64,
}

/// What a shown notice claimed, as kept.
pub(crate) struct SeenNoticeClaim {
    pub author: PublicKey,
    pub seq: u64,
    pub channel: String,
    pub reason: Reason,
    pub shown_ms: i64,
}

fn reason_number(reason: Reason) -> i64 {
    match reason {
        Reason::Dm => 0,
        Reason::Mention => 1,
        Reason::ThreadReply => 2,
        Reason::GroupMention => 3,
    }
}

fn reason_of(number: i64) -> Result<Reason> {
    Ok(match number {
        0 => Reason::Dm,
        1 => Reason::Mention,
        2 => Reason::ThreadReply,
        3 => Reason::GroupMention,
        _ => anyhow::bail!("a shown notice's kept reason is damaged"),
    })
}

impl Store {
    pub(crate) fn has_seen_notice(&self, author: &PublicKey, seq: u64) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM notice_seen WHERE author = ? AND seq = ?",
            params![author.as_bytes().as_slice(), i64::try_from(seq)?],
        )
    }

    /// Keeps `seen`, forgetting the expired and, past the bound, the oldest.
    pub(crate) fn note_seen_notice(&self, seen: SeenNotice<'_>) -> Result<()> {
        self.db.execute(
            "DELETE FROM notice_seen WHERE shown_ms < ?",
            [seen.shown_ms.saturating_sub(SEEN_NOTICE_LIFETIME_MS)],
        )?;
        self.db.execute(
            "INSERT OR REPLACE INTO notice_seen
                (author, seq, message, channel, reason, is_sounded, shown_ms)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                seen.author.as_bytes().as_slice(),
                i64::try_from(seen.seq)?,
                seen.message,
                seen.channel,
                reason_number(seen.reason),
                seen.is_sounded,
                seen.shown_ms
            ],
        )?;
        self.db.execute(
            "DELETE FROM notice_seen WHERE rowid IN
                (SELECT rowid FROM notice_seen ORDER BY shown_ms DESC, rowid DESC LIMIT -1 OFFSET ?)",
            [MAX_SEEN_NOTICES],
        )?;
        Ok(())
    }

    /// The latest notice shown for `message`, if any is kept.
    pub(crate) fn seen_notice_of(&self, message: &str) -> Result<Option<SeenNoticeClaim>> {
        let row = self
            .db
            .query_row(
                "SELECT author, seq, channel, reason, shown_ms FROM notice_seen WHERE message = ?
                 ORDER BY shown_ms DESC, rowid DESC LIMIT 1",
                [message],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get::<_, i64>(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()?;
        row.map(|(author, seq, channel, reason, shown_ms)| {
            Ok(SeenNoticeClaim {
                author: to_public_key(author)?,
                seq: u64::try_from(seq)?,
                channel,
                reason: reason_of(reason)?,
                shown_ms,
            })
        })
        .transpose()
    }

    /// Whether `author`'s op at `seq` is the stored `message`, in `channel`.
    pub(crate) fn is_message_at(
        &self,
        message: &str,
        author: &PublicKey,
        seq: u64,
        channel: &str,
    ) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM messages WHERE id = ? AND author = ? AND seq = ? AND channel = ?",
            params![
                message,
                author.as_bytes().as_slice(),
                i64::try_from(seq)?,
                channel
            ],
        )
    }

    /// How many notices from `author` showed from `from_ms` to `to_ms`.
    pub(crate) fn notices_shown_between(&self, author: &PublicKey, from_ms: i64, to_ms: i64) -> Result<u32> {
        Ok(self.db.query_row(
            "SELECT COUNT(*) FROM notice_seen WHERE author = ? AND shown_ms BETWEEN ? AND ?",
            params![author.as_bytes().as_slice(), from_ms, to_ms],
            |row| row.get(0),
        )?)
    }

    /// Whether a group mention from `author` in `channel` showed from
    /// `from_ms` to `to_ms`.
    pub(crate) fn has_shown_group_mention_between(
        &self,
        author: &PublicKey,
        channel: &str,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM notice_seen
             WHERE author = ? AND channel = ? AND reason = ? AND shown_ms BETWEEN ? AND ?",
            params![
                author.as_bytes().as_slice(),
                channel,
                reason_number(Reason::GroupMention),
                from_ms,
                to_ms
            ],
        )
    }

    /// Whether a notice in `channel` sounded from `from_ms` to `to_ms`.
    pub(crate) fn has_sounded_between(&self, channel: &str, from_ms: i64, to_ms: i64) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM notice_seen WHERE channel = ? AND is_sounded = 1 AND shown_ms BETWEEN ? AND ?",
            params![channel, from_ms, to_ms],
        )
    }

    /// When notices from unknown authors last asked for a sync, oldest first.
    pub(crate) fn unknown_author_notice_syncs(&self) -> Result<Vec<i64>> {
        let Some(bytes) = self.meta(UNKNOWN_AUTHOR_SYNCS_META)? else {
            return Ok(Vec::new());
        };
        let (times, rest) = bytes.as_chunks::<8>();
        ensure!(rest.is_empty(), "the saved unknown-author sync times are damaged");
        Ok(times.iter().map(|time| i64::from_be_bytes(*time)).collect())
    }

    pub(crate) fn set_unknown_author_notice_syncs(&self, times: &[i64]) -> Result<()> {
        let bytes: Vec<u8> = times.iter().flat_map(|time| time.to_be_bytes()).collect();
        self.set_meta(UNKNOWN_AUTHOR_SYNCS_META, &bytes)
    }
}
