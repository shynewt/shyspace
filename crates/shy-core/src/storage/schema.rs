//! The database schema, as a list of SQL steps: its `user_version` is how many
//! a store has run, and `meta` keeps a fingerprint of those. A store from an
//! earlier version runs the steps it lacks, all in one transaction, so a
//! failure leaves it as it was; steps that have shipped are never edited.
//! A store whose steps don't match the start of ours (edited, or from a
//! build that never shipped) is refused as another schema. One from a newer
//! app is refused ("update shyspace"), and so is one whose views a newer
//! app built under newer view rules, which change without a step. A store
//! records the newest op format its log may hold, raised on opening by a
//! version that writes a newer one, also without a step; one in an op
//! format this version doesn't read, older than 0.1.8's or newer than ours,
//! is refused first, saying which way its version lies. Steps run in one
//! transaction, so they can't use `VACUUM` or `PRAGMA foreign_keys`.

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};

use crate::crypto::{OLDEST_OP_FORMAT, OP_FORMAT};

/// Every step in order. Until 0.1.8, when stores were set up again on
/// each update, the first was edited in place.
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
    NOTICE_SEEN,
    SHOWN_ALERTS,
    ERASED_ON_REMOVAL,
    WRITE_PASSES,
];

/// The schema each release shipped: its version, how many steps it had,
/// and their fingerprint, which no later change to the steps or to how a
/// fingerprint is taken may alter. Each release's kept fixture holds the
/// same.
#[cfg(test)]
pub(crate) const RELEASED_SCHEMAS: &[(&str, usize, &str)] = &[
    (
        "0.1.8",
        16,
        "4c7d0ff2aeec3c21319c73fc30bf752c0624da9ecd02d97efac64a169025bb9f",
    ),
    (
        "0.1.9",
        18,
        "677ce2e4b348242aaff2825af176280e2367836b68cdd661f46d0141a84e59d3",
    ),
];

/// Two meta values, no table: whether a removal deletes this copy, and
/// whether it's hidden as likely removed. An older version would show a
/// hidden workspace, so it refuses the store.
const ERASED_ON_REMOVAL: &str = "";

/// The key package key each newcomer joined with, for sealing its first
/// write pass, and where the slots of a link code shown here are when not
/// at the place its token names. Meta values hold the main storage key and
/// what this device was handed to write with, which an older version would
/// write past.
const WRITE_PASSES: &str = r#"
CREATE TABLE join_keys (device BLOB PRIMARY KEY, public BLOB NOT NULL);
CREATE TABLE link_folders (token BLOB PRIMARY KEY, folder TEXT NOT NULL);
"#;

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

/// The notices this device showed, by the author device and seq of the
/// message op each named; this device only. `reason` is the one claimed:
/// 0 a DM, 1 a mention, 2 a reply in a followed thread, 3 a group
/// mention. Times are this device's clock.
const NOTICE_SEEN: &str = r#"
CREATE TABLE notice_seen (
    author BLOB NOT NULL, seq INTEGER NOT NULL, message TEXT NOT NULL, channel TEXT NOT NULL,
    reason INTEGER NOT NULL, is_sounded INTEGER NOT NULL, shown_ms INTEGER NOT NULL,
    PRIMARY KEY (author, seq));
CREATE INDEX notice_seen_by_author ON notice_seen (author, shown_ms);
CREATE INDEX notice_seen_by_channel ON notice_seen (channel, shown_ms);
CREATE INDEX notice_seen_by_message ON notice_seen (message);
CREATE INDEX notice_seen_by_time ON notice_seen (shown_ms);
"#;

/// Alerts this device's app confirmed in the last week, so a notice about
/// the same message never shows it again and none sounds right after one
/// that did; this device only. `kind`, `item` and `conversation` as in
/// `pending_alerts`; `shown_ms` is this device's clock.
const SHOWN_ALERTS: &str = r#"
CREATE TABLE shown_alerts (
    kind INTEGER NOT NULL, item TEXT NOT NULL, conversation TEXT NOT NULL, is_loud INTEGER NOT NULL,
    shown_ms INTEGER NOT NULL, PRIMARY KEY (kind, item));
