//! The database schema, as a list of migrations run on a new store: its
//! `user_version` is how many it had, and `meta` keeps a fingerprint of
//! them all. Any migration may be edited outright: a store made under
//! another schema, older, edited or from a build that never shipped, is
//! refused (update, or remove it from this device and set it up again)
//! rather than upgraded. One from a newer app is refused too ("update
//! shyspace"): everyone moves to new versions together. So is one whose
//! views a newer app built under newer view rules, which change without a
//! migration. A store whose log is in another op format is refused first,
//! saying which way its version lies. Migrations run in one transaction,
//! so they can't use `VACUUM` or `PRAGMA foreign_keys`.

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension};

use crate::crypto::OP_FORMAT;

/// Every migration in order; the first is the schema as of v0.1.0.
const MIGRATIONS: &[&str] = &[
    FIRST_SCHEMA,
    WORKSPACE_LOOK,
    PAGE_MENTIONS,
    DEVICES,
    DEVICE_CHANGES,
    DEVICE_ACTIONS,
    PENDING_LINKS,
    PENDING_LINK_HANDOVERS,
    PRIVATE_DEVICE_CUTS,
    PERSON_SECRETS,
    PERSON_KEYS,
    PENDING_ALERTS,
    NOTICE_REGISTRATION,
    FILES_IN_MESSAGE_ORDER,
];

/// Each message's files in log order, so a reader ranks only that
/// message's first few. Files outside a message stay out, so a page's are
/// found by `files_by_place`.
const FILES_IN_MESSAGE_ORDER: &str = r#"
DROP INDEX files_by_message;
CREATE INDEX files_by_message ON files (message, seq, id) WHERE message IS NOT NULL;
"#;

/// Which secrets are a person's and which a device's own; each device's
/// device-only key; the sealing keys that once counted as each person's; and
/// which of a person's secrets each sibling was handed, by which op. The
/// last three are views, refilled by the rebuild the raised view rules bring.
const PERSON_SECRETS: &str = r#"
ALTER TABLE sealing_secrets ADD COLUMN kind TEXT NOT NULL DEFAULT 'person';
CREATE TABLE device_keys (device BLOB PRIMARY KEY, public BLOB NOT NULL, lamport INTEGER NOT NULL);
CREATE TABLE person_publics (person BLOB NOT NULL, public BLOB NOT NULL, PRIMARY KEY (person, public));
CREATE TABLE secrets_given (
    receiver BLOB NOT NULL, key BLOB NOT NULL, origin_author BLOB NOT NULL, origin_seq INTEGER NOT NULL,
    PRIMARY KEY (receiver, key, origin_author, origin_seq));
"#;

/// The person keys written after a device removal, a view; and this
/// device's own record of the person keys it granted a channel's or DM's
/// newest key to, which survives rebuilds.
const PERSON_KEYS: &str = r#"
CREATE TABLE person_keys (
    person BLOB NOT NULL, public BLOB NOT NULL, author BLOB NOT NULL, seq INTEGER NOT NULL,
    epoch INTEGER NOT NULL, PRIMARY KEY (author, seq));
CREATE TABLE rekeyed_for (channel TEXT NOT NULL, public BLOB NOT NULL, PRIMARY KEY (channel, public));
"#;

/// The epoch of the op that took each position, and made each ownership,
/// add and closure, so
/// device rules read it from the row, even while that op applies; the
/// device that manages the channel under each ownership; and where
/// each of a person's other devices starts or ends in a membership,
/// and where each of the owner's devices starts or ends its ownership
/// (`kind` 0 or 1). Private state, refilled by the rebuild the
/// raised view rules bring.
const PRIVATE_DEVICE_CUTS: &str = r#"
ALTER TABLE private_positions ADD COLUMN epoch INTEGER;
ALTER TABLE private_owners ADD COLUMN epoch INTEGER;
ALTER TABLE private_owners ADD COLUMN managing BLOB;
ALTER TABLE private_adds ADD COLUMN epoch INTEGER;
ALTER TABLE private_closures ADD COLUMN epoch INTEGER;
CREATE TABLE private_add_cuts (
    channel TEXT NOT NULL, origin_author BLOB NOT NULL, origin_seq INTEGER NOT NULL,
    member BLOB NOT NULL, device BLOB NOT NULL, seq INTEGER NOT NULL,
    PRIMARY KEY (origin_author, origin_seq, member, device));
CREATE INDEX private_add_cuts_by_device ON private_add_cuts (channel, device);
CREATE TABLE private_closure_cuts (
    channel TEXT NOT NULL, origin_author BLOB NOT NULL, origin_seq INTEGER NOT NULL,
    device BLOB NOT NULL, seq INTEGER NOT NULL,
    PRIMARY KEY (origin_author, origin_seq, device));
