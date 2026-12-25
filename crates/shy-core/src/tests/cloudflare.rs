//! Setting up storage at Cloudflare with one code: what it makes, going on
//! after a failure, leaving nothing behind, and what the code must never do.

use std::sync::Mutex;

use super::{
    cloudflare_api::{ACCOUNT, CODE, CODE_ID, CloudflareApi, FaultKind, IN_AN_HOUR, answer, refusal},
    r2::R2,
};
use crate::{
    Networking,
    cloudflare::{CloudflareSetup, Place, SetUp, SetupStep},
    workspaces::{DeviceKeys, Workspaces},
};

struct Desk {
    _root: tempfile::TempDir,
    r2: R2,
    api: CloudflareApi,
    workspaces: Workspaces,
}

impl Desk {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let keys = root.path().join("keys");
        std::fs::create_dir_all(&keys).unwrap();
        let r2 = R2::new();
        Self {
            api: CloudflareApi::start(&r2).await,
            workspaces: Workspaces::with_connector(
                root.path().join("app"),
                DeviceKeys::Files(keys),
                r2.connector(),
            ),
            r2,
            _root: root,
        }
    }

    fn setup(&self, place: Place) -> CloudflareSetup {
        CloudflareSetup::at(&self.api.address, CODE, place, "Acme", "Ada").unwrap()
    }

    async fn run(&self, setup: &mut CloudflareSetup) -> anyhow::Result<SetUp> {
        setup.run(&self.workspaces, Networking::Offline, |_| {}).await
    }

    /// Runs a setup that must fail; how it says so.
    async fn failure(&self, setup: &mut CloudflareSetup) -> String {
        match self.run(setup).await {
            Ok(_) => panic!("the setup should have failed"),
            Err(error) => format!("{error:#}"),
        }
    }

    fn assert_nothing_is_left(&self) {
        let state = self.api.state();
        assert!(state.bucket.is_none(), "{:?}", state.bucket);
        assert!(state.keys.is_empty(), "{:?}", state.keys);
        assert!(!state.is_code_there);
    }
}

/// The calls that make something, each of which can lose its answer.
fn making_calls() -> [String; 3] {
    [
        format!("POST /accounts/{ACCOUNT}/r2/buckets"),
        format!("POST /accounts/{ACCOUNT}/tokens"),
        "/lock".to_owned(),
    ]
}

fn deleting_the_code() -> String {
    format!("DELETE /accounts/{ACCOUNT}/tokens/{CODE_ID}")
}

#[tokio::test]
async fn one_code_makes_a_locked_bucket_with_two_keys_and_the_workspace() {
    let desk = Desk::new().await;
    let steps = Mutex::new(Vec::new());
    let mut setup = desk.setup(Place::Eu);

    let made = setup
        .run(&desk.workspaces, Networking::Offline, |step| {
            steps.lock().unwrap().push(step);
        })
        .await
        .unwrap();

    assert!(made.is_code_deleted);
    assert_eq!(
        *steps.lock().unwrap(),
        [
            SetupStep::LimitCode,
            SetupStep::MakeStorage,
            SetupStep::MakeKeys,
            SetupStep::ProtectMessages,
            SetupStep::CreateWorkspace,
            SetupStep::DeleteCode,
        ]
    );
    let state = desk.api.state();
    assert!(!state.is_code_there);
    let (bucket, jurisdiction) = state.bucket.clone().unwrap();
    assert_eq!(jurisdiction.as_deref(), Some("eu"));
    assert_eq!(
        state.locked_folders,
        [format!("{}/ops/", made.workspace.workspace_id())]
    );
    assert_eq!(state.keys.len(), 2);
    for (_, key) in &state.keys {
        let resources = key["policies"][0]["resources"].as_object().unwrap();
        let only = format!("com.cloudflare.edge.r2.bucket.{ACCOUNT}_eu_{bucket}");
        assert_eq!(resources.keys().collect::<Vec<_>>(), [&only]);
    }
    let settings = made.workspace.storage_settings().unwrap();
    assert_eq!(
        settings.endpoint,
        format!("https://{ACCOUNT}.eu.r2.cloudflarestorage.com")
    );
    assert_eq!(settings.bucket, bucket);
    // Members get the key that only reads.
    let members_key = state.keys.iter().find(|(id, _)| *id == settings.access_key_id);
    assert!(
        members_key.unwrap().1["name"]
            .as_str()
            .unwrap()
            .starts_with("shyspace members")
    );
}

