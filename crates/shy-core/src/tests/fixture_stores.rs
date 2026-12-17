//! Reading a kept workspace's stores as they are on disk: each store in the
//! fixture, the rows no rebuild can make again, the meta keys set, and the
//! schema. Also saving and loading an in-memory bucket's objects as files.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result};
use futures_lite::StreamExt;
use object_store::{ObjectStore, ObjectStoreExt, memory::InMemory, path::Path as ObjectPath};
use rusqlite::{Connection, OptionalExtension, types::Value as SqlValue};

use super::support::data_dir;
use crate::{
    storage::{
        OP_FORMAT_META, PRIVATE_STATE_TABLES, SCHEMA_META, SHARED_VIEW_TABLES, Store, TEST_DB_KEY,
        VIEW_RULES_META, open_encrypted,
    },
    transport::bucket::Bucket,
    workspace::{DataDir, linking_store::LINKING_SUFFIX},
};

/// Each table's columns, each index's kind and columns, and each trigger's
/// table, each followed by its definition, keyed `table <name>`,
/// `index <name>` and `trigger <name>`.
pub type Schema = BTreeMap<String, Vec<Vec<String>>>;
/// Each table's rows.
pub type Rows = BTreeMap<String, Vec<Vec<SqlValue>>>;

/// The version record, which opening a store from an earlier version updates.
const VERSION_META: [&str; 3] = [SCHEMA_META, VIEW_RULES_META, OP_FORMAT_META];

pub async fn open_database(store: &DataDir, database: &str) -> Result<Connection> {
    let device_key = store.keys.load(&store.path).await?;
    open_encrypted(&store.path.join(database), &device_key.database_key(database))
}

/// How many schema steps a store ran, and their fingerprint as hex.
pub async fn schema_made_under(store: &DataDir) -> Result<(usize, String)> {
    let db = open_database(store, "shy.db").await?;
    let steps: usize = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let fingerprint: [u8; 32] = meta_value(&db, SCHEMA_META)?
        .context("no schema fingerprint")?
        .try_into()
        .map_err(|_| anyhow::anyhow!("a damaged schema fingerprint"))?;
    Ok((steps, blake3::Hash::from_bytes(fingerprint).to_hex().to_string()))
}

/// Every store in a fixture: each member's, and any other device's, such as
/// a linking device's beside the folder it will finish in.
pub fn stores_in(fixture: &Path) -> Result<Vec<DataDir>> {
    let mut stores = Vec::new();
    for entry in std::fs::read_dir(fixture).with_context(|| format!("listing {}", fixture.display()))? {
        let path = entry?.path();
        if !path.join("shy.db").exists() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("a store's folder name isn't text")?;
        stores.push(match name.strip_suffix(LINKING_SUFFIX) {
            Some(device) => data_dir(&fixture.join(device)).linking(),
            None => data_dir(&path),
        });
    }
    stores.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(stores)
}

/// Each table no rebuild refills, with its columns.
pub fn kept_tables(db: &Connection, skipped: &[&str]) -> Result<BTreeMap<String, Vec<String>>> {
    let rebuilt: BTreeSet<&str> = SHARED_VIEW_TABLES
        .iter()
        .chain(PRIVATE_STATE_TABLES)
        .chain(skipped)
        .copied()
        .collect();
    let mut tables = BTreeMap::new();
    for table in table_names(db)? {
        if rebuilt.contains(table.as_str()) {
            continue;
        }
        let mut statement = db.prepare("SELECT name FROM pragma_table_xinfo(?1)")?;
        let columns = statement
            .query_map([&table], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        tables.insert(table, columns);
    }
    Ok(tables)
}

/// The rows of `tables`, reading only the columns listed, so a column a
/// later step adds doesn't count as a change. The version record is left
/// out of `meta`.
pub fn read_rows(db: &Connection, tables: &BTreeMap<String, Vec<String>>) -> Result<Rows> {
    let mut all = BTreeMap::new();
    for (table, columns) in tables {
        let listed = columns
            .iter()
            .map(|column| format!("\"{column}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let skip_version = if table == "meta" {
            let keys = VERSION_META.map(|key| format!("'{key}'")).join(", ");
            format!(" WHERE key NOT IN ({keys})")
        } else {
            String::new()
        };
        let sql = format!("SELECT {listed} FROM \"{table}\"{skip_version} ORDER BY {listed}");
        let mut statement = db.prepare(&sql).with_context(|| format!("reading {table}"))?;
        let rows = statement
            .query_map([], |row| {
                (0..columns.len())
                    .map(|index| row.get::<_, SqlValue>(index))
                    .collect()
            })?
            .collect::<rusqlite::Result<Vec<Vec<SqlValue>>>>()?;
        all.insert(table.clone(), rows);
    }
    Ok(all)
}

pub fn set_meta_keys(db: &Connection) -> Result<Vec<String>> {
    let mut statement = db.prepare("SELECT key FROM meta")?;
    let keys = statement
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(keys)
}

pub fn meta_value(db: &Connection, key: &str) -> Result<Option<Vec<u8>>> {
    Ok(db
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| row.get(0))
        .optional()?)
}

pub fn set_meta_value(db: &Connection, key: &str, value: &[u8]) -> Result<()> {
    db.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = ?2",
        rusqlite::params![key, value],
    )?;
    Ok(())
}