CREATE TABLE private_owner_cuts (
    channel TEXT NOT NULL, from_position INTEGER NOT NULL, device BLOB NOT NULL, kind INTEGER NOT NULL,
    seq INTEGER NOT NULL, origin_author BLOB NOT NULL, origin_seq INTEGER NOT NULL,
    PRIMARY KEY (channel, from_position, device, kind));
"#;

/// The hand-over a confirmed link first put up, so the one put back is the
/// same, never one sealed again later with newer keys.
const PENDING_LINK_HANDOVERS: &str = r#"
ALTER TABLE pending_links ADD COLUMN handover BLOB;
"#;

/// The workspace's icon and default look, set by the admin.
const WORKSPACE_LOOK: &str = r#"
CREATE TABLE workspace_icon (id INTEGER PRIMARY KEY CHECK (id = 1), blob BLOB, lamport INTEGER NOT NULL);
CREATE TABLE workspace_look (id INTEGER PRIMARY KEY CHECK (id = 1), look BLOB NOT NULL, lamport INTEGER NOT NULL);
"#;

/// This device's registration for notices by push in this workspace; this
/// device only. The endpoint and push keys come from the push service once
/// it confirms. The previous notice key still opens notices in flight until
/// `previous_until_ms`. A notice key rotates when the week, shifted by
/// `rotation_offset_ms`, turns.
const NOTICE_REGISTRATION: &str = r#"
CREATE TABLE notice_registration (
    id INTEGER PRIMARY KEY CHECK (id = 1), vapid_secret BLOB NOT NULL,
    notice_secret BLOB NOT NULL, notice_public BLOB NOT NULL, notice_made_ms INTEGER NOT NULL,
    previous_secret BLOB, previous_public BLOB, previous_until_ms INTEGER,
    endpoint TEXT, push_key BLOB, push_auth BLOB, rotation_offset_ms INTEGER NOT NULL);
"#;

/// Alerts this device earned and its app hasn't confirmed yet; this device
/// only. `kind` is 0 for a message (`item` its id, `conversation` its
/// channel) and 1 for a page mention (`item` and `conversation` the page).
/// `author` is the person; times are this device's clock, `written_ms` the
/// author's, never later than `received_ms`.
const PENDING_ALERTS: &str = r#"
CREATE TABLE pending_alerts (
    id INTEGER PRIMARY KEY AUTOINCREMENT, kind INTEGER NOT NULL, conversation TEXT NOT NULL,
    item TEXT NOT NULL, author BLOB NOT NULL, received_ms INTEGER NOT NULL, written_ms INTEGER NOT NULL,
    UNIQUE (kind, item, author));
CREATE INDEX pending_alerts_by_conversation ON pending_alerts (kind, conversation, received_ms);
CREATE INDEX pending_alerts_by_author ON pending_alerts (author, received_ms);
CREATE INDEX pending_alerts_by_time ON pending_alerts (received_ms);
"#;

/// Unread mentions of you in pages, one per page and author; this device only.
const PAGE_MENTIONS: &str = r#"
CREATE TABLE page_mentions (
    page TEXT NOT NULL, author BLOB NOT NULL, position BLOB NOT NULL, preview TEXT NOT NULL,
    mentioned_ms INTEGER NOT NULL,
    PRIMARY KEY (page, author));
"#;

/// Devices linked to a person, and what the views will need to tell a
/// person's devices apart. `frozen_epoch` is the epoch of the commit that
/// froze the log.
const DEVICES: &str = r#"
CREATE TABLE devices (
    device BLOB PRIMARY KEY, person BLOB NOT NULL, voucher BLOB NOT NULL,
    certificate BLOB NOT NULL, added_epoch INTEGER NOT NULL,
    from_grant INTEGER NOT NULL, added_ms INTEGER NOT NULL);
CREATE INDEX devices_by_person ON devices (person);
ALTER TABLE message_edits ADD COLUMN device BLOB;
ALTER TABLE file_names ADD COLUMN device BLOB;
ALTER TABLE frozen_authors ADD COLUMN frozen_epoch INTEGER;
"#;

/// Device changes every member judged and kept, a view rebuilt from ops.
const DEVICE_CHANGES: &str = r#"
CREATE TABLE device_changes (
    author BLOB NOT NULL, seq INTEGER NOT NULL, epoch INTEGER NOT NULL, person BLOB NOT NULL,
    change BLOB NOT NULL, shown_ms INTEGER NOT NULL,
    PRIMARY KEY (author, seq));
