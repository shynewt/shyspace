//! Workspaces a release made, kept in `tests/fixtures/<version>/`, and what
//! every later version must still do with them: restore the admin from the
//! recovery kit, open and upgrade every store, keep what no rebuild can make
//! again, end with the schema a new store has, show each member what they
//! saw, sync, write, and restore again. Each fixture also pins the kinds an
//! op could hold under its view rules. A release's fixture is made from its
//! tag by the ignored `make_this_versions_fixture` (see
//! `docs/development.md`).
//!
//! A fixture holds fake bucket settings and an in-memory bucket's objects,
//! never real credentials.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use super::{
    fixture_check::{check_fixture, expected_in},
    fixture_meta_keys::meta_keys_in_the_code,
    fixture_opening::KEY_ROTATION_META,
    fixture_scenario::make_fixture,
    fixture_stores::{
        copy_files, kept_tables, open_database, read_rows, set_meta_keys, set_meta_value, stores_in,
    },
    support::data_dir,
};
use crate::{
    storage::{Store, VIEW_RULES},
    workspace::DataDir,
};

/// What the scenario doesn't hold yet. Empty once the scenario is complete,
/// and until then no release keeps a fixture.
const NOT_IN_THE_SCENARIO_YET: &[&str] = &[];

/// What no fixture can hold, each with the reason.
const NEVER_IN_A_FIXTURE: &[(&str, &str)] = &[(
    "meta recovery_oversized_generation",
    "set only once the recovery snapshot outgrows the 32 MiB a bucket object may hold, and then the \
     recovery kit can't restore the workspace, which every check does",
)];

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
    let needed: BTreeSet<String> = meta_keys_in_the_code()
        .unwrap()
        .into_iter()
        .map(|key| format!("meta {key}"))
        .chain(kept)
        .collect();
    ensure_exceptions_hold(&needed, &filled, NEVER_IN_A_FIXTURE).unwrap();
    let unfilled: Vec<&String> = needed
        .iter()
        .filter(|item| !is_filled(item, &filled))
        .filter(|item| !NEVER_IN_A_FIXTURE.iter().any(|(never, _)| never == item))
        .collect();
    assert_eq!(
        unfilled, NOT_IN_THE_SCENARIO_YET,
        "every table no rebuild refills and every meta key needs data in the scenario, \
         so later versions are checked against it"
    );
}

/// An exception can't hide something the scenario fills, or outlive what
/// it names, so the list can't grow quietly.
#[test]
fn an_exception_names_something_in_the_code_no_scenario_fills() {
    let needed = BTreeSet::from(["meta outgrown".to_owned()]);
    let exceptions = [("meta outgrown", "too large for a fixture")];

    ensure_exceptions_hold(&needed, &BTreeSet::new(), &exceptions).unwrap();
    let filled_now = ensure_exceptions_hold(&needed, &needed, &exceptions).unwrap_err();
    let gone = ensure_exceptions_hold(&BTreeSet::new(), &BTreeSet::new(), &exceptions).unwrap_err();

    assert!(
        filled_now
            .to_string()
            .contains("the scenario fills meta outgrown"),
        "{filled_now:#}"
    );
    assert!(
        gone.to_string()
            .contains("meta outgrown is no longer in the code"),
        "{gone:#}"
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
    expected["changed_on_open"]["bob"] = json!(["meta lamport", "meta pending_profile"]);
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
    expected["changed_on_open"]["bob"] = json!(["table files"]);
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
    expected["changed_on_open"]["bob"] = json!(["meta pending_profile"]);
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
    let linking = data_dir(&fixture.join("tablet")).linking();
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
        format!("{other_schema:#}").contains("tablet.linking: the upgraded store has another schema"),
        "{other_schema:#}"
    );
    assert!(
        format!("{real_key_kept:#}").contains("keeps a bucket key other than the fake ones"),
        "{real_key_kept:#}"
    );
    check_fixture(&fixture).await.unwrap();
}