#[tokio::test]
async fn a_bucket_kept_anywhere_has_the_plain_address() {
    let desk = Desk::new().await;

    let made = desk.run(&mut desk.setup(Place::Anywhere)).await.unwrap();

    let settings = made.workspace.storage_settings().unwrap();
    assert_eq!(
        settings.endpoint,
        format!("https://{ACCOUNT}.r2.cloudflarestorage.com")
    );
    let key = desk.api.state().keys[0].1.to_string();
    assert!(key.contains(&format!("{ACCOUNT}_default_")), "{key}");
}

#[tokio::test]
async fn the_code_is_limited_to_an_hour_before_anything_is_made() {
    let desk = Desk::new().await;
    desk.api.fail_once(
        "/r2/buckets",
        FaultKind::Answer(refusal("500 Internal Server Error", 1, "no")),
    );

    desk.failure(&mut desk.setup(Place::Eu)).await;

    let state = desk.api.state();
    assert_eq!(state.code_expiry.as_deref(), Some(IN_AN_HOUR));
    let changes: Vec<_> = state.calls.iter().filter(|call| call.method != "GET").collect();
    assert_eq!(changes[0].method, "PUT");
    assert!(changes[0].path.contains("/tokens/"), "{changes:?}");
    assert_eq!(changes.len(), 2, "{changes:?}");
}

#[tokio::test]
async fn a_code_that_ends_sooner_keeps_its_end() {
    let desk = Desk::new().await;
    desk.api.state().code_expiry = Some("2020-01-01T00:00:00Z".into());

    desk.run(&mut desk.setup(Place::Eu)).await.unwrap();

    assert_eq!(
        desk.api.state().code_expiry.as_deref(),
        Some("2020-01-01T00:00:00Z")
    );
}

#[tokio::test]
async fn a_setup_goes_on_after_a_lost_answer_and_makes_nothing_twice() {
    for call in making_calls() {
        let desk = Desk::new().await;
        desk.api.fail_once(&call, FaultKind::LostAnswer);
        let mut setup = desk.setup(Place::Eu);

        let failure = desk.failure(&mut setup).await;
        assert!(failure.starts_with("Cloudflare didn't answer."), "{failure}");
        let made = desk.run(&mut setup).await.unwrap();

        assert!(made.is_code_deleted);
        assert_eq!(desk.api.state().keys.len(), 2, "after losing {call}");
    }
}

#[tokio::test]
async fn undoing_a_failed_setup_leaves_nothing_in_the_account() {
    for call in making_calls() {
        let desk = Desk::new().await;
        desk.api.fail_once(&call, FaultKind::LostAnswer);
        let mut setup = desk.setup(Place::Eu);
        desk.failure(&mut setup).await;

        assert!(setup.undo(&desk.workspaces).await.unwrap());

        desk.assert_nothing_is_left();
    }
}

#[tokio::test]
async fn an_undo_before_cloudflare_answered_says_the_code_is_still_there() {
    let desk = Desk::new().await;
    desk.api.fail_once("/accounts", FaultKind::LostAnswer);
    let mut setup = desk.setup(Place::Eu);
    desk.failure(&mut setup).await;

    assert!(!setup.undo(&desk.workspaces).await.unwrap());
}

#[tokio::test]
async fn an_undo_that_fails_says_what_is_left_and_can_be_tried_again() {
    let desk = Desk::new().await;
    desk.api.fail_once("/lock", FaultKind::LostAnswer);
    let mut setup = desk.setup(Place::Eu);
    desk.failure(&mut setup).await;
    let bucket = desk.api.state().bucket.clone().unwrap().0;
    desk.api.fail_once("/lock", FaultKind::LostAnswer);

    let failure = format!("{:#}", setup.undo(&desk.workspaces).await.unwrap_err());
    assert!(failure.contains(&bucket), "{failure}");
    assert!(desk.api.state().is_code_there);
    assert!(setup.undo(&desk.workspaces).await.unwrap());

    desk.assert_nothing_is_left();
}

