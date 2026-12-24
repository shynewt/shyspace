//! Opening a kept store as a later version does, and what that may
//! change: each member's stores and every other store open and upgrade,
//! keep what no rebuild can make again apart from what opening uses up,
//! hold only the fake bucket keys, and end with the schema a new store has.

use std::{collections::BTreeSet, future::Future, path::Path, sync::Arc};

use anyhow::{Context, Result, bail, ensure};
use object_store::memory::InMemory;
use rusqlite::{Connection, types::Value as SqlValue};
use serde_json::Value;

use super::{
    fixture_passes::{ensure_only_a_fake_move, fake_next_settings},
    fixture_stores::{Rows, Schema, kept_tables, meta_value, open_database, read_rows, schema_of},
    support::{TEST_WORKSPACE_ID, data_dir, test_bucket_config},
};
use crate::{
    BucketConfig, Networking, Workspace,
    storage::Store,
    transport::bucket::{Bucket, Connector, Login},
    workspace::DataDir,
};

/// The databases in a member's folder, with the tables a newer version may
/// add to: the MLS one records its own migrations.
const MEMBER_DATABASES: &[(&str, &[&str])] = &[("shy.db", &[]), ("mls.db", &["refinery_schema_history"])];
/// What opening a store alone touches.
const STORE_ONLY_DATABASES: &[(&str, &[&str])] = &[("shy.db", &[])];

const LAMPORT: &str = "meta lamport";

/// What opening may use up, so a fixture may list it under
/// `changed_on_open` for the member it happens to: a name chosen when
/// joining that wasn't written yet, the clock that write moves on, and a
/// commit whose epoch wasn't settled. Anything else opening loses or
/// changes is data lost.
const MAY_CHANGE_ON_OPEN: [&str; 3] = [LAMPORT, "meta pending_profile", "meta unsettled_commit"];

/// Where a bucket key change keeps the keys it replaced, and which keys a
/// removed member had.
pub const KEY_ROTATION_META: &str = "storage_rotation";

#[test]
fn only_the_fake_bucket_settings_connect() {
    let connect = fake_settings_only(&Bucket::without_signing(Arc::new(InMemory::new())));
    let connects = |settings| connect(TEST_WORKSPACE_ID, &Login::shared(settings)).is_ok();
    assert!(connects(test_bucket_config()));
    assert!(connects(changed_bucket_key()));
    let real = BucketConfig {
        endpoint: "https://s3.example.com".into(),
        ..test_bucket_config()
    };
    assert!(!connects(real));
}

#[test]
fn the_clock_may_only_move_on_when_opening() {
    let clock_at = |clock: u64| {
        let row = vec![
            SqlValue::Text("lamport".into()),
            SqlValue::Blob(clock.to_be_bytes().to_vec()),
        ];
        Rows::from([("meta".to_owned(), vec![row])])
    };
    let clock = BTreeSet::from([LAMPORT.to_owned()]);

    assert!(ensure_changed_as_expected(&clock_at(5), &clock_at(7), &clock).is_ok());
    let went_back = ensure_changed_as_expected(&clock_at(7), &clock_at(5), &clock).unwrap_err();
    assert!(
        went_back.to_string().contains("the clock went back"),
        "{went_back:#}"
    );
}

/// Opens the workspace in `path`, checked as [`check_opening`] does, and
/// checks it holds only the fake bucket settings.
pub async fn open_member(
    path: &Path,
    connect: &Connector,
    fresh_schema: &Schema,
    changed: &BTreeSet<String>,
) -> Result<Workspace> {
    let store = data_dir(path);
    let opening = Workspace::open_with(&store, connect.clone(), Networking::Offline);
    let member = check_opening(&store, MEMBER_DATABASES, opening, fresh_schema, changed).await?;
    ensure!(
        is_fake(&member.bucket_config()?),
        "the workspace holds bucket settings other than the fake ones"
    );
    Ok(member)
}

/// Opens a store no member opens here, as a later version does before it
/// resumes, ends or catches up with what it holds (a linking device's, the
/// enrollment it will finish in, a restore that hadn't caught up), checked
/// as [`check_opening`] does.
pub async fn open_store_only(store: &DataDir, fresh_schema: &Schema) -> Result<()> {
    let opening = async {
        let device_key = store.keys.load(&store.path).await?;
        Store::open(&store.path.join("shy.db"), &device_key.database_key("shy.db")).map(drop)
    };
    check_opening(
        store,
        STORE_ONLY_DATABASES,
        opening,
        fresh_schema,
        &BTreeSet::new(),
    )
    .await
}

/// Runs `opening` on `store`, checking it kept only fake bucket keys, kept
/// what no rebuild makes again in `databases` apart from what `changed`
/// lists, changed each item listed, and left the schema a new store has.
async fn check_opening<T>(
    store: &DataDir,
    databases: &[(&str, &[&str])],
    opening: impl Future<Output = Result<T>>,
    fresh_schema: &Schema,
    changed: &BTreeSet<String>,
) -> Result<T> {
    let kept = open_database(store, "shy.db").await?;
    ensure_only_fake_keys_kept(&kept)?;
    ensure_only_a_fake_move(&kept)?;
    drop(kept);
    let mut kept_before = Vec::new();
    for (database, skipped) in databases {
        let db = open_database(store, database).await?;
        let tables = kept_tables(&db, skipped)?;
        let rows = read_rows(&db, &tables)?;
        kept_before.push((database, tables, rows));
    }
    let opened = opening.await?;
    for (database, tables, before) in kept_before {
        let after = read_rows(&open_database(store, database).await?, &tables)?;
        let lost = lost_on_opening(&before, &after, changed);
        ensure!(
            lost.is_empty(),
            "{database} lost or changed {} on opening",
            lost.into_iter().collect::<Vec<_>>().join(", ")
        );
        if *database == "shy.db" {
            ensure_changed_as_expected(&before, &after, changed)?;
        }
    }
    let db = open_database(store, "shy.db").await?;
    ensure!(
        schema_of(&db)? == *fresh_schema,
        "the upgraded store has another schema than a new one"
    );
    Ok(opened)
}

