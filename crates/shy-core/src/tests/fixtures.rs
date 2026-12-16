//! Workspaces a release made, kept in `tests/fixtures/<version>/`, and what
//! every later version must still do with them: restore the admin from the
//! recovery kit, open and upgrade each member's stores and a linking
//! device's, keep what no rebuild can make again, end with the schema a new
//! store has, show each member what they saw, sync, write, and restore
//! again. Each fixture also pins the kinds an op could hold under its view
//! rules. A release's fixture is made from its tag by the ignored
//! `make_this_versions_fixture` (see `docs/development.md`).
//!
//! A fixture holds fake bucket settings and an in-memory bucket's objects,
//! never real credentials.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use object_store::memory::InMemory;
use serde_json::{Map, Value, json};

use super::{
    fixture_meta_keys::meta_keys_in_the_code,
    fixture_opening::{
        KEY_ROTATION_META, changed_on_open, fake_settings_only, is_linking, open_linking_store, open_member,
    },
    fixture_snapshots::{check_sees, snapshot},
    fixture_stores::{
        copy_files, fresh_schema, kept_tables, load_bucket, open_database, read_rows, save_bucket,
        set_meta_keys, set_meta_value, stores_in,
    },
    support::{channel_id, create_admin, data_dir, join, sync_all, texts_in},
};
use crate::{
    Networking, Workspace,
    ops::tests::{KINDS_AT_EACH_VIEW_RULES, KindsOf, kinds_now},
    storage::{Store, VIEW_RULES},
    transport::bucket::{Bucket, Connector},
    workspace::DataDir,
};

const WELCOME: &str = "Welcome to the fixture";

/// What the scenario doesn't hold yet. Empty once the scenario is complete,
/// and until then no release keeps a fixture.
const NOT_IN_THE_SCENARIO_YET: &[&str] = &[
    "meta appear_offline",
    "meta bucket_config_lamport",
    "meta catching_up_after_restore",
    "meta has_checked_in_background",
    "meta huddle_devices",
    "meta huddle_sounds",
    "meta key_only_commit_owed",
    "meta link_code",
    "meta link_ended",
    "meta link_finishing",
    "meta link_handover_secret",
    "meta link_request",
    "meta link_started_ms",
    "meta linking_person",
    "meta pending_profile",
    "meta recovery_oversized_generation",
    "meta restored_from_kit",
    "meta signed_as_this_device",
    "meta storage_rotation",
    "meta unknown_author_notice_syncs",
    "meta unsettled_commit",
    "table blob_removals",
    "table channel_notify",
    "table deliveries",
    "table device_changes_acted",
    "table device_notices",
    "table device_platforms",
    "table devices",
    "table drafts",
    "table dropped_slots",
    "table fork_proof_copies",
    "table fork_proof_failures",
    "table fork_proofs_checked",
    "table forks",
    "table frozen_authors",
    "table later",
    "table link_deliveries",
    "table notice_registration",
    "table notice_seen",
    "table page_mentions",
    "table pending_links",
    "table pending_ops",
    "table pending_outcomes",
    "table rekeyed_for",
    "table shown_alerts",
    "table shown_link_codes",
    "table sidebar_placement",
    "table thread_follows",
];