#[tokio::test]
async fn a_code_that_cant_be_deleted_doesnt_cost_the_workspace() {
    let desk = Desk::new().await;
    let mut setup = desk.setup(Place::Eu);
    let refused = refusal("500 Internal Server Error", 1, "no");
    desk.api
        .fail_once(&deleting_the_code(), FaultKind::Answer(refused));

    let made = desk.run(&mut setup).await.unwrap();

    assert!(!made.is_code_deleted);
    assert_eq!(desk.workspaces.open_workspaces().len(), 1);
}

#[tokio::test]
async fn a_code_with_a_permission_missing_makes_nothing() {
    for (missing, can_delete_itself) in [
        ("Workers R2 Storage Write", true),
        ("Account API Tokens Write", false),
    ] {
        let desk = Desk::new().await;
        desk.api.state().code_rights.retain(|right| *right != missing);
        let mut setup = desk.setup(Place::Eu);

        let failure = desk.failure(&mut setup).await;

        assert!(
            failure.starts_with("This code is missing a permission."),
            "{failure}"
        );
        assert_eq!(setup.undo(&desk.workspaces).await.unwrap(), can_delete_itself);
        let state = desk.api.state();
        assert!(state.bucket.is_none() && state.keys.is_empty());
        assert_eq!(state.is_code_there, !can_delete_itself);
    }
}

#[tokio::test]
async fn a_workspace_that_failed_halfway_is_made_again_and_leaves_no_copy() {
    let desk = Desk::new().await;
    let mut setup = desk.setup(Place::Eu);
    let first_id = setup.workspace_id().to_owned();
    let folder = desk.workspaces.folder(&first_id).unwrap().path;
    crate::workspace::CUT_SHORT_CREATES.lock().unwrap().push(folder);

    desk.failure(&mut setup).await;
    assert!(desk.workspaces.list().unwrap().is_empty());
    let made = desk.run(&mut setup).await.unwrap();

    assert_ne!(made.workspace.workspace_id(), first_id);
    assert_eq!(desk.workspaces.list().unwrap().len(), 1);
    assert_eq!(
        desk.api.state().locked_folders,
        [format!("{}/ops/", made.workspace.workspace_id())]
    );
}

#[tokio::test]
async fn undoing_empties_the_bucket_first() {
    let desk = Desk::new().await;
    let mut setup = desk.setup(Place::Eu);
    desk.api.fail_once("/lock", FaultKind::LostAnswer);
    desk.failure(&mut setup).await;
    desk.r2.put_object("access-check-1/probe", b"left".to_vec()).await;

    assert!(setup.undo(&desk.workspaces).await.unwrap());

    desk.assert_nothing_is_left();
    assert!(desk.r2.everything().await.is_empty());
}

#[tokio::test]
async fn an_undo_goes_on_when_the_bucket_is_gone_already() {
    let desk = Desk::new().await;
    let mut setup = desk.setup(Place::Eu);
    desk.api.fail_once("/lock", FaultKind::LostAnswer);
    desk.failure(&mut setup).await;
    let bucket = desk.api.state().bucket.clone().unwrap().0;
    let deleting = format!("DELETE /accounts/{ACCOUNT}/r2/buckets/{bucket}");
    desk.api.fail_once(&deleting, FaultKind::LostAnswer);
    assert!(setup.undo(&desk.workspaces).await.is_err());

    assert!(setup.undo(&desk.workspaces).await.unwrap());

    desk.assert_nothing_is_left();
}

#[tokio::test]
async fn undoing_with_a_code_that_ended_says_what_to_delete_by_hand_and_is_over() {
    let desk = Desk::new().await;
    let mut setup = desk.setup(Place::Eu);
    desk.api.fail_once("/lock", FaultKind::LostAnswer);
    desk.failure(&mut setup).await;
    assert!(setup.can_go_on());
    desk.api.state().is_code_there = false;

    let failure = format!("{:#}", setup.undo(&desk.workspaces).await.unwrap_err());

    assert!(failure.starts_with("The code no longer works"), "{failure}");
    assert!(!setup.can_go_on());
}