CREATE INDEX device_changes_by_person ON device_changes (person);
"#;

/// The admin's record of acting on device changes, and what each still
/// owes; not views, so the recovery snapshot keeps them.
const DEVICE_ACTIONS: &str = r#"
CREATE TABLE device_changes_acted (
    author BLOB NOT NULL, seq INTEGER NOT NULL, acted TEXT NOT NULL, acted_ms INTEGER NOT NULL,
    PRIMARY KEY (author, seq));
CREATE TABLE link_deliveries (
    device BLOB PRIMARY KEY, token BLOB NOT NULL, welcome BLOB NOT NULL, map_digest BLOB NOT NULL,
    epoch INTEGER NOT NULL, devices_before BLOB NOT NULL, sealed_grant BLOB, until_ms INTEGER NOT NULL);
CREATE TABLE pending_outcomes (
    token BLOB NOT NULL, device BLOB NOT NULL, outcome BLOB NOT NULL, until_ms INTEGER NOT NULL,
    PRIMARY KEY (token, device));
"#;

/// Links this device confirmed and vouched for, until they are acted on;
/// and the codes it showed, until their slots in the bucket are cleared.
const PENDING_LINKS: &str = r#"
CREATE TABLE pending_links (
    token BLOB PRIMARY KEY, code BLOB NOT NULL, request BLOB NOT NULL, certificate BLOB NOT NULL,
    answer_until_ms INTEGER NOT NULL, handed_over INTEGER NOT NULL, refused INTEGER NOT NULL,
    slots_deleted INTEGER NOT NULL, until_ms INTEGER NOT NULL);
CREATE TABLE shown_link_codes (token BLOB PRIMARY KEY, answer_until_ms INTEGER NOT NULL);
CREATE TABLE device_platforms (device BLOB PRIMARY KEY, platform BLOB NOT NULL);
CREATE TABLE device_notices (
    device BLOB NOT NULL, kind INTEGER NOT NULL, at_ms INTEGER NOT NULL, seen INTEGER NOT NULL,
    PRIMARY KEY (device, kind));
"#;

const FIRST_SCHEMA: &str = r#"
CREATE TABLE meta (key TEXT PRIMARY KEY, value BLOB NOT NULL);
CREATE TABLE epoch_keys (epoch INTEGER PRIMARY KEY, key BLOB NOT NULL, history_fold BLOB NOT NULL);
CREATE TABLE epoch_members (epoch INTEGER NOT NULL, member BLOB NOT NULL, PRIMARY KEY (epoch, member));
CREATE INDEX epoch_members_by_member ON epoch_members (member, epoch);
CREATE TABLE members (member BLOB PRIMARY KEY, active INTEGER NOT NULL);
CREATE TABLE member_signing_keys (
    member BLOB NOT NULL, scheme INTEGER NOT NULL, key_hash BLOB NOT NULL, PRIMARY KEY (member, scheme));
CREATE TABLE commits (from_epoch INTEGER PRIMARY KEY, signed BLOB NOT NULL);
CREATE TABLE ops (
    author BLOB NOT NULL, seq INTEGER NOT NULL, epoch INTEGER NOT NULL,
    envelope BLOB NOT NULL, pushed INTEGER NOT NULL, hybrid_number INTEGER,
    rival BLOB, rival_number INTEGER,
    PRIMARY KEY (author, seq));
CREATE INDEX ops_by_hybrid_number ON ops (author, hybrid_number) WHERE hybrid_number IS NOT NULL;
CREATE INDEX ops_by_rival_number ON ops (author, rival_number) WHERE rival_number IS NOT NULL;
CREATE TABLE pending_ops (
    hash BLOB PRIMARY KEY, author BLOB NOT NULL, seq INTEGER NOT NULL, epoch INTEGER NOT NULL,
    format INTEGER NOT NULL, envelope BLOB NOT NULL);
CREATE TABLE profiles (
    member BLOB PRIMARY KEY, name TEXT NOT NULL, is_bot INTEGER NOT NULL, lamport INTEGER NOT NULL);
CREATE TABLE channels (
    id TEXT PRIMARY KEY, name TEXT NOT NULL, created_ms INTEGER NOT NULL,
    lamport INTEGER NOT NULL, author BLOB NOT NULL);
CREATE TABLE messages (
    id TEXT PRIMARY KEY, channel TEXT NOT NULL, author BLOB NOT NULL, text TEXT NOT NULL,
    reply_to TEXT, lamport INTEGER NOT NULL, created_ms INTEGER NOT NULL, seq INTEGER);
