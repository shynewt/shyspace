//! Consistent copies of the encrypted databases, for the admin's recovery
//! snapshot. Copies keep the source's encryption.

use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::backup::Backup;

use super::{CATCHING_UP_META, open_encrypted, private::PRIVATE_STATE_TABLES, rebuild::SHARED_VIEW_TABLES};

/// The op log and how far we've read the bucket: a restore reads them again.
const OP_LOG_TABLES: &[&str] = &[
    "ops",
    "pending_ops",
    "forks",
    "fork_proofs_checked",
    "fork_proof_failures",
    "fork_proof_copies",
    "hybrid_numbers",
    "dropped_slots",
];

/// This device's own state (read positions, alert levels and saved
/// alerts, follows, drafts, Later), which a new device starts without. The sidebar's sections and
/// which channel sits in each are kept together, so they come back as one.
const PERSONAL_TABLES: &[&str] = &[
    "read_markers",
    "channel_notify",
    "thread_follows",
    "drafts",
    "later",
    "page_mentions",
    "pending_alerts",
    "shown_alerts",
    "notice_registration",
    "notice_seen",
    "pending_links",
    "shown_link_codes",
    "link_folders",
    "device_platforms",
    "device_notices",
    "rekeyed_for",
];

/// Everything a snapshot leaves out: what replaying the bucket gives back
/// (the op log, the views, private channel state), queued file removals,
/// which a rebuild starts without too, and this device's personal state.
fn tables_left_out() -> impl Iterator<Item = &'static str> {
    OP_LOG_TABLES
        .iter()
        .chain(SHARED_VIEW_TABLES)
        .chain(PRIVATE_STATE_TABLES)
        .chain(PERSONAL_TABLES)
        .chain(&["blob_removals"])
        .copied()
}

/// Copies the database at `source` to `destination`, both under `key`.
pub fn snapshot_database(source: &Path, key: &str, destination: &Path) -> Result<()> {
    let from = open_encrypted(source, key)?;
    let mut to = open_encrypted(destination, key)?;
    Backup::new(&from, &mut to)?
        .run_to_completion(256, std::time::Duration::ZERO, None)
        .with_context(|| format!("copying {}", source.display()))
}

/// Like [`snapshot_database`] for the main store, minus everything the bucket
/// can give back.
pub fn snapshot_store_without_content(source: &Path, key: &str, destination: &Path) -> Result<()> {
    snapshot_database(source, key, destination)?;
    let copy = open_encrypted(destination, key)?;
    for table in tables_left_out() {
        copy.execute(&format!("DELETE FROM {table}"), [])?;
    }
    // A device-only secret stays on its device; a device restored from this
    // makes and announces its own.
    copy.execute(
        "DELETE FROM sealing_secrets WHERE kind = ?",
        [super::sealing::SecretKind::Device.as_str()],
    )?;
    // Without its op log, a restored store must read its own back first.
    copy.execute(
        "INSERT INTO meta (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        rusqlite::params![CATCHING_UP_META, [1u8].as_slice()],
    )?;
    copy.execute_batch("VACUUM")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        private::crypto::new_sealing_key_pair,
        storage::{SecretKind, Store, TEST_DB_KEY},
    };

    /// What a snapshot keeps: the keys, the membership and its history,
    /// invites and their pending welcomes, what the admin acted on among
    /// device changes and still owes for them, settings, and the admin's
    /// sidebar.
    const TABLES_KEPT: &[&str] = &[
        "commits",
        "deliveries",
        "device_changes_acted",
        "devices",
        "epoch_keys",
        "epoch_members",
        "frozen_authors",
        "invites",
        "join_keys",
        "link_deliveries",
        "member_signing_keys",
        "members",
        "meta",
        "pending_outcomes",
        "sealing_secrets",
        "sidebar_placement",
        "sidebar_sections",
    ];

    /// FTS5 keeps the search index in tables of its own.
    const SEARCH_INDEX_PARTS: &[&str] = &[
        "search_config",
        "search_content",
        "search_data",
        "search_docsize",
        "search_idx",
    ];

    #[test]
    fn a_snapshot_keeps_person_secrets_and_leaves_device_only_ones_out() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("db");
        let store = Store::open(&source, TEST_DB_KEY).unwrap();
        let person = new_sealing_key_pair().unwrap();
        let device = new_sealing_key_pair().unwrap();
        store.put_sealing_secret(&person, SecretKind::Person).unwrap();
        store.put_sealing_secret(&device, SecretKind::Device).unwrap();

        let copy = dir.path().join("copy");
        snapshot_store_without_content(&source, TEST_DB_KEY, &copy).unwrap();

        let restored = Store::open(&copy, TEST_DB_KEY).unwrap();
        assert!(restored.has_sealing_secret(&person.public).unwrap());
        assert!(!restored.has_sealing_secret(&device.public).unwrap());
    }

    #[test]
    fn every_table_is_kept_or_left_out_of_snapshots_and_every_listed_one_exists() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db"), TEST_DB_KEY).unwrap();
        let left_out: Vec<&str> = tables_left_out().collect();
        let mut unsorted = Vec::new();
        for table in store.table_names() {
            let places = usize::from(left_out.contains(&table.as_str()))
                + usize::from(TABLES_KEPT.contains(&table.as_str()))
                + usize::from(SEARCH_INDEX_PARTS.contains(&table.as_str()));
            if places != 1 {
                unsorted.push(table);
            }
        }
        assert!(unsorted.is_empty(), "in no list, or in two: {unsorted:?}");
        let tables = store.table_names();
        let missing: Vec<&str> = left_out
            .iter()
            .chain(TABLES_KEPT)
            .filter(|listed| !tables.iter().any(|table| table == *listed))
            .copied()
            .collect();
        assert!(missing.is_empty(), "listed but not tables: {missing:?}");
    }
}