#[tokio::test]
async fn a_setup_goes_on_after_an_undo_that_stopped_halfway() {
    let desk = Desk::new().await;
    let mut setup = desk.setup(Place::Eu);
    desk.api.fail_once("/lock", FaultKind::LostAnswer);
    desk.failure(&mut setup).await;
    let listing = format!("GET /accounts/{ACCOUNT}/tokens?per_page=50&page=1");
    desk.api.fail_once(&listing, FaultKind::LostAnswer);
    assert!(setup.undo(&desk.workspaces).await.is_err());

    desk.run(&mut setup).await.unwrap();

    assert_eq!(desk.api.state().keys.len(), 2);
}

#[tokio::test]
async fn undoing_a_finished_setup_only_deletes_the_code() {
    let desk = Desk::new().await;
    let mut setup = desk.setup(Place::Eu);
    let refused = refusal("500 Internal Server Error", 1, "no");
    desk.api
        .fail_once(&deleting_the_code(), FaultKind::Answer(refused));
    desk.run(&mut setup).await.unwrap();

    assert!(setup.undo(&desk.workspaces).await.unwrap());

    let state = desk.api.state();
    assert!(!state.is_code_there);
    assert!(state.bucket.is_some());
    assert_eq!(state.keys.len(), 2);
    assert_eq!(state.locked_folders.len(), 1);
}

#[tokio::test]
async fn an_account_without_r2_says_to_turn_it_on_and_then_goes_on() {
    let desk = Desk::new().await;
    let off = refusal("403 Forbidden", 10_042, "Please enable R2");
    desk.api.fail_once("/r2/buckets", FaultKind::Answer(off));
    let mut setup = desk.setup(Place::Eu);

    let failure = desk.failure(&mut setup).await;

    assert_eq!(
        failure,
        "R2 isn't turned on in your Cloudflare account. Turn it on, then try again."
    );
    desk.run(&mut setup).await.unwrap();
}

#[tokio::test]
async fn no_failure_shows_the_code_or_a_key() {
    let secret = "cfat_a-new-keys-value";
    let unreadable = answer("200 OK", &serde_json::json!({ "result": { "value": secret } }));
    for reply in [unreadable, refusal("401 Unauthorized", 1000, "Invalid")] {
        let desk = Desk::new().await;
        let making = format!("POST /accounts/{ACCOUNT}/tokens");
        desk.api.fail_once(&making, FaultKind::Answer(reply));

        let failure = desk.failure(&mut desk.setup(Place::Eu)).await;

        assert!(!failure.contains(secret), "{failure}");
        assert!(!failure.contains(CODE), "{failure}");
        for made in &desk.api.state().secrets {
            assert!(!failure.contains(made), "{failure}");
        }
    }
}

#[tokio::test]
async fn a_redirect_never_gets_the_code() {
    let desk = Desk::new().await;
    let elsewhere = CloudflareApi::start(&desk.r2).await;
    let redirect = format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: {}/accounts\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        elsewhere.address
    );
    desk.api.fail_once("/accounts", FaultKind::Answer(redirect));

    desk.failure(&mut desk.setup(Place::Eu)).await;

    assert!(elsewhere.state().calls.is_empty());
}

#[tokio::test]
async fn an_account_id_that_isnt_one_never_becomes_an_address() {
    let desk = Desk::new().await;
    desk.api.state().account = "evil.example/".into();

    desk.failure(&mut desk.setup(Place::Eu)).await;

    assert_eq!(desk.api.state().calls.len(), 1);
}

#[tokio::test]
async fn an_endless_answer_is_cut_off() {
    let desk = Desk::new().await;
    let endless = answer("200 OK", &serde_json::json!("x".repeat(5 * 1024 * 1024)));
    desk.api.fail_once("/accounts", FaultKind::Answer(endless));

    let failure = desk.failure(&mut desk.setup(Place::Eu)).await;

    assert_eq!(failure, "Cloudflare's answer is too large");
}