#[tokio::test(flavor = "multi_thread")]
#[ignore = "run once from a release's tag, to keep that release's workspace (docs/development.md)"]
async fn make_this_versions_fixture() {
    let folder = kept_fixtures_folder().join(env!("CARGO_PKG_VERSION"));
    keep_fixture(&folder, NOT_IN_THE_SCENARIO_YET).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn every_kept_fixture_opens_and_shows_what_it_showed() {
    for fixture in fixtures_in(&kept_fixtures_folder()).unwrap() {
        check_fixture(&fixture)
            .await
            .unwrap_or_else(|error| panic!("{}: {error:#}", fixture.display()));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fixture_made_now_passes_every_check() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture");
    make_fixture(&fixture).await.unwrap();
    check_fixture(&fixture).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_scenario_fills_every_kept_table_and_meta_key() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture");
    make_fixture(&fixture).await.unwrap();

    let (kept, filled) = what_the_fixture_holds(&fixture).await.unwrap();
    let needed = meta_keys_in_the_code()
        .unwrap()
        .into_iter()
        .map(|key| format!("meta {key}"))
        .chain(kept);
    let unfilled: Vec<String> = needed.filter(|item| !is_filled(item, &filled)).collect();
    assert_eq!(
        unfilled, NOT_IN_THE_SCENARIO_YET,
        "every table no rebuild refills and every meta key needs data in the scenario, \
         so later versions are checked against it"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_coverage_reads_a_linking_devices_store_too() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture");
    make_linking_store(&fixture, "phone").await;

    let (_, filled) = what_the_fixture_holds(&fixture).await.unwrap();

    assert!(filled.contains("meta link_code"), "{filled:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_release_keeps_no_fixture_until_the_scenario_holds_everything() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("0.1.8");

    let refused = keep_fixture(&folder, &["meta link_code"]).await.unwrap_err();

    assert!(refused.to_string().contains("meta link_code"), "{refused:#}");
    assert!(!folder.exists());
}

/// A fixture could also hold real credentials as a key a bucket key change
/// replaced, kept until it is proved dead.
#[tokio::test(flavor = "multi_thread")]
async fn a_fixture_keeping_a_real_bucket_key_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture");
    make_fixture(&fixture).await.unwrap();
    let real_key = json!({
        "compromised": [],
        "old_keys": [{ "access_key_id": "AKIAREAL", "secret_access_key": "a real secret" }],
        "old_key": "not_checked",
    });
    let ada = open_database(&data_dir(&fixture.join("ada")), "shy.db")
        .await
        .unwrap();
    set_meta_value(&ada, KEY_ROTATION_META, &serde_json::to_vec(&real_key).unwrap()).unwrap();
    drop(ada);

    let refused = check_fixture(&fixture).await.unwrap_err();

    assert!(
        format!("{refused:#}").contains("keeps a bucket key other than the fake ones"),
        "{refused:#}"
    );
}

/// Opening finishes a write left over (here a name chosen when joining,
/// not yet written), which uses it up and moves the clock: that counts only
/// where the fixture says to expect it.
#[tokio::test(flavor = "multi_thread")]
async fn opening_may_change_only_what_the_fixture_expects_it_to() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture");
    make_fixture(&fixture).await.unwrap();
    let bob = open_database(&data_dir(&fixture.join("bob")), "shy.db")
        .await
        .unwrap();
    set_meta_value(&bob, "pending_profile", br#"{"name":"Bob","is_bot":false}"#).unwrap();
    drop(bob);

    let refused = check_fixture(&fixture).await.unwrap_err();
    assert!(
        format!("{refused:#}").contains("lost or changed meta lamport, meta pending_profile"),
        "{refused:#}"
    );

    let mut expected = expected_in(&fixture).unwrap();
    expected["changed_on_open"] = json!({ "bob": ["meta lamport", "meta pending_profile"] });
    write_expected(&fixture, &expected);
    check_fixture(&fixture).await.unwrap();
}

/// What a fixture may excuse is fixed in the code, not in the fixture:
/// only what opening uses up.
#[tokio::test(flavor = "multi_thread")]
async fn a_fixture_may_excuse_only_what_opening_uses_up() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture");
    make_fixture(&fixture).await.unwrap();
    let mut expected = expected_in(&fixture).unwrap();
    expected["changed_on_open"] = json!({ "bob": ["table files"] });
    write_expected(&fixture, &expected);

    let refused = check_fixture(&fixture).await.unwrap_err();

    assert!(
        format!("{refused:#}").contains("no version may change table files on opening"),
        "{refused:#}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_fixture_expects_opening_to_change_must_change() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture");
    make_fixture(&fixture).await.unwrap();
    let mut expected = expected_in(&fixture).unwrap();
    expected["changed_on_open"] = json!({ "bob": ["meta pending_profile"] });
    write_expected(&fixture, &expected);

    let refused = check_fixture(&fixture).await.unwrap_err();

    assert!(
        format!("{refused:#}").contains("meta pending_profile didn't change on opening"),
        "{refused:#}"
    );
}

/// A release's fixture records the kinds an op could hold under its view
/// rules, so that entry of the history can't change afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn the_kinds_a_release_knew_stay_in_the_history() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture");
    make_fixture(&fixture).await.unwrap();
    let made = expected_in(&fixture).unwrap();

    let mut fewer_kinds = made.clone();
    fewer_kinds["kinds"]["Op"].as_array_mut().unwrap().pop();
    write_expected(&fixture, &fewer_kinds);
    let added_later = check_fixture(&fixture).await.unwrap_err();
    let mut renumbered = made;
    renumbered["view_rules"] = json!(VIEW_RULES - 1);
    write_expected(&fixture, &renumbered);
    let left_the_history = check_fixture(&fixture).await.unwrap_err();

    assert!(
        format!("{added_later:#}").contains(&format!("the kinds at view rules {VIEW_RULES} changed")),
        "{added_later:#}"
    );
    assert!(
        format!("{left_the_history:#}").contains(&format!("view rules {} left the history", VIEW_RULES - 1)),
        "{left_the_history:#}"
    );
}

/// A device in the middle of linking keeps a store of its own, which a later
/// version opens too.
#[tokio::test(flavor = "multi_thread")]
async fn a_linking_devices_store_is_checked_like_a_members() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture");
    make_fixture(&fixture).await.unwrap();
    let linking = make_linking_store(&fixture, "phone").await;
    let db = open_database(&linking, "shy.db").await.unwrap();

    db.execute_batch("CREATE INDEX stray ON meta (value)").unwrap();
    let other_schema = check_fixture(&fixture).await.unwrap_err();
    db.execute_batch("DROP INDEX stray").unwrap();
    let real_key = json!({
        "compromised": [],
        "old_keys": [{ "access_key_id": "AKIAREAL", "secret_access_key": "a real secret" }],
        "old_key": "not_checked",
    });
    set_meta_value(&db, KEY_ROTATION_META, &serde_json::to_vec(&real_key).unwrap()).unwrap();
    let real_key_kept = check_fixture(&fixture).await.unwrap_err();
    db.execute_batch("DELETE FROM meta WHERE key = 'storage_rotation'")
        .unwrap();
    drop(db);

    assert!(
        format!("{other_schema:#}").contains("phone.linking: the upgraded store has another schema"),
        "{other_schema:#}"
    );
    assert!(
        format!("{real_key_kept:#}").contains("keeps a bucket key other than the fake ones"),
        "{real_key_kept:#}"
    );
    check_fixture(&fixture).await.unwrap();
}

