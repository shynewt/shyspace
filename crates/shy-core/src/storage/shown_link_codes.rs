//! The link codes this device showed, kept until their request and answer
//! slots are cleared from the bucket, so a code closed, run out or cut off
//! by a restart leaves nothing behind. Only this device's own codes are
//! noted, so nothing anyone else writes can name a slot to delete. This
//! device's own state: it never leaves the device.

use anyhow::{Context, Result};
use rusqlite::params;

use super::Store;
use crate::membership::link::Token;

/// Codes noted at once, waiting for their slots to be cleared: a code is
/// cleared about an hour after it was made, and a person makes far fewer
/// in an hour.
pub(crate) const MAX_SHOWN_LINK_CODES: usize = 32;

impl Store {
    /// Notes a code whose slots this device writes in; noting it again
    /// changes nothing.
    pub fn note_shown_link_code(&self, token: &Token, answer_until_ms: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO shown_link_codes (token, answer_until_ms) VALUES (?, ?) ON CONFLICT (token) DO NOTHING",
            params![token.as_slice(), answer_until_ms],
        )?;
        Ok(())
    }

    pub fn shown_link_code_count(&self) -> Result<usize> {
        let count: i64 = self
            .db
            .query_row("SELECT COUNT(*) FROM shown_link_codes", [], |row| row.get(0))?;
        Ok(usize::try_from(count)?)
    }

    /// The noted codes whose answer link has run out by `now_ms`.
    pub fn run_out_link_codes(&self, now_ms: i64) -> Result<Vec<Token>> {
        let mut statement = self
            .db
            .prepare("SELECT token FROM shown_link_codes WHERE answer_until_ms <= ?")?;
        let rows = statement.query_map([now_ms], |row| row.get::<_, Vec<u8>>(0))?;
        rows.map(|token| {
            Token::try_from(token?.as_slice()).context("a shown link code's token isn't 16 bytes")
        })
        .collect()
    }

    pub fn forget_shown_link_code(&self, token: &Token) -> Result<()> {
        self.db
            .execute("DELETE FROM shown_link_codes WHERE token = ?", [token.as_slice()])?;
        self.forget_link_folders_of_ended_codes()
    }
}

#[cfg(test)]
mod tests {
    use crate::storage::{Store, TEST_DB_KEY};

    #[test]
    fn only_codes_whose_answer_link_ran_out_are_listed_and_each_is_noted_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), TEST_DB_KEY).unwrap();
        store.note_shown_link_code(&[1; 16], 100).unwrap();
        store.note_shown_link_code(&[2; 16], 200).unwrap();
        store.note_shown_link_code(&[1; 16], 300).unwrap();

        assert_eq!(store.shown_link_code_count().unwrap(), 2);
        assert_eq!(store.run_out_link_codes(150).unwrap(), vec![[1; 16]]);
        store.forget_shown_link_code(&[1; 16]).unwrap();
        assert!(store.run_out_link_codes(150).unwrap().is_empty());
    }
}