CREATE INDEX messages_by_channel ON messages (channel, lamport, author);
CREATE TABLE reactions (
    message TEXT NOT NULL, author BLOB NOT NULL, emoji TEXT NOT NULL,
    active INTEGER NOT NULL, lamport INTEGER NOT NULL, PRIMARY KEY (message, author, emoji));
CREATE TABLE pages (
    id TEXT PRIMARY KEY, parent TEXT, title TEXT NOT NULL DEFAULT '',
    title_lamport INTEGER NOT NULL DEFAULT 0, title_author BLOB,
    created_ms INTEGER, create_lamport INTEGER, create_author BLOB,
    updated_ms INTEGER NOT NULL DEFAULT 0, doc BLOB);
CREATE VIRTUAL TABLE search USING fts5(
    kind UNINDEXED, ref UNINDEXED, title, body, tokenize = 'unicode61 remove_diacritics 2');
CREATE TABLE frozen_authors (member BLOB PRIMARY KEY, last_seq INTEGER NOT NULL, hybrid_count INTEGER NOT NULL);
CREATE TABLE invites (
    token TEXT PRIMARY KEY, label TEXT NOT NULL, created_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL,
    state TEXT NOT NULL, joiner BLOB, joiner_signer BLOB, joiner_name TEXT, joiner_is_bot INTEGER, request BLOB);
CREATE TABLE deliveries (joiner BLOB PRIMARY KEY, token TEXT NOT NULL, payload BLOB NOT NULL);
CREATE TABLE message_edits (message TEXT PRIMARY KEY, text TEXT NOT NULL, lamport INTEGER NOT NULL);
CREATE TABLE channel_names (
    channel TEXT PRIMARY KEY, name TEXT NOT NULL, lamport INTEGER NOT NULL, author BLOB NOT NULL);
CREATE TABLE deleted (id TEXT PRIMARY KEY, deleter BLOB);
CREATE TABLE read_markers (channel TEXT PRIMARY KEY, lamport INTEGER NOT NULL, author BLOB NOT NULL);
CREATE TABLE channel_notify (channel TEXT PRIMARY KEY, level TEXT NOT NULL);
CREATE TABLE thread_follows (root TEXT PRIMARY KEY, is_following INTEGER NOT NULL);
CREATE TABLE drafts (target TEXT PRIMARY KEY, text TEXT NOT NULL, updated_ms INTEGER NOT NULL);
CREATE TABLE later (
    item TEXT PRIMARY KEY, saved_ms INTEGER NOT NULL, remind_ms INTEGER,
    is_reminded INTEGER NOT NULL DEFAULT 0, is_done INTEGER NOT NULL DEFAULT 0);
CREATE TABLE sidebar_sections (
    id TEXT PRIMARY KEY, name TEXT NOT NULL, position INTEGER NOT NULL,
    sort TEXT NOT NULL DEFAULT 'name', is_collapsed INTEGER NOT NULL DEFAULT 0);
CREATE TABLE sidebar_placement (channel TEXT PRIMARY KEY, section TEXT NOT NULL);
CREATE TABLE member_status (
    member BLOB PRIMARY KEY, emoji TEXT NOT NULL, text TEXT NOT NULL, until_ms INTEGER,
    alerts INTEGER NOT NULL, lamport INTEGER NOT NULL);
CREATE TABLE sealing_secrets (public BLOB PRIMARY KEY, secret BLOB NOT NULL, created_ms INTEGER NOT NULL);
CREATE TABLE sealing_keys (member BLOB PRIMARY KEY, public BLOB NOT NULL, lamport INTEGER NOT NULL);
CREATE TABLE private_channels (
    id TEXT PRIMARY KEY, kind TEXT NOT NULL, origin_author BLOB NOT NULL, origin_seq INTEGER NOT NULL);
CREATE TABLE private_generations (
    channel TEXT NOT NULL, generation INTEGER NOT NULL, commitment BLOB NOT NULL,
    origin_author BLOB NOT NULL, origin_seq INTEGER NOT NULL, PRIMARY KEY (channel, generation));
CREATE TABLE private_keys (
    channel TEXT NOT NULL, generation INTEGER NOT NULL, key BLOB NOT NULL,
    origin_author BLOB NOT NULL, origin_seq INTEGER NOT NULL, PRIMARY KEY (channel, generation, key));
CREATE TABLE private_adds (
    channel TEXT NOT NULL, member BLOB NOT NULL, after_seq INTEGER NOT NULL, from_generation INTEGER NOT NULL,
    origin_author BLOB NOT NULL, origin_seq INTEGER NOT NULL, PRIMARY KEY (origin_author, origin_seq, member));