#[test]
fn a_stray_file_beside_the_fixtures_is_no_fixture() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("0.1.8")).unwrap();
    std::fs::write(dir.path().join("README.md"), "notes").unwrap();

    assert_eq!(fixtures_in(dir.path()).unwrap(), vec![dir.path().join("0.1.8")]);
}

/// Makes a release's fixture, once the scenario holds everything later
/// versions must keep.
async fn keep_fixture(folder: &Path, not_in_the_scenario: &[&str]) -> Result<()> {
    ensure!(
        not_in_the_scenario.is_empty(),
        "the scenario doesn't hold {} yet: fill it in before keeping a release's workspace",
        not_in_the_scenario.join(", ")
    );
    make_fixture(folder).await
}

/// Ada makes the workspace, Bob joins, and both write. Each member's folder
/// keeps its key file beside it, as `data_dir` does.
async fn make_fixture(folder: &Path) -> Result<()> {
    ensure!(!folder.exists(), "{} exists already", folder.display());
    std::fs::create_dir_all(folder)?;
    let objects = Arc::new(InMemory::new());
    let bucket = Bucket::without_signing(objects.clone());
    let ada = create_admin(&folder.join("ada"), &bucket).await;
    let bob = join(&ada, &folder.join("bob"), &bucket, "Bob", false).await;
    let general = channel_id(&ada, "general");
    let welcome = ada.send_message(&general, WELCOME, None)?;
    sync_all(&[&ada, &bob]).await;
    bob.send_message(&general, "Glad to be here", Some(welcome))?;
    sync_all(&[&ada, &bob]).await;

    std::fs::write(folder.join("recovery-kit"), ada.recovery_kit().await?.as_bytes())?;
    let expected = json!({
        "admin": "ada",
        "members": { "ada": snapshot(&ada)?, "bob": snapshot(&bob)? },
        "view_rules": VIEW_RULES,
        "kinds": kinds_as_json(&kinds_now()),
    });
    std::fs::write(
        folder.join("expected.json"),
        serde_json::to_vec_pretty(&expected)?,
    )?;
    for member in [ada, bob] {
        member.shutdown().await?;
    }
    save_bucket(&objects, &folder.join("bucket")).await
}