CREATE INDEX shown_alerts_by_conversation ON shown_alerts (kind, conversation, shown_ms);
CREATE INDEX shown_alerts_by_time ON shown_alerts (shown_ms);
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
/// The newest op format the store's log may hold, as a little-endian `u32`:
/// recorded when the store is made and raised when a version that writes a
/// newer one opens it, so an op format comes without a step. A store in a
/// format older than 0.1.8's or newer than ours is refused, never
/// converted: its log holds ops this version doesn't read.
pub(crate) const OP_FORMAT_META: &str = "op_format";
const NEWER_VERSION: &str =
    "This workspace was opened by a newer version of shyspace. Update shyspace to open it.";
const OLDER_VERSION: &str = "This workspace was made by an older version of shyspace, which this version can't open. Remove it from this device and set it up again.";
const OTHER_SCHEMA: &str = "This workspace was made by a different version of shyspace. Update shyspace; if it still won't open, remove it from this device and set it up again.";
pub(crate) const SCHEMA_META: &str = "schema";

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
    migrate(db, MIGRATIONS, OP_FORMAT)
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
fn refuse_another_op_format(db: &Connection, op_format: u32) -> Result<()> {
    let format = stored_op_format(db)?.unwrap_or(0);
    ensure!(format <= op_format, StoreVersionRefusal::Newer);
    ensure!(format >= OLDEST_OP_FORMAT, StoreVersionRefusal::Older);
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

/// Every refusal comes before a step runs, so a store this version can't
/// open is left as it was for one that can. The checks run in the same
/// write transaction as the steps, so another process's upgrade is never
/// read halfway or run twice.
fn migrate(db: &mut Connection, migrations: &[&str], op_format: u32) -> Result<()> {
    let transaction = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let applied: i32 = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let known = i32::try_from(migrations.len())?;
    ensure!(
        (0..=LARGEST_COUNT).contains(&applied),
        StoreVersionRefusal::Different
    );
    let tables: i64 = transaction.query_row("SELECT COUNT(*) FROM sqlite_master", [], |row| row.get(0))?;
    ensure!(
        applied > 0 || tables == 0,
        "this database isn't a shyspace workspace, or is damaged"
    );
    if applied == 0 {
        create(&transaction, migrations, op_format)?;
        return Ok(transaction.commit()?);
    }
    refuse_another_op_format(&transaction, op_format)?;
    refuse_newer_rules(&transaction)?;
    ensure!(applied <= known, StoreVersionRefusal::Newer);
    let applied = usize::try_from(applied)?;
    let has_our_steps = stored(&transaction, SCHEMA_META)?.as_deref()
        == Some(schema_fingerprint(&migrations[..applied]).as_slice());
    ensure!(has_our_steps, StoreVersionRefusal::Different);
    if applied < migrations.len() {
        run_steps(&transaction, migrations, applied)?;
    }
    raise_op_format(&transaction, op_format)?;
    Ok(transaction.commit()?)
}

fn run_steps(transaction: &Transaction<'_>, migrations: &[&str], applied: usize) -> Result<()> {
    for (index, step) in migrations.iter().enumerate().skip(applied) {
        transaction
            .execute_batch(step)
            .with_context(|| format!("updating the database (step {})", index + 1))?;
    }
    transaction.execute(
        "UPDATE meta SET value = ?1 WHERE key = ?2",
        rusqlite::params![schema_fingerprint(migrations).as_slice(), SCHEMA_META],
    )?;
    transaction.pragma_update(None, "user_version", i32::try_from(migrations.len())?)?;
    Ok(())
}

/// Records `op_format` if the store holds an older one, so a version that
/// can't read ops in it refuses the store from now on.
fn raise_op_format(transaction: &Transaction<'_>, op_format: u32) -> Result<()> {
    if stored_op_format(transaction)? >= Some(op_format) {
        return Ok(());
    }
    transaction.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = ?2",
        rusqlite::params![OP_FORMAT_META, op_format.to_le_bytes().as_slice()],
    )?;
    Ok(())
}