CREATE INDEX private_adds_by_member ON private_adds (channel, member);
CREATE TABLE dm_members (channel TEXT NOT NULL, member BLOB NOT NULL, PRIMARY KEY (channel, member));
CREATE TABLE sealed_pending (
    author BLOB NOT NULL, seq INTEGER NOT NULL, hint BLOB NOT NULL, channel TEXT, PRIMARY KEY (author, seq));
CREATE TABLE private_applied (
    channel TEXT NOT NULL, author BLOB NOT NULL, seq INTEGER NOT NULL, generation INTEGER, PRIMARY KEY (author, seq));
CREATE INDEX private_applied_by_channel ON private_applied (channel, author, seq);
CREATE TABLE private_owners (
    channel TEXT NOT NULL, from_position INTEGER NOT NULL, owner BLOB NOT NULL,
    origin_author BLOB NOT NULL, origin_seq INTEGER NOT NULL, PRIMARY KEY (channel, from_position));
CREATE TABLE private_positions (
    channel TEXT NOT NULL, position INTEGER NOT NULL,
    origin_author BLOB NOT NULL, origin_seq INTEGER NOT NULL, PRIMARY KEY (channel, position));
CREATE TABLE private_closures (
    channel TEXT NOT NULL, member BLOB NOT NULL, at_seq INTEGER NOT NULL, before_generation INTEGER NOT NULL,
    is_leave INTEGER NOT NULL, origin_author BLOB NOT NULL, origin_seq INTEGER NOT NULL,
    PRIMARY KEY (origin_author, origin_seq));
CREATE INDEX private_closures_by_member ON private_closures (channel, member);
CREATE TABLE forks (
    author BLOB NOT NULL, seq INTEGER NOT NULL, kind TEXT NOT NULL, proof BLOB NOT NULL,
    name_hash TEXT NOT NULL, other_order_name_hash TEXT NOT NULL,
    PRIMARY KEY (author, seq, kind));
CREATE TABLE hybrid_numbers (
    author BLOB NOT NULL, number INTEGER NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY (author, number));
CREATE TABLE dropped_slots (author BLOB NOT NULL, seq INTEGER NOT NULL, PRIMARY KEY (author, seq));
CREATE TABLE fork_proofs_checked (
    path TEXT PRIMARY KEY, waiting_for_epoch INTEGER, newer_proof_format INTEGER, newer_op_format INTEGER);
CREATE TABLE fork_proof_failures (path TEXT PRIMARY KEY, failures INTEGER NOT NULL, retry_after_ms INTEGER NOT NULL);
CREATE TABLE fork_proof_copies (
    author BLOB NOT NULL, seq INTEGER NOT NULL, kind TEXT NOT NULL, path TEXT NOT NULL, version TEXT,
    PRIMARY KEY (author, seq, kind));
CREATE TABLE profile_details (
    member BLOB PRIMARY KEY, title TEXT NOT NULL, pronouns TEXT NOT NULL, bio TEXT NOT NULL,
    email TEXT NOT NULL, phone TEXT NOT NULL, website TEXT NOT NULL, location TEXT NOT NULL,
    time_zone TEXT NOT NULL, work_days INTEGER, work_start INTEGER, work_end INTEGER,
    lamport INTEGER NOT NULL);
CREATE TABLE files (
    id TEXT PRIMARY KEY, place TEXT NOT NULL, message TEXT, author BLOB NOT NULL, name TEXT NOT NULL,
    media_type TEXT NOT NULL, size INTEGER NOT NULL, blob BLOB NOT NULL, created_ms INTEGER NOT NULL,
    seq INTEGER NOT NULL);
CREATE INDEX files_by_place ON files (place, created_ms);
CREATE INDEX files_by_message ON files (message);
CREATE TABLE profile_pictures (member BLOB PRIMARY KEY, blob BLOB, lamport INTEGER NOT NULL);
CREATE TABLE blob_removals (
    author BLOB NOT NULL, blob_id TEXT NOT NULL, requested_by BLOB NOT NULL,
    PRIMARY KEY (author, blob_id, requested_by));
CREATE TABLE file_names (file TEXT PRIMARY KEY, name TEXT NOT NULL, lamport INTEGER NOT NULL);
CREATE TABLE search_rows (
    kind TEXT NOT NULL, ref TEXT NOT NULL, search_rowid INTEGER NOT NULL,
    PRIMARY KEY (kind, ref)) WITHOUT ROWID;
CREATE INDEX messages_by_reply_to ON messages (reply_to, channel);
-- The built-in section every channel starts in.
INSERT INTO sidebar_sections (id, name, position) VALUES ('channels', 'Channels', 0);
"#;

