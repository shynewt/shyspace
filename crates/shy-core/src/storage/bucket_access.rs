//! What handing out write passes needs to remember: the key each newcomer
//! joined with, and which place each link code shown here uses.

use anyhow::Result;
use iroh::PublicKey;
use rusqlite::{OptionalExtension, params};

use super::Store;
use crate::{membership::link::Token, transport::bucket::links::LinkFolder};

impl Store {
    /// Keeps the public key of the key package `device` joined with: what
    /// is sealed to it before it announces a key of its own.
    pub fn put_join_key(&self, device: &PublicKey, public: &[u8]) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO join_keys (device, public) VALUES (?, ?)",
            params![device.as_bytes(), public],
        )?;
        Ok(())
    }

    pub fn join_key_of(&self, device: &PublicKey) -> Result<Option<Vec<u8>>> {
        Ok(self
            .db
            .query_row(
                "SELECT public FROM join_keys WHERE device = ?",
                [device.as_bytes()],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn put_link_folder(&self, token: &Token, folder: &LinkFolder) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO link_folders (token, folder) VALUES (?, ?)",
            params![token.as_slice(), folder.as_str()],
        )?;
        Ok(())
    }

    /// Where a code's slots are, if not at the place its token names.
    pub fn link_folder(&self, token: &Token) -> Result<Option<LinkFolder>> {
        let folder: Option<String> = self
            .db
            .query_row(
                "SELECT folder FROM link_folders WHERE token = ?",
                [token.as_slice()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(folder.map(LinkFolder::stored))
    }

    /// The places whose slots a code shown here, or a link confirmed here,
    /// may still need.
    pub fn link_folders_in_use(&self) -> Result<Vec<LinkFolder>> {
        let mut statement = self.db.prepare(
            "SELECT folder FROM link_folders
             WHERE token IN (SELECT token FROM shown_link_codes)
                OR token IN (SELECT token FROM pending_links WHERE NOT slots_deleted)",
        )?;
        let folders = statement.query_map([], |row| row.get::<_, String>(0))?;
        folders.map(|folder| Ok(LinkFolder::stored(folder?))).collect()
    }

    pub(super) fn forget_link_folders_of_ended_codes(&self) -> Result<()> {
        self.db.execute(
            "DELETE FROM link_folders
             WHERE token NOT IN (SELECT token FROM shown_link_codes)
               AND token NOT IN (SELECT token FROM pending_links)",
            [],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        storage::{Store, TEST_DB_KEY},
        transport::bucket::links::LinkFolder,
    };

    #[test]
    fn a_codes_place_is_in_use_until_the_code_ends() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), TEST_DB_KEY).unwrap();
        let device = iroh::SecretKey::from_bytes(&[1; 32]).public();
        let (shown, folder) = ([1; 16], LinkFolder::new_of(&device));
        store.note_shown_link_code(&shown, 100).unwrap();
        store.put_link_folder(&shown, &folder).unwrap();

        assert_eq!(store.link_folder(&shown).unwrap(), Some(folder.clone()));
        assert_eq!(store.link_folder(&[2; 16]).unwrap(), None);
        assert_eq!(store.link_folders_in_use().unwrap(), [folder]);

        store.forget_shown_link_code(&shown).unwrap();
        assert!(store.link_folders_in_use().unwrap().is_empty());
        assert_eq!(store.link_folder(&shown).unwrap(), None);
    }
}