async fn check_fixture(kept: &Path) -> Result<()> {
    // Opening upgrades a store in place, and git keeps no empty folders.
    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("fixture");
    copy_files(kept, &fixture)?;
    let expected = expected_in(&fixture)?;
    ensure_kinds_kept_in_history(&expected)?;
    let members = members_in(&expected)?;
    let admin = expected["admin"]
        .as_str()
        .context("expected.json names no admin")?;
    let fresh_schema = fresh_schema(dir.path())?;

    // First from the bucket as the release left it, before a member's newer
    // version writes to it.
    let untouched = fake_settings_only(&load_bucket(&fixture.join("bucket")).await?);
    let restored = restore_admin(&fixture, &dir.path().join("restored-first"), untouched).await?;
    let seen_by_admin = members.get(admin).context("the admin isn't a member")?;
    check_sees(admin, &restored, seen_by_admin, "once restored")?;
    restored.shutdown().await?;

    for linking in stores_in(&fixture)?.into_iter().filter(is_linking) {
        open_linking_store(&linking, &fresh_schema)
            .await
            .with_context(|| format!("opening {}", linking.path.display()))?;
    }
    let connect = fake_settings_only(&load_bucket(&fixture.join("bucket")).await?);
    let mut opened = Vec::new();
    for (name, seen) in members {
        let changed = changed_on_open(&expected, name)?;
        let member = open_member(&fixture.join(name), &connect, &fresh_schema, &changed)
            .await
            .with_context(|| format!("opening {name}'s workspace"))?;
        check_sees(name, &member, seen, "once opened")?;
        opened.push((name, member, seen));
    }
    // Everyone is compared before anyone writes, so no one sees another's
    // new message.
    for (name, member, seen) in &opened {
        member.sync().await;
        ensure!(member.status().error.is_none(), "{name} doesn't sync");
        check_sees(name, member, seen, "after syncing")?;
    }
    for (name, member, _) in &opened {
        let general = channel_id(member, "general");
        member.send_message(&general, &format!("{name} wrote after updating"), None)?;
        member.sync().await;
        ensure!(member.status().error.is_none(), "{name} doesn't upload");
    }
    for (_, member, _) in opened {
        member.shutdown().await?;
    }

    let restored = restore_admin(&fixture, &dir.path().join("restored"), connect).await?;
    let texts = texts_in(&restored, &channel_id(&restored, "general"));
    for text in [WELCOME.to_owned(), format!("{admin} wrote after updating")] {
        ensure!(
            texts.contains(&text),
            "the restored admin lacks {text:?}: {texts:?}"
        );
    }
    restored.shutdown().await
}