/// What a fixture says opening may change in `member`'s stores, such as a
/// write left over that opening finishes, as `meta <key>` or `table <name>`.
pub fn changed_on_open(expected: &Value, member: &str) -> Result<BTreeSet<String>> {
    let Some(listed) = expected.get("changed_on_open").and_then(|all| all.get(member)) else {
        return Ok(BTreeSet::new());
    };
    listed
        .as_array()
        .context("changed_on_open holds no list")?
        .iter()
        .map(|item| {
            let item = item
                .as_str()
                .context("changed_on_open lists something other than text")?;
            ensure!(
                MAY_CHANGE_ON_OPEN.contains(&item),
                "the fixture excuses {item} for {member}, but no version may change {item} on opening"
            );
            Ok(item.to_owned())
        })
        .collect()
}

/// Each item `changed` lists, all meta keys, changed on opening, and the
/// clock only moved on.
fn ensure_changed_as_expected(before: &Rows, after: &Rows, changed: &BTreeSet<String>) -> Result<()> {
    for item in changed {
        let key = item
            .strip_prefix("meta ")
            .with_context(|| format!("{item} isn't a meta key"))?;
        let (old, new) = (meta_in(before, key), meta_in(after, key));
        ensure!(
            old != new,
            "{item} didn't change on opening, though the fixture expects it to"
        );
        if item == LAMPORT {
            ensure!(clock_of(new)? > clock_of(old)?, "the clock went back on opening");
        }
    }
    Ok(())
}

/// The value kept under `key` in a store's `meta` rows.
fn meta_in<'a>(rows: &'a Rows, key: &str) -> Option<&'a SqlValue> {
    rows.get("meta")?
        .iter()
        .find(|row| matches!(row.first(), Some(SqlValue::Text(name)) if name == key))?
        .get(1)
}

fn clock_of(saved: Option<&SqlValue>) -> Result<u64> {
    match saved {
        None => Ok(0),
        Some(SqlValue::Blob(bytes)) => {
            let bytes = <[u8; 8]>::try_from(bytes.as_slice()).context("a clock isn't 8 bytes")?;
            Ok(u64::from_be_bytes(bytes))
        }
        Some(other) => bail!("a clock saved as {other:?}"),
    }
}

/// The kept rows gone after opening, as the items they belong to, leaving
/// out what `changed` lists. New rows count for nothing: opening may write.
fn lost_on_opening(before: &Rows, after: &Rows, changed: &BTreeSet<String>) -> BTreeSet<String> {
    let mut lost = BTreeSet::new();
    for (table, rows) in before {
        let kept = after.get(table).map(Vec::as_slice).unwrap_or_default();
        for row in rows {
            let item = item_of(table, row);
            if !changed.contains(&item) && !kept.contains(row) {
                lost.insert(item);
            }
        }
    }
    lost
}

/// `meta <key>` for a row of `meta`, `table <name>` for any other.
fn item_of(table: &str, row: &[SqlValue]) -> String {
    match (table, row.first()) {
        ("meta", Some(SqlValue::Text(key))) => format!("meta {key}"),
        _ => format!("table {table}"),
    }
}

/// The key a fixture's bucket key change moves to, as fake as the first.
fn changed_bucket_key() -> BucketConfig {
    BucketConfig {
        access_key_id: "changed-key".into(),
        secret_access_key: "changed-key-secret".into(),
        ..test_bucket_config()
    }
}

fn is_fake(settings: &BucketConfig) -> bool {
    [test_bucket_config(), changed_bucket_key(), fake_next_settings()].contains(settings)
}

/// Connects to `bucket`, refusing any settings but the fake ones, so a
/// fixture holding real credentials is caught.
pub fn fake_settings_only(bucket: &Bucket) -> Connector {
    let bucket = bucket.clone();
    Arc::new(move |_: &str, login: &Login| {
        ensure!(
            is_fake(&login.settings),
            "a fixture holds bucket settings other than the fake ones"
        );
        Ok(bucket.clone())
    })
}

/// Refuses a store whose bucket key change keeps a key other than the fake
/// ones, as a key it replaced or one a removed member had.
fn ensure_only_fake_keys_kept(db: &Connection) -> Result<()> {
    let Some(saved) = meta_value(db, KEY_ROTATION_META)? else {
        return Ok(());
    };
    let rotation: Value = serde_json::from_slice(&saved).context("reading the bucket key change")?;
    let fake = [test_bucket_config(), changed_bucket_key()];
    let compromised = rotation["compromised"]
        .as_array()
        .context("the key change lists no compromised keys")?;
    let is_fake_id = |id: &Value| {
        fake.iter()
            .any(|key| id.as_str() == Some(key.access_key_id.as_str()))
    };
    let replaced = rotation["old_keys"]
        .as_array()
        .context("the key change lists no replaced keys")?;
    let is_fake_key = |old: &Value| {
        fake.iter().any(|key| {
            old["access_key_id"].as_str() == Some(key.access_key_id.as_str())
                && old["secret_access_key"].as_str() == Some(key.secret_access_key.as_str())
        })
    };
    ensure!(
        compromised.iter().all(is_fake_id) && replaced.iter().all(is_fake_key),
        "the store keeps a bucket key other than the fake ones"
    );
    Ok(())
}