/// Raised when the rules for showing ops change (what a view holds, not
/// its tables), or a new kind of op is added: a store whose views were built
/// under other rules has them rebuilt from its log on opening, which also
/// applies ops of new kinds that an older version kept as unreadable. Rules
/// 2 add the workspace icon and look; rules 3 let any device of a person
/// edit their content, with equal clocks settled by device key; rules 4 add
/// device changes.
pub(crate) const VIEW_RULES: u8 = 10;
pub(crate) const VIEW_RULES_META: &str = "view_rules";
/// The op format the store's log is in, as a little-endian `u32`, recorded
/// when the store is made. A store in any other format is refused, never
/// converted: its log holds ops this version doesn't read.
pub(crate) const OP_FORMAT_META: &str = "op_format";
const NEWER_VERSION: &str =
    "This workspace was opened by a newer version of shyspace. Update shyspace to open it.";
const OLDER_VERSION: &str = "This workspace was made by an older version of shyspace, which this version can't open. Remove it from this device and set it up again.";
const OTHER_SCHEMA: &str = "This workspace was made by a different version of shyspace. Update shyspace; if it still won't open, remove it from this device and set it up again.";
const SCHEMA_META: &str = "schema";

/// Why a store from another version of shyspace is refused, so the app can
/// offer only what helps. Its message says the same in words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreVersionRefusal {
    /// Made by an older version: only removing it from this device helps.
    Older,
    /// Opened by a newer version: updating shyspace opens it.
    Newer,
    /// Made by a build with another schema: updating may open it; if not,
    /// removing it from this device.
    Different,
}

impl StoreVersionRefusal {
    /// The refusal that made opening fail, if one did, under any context.
    pub fn of(error: &anyhow::Error) -> Option<Self> {
        error
            .chain()
            .find_map(|cause| cause.downcast_ref::<Self>())
            .copied()
    }
}

impl std::fmt::Display for StoreVersionRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Older => OLDER_VERSION,
            Self::Newer => NEWER_VERSION,
            Self::Different => OTHER_SCHEMA,
        })
    }
}

impl std::error::Error for StoreVersionRefusal {}

/// Above this, a `user_version` is no migration count but the fingerprint
/// of a build that never shipped.
const LARGEST_COUNT: i32 = 1_000;

/// Sets up a new store, or brings an existing one up to date.
pub(super) fn create_or_migrate(db: &mut Connection) -> Result<()> {
    migrate(db, MIGRATIONS)?;
    refuse_newer_rules(db)
}

/// View rules change without a migration, so a newer version leaves them
/// in `meta` for an older one to refuse.
fn refuse_newer_rules(db: &Connection) -> Result<()> {
    if let Some(rules) = stored(db, VIEW_RULES_META)? {
        let [rules] = rules.as_slice() else {
            anyhow::bail!("the stored view rules are damaged");
        };
        ensure!(*rules <= VIEW_RULES, StoreVersionRefusal::Newer);
    }
    Ok(())
}

/// Checked before the schema, so a store from another version is refused
/// saying which way that version lies. Every store a released version made
/// records its op format; one without is from before that.
fn refuse_another_op_format(db: &Connection) -> Result<()> {
    let format = stored_op_format(db)?.unwrap_or(0);
    ensure!(format <= OP_FORMAT, StoreVersionRefusal::Newer);
    ensure!(format == OP_FORMAT, StoreVersionRefusal::Older);
    Ok(())
}

fn stored_op_format(db: &Connection) -> Result<Option<u32>> {
    stored(db, OP_FORMAT_META)?
        .map(|bytes| {
            let bytes: [u8; 4] = bytes
                .try_into()
                .map_err(|_| anyhow::anyhow!("the stored op format is damaged"))?;
            Ok(u32::from_le_bytes(bytes))
        })
        .transpose()
}

fn stored(db: &Connection, key: &str) -> Result<Option<Vec<u8>>> {
    Ok(db
        .query_row("SELECT value FROM meta WHERE key = ?", [key], |row| row.get(0))
        .optional()?)
}