/// The kinds an op could hold, as a fixture records them.
fn kinds_as_json(kinds: &[KindsOf]) -> Value {
    Value::Object(
        kinds
            .iter()
            .map(|(name, kinds)| ((*name).to_owned(), json!(kinds)))
            .collect(),
    )
}

/// The history's entry for the view rules a fixture was made under must
/// still hold the kinds it recorded: an entry a release used never changes,
/// so new kinds come in a new entry with raised view rules.
fn ensure_kinds_kept_in_history(expected: &Value) -> Result<()> {
    let rules = expected["view_rules"]
        .as_u64()
        .context("expected.json records no view rules")?;
    let (_, kinds) = KINDS_AT_EACH_VIEW_RULES
        .iter()
        .find(|(entry, _)| u64::from(*entry) == rules)
        .with_context(|| format!("view rules {rules} left the history, though a release used them"))?;
    ensure!(
        expected["kinds"] == kinds_as_json(kinds),
        "the kinds at view rules {rules} changed since a release used them: add new kinds in a new \
         entry, with VIEW_RULES raised to it"
    );
    Ok(())
}

/// Every table no rebuild refills, and every table and meta key that holds
/// something, across every store in the fixture.
async fn what_the_fixture_holds(fixture: &Path) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
    let mut kept = BTreeSet::new();
    let mut filled = BTreeSet::new();
    for store in stores_in(fixture)? {
        let db = open_database(&store, "shy.db").await?;
        for (table, rows) in read_rows(&db, &kept_tables(&db, &[])?)? {
            kept.insert(format!("table {table}"));
            if !rows.is_empty() {
                filled.insert(format!("table {table}"));
            }
        }
        for key in set_meta_keys(&db)? {
            filled.insert(format!("meta {key}"));
        }
    }
    Ok((kept, filled))
}

/// A key ending in `/` names a family, filled by any key in it.
fn is_filled(item: &str, filled: &BTreeSet<String>) -> bool {
    match item.ends_with('/') {
        true => filled.iter().any(|key| key.starts_with(item)),
        false => filled.contains(item),
    }
}

async fn restore_admin(fixture: &Path, folder: &Path, connect: Connector) -> Result<Workspace> {
    let kit = std::fs::read_to_string(fixture.join("recovery-kit"))?;
    Workspace::restore_with(&data_dir(folder), &kit, connect, Networking::Offline)
        .await
        .context("restoring from the recovery kit")
}

fn kept_fixtures_folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Each fixture folder in `folder`, leaving out loose files.
fn fixtures_in(folder: &Path) -> Result<Vec<PathBuf>> {
    if !folder.exists() {
        return Ok(Vec::new());
    }
    let mut fixtures = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        if path.is_dir() {
            fixtures.push(path);
        }
    }
    fixtures.sort();
    Ok(fixtures)
}

fn write_expected(fixture: &Path, expected: &Value) {
    std::fs::write(
        fixture.join("expected.json"),
        serde_json::to_vec_pretty(expected).unwrap(),
    )
    .unwrap();
}

/// A store for `device`, linking into `fixture` and holding its link code,
/// beside the folder it will finish in.
async fn make_linking_store(fixture: &Path, device: &str) -> DataDir {
    let linking = data_dir(&fixture.join(device)).linking();
    std::fs::create_dir_all(&linking.path).unwrap();
    let device_key = linking.keys.load_or_create(&linking.path).await.unwrap();
    let store = Store::open(&linking.path.join("shy.db"), &device_key.database_key("shy.db")).unwrap();
    store.set_meta("link_code", b"a code").unwrap();
    linking
}

fn expected_in(fixture: &Path) -> Result<Value> {
    let bytes = std::fs::read(fixture.join("expected.json")).context("reading expected.json")?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn members_in(expected: &Value) -> Result<&Map<String, Value>> {
    expected["members"]
        .as_object()
        .context("expected.json lists no members")
}