pub fn schema_of(db: &Connection) -> Result<Schema> {
    let mut schema = Schema::new();
    for table in table_names(db)? {
        let mut described = table_columns(db, &table)?;
        described.push(definition_of(db, &table)?);
        schema.insert(format!("table {table}"), described);
        for (index, columns) in indexes_of(db, &table)? {
            schema.insert(format!("index {index}"), columns);
        }
    }
    let mut statement = db.prepare("SELECT name, tbl_name FROM sqlite_schema WHERE type = 'trigger'")?;
    let triggers = statement
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (trigger, table) in triggers {
        let definition = definition_of(db, &trigger)?;
        schema.insert(format!("trigger {trigger}"), vec![vec![table], definition]);
    }
    Ok(schema)
}

pub fn fresh_schema(scratch: &Path) -> Result<Schema> {
    let path = scratch.join("fresh.db");
    drop(Store::open(&path, TEST_DB_KEY)?);
    schema_of(&open_encrypted(&path, TEST_DB_KEY)?)
}

/// Tables and virtual tables, without SQLite's own or a virtual table's
/// shadow tables.
fn table_names(db: &Connection) -> Result<Vec<String>> {
    let mut statement = db.prepare(
        "SELECT name FROM pragma_table_list
         WHERE schema = 'main' AND type IN ('table', 'virtual') AND name NOT LIKE 'sqlite_%'
         ORDER BY name",
    )?;
    let names = statement
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(names)
}

/// Each column of `table`: position, name, type, not null, default, key
/// and hidden, as text.
fn table_columns(db: &Connection, table: &str) -> Result<Vec<Vec<String>>> {
    rows_as_text(db, "SELECT * FROM pragma_table_xinfo(?1)", table, 7)
}