/// A link a release left in progress either goes on or ends with nothing
/// of it left, never stuck on what the older version kept.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_left_in_progress_goes_on_or_ends_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture");
    make_fixture(&fixture).await.unwrap();
    check_fixture(&fixture).await.unwrap();
    let tablet = data_dir(&fixture.join("tablet")).linking();
    let db = open_database(&tablet, "shy.db").await.unwrap();

    db.execute_batch("DELETE FROM meta WHERE key = 'link_started_ms'")
        .unwrap();
    drop(db);
    let stuck = check_fixture(&fixture).await.unwrap_err();

    assert!(
        format!("{stuck:#}").contains("tablet: the link neither goes on nor ends"),
        "{stuck:#}"
    );
}

/// A store no member opens here, such as the tablet's, which waits for its
/// link, or a restore that hadn't caught up, still opens and upgrades.
#[tokio::test(flavor = "multi_thread")]
async fn every_store_opens_not_only_the_members() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture");
    make_fixture(&fixture).await.unwrap();
    let mut refusals = Vec::new();
    for store in ["tablet", "ada-restoring"] {
        let db = open_database(&data_dir(&fixture.join(store)), "shy.db")
            .await
            .unwrap();
        db.execute_batch("CREATE INDEX stray ON meta (value)").unwrap();
        refusals.push(check_fixture(&fixture).await.unwrap_err());
        db.execute_batch("DROP INDEX stray").unwrap();
    }

    for (store, refused) in ["tablet", "ada-restoring"].iter().zip(refusals) {
        assert!(
            format!("{refused:#}").contains(&format!("{store}: the upgraded store has another schema")),
            "{refused:#}"
        );
    }
}

/// Someone signed as the phone, which warns it for good: a later version
/// must still warn it, and no device the fixture doesn't name.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_someone_signed_as_stays_warned_and_no_other_is() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture");
    make_fixture(&fixture).await.unwrap();
    let unexpected = dir.path().join("unexpected");
    copy_files(&fixture, &unexpected).unwrap();
    let mut expected = expected_in(&unexpected).unwrap();
    expected["signed_as"] = json!([]);
    write_expected(&unexpected, &expected);
    let forgotten = dir.path().join("forgotten");
    copy_files(&fixture, &forgotten).unwrap();
    let phone = open_database(&data_dir(&forgotten.join("phone")), "shy.db")
        .await
        .unwrap();
    phone
        .execute_batch("DELETE FROM meta WHERE key = 'signed_as_this_device'")
        .unwrap();
    drop(phone);

    let warned_unexpectedly = check_fixture(&unexpected).await.unwrap_err();
    let warning_forgotten = check_fixture(&forgotten).await.unwrap_err();

    assert!(
        format!("{warned_unexpectedly:#}")
            .contains("phone warns that someone signed as it, which the fixture doesn't expect"),
        "{warned_unexpectedly:#}"
    );
    assert!(
        format!("{warning_forgotten:#}").contains("phone stopped warning that someone signed as it"),
        "{warning_forgotten:#}"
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

/// Each exception still names something the code has, which the scenario
/// doesn't fill.
fn ensure_exceptions_hold(
    needed: &BTreeSet<String>,
    filled: &BTreeSet<String>,
    exceptions: &[(&str, &str)],
) -> Result<()> {
    for (item, _) in exceptions {
        ensure!(
            needed.contains(*item),
            "{item} is no longer in the code: take it off NEVER_IN_A_FIXTURE"
        );
        ensure!(
            !is_filled(item, filled),
            "the scenario fills {item}: take it off NEVER_IN_A_FIXTURE"
        );
    }
    Ok(())
}

/// A key ending in `/` names a family, filled by any key in it.
fn is_filled(item: &str, filled: &BTreeSet<String>) -> bool {
    match item.ends_with('/') {
        true => filled.iter().any(|key| key.starts_with(item)),
        false => filled.contains(item),
    }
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