fn migrate(db: &mut Connection, migrations: &[&str]) -> Result<()> {
    let applied: i32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let known = i32::try_from(migrations.len())?;
    ensure!(
        (0..=LARGEST_COUNT).contains(&applied),
        StoreVersionRefusal::Different
    );
    let tables: i64 = db.query_row("SELECT COUNT(*) FROM sqlite_master", [], |row| row.get(0))?;
    ensure!(
        applied > 0 || tables == 0,
        "this database isn't a shyspace workspace, or is damaged"
    );
    if applied > 0 {
        refuse_another_op_format(db)?;
        ensure!(applied <= known, StoreVersionRefusal::Newer);
        let fingerprint = schema_fingerprint(migrations);
        let is_same_schema = stored(db, SCHEMA_META)?.as_deref() == Some(fingerprint.as_slice());
        ensure!(is_same_schema, StoreVersionRefusal::Different);
        return Ok(());
    }
    let transaction = db.transaction()?;
    for (index, migration) in migrations.iter().enumerate() {
        transaction
            .execute_batch(migration)
            .with_context(|| format!("creating the database (step {})", index + 1))?;
    }
    transaction.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2), (?3, ?4), (?5, ?6)",
        rusqlite::params![
            VIEW_RULES_META,
            [VIEW_RULES].as_slice(),
            SCHEMA_META,
            schema_fingerprint(migrations).as_slice(),
            OP_FORMAT_META,
            OP_FORMAT.to_le_bytes().as_slice()
        ],
    )?;
    transaction.pragma_update(None, "user_version", known)?;
    transaction.commit()?;
    Ok(())
}