/// Each index on `table`, also those its constraints make: whether it is
/// unique, what made it and whether it is partial, then each of its
/// columns as `PRAGMA index_xinfo` gives them.
fn indexes_of(db: &Connection, table: &str) -> Result<Vec<(String, Vec<Vec<String>>)>> {
    let mut statement = db.prepare("SELECT name, \"unique\", origin, partial FROM pragma_index_list(?1)")?;
    let indexes = statement
        .query_map([table], |row| {
            let kind = (1..4)
                .map(|column| Ok(format!("{:?}", row.get::<_, SqlValue>(column)?)))
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((row.get::<_, String>(0)?, kind))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    indexes
        .into_iter()
        .map(|(index, kind)| {
            let mut described = vec![kind];
            described.extend(rows_as_text(
                db,
                "SELECT * FROM pragma_index_xinfo(?1)",
                &index,
                6,
            )?);
            described.push(definition_of(db, &index)?);
            Ok((index, described))
        })
        .collect()
}

/// The statement that made `name`, without its layout, so CHECK
/// constraints and `WITHOUT ROWID` count too: a new store runs the same
/// steps, and so has the same text. An index a constraint makes, or a
/// `WITHOUT ROWID` table's key, has none.
fn definition_of(db: &Connection, name: &str) -> Result<Vec<String>> {
    let sql: Option<String> = db
        .query_row("SELECT sql FROM sqlite_schema WHERE name = ?1", [name], |row| {
            row.get(0)
        })
        .optional()?
        .flatten();
    Ok(sql.as_deref().map(without_layout).into_iter().collect())
}

/// `sql` with each run of white space made one space, and none beside
/// brackets or commas.
fn without_layout(sql: &str) -> String {
    let spaced = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    ["(", ")", ","].iter().fold(spaced, |text, mark| {
        text.replace(&format!(" {mark}"), mark)
            .replace(&format!("{mark} "), mark)
    })
}

/// The rows `sql` gives for `argument`, each of its first `columns` columns
/// as text.
fn rows_as_text(db: &Connection, sql: &str, argument: &str, columns: usize) -> Result<Vec<Vec<String>>> {
    let mut statement = db.prepare(sql)?;
    let rows = statement
        .query_map([argument], |row| {
            (0..columns)
                .map(|index| Ok(format!("{:?}", row.get::<_, SqlValue>(index)?)))
                .collect()
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

pub async fn save_bucket(objects: &InMemory, folder: &Path) -> Result<()> {
    let listed: Vec<_> = objects.list(None).try_collect().await?;
    for object in listed {
        let bytes = objects.get(&object.location).await?.bytes().await?;
        let path = folder.join(object.location.as_ref());
        std::fs::create_dir_all(path.parent().context("an object has a folder")?)?;
        std::fs::write(path, bytes)?;
    }
    Ok(())
}

pub async fn load_bucket(folder: &Path) -> Result<Bucket> {
    let objects = Arc::new(InMemory::new());
    for file in files_in(folder)? {
        let location = file
            .strip_prefix(folder)?
            .to_str()
            .context("an object's name isn't text")?;
        objects
            .put(&ObjectPath::from(location), std::fs::read(&file)?.into())
            .await?;
    }
    Ok(Bucket::without_signing(objects))
}

pub fn copy_files(from: &Path, to: &Path) -> Result<()> {
    for file in files_in(from)? {
        let target = to.join(file.strip_prefix(from)?);
        std::fs::create_dir_all(target.parent().context("a file has a folder")?)?;
        std::fs::copy(&file, &target)?;
    }
    Ok(())
}

pub fn files_in(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(folder).with_context(|| format!("listing {}", folder.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(files_in(&path)?);
        } else {
            files.push(path);
        }
    }
    Ok(files)
}

#[test]
fn the_schema_check_sees_indexes_and_triggers() {
    let dir = tempfile::tempdir().unwrap();
    let fresh = fresh_schema(dir.path()).unwrap();
    let db = open_encrypted(&dir.path().join("fresh.db"), TEST_DB_KEY).unwrap();

    db.execute_batch("DROP INDEX files_by_place").unwrap();
    let without_index = schema_of(&db).unwrap();
    db.execute_batch("CREATE INDEX files_by_place ON files (place)")
        .unwrap();
    let other_index = schema_of(&db).unwrap();
    db.execute_batch(
        "DROP INDEX files_by_place;
         CREATE INDEX files_by_place ON files (place, created_ms);
         CREATE TRIGGER stray AFTER INSERT ON meta BEGIN SELECT 1; END;",
    )
    .unwrap();
    let with_trigger = schema_of(&db).unwrap();

    assert_ne!(without_index, fresh, "a missing index");
    assert_ne!(other_index, fresh, "an index on other columns");
    assert_ne!(with_trigger, fresh, "a trigger a new store lacks");
}

#[test]
fn the_schema_check_sees_constraints_but_not_layout() {
    let dir = tempfile::tempdir().unwrap();
    let fresh = fresh_schema(dir.path()).unwrap();
    let db = open_encrypted(&dir.path().join("fresh.db"), TEST_DB_KEY).unwrap();
    let defined_as = |definition: &str| {
        db.execute_batch(&format!("DROP TABLE workspace_look; {definition}"))
            .unwrap();
        schema_of(&db).unwrap()
    };

    let without_check = defined_as(
        "CREATE TABLE workspace_look (id INTEGER PRIMARY KEY, look BLOB NOT NULL, lamport INTEGER NOT NULL)",
    );
    let without_rowid = defined_as(
        "CREATE TABLE workspace_look (id INTEGER PRIMARY KEY CHECK (id = 1), look BLOB NOT NULL, \
         lamport INTEGER NOT NULL) WITHOUT ROWID",
    );
    let laid_out_otherwise = defined_as(
        "CREATE TABLE workspace_look (
             id INTEGER PRIMARY KEY CHECK ( id = 1 ),
             look BLOB NOT NULL , lamport INTEGER NOT NULL
         )",
    );

    assert_ne!(without_check, fresh, "a CHECK a new store has");
    assert_ne!(without_rowid, fresh, "WITHOUT ROWID");
    assert_eq!(laid_out_otherwise, fresh, "only the layout differs");
}
