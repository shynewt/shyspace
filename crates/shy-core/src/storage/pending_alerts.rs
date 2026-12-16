//! Alerts this device earned and its app hasn't confirmed: one row per
//! message or page mention, written in the transaction of the op that
//! earned it. Bounded, so a member flooding can neither grow the table nor
//! push out everyone else's alerts. Once confirmed, an alert is remembered
//! as shown for as long as a notice about it could arrive.

use anyhow::Result;
use rusqlite::params;

use super::{SEEN_NOTICE_LIFETIME_MS, Store};
use crate::views::{AlertKind, AlertReceipt, MessageReceipt};

pub(crate) const MAX_ALERTS_PER_CONVERSATION: u32 = 20;
pub(crate) const MAX_ALERT_CONVERSATIONS: u32 = 50;
/// How many conversations one person's alerts may be spread over.
pub(crate) const MAX_ALERT_CONVERSATIONS_PER_AUTHOR: u32 = 10;
/// How long an alert the app never confirms is kept.
pub(crate) const PENDING_ALERT_LIFETIME_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_SHOWN_ALERTS: u32 = 2_000;
/// Set once this device has finished a background check: until then only
/// recent messages earn an alert, so catching up on history never does.
const HAS_CHECKED_META: &str = "has_checked_in_background";

/// An alert to keep, as the op that earned it is applied.
pub(crate) struct EarnedAlert<'a> {
    pub kind: AlertKind,
    pub conversation: &'a str,
    pub item: &'a str,
    /// The person who wrote it.
    pub author: &'a [u8],
    pub received_ms: i64,
    /// The author's time, never later than `received_ms`.
    pub written_ms: i64,
}

pub(crate) struct PendingAlertRow {
    pub id: i64,
    pub kind: AlertKind,
    pub conversation: String,
    pub item: String,
    pub author: Vec<u8>,
    pub received_ms: i64,
    pub written_ms: i64,
}

fn kind_number(kind: AlertKind) -> i64 {
    match kind {
        AlertKind::Message => 0,
        AlertKind::PageMention => 1,
    }
}

fn kind_of(number: i64) -> rusqlite::Result<AlertKind> {
    match number {
        0 => Ok(AlertKind::Message),
        1 => Ok(AlertKind::PageMention),
        _ => Err(rusqlite::Error::IntegralValueOutOfRange(1, number)),
    }
}

impl Store {
    /// Keeps `alert` within the bounds. A few indexed statements, whatever
    /// the table holds. Past a bound, the rows of whoever holds the most are
    /// let go, ties going against the newer, so a member's flood pushes out
    /// their own alerts first.
    pub(crate) fn keep_pending_alert(&self, alert: EarnedAlert<'_>) -> Result<()> {
        self.forget_expired_alerts(alert.received_ms)?;
        let kind = kind_number(alert.kind);
        let is_new_conversation = !self.exists(
            "SELECT 1 FROM pending_alerts WHERE kind = ? AND conversation = ?",
            params![kind, alert.conversation],
        )?;
        // Inserted again rather than updated, so it gets a new id and a
        // receipt taken before it arrived doesn't cover it.
        self.db.execute(
            "DELETE FROM pending_alerts WHERE kind = ? AND item = ? AND author = ?",
            params![kind, alert.item, alert.author],
        )?;
        self.db.execute(
            "INSERT INTO pending_alerts (kind, conversation, item, author, received_ms, written_ms)
             VALUES (?, ?, ?, ?, ?, ?)",
            params![
                kind,
                alert.conversation,
                alert.item,
                alert.author,
                alert.received_ms,
                alert.written_ms
            ],
        )?;
        self.keep_conversation_bounded(kind, alert.conversation)?;
        self.keep_author_conversations_bounded(alert.author)?;
        if is_new_conversation {
            self.keep_alert_conversations_bounded()?;
        }
        Ok(())
    }

