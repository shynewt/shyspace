//! What the kept workspace must hold: every table no rebuild refills and
//! every meta key the code names, so later versions are checked against
//! each. No release keeps a fixture until the scenario fills them all, but
//! for the few no fixture can hold, named with their reasons.

use std::{collections::BTreeSet, path::Path};

use anyhow::{Result, ensure};

use super::{
    fixture_meta_keys::meta_keys_in_the_code,
    fixture_scenario::make_fixture,
    fixture_stores::{kept_tables, open_database, read_rows, set_meta_keys, stores_in},
    support::data_dir,
};
use crate::{storage::Store, workspace::DataDir};

/// What the scenario doesn't hold yet. Empty once the scenario is complete,
/// and until then no release keeps a fixture.
pub const NOT_IN_THE_SCENARIO_YET: &[&str] = &[];

/// What no fixture can hold, each with the reason.
const NEVER_IN_A_FIXTURE: &[(&str, &str)] = &[(
    "meta recovery_oversized_generation",
    "set only once the recovery snapshot outgrows the 32 MiB a bucket object may hold, and then the \
     recovery kit can't restore the workspace, which every check does",
)];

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

/// Makes a release's fixture, once the scenario holds everything later
/// versions must keep.
pub async fn keep_fixture(folder: &Path, not_in_the_scenario: &[&str]) -> Result<()> {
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
