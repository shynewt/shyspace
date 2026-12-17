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

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{
    fixture_check::{check_fixture, expected_in},
    fixture_coverage::{NOT_IN_THE_SCENARIO_YET, keep_fixture},
    fixture_opening::KEY_ROTATION_META,
    fixture_scenario::make_fixture,
    fixture_stores::{copy_files, open_database, schema_made_under, set_meta_value, stores_in},
    support::data_dir,
};
use crate::storage::{RELEASED_SCHEMAS, Store, VIEW_RULES};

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

/// So a kept fixture and the schema its release pinned can't drift apart.
#[tokio::test(flavor = "multi_thread")]
async fn every_kept_fixture_was_made_under_its_releases_schema() {
    for fixture in fixtures_in(&kept_fixtures_folder()).unwrap() {
        ensure_made_under_its_releases_schema(&fixture, RELEASED_SCHEMAS)
            .await
            .unwrap_or_else(|error| panic!("{}: {error:#}", fixture.display()));
    }
}

/// A release pins its schema before it is tagged and keeps its fixture
/// after, so from the next version on, one without a fixture is missing.
#[test]
fn every_earlier_release_keeps_a_fixture() {
    let kept: Vec<String> = fixtures_in(&kept_fixtures_folder())
        .unwrap()
        .iter()
        .filter_map(|fixture| Some(fixture.file_name()?.to_str()?.to_string()))
        .collect();
    let missing = releases_missing_a_fixture(RELEASED_SCHEMAS, &kept, env!("CARGO_PKG_VERSION")).unwrap();
    assert!(missing.is_empty(), "no fixture kept for {missing:?}");
}

/// A release is pinned before it is tagged, so a version newer than every
/// pin is one whose bump didn't add its own.
#[test]
fn this_version_is_no_newer_than_every_pin() {
    let version = env!("CARGO_PKG_VERSION");
    let is_unpinned = is_newer_than_every_pin(RELEASED_SCHEMAS, version).unwrap();
    assert!(!is_unpinned, "{version} has no pin in RELEASED_SCHEMAS");
}

#[test]
fn a_version_past_the_newest_pin_is_unpinned() {
    let released = [("0.1.8", 16, "pinned"), ("0.1.10", 17, "pinned")];

    assert!(!is_newer_than_every_pin(&released, "0.1.9").unwrap());
    assert!(!is_newer_than_every_pin(&released, "0.1.10").unwrap());
    assert!(is_newer_than_every_pin(&released, "0.1.11").unwrap());
    assert!(is_newer_than_every_pin(&[], "0.1.8").unwrap());
}

#[test]
fn only_a_release_older_than_this_version_needs_a_fixture() {
    let released = [("0.1.8", 16, "pinned"), ("0.1.10", 17, "pinned")];
    let kept = ["0.1.8".to_string()];

    assert!(
        releases_missing_a_fixture(&released, &[], "0.1.8")
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        releases_missing_a_fixture(&released, &[], "0.1.9").unwrap(),
        ["0.1.8"]
    );
    assert_eq!(
        releases_missing_a_fixture(&released, &kept, "0.1.11").unwrap(),
        ["0.1.10"]
    );
    assert!(releases_missing_a_fixture(&released, &kept, "0.1.9-beta").is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fixture_made_under_another_schema_than_its_release_pinned_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("9.9.9");
    let store = data_dir(&fixture.join("ada"));
    std::fs::create_dir_all(&store.path).unwrap();
    let device_key = store.keys.load_or_create(&store.path).await.unwrap();
    drop(Store::open(&store.path.join("shy.db"), &device_key.database_key("shy.db")).unwrap());
    let (steps, fingerprint) = schema_made_under(&store).await.unwrap();

    let pinned = [("9.9.9", steps, fingerprint.as_str())];
    let pinned_otherwise = [("9.9.9", steps, "00")];
    let pinned_for_another_release = [("9.9.8", steps, fingerprint.as_str())];

    ensure_made_under_its_releases_schema(&fixture, &pinned)
        .await
        .unwrap();
    let otherwise = ensure_made_under_its_releases_schema(&fixture, &pinned_otherwise)
        .await
        .unwrap_err();
    let unpinned = ensure_made_under_its_releases_schema(&fixture, &pinned_for_another_release)
        .await
        .unwrap_err();
    assert!(
        otherwise.to_string().contains("not its release's"),
        "{otherwise:#}"
    );
    assert!(
        unpinned.to_string().contains("no schema in RELEASED_SCHEMAS"),
        "{unpinned:#}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fixture_made_now_passes_every_check() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("fixture");
    make_fixture(&fixture).await.unwrap();
    check_fixture(&fixture).await.unwrap();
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

/// The releases in `released` older than `this_version` with no fixture
/// among `kept`.
fn releases_missing_a_fixture(
    released: &[(&str, usize, &str)],
    kept: &[String],
    this_version: &str,
) -> Result<Vec<String>> {
    let this_version = version_numbers(this_version)?;
    let mut missing = Vec::new();
    for (release, ..) in released {
        if version_numbers(release)? < this_version && !kept.iter().any(|name| name == release) {
            missing.push(release.to_string());
        }
    }
    Ok(missing)
}

fn is_newer_than_every_pin(released: &[(&str, usize, &str)], this_version: &str) -> Result<bool> {
    let this_version = version_numbers(this_version)?;
    for (release, ..) in released {
        if version_numbers(release)? >= this_version {
            return Ok(false);
        }
    }
    Ok(true)
}

fn version_numbers(version: &str) -> Result<Vec<u64>> {
    let not_a_version = || format!("{version} isn't a version like 0.1.8");
    let numbers = version
        .split('.')
        .map(|part| part.parse().with_context(not_a_version))
        .collect::<Result<Vec<u64>>>()?;
    ensure!(numbers.len() == 3, not_a_version());
    Ok(numbers)
}

/// Every store in `fixture` was made with the steps and fingerprint
/// `released` pins for the version the fixture's folder is named after.
async fn ensure_made_under_its_releases_schema(
    fixture: &Path,
    released: &[(&str, usize, &str)],
) -> Result<()> {
    let version = fixture
        .file_name()
        .and_then(|name| name.to_str())
        .context("a fixture's folder name isn't text")?;
    let (_, steps, fingerprint) = released
        .iter()
        .find(|(released, ..)| *released == version)
        .with_context(|| format!("{version} has no schema in RELEASED_SCHEMAS"))?;
    // Even reading a store writes beside it, and other checks copy the same
    // kept folder at the same time.
    let dir = tempfile::tempdir()?;
    copy_files(fixture, dir.path())?;
    for store in stores_in(dir.path())? {
        let made_under = schema_made_under(&store).await?;
        ensure!(
            made_under == (*steps, fingerprint.to_string()),
            "{} was made under {made_under:?}, not its release's",
            store.path.file_name().unwrap_or_default().display()
        );
    }
    Ok(())
}

fn write_expected(fixture: &Path, expected: &Value) {
    std::fs::write(
        fixture.join("expected.json"),
        serde_json::to_vec_pretty(expected).unwrap(),
    )
    .unwrap();
}