fn schema_fingerprint(migrations: &[&str]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    for migration in migrations {
        hasher.update(&(migration.len() as u64).to_le_bytes());
        hasher.update(migration.as_bytes());
    }
    *hasher.finalize().as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(db: &Connection) -> i32 {
        db.pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn a_new_store_gets_the_schema_once() {
        let mut db = Connection::open_in_memory().unwrap();
        create_or_migrate(&mut db).unwrap();
        create_or_migrate(&mut db).unwrap();
        let tables: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(tables > 40, "{tables} tables");
        assert_eq!(version(&db), i32::try_from(MIGRATIONS.len()).unwrap());
    }

    #[test]
    fn a_store_made_under_another_schema_is_refused_clearly() {
        let older = &MIGRATIONS[..MIGRATIONS.len() - 1];
        let mut edited = MIGRATIONS.to_vec();
        let last = edited.len() - 1;
        let edited_last = format!("{}\nCREATE TABLE added (id TEXT PRIMARY KEY);", edited[last]);
        edited[last] = &edited_last;
        for (case, schema) in [("older", older), ("edited", edited.as_slice())] {
            let mut db = Connection::open_in_memory().unwrap();
            migrate(&mut db, schema).unwrap();
            let made_with = version(&db);

            let error = create_or_migrate(&mut db).unwrap_err();

            assert!(error.to_string().contains("set it up again"), "{case}: {error}");
            assert_eq!(
                StoreVersionRefusal::of(&error),
                Some(StoreVersionRefusal::Different),
                "{case}"
            );
            assert_eq!(version(&db), made_with, "{case}: left as it was");
        }
    }

    #[test]
    fn a_store_without_a_schema_fingerprint_is_refused_clearly() {
        let mut db = Connection::open_in_memory().unwrap();
        create_or_migrate(&mut db).unwrap();
        db.execute("DELETE FROM meta WHERE key = ?", [SCHEMA_META])
            .unwrap();

        let error = create_or_migrate(&mut db).unwrap_err();

        assert!(error.to_string().contains("set it up again"), "{error}");
        assert_eq!(
            StoreVersionRefusal::of(&error),
            Some(StoreVersionRefusal::Different)
        );
    }

    #[test]
    fn a_store_from_a_newer_app_is_refused_clearly() {
        let mut db = Connection::open_in_memory().unwrap();
        let mut newer = MIGRATIONS.to_vec();
        newer.push("CREATE TABLE added (id TEXT PRIMARY KEY);");
        migrate(&mut db, &newer).unwrap();

        let error = create_or_migrate(&mut db).unwrap_err();

        assert!(error.to_string().contains("Update shyspace"), "{error}");
        assert_eq!(StoreVersionRefusal::of(&error), Some(StoreVersionRefusal::Newer));
        assert_eq!(
            version(&db),
            i32::try_from(newer.len()).unwrap(),
            "left as it was"
        );
    }

    fn meta(db: &Connection, key: &str) -> Option<Vec<u8>> {
        db.query_row("SELECT value FROM meta WHERE key = ?", [key], |row| row.get(0))
            .ok()
    }

    fn set_meta(db: &Connection, key: &str, value: &[u8]) {
        db.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = ?2",
            rusqlite::params![key, value],
        )
        .unwrap();
    }

    /// Newer view rules or op formats come without a migration, so the
    /// store records them and an older app refuses rather than rebuilding
    /// its views from ops it can't read.
    #[test]
    fn a_store_with_newer_views_or_ops_is_refused_clearly() {
        let newer_rules = [VIEW_RULES + 1];
        let newer_format = (OP_FORMAT + 1).to_le_bytes();
        for (key, value) in [
            (VIEW_RULES_META, newer_rules.as_slice()),
            (OP_FORMAT_META, newer_format.as_slice()),
        ] {
            let mut db = Connection::open_in_memory().unwrap();
            create_or_migrate(&mut db).unwrap();
            set_meta(&db, key, value);

            let error = create_or_migrate(&mut db).unwrap_err();

            assert!(error.to_string().contains("Update shyspace"), "{key}: {error}");
            assert_eq!(
                StoreVersionRefusal::of(&error),
                Some(StoreVersionRefusal::Newer),
                "{key}"
            );
            assert_eq!(meta(&db, key).as_deref(), Some(value), "left as it was");
        }
    }

    #[test]
    fn damaged_view_rules_or_op_format_are_refused() {
        for key in [VIEW_RULES_META, OP_FORMAT_META] {
            let mut db = Connection::open_in_memory().unwrap();
            create_or_migrate(&mut db).unwrap();
            set_meta(&db, key, &[1, 2, 3]);

            let error = create_or_migrate(&mut db).unwrap_err();

            assert!(error.to_string().contains("damaged"), "{key}: {error}");
            assert_eq!(StoreVersionRefusal::of(&error), None, "{key}");
        }
    }

    #[test]
    fn a_new_store_records_its_op_format() {
        let mut db = Connection::open_in_memory().unwrap();
        create_or_migrate(&mut db).unwrap();

        assert_eq!(meta(&db, OP_FORMAT_META), Some(OP_FORMAT.to_le_bytes().to_vec()));
    }

    /// Its log holds ops in a format this version doesn't read, so it is
    /// refused as older, whatever its schema, and never converted.
    #[test]
    fn a_store_from_an_older_version_is_refused_and_left_as_it_was() {
        let older_format = (OP_FORMAT - 1).to_le_bytes();
        let mut more_migrations = MIGRATIONS.to_vec();
        more_migrations.push("CREATE TABLE added (id TEXT PRIMARY KEY);");
        for (case, schema, format) in [
            ("older format", MIGRATIONS.to_vec(), Some(older_format.as_slice())),
            ("no format recorded", MIGRATIONS.to_vec(), None),
            (
                "more migrations than ours",
                more_migrations,
                Some(older_format.as_slice()),
            ),
        ] {
            let mut db = Connection::open_in_memory().unwrap();
            migrate(&mut db, &schema).unwrap();
            match format {
                Some(format) => set_meta(&db, OP_FORMAT_META, format),
                None => {
                    db.execute("DELETE FROM meta WHERE key = ?", [OP_FORMAT_META])
                        .unwrap();
                }
            }

            let error = create_or_migrate(&mut db).unwrap_err();

            assert_eq!(error.to_string(), OLDER_VERSION, "{case}");
            assert_eq!(
                StoreVersionRefusal::of(&error),
                Some(StoreVersionRefusal::Older),
                "{case}"
            );
            assert_eq!(
                meta(&db, OP_FORMAT_META).as_deref(),
                format,
                "{case}: left as it was"
            );
        }
    }

    #[test]
    fn a_store_from_a_build_that_never_shipped_is_refused_as_another_schema() {
        for unknown in [1_234_567_890, -1_234_567_890, -1] {
            let mut db = Connection::open_in_memory().unwrap();
            db.execute_batch(FIRST_SCHEMA).unwrap();
            db.pragma_update(None, "user_version", unknown).unwrap();

            let error = create_or_migrate(&mut db).unwrap_err();

            let message = error.to_string();
            assert_eq!(
                StoreVersionRefusal::of(&error),
                Some(StoreVersionRefusal::Different),
                "{unknown}: {message}"
            );
            assert!(message.contains("set it up again"), "{unknown}: {message}");
            assert_eq!(version(&db), unknown, "left as it was");
        }
    }

    #[test]
    fn a_store_with_tables_but_no_version_is_refused_clearly() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value BLOB NOT NULL);")
            .unwrap();

        let error = create_or_migrate(&mut db).unwrap_err();

        assert!(
            error.to_string().contains("isn't a shyspace workspace"),
            "{error}"
        );
        assert_eq!(StoreVersionRefusal::of(&error), None);
    }

    #[test]
    fn a_refusal_is_told_apart_under_any_context() {
        let error = anyhow::Error::new(StoreVersionRefusal::Older)
            .context("opening the store")
            .context("opening a workspace");

        assert_eq!(StoreVersionRefusal::of(&error), Some(StoreVersionRefusal::Older));
        assert_eq!(StoreVersionRefusal::of(&anyhow::anyhow!("{error:#}")), None);
    }
}