    /// Past the bound, the oldest alert of whoever holds the most in the
    /// conversation goes.
    fn keep_conversation_bounded(&self, kind: i64, conversation: &str) -> Result<()> {
        loop {
            let held: u32 = self.db.query_row(
                "SELECT COUNT(*) FROM pending_alerts WHERE kind = ? AND conversation = ?",
                params![kind, conversation],
                |row| row.get(0),
            )?;
            if held <= MAX_ALERTS_PER_CONVERSATION {
                return Ok(());
            }
            self.db.execute(
                "DELETE FROM pending_alerts WHERE id =
                    (SELECT id FROM pending_alerts WHERE kind = ?1 AND conversation = ?2 AND author =
                        (SELECT author FROM pending_alerts WHERE kind = ?1 AND conversation = ?2
                         GROUP BY author ORDER BY COUNT(*) DESC, MAX(id) DESC LIMIT 1)
                     ORDER BY received_ms, id LIMIT 1)",
                params![kind, conversation],
            )?;
        }
    }

    /// Past the bound, `author` loses their alerts in the conversation of
    /// their oldest.
    fn keep_author_conversations_bounded(&self, author: &[u8]) -> Result<()> {
        loop {
            let conversations: u32 = self.db.query_row(
                "SELECT COUNT(*) FROM (SELECT DISTINCT kind, conversation FROM pending_alerts WHERE author = ?)",
                [author],
                |row| row.get(0),
            )?;
            if conversations <= MAX_ALERT_CONVERSATIONS_PER_AUTHOR {
                return Ok(());
            }
            self.db.execute(
                "DELETE FROM pending_alerts WHERE author = ?1 AND (kind, conversation) =
                    (SELECT kind, conversation FROM pending_alerts WHERE author = ?1
                     ORDER BY received_ms, id LIMIT 1)",
                [author],
            )?;
        }
    }