fn create(transaction: &Transaction<'_>, migrations: &[&str], op_format: u32) -> Result<()> {
    for (index, step) in migrations.iter().enumerate() {
        transaction
            .execute_batch(step)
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
            op_format.to_le_bytes().as_slice()
        ],
    )?;
    transaction.pragma_update(None, "user_version", i32::try_from(migrations.len())?)?;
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
    fn every_released_schema_is_still_where_ours_begins() {
        for (version, steps, fingerprint) in RELEASED_SCHEMAS {
            let ours = blake3::Hash::from_bytes(schema_fingerprint(&MIGRATIONS[..*steps]));
            assert_eq!(
                ours.to_hex().as_str(),
                *fingerprint,
                "{version}: a step it shipped, or how the fingerprint is taken, changed"
            );
        }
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
    fn a_store_made_under_an_edited_schema_is_refused_clearly() {
        let mut edited = MIGRATIONS.to_vec();
        let edited_first = format!("{FIRST_SCHEMA}\nCREATE TABLE added (id TEXT PRIMARY KEY);");
        edited[0] = &edited_first;
        let mut db = Connection::open_in_memory().unwrap();
        migrate(&mut db, &edited, OP_FORMAT).unwrap();
        let made_with = version(&db);

        let error = migrate(&mut db, MIGRATIONS, OP_FORMAT + 1).unwrap_err();

        assert!(error.to_string().contains("set it up again"), "{error}");
        assert_eq!(
            StoreVersionRefusal::of(&error),
            Some(StoreVersionRefusal::Different)
        );
        assert_eq!(version(&db), made_with, "left as it was");
        assert_eq!(meta(&db, OP_FORMAT_META), Some(OP_FORMAT.to_le_bytes().to_vec()));
    }

    fn table_exists(db: &Connection, name: &str) -> bool {
        db.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
            [name],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
            == 1
    }

    fn with_steps<'a>(steps: &[&'a str]) -> Vec<&'a str> {
        MIGRATIONS.iter().chain(steps).copied().collect()
    }

    #[test]
    fn a_store_from_an_earlier_version_runs_only_the_steps_it_lacks() {
        let later = with_steps(&[
            "CREATE TABLE added (id TEXT PRIMARY KEY);",
            "INSERT INTO added (id) SELECT key FROM meta WHERE key = 'kept';",
        ]);
        let mut db = Connection::open_in_memory().unwrap();
        create_or_migrate(&mut db).unwrap();
        set_meta(&db, "kept", b"from before");

        migrate(&mut db, &later, OP_FORMAT).unwrap();

        assert_eq!(version(&db), i32::try_from(later.len()).unwrap());
        assert_eq!(meta(&db, SCHEMA_META), Some(schema_fingerprint(&later).to_vec()));
        assert_eq!(meta(&db, "kept").as_deref(), Some(b"from before".as_slice()));
        let filled: String = db
            .query_row("SELECT id FROM added", [], |row| row.get(0))
            .unwrap();
        assert_eq!(filled, "kept");
        migrate(&mut db, &later, OP_FORMAT).unwrap();
    }

    /// Another process may be upgrading the store: until it commits, the
    /// store is checked neither as it was nor as it will be.
    #[test]
    fn a_store_being_upgraded_elsewhere_is_checked_once_that_ends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        let mut older = Connection::open(&path).unwrap();
        create_or_migrate(&mut older).unwrap();
        older.busy_timeout(std::time::Duration::ZERO).unwrap();
        let later = with_steps(&["CREATE TABLE added (id TEXT PRIMARY KEY);"]);
        let newer = Connection::open(&path).unwrap();
        newer.execute_batch("BEGIN IMMEDIATE").unwrap();
        newer.execute_batch(later[later.len() - 1]).unwrap();
        newer
            .pragma_update(None, "user_version", i32::try_from(later.len()).unwrap())
            .unwrap();

        let while_upgrading = create_or_migrate(&mut older);
        newer.execute_batch("COMMIT").unwrap();
        let after = create_or_migrate(&mut older).unwrap_err();

        assert!(while_upgrading.is_err(), "not checked halfway");
        assert_eq!(StoreVersionRefusal::of(&after), Some(StoreVersionRefusal::Newer));
    }

    #[test]
    fn a_step_that_fails_leaves_the_store_as_it_was() {
        let later = with_steps(&["CREATE TABLE added (id TEXT PRIMARY KEY);", "this isn't SQL"]);
        let mut db = Connection::open_in_memory().unwrap();
        create_or_migrate(&mut db).unwrap();
        let fingerprint = meta(&db, SCHEMA_META);

        let error = migrate(&mut db, &later, OP_FORMAT + 1).unwrap_err();

        let last = later.len();
        assert!(
            format!("{error:#}").contains(&format!("updating the database (step {last})")),
            "{error:#}"
        );
        assert_eq!(version(&db), i32::try_from(MIGRATIONS.len()).unwrap());
        assert_eq!(meta(&db, SCHEMA_META), fingerprint);
        assert_eq!(meta(&db, OP_FORMAT_META), Some(OP_FORMAT.to_le_bytes().to_vec()));
        assert!(!table_exists(&db, "added"));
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
        let newer = with_steps(&["CREATE TABLE added (id TEXT PRIMARY KEY);"]);
        migrate(&mut db, &newer, OP_FORMAT).unwrap();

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

    /// Newer view rules and op formats come without a step: a newer version
    /// records them in the store, and an older app refuses rather than
    /// rebuilding its views from ops it can't read.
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
    fn a_store_with_newer_views_is_refused_before_any_step_runs() {
        let mut db = Connection::open_in_memory().unwrap();
        create_or_migrate(&mut db).unwrap();
        set_meta(&db, VIEW_RULES_META, &[VIEW_RULES + 1]);
        let later = with_steps(&["CREATE TABLE added (id TEXT PRIMARY KEY);"]);

        let error = migrate(&mut db, &later, OP_FORMAT + 1).unwrap_err();

        assert_eq!(StoreVersionRefusal::of(&error), Some(StoreVersionRefusal::Newer));
        assert_eq!(version(&db), i32::try_from(MIGRATIONS.len()).unwrap());
        assert_eq!(meta(&db, OP_FORMAT_META), Some(OP_FORMAT.to_le_bytes().to_vec()));
        assert!(!table_exists(&db, "added"));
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

    /// A version that writes ops in a newer format raises the store's on
    /// opening, with no step of its own, so this version refuses it after.
    #[test]
    fn opening_with_a_newer_op_format_records_it_for_this_version_to_refuse() {
        let mut db = Connection::open_in_memory().unwrap();
        create_or_migrate(&mut db).unwrap();

        migrate(&mut db, MIGRATIONS, OP_FORMAT + 1).unwrap();

        let newer = (OP_FORMAT + 1).to_le_bytes().to_vec();
        assert_eq!(meta(&db, OP_FORMAT_META), Some(newer.clone()));
        assert_eq!(version(&db), i32::try_from(MIGRATIONS.len()).unwrap());
        let error = create_or_migrate(&mut db).unwrap_err();
        assert_eq!(StoreVersionRefusal::of(&error), Some(StoreVersionRefusal::Newer));
        assert_eq!(meta(&db, OP_FORMAT_META), Some(newer), "never lowered");
    }

    /// Its log holds ops in a format this version doesn't read, so it is
    /// refused as older, whatever its schema, and never converted.
    #[test]
    fn a_store_from_an_older_version_is_refused_and_left_as_it_was() {
        let older_format = (OLDEST_OP_FORMAT - 1).to_le_bytes();
        let more_migrations = with_steps(&["CREATE TABLE added (id TEXT PRIMARY KEY);"]);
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
            migrate(&mut db, &schema, OP_FORMAT).unwrap();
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

    /// 0.1.7 ran 11 steps and wrote ops in format 2: its store is refused
    /// as older, and no step of ours runs on it.
    #[test]
    fn a_store_from_0_1_7_is_refused_as_older() {
        let mut db = Connection::open_in_memory().unwrap();
        migrate(&mut db, &MIGRATIONS[..11], OP_FORMAT).unwrap();
        set_meta(&db, OP_FORMAT_META, &2_u32.to_le_bytes());

        let error = create_or_migrate(&mut db).unwrap_err();

        assert_eq!(
            StoreVersionRefusal::of(&error),
            Some(StoreVersionRefusal::Older),
            "{error}"
        );
        assert_eq!(version(&db), 11, "left as it was");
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