    /// Past the bound, whoever holds the most alerts (on a tie, whoever's
    /// came last) loses theirs in the conversation of their oldest, until
    /// few enough conversations are left.
    fn keep_alert_conversations_bounded(&self) -> Result<()> {
        loop {
            let conversations: u32 = self.db.query_row(
                "SELECT COUNT(*) FROM (SELECT DISTINCT kind, conversation FROM pending_alerts)",
                [],
                |row| row.get(0),
            )?;
            if conversations <= MAX_ALERT_CONVERSATIONS {
                return Ok(());
            }
            let (kind, conversation, author): (i64, String, Vec<u8>) = self.db.query_row(
                "SELECT kind, conversation, author FROM pending_alerts
                 WHERE author = (SELECT author FROM pending_alerts GROUP BY author
                                 ORDER BY COUNT(*) DESC, MAX(id) DESC LIMIT 1)
                 ORDER BY received_ms, id LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            self.db.execute(
                "DELETE FROM pending_alerts WHERE kind = ? AND conversation = ? AND author = ?",
                params![kind, conversation, author],
            )?;
        }
    }

    fn forget_expired_alerts(&self, now_ms: i64) -> Result<()> {
        self.db.execute(
            "DELETE FROM pending_alerts WHERE received_ms < ?",
            [now_ms.saturating_sub(PENDING_ALERT_LIFETIME_MS)],
        )?;
        Ok(())
    }

    /// Every alert not yet expired, newest first.
    pub(crate) fn pending_alert_rows(&self, now_ms: i64) -> Result<Vec<PendingAlertRow>> {
        self.forget_expired_alerts(now_ms)?;
        let mut statement = self.db.prepare(
            "SELECT id, kind, conversation, item, author, received_ms, written_ms FROM pending_alerts
             ORDER BY received_ms DESC, id DESC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(PendingAlertRow {
                id: row.get(0)?,
                kind: kind_of(row.get(1)?)?,
                conversation: row.get(2)?,
                item: row.get(3)?,
                author: row.get(4)?,
                received_ms: row.get(5)?,
                written_ms: row.get(6)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub(crate) fn forget_pending_alert(&self, id: i64) -> Result<()> {
        self.db.execute("DELETE FROM pending_alerts WHERE id = ?", [id])?;
        Ok(())
    }

    /// Whether an alert for the message `id` waits for the app.
    pub(crate) fn has_message_alert(&self, id: &str) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM pending_alerts WHERE kind = ? AND item = ?",
            params![kind_number(AlertKind::Message), id],
        )
    }

    /// Remembers each message as shown at `now_ms` and forgets its alert,
    /// so none is saved for it later either. One that sounded stays
    /// remembered as sounding.
    pub(crate) fn confirm_message_alerts(&self, receipts: &[MessageReceipt], now_ms: i64) -> Result<()> {
        let kind = kind_number(AlertKind::Message);
        for receipt in receipts {
            self.db.execute(
                "INSERT OR IGNORE INTO shown_alerts (kind, item, conversation, is_loud, shown_ms)
                 VALUES (?, ?, ?, 0, ?)",
                params![kind, receipt.message, receipt.channel, now_ms],
            )?;
            self.db.execute(
                "DELETE FROM pending_alerts WHERE kind = ? AND item = ?",
                params![kind, receipt.message],
            )?;
        }
        self.keep_shown_alerts_bounded(now_ms)
    }

    /// Forgets the alerts `receipt` covers, remembering them as shown at
    /// `now_ms`.
    pub(crate) fn confirm_pending_alerts(&self, receipt: &AlertReceipt, now_ms: i64) -> Result<()> {
        let covered: Vec<i64> = {
            let mut statement = self
                .db
                .prepare("SELECT id FROM pending_alerts WHERE kind = ? AND conversation = ? AND id <= ?")?;
            let ids = statement.query_map(
                params![kind_number(receipt.kind), receipt.conversation, receipt.through],
                |row| row.get(0),
            )?;
            ids.collect::<Result<_, _>>()?
        };
        for id in covered
            .into_iter()
            .filter(|id| !receipt.still_showing.contains(id))
        {
            self.db.execute(
                "INSERT OR REPLACE INTO shown_alerts (kind, item, conversation, is_loud, shown_ms)
                 SELECT kind, item, conversation, ?, ? FROM pending_alerts WHERE id = ?",
                params![receipt.is_loud, now_ms, id],
            )?;
            self.forget_pending_alert(id)?;
        }
        self.keep_shown_alerts_bounded(now_ms)
    }

    /// Forgets the expired and, past the bound, the oldest.
    fn keep_shown_alerts_bounded(&self, now_ms: i64) -> Result<()> {
        self.db.execute(
            "DELETE FROM shown_alerts WHERE shown_ms < ?",
            [now_ms.saturating_sub(SEEN_NOTICE_LIFETIME_MS)],
        )?;
        self.db.execute(
            "DELETE FROM shown_alerts WHERE rowid IN
                (SELECT rowid FROM shown_alerts ORDER BY shown_ms DESC, rowid DESC LIMIT -1 OFFSET ?)",
            [MAX_SHOWN_ALERTS],
        )?;
        Ok(())
    }

    /// Whether a saved alert for a message in `channel` that sounded was
    /// confirmed between the two times.
    pub(crate) fn has_alert_sounded_between(&self, channel: &str, from_ms: i64, to_ms: i64) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM shown_alerts
             WHERE kind = ? AND conversation = ? AND is_loud = 1 AND shown_ms BETWEEN ? AND ?",
            params![kind_number(AlertKind::Message), channel, from_ms, to_ms],
        )
    }

    /// Whether the app confirmed an alert for `item` lately.
    pub(crate) fn was_alert_shown(&self, kind: AlertKind, item: &str) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM shown_alerts WHERE kind = ? AND item = ?",
            params![kind_number(kind), item],
        )
    }

    /// Whether the read position under `marker` (a channel, or a thread's
    /// first message) is at or past `message`.
    pub(crate) fn is_read_past(&self, marker: &str, message: &str) -> Result<bool> {
        self.exists(
            "SELECT 1 FROM messages m JOIN read_markers r ON r.channel = ?1
             WHERE m.id = ?2 AND (r.lamport > m.lamport OR (r.lamport = m.lamport AND r.author >= m.author))",
            params![marker, message],
        )
    }

    pub fn has_checked_in_background(&self) -> Result<bool> {
        Ok(self.meta(HAS_CHECKED_META)?.is_some())
    }

    pub(crate) fn note_checked_in_background(&self) -> Result<()> {
        self.set_meta(HAS_CHECKED_META, &[1])
    }
}
