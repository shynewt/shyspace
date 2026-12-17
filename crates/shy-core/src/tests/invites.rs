//! Invites: single use, approved by the admin, expiring, revocable.

use std::{path::Path, time::Duration};

use super::support::*;
use crate::{JoinCancel, Workspace, transport::bucket::Bucket, views::InviteState};

fn invite_state(admin: &crate::Workspace, token: &str) -> InviteState {
    admin
        .invites()
        .unwrap()
        .into_iter()
        .find(|invite| invite.token == token)
        .unwrap()
        .state
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_waits_for_the_admin_to_approve_it() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let invite = admin
        .create_test_invite("for Bob", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &root.path().join("bob"), &bucket, "Bob", false);

    wait_for_request(&admin, &token).await;
    let request = admin
        .invites()
        .unwrap()
        .into_iter()
        .find(|invite| invite.token == token)
        .unwrap();
    assert_eq!(request.label, "for Bob");
    assert_eq!(request.requester_name.as_deref(), Some("Bob"));
    for _ in 0..5 {
        admin.sync().await;
    }
    assert!(!joining.is_finished(), "nobody gets in without approval");
    assert_eq!(
        admin
            .members()
            .unwrap()
            .iter()
            .filter(|member| member.active)
            .count(),
        1
    );

    admin.approve_invite(&token).await.unwrap();
    let bob = joining.await.unwrap().unwrap();
    assert_eq!(invite_state(&admin, &token), InviteState::Accepted);
    sync_all(&[&admin, &bob]).await;
    assert!(
        admin
            .members()
            .unwrap()
            .iter()
            .any(|member| member.name == "Bob" && member.active)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rejected_requester_is_told_so() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let invite = admin.create_test_invite("", Duration::from_secs(600)).unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &root.path().join("mallory"), &bucket, "Mallory", false);
    wait_for_request(&admin, &token).await;

    admin.reject_invite(&token).await.unwrap();
    let error = joining.await.unwrap().err().unwrap();
    assert!(error.to_string().contains("declined"), "{error}");
    assert_eq!(invite_state(&admin, &token), InviteState::Rejected);
}

async fn create_named(dir: &Path, bucket: &Bucket, workspace_name: &str) -> anyhow::Result<Workspace> {
    Workspace::create_with(
        &data_dir(dir),
        TEST_WORKSPACE_ID.into(),
        workspace_name,
        crate::Profile {
            name: "Ada",
            is_bot: false,
        },
        test_bucket_config(),
        connector(bucket),
        crate::Networking::Offline,
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_name_past_the_limit_is_refused_and_one_at_it_can_be_joined() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let longest = "\u{1d11e}".repeat(crate::config::MAX_WORKSPACE_NAME_CHARS);

    let error = create_named(&root.path().join("ada"), &bucket, &format!("{longest}w"))
        .await
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("workspace name"), "{error:#}");
    assert!(!root.path().join("ada").exists());

    let admin = create_named(&root.path().join("ada"), &bucket, &longest)
        .await
        .unwrap();
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    assert_eq!(bob.name(), longest);
}

/// The workspace name an invite brings is bounded like any other, so one
/// past the limit is refused before the admin is asked.
#[tokio::test(flavor = "multi_thread")]
async fn an_invite_naming_the_workspace_past_the_limit_is_refused_before_asking() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    // Short-lived, so a join that asks anyway fails fast rather than waiting.
    let mut invite = admin
        .create_test_invite("for Bob", Duration::from_secs(60))
        .unwrap();
    invite.workspace_name = "w".repeat(crate::config::MAX_WORKSPACE_NAME_CHARS + 1);
    let token = invite.token.clone();

    let error = start_join(invite, &root.path().join("bob"), &bucket, "Bob", false)
        .await
        .unwrap()
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("workspace name"), "{error:#}");
    assert_eq!(bucket.invite_request(&token).await.unwrap(), None);
    assert!(!root.path().join("bob").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invite_works_only_once() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let invite = admin.create_test_invite("", Duration::from_secs(3)).unwrap();
    let token = invite.token.clone();
    let first = start_join(invite.clone(), &root.path().join("bob"), &bucket, "Bob", false);
    wait_for_request(&admin, &token).await;
    admin.approve_invite(&token).await.unwrap();
    first.await.unwrap().unwrap();

    let second = start_join(invite, &root.path().join("eve"), &bucket, "Eve", false);
    while !second.is_finished() {
        admin.sync().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        second.await.unwrap().is_err(),
        "a used invite must not let a second person in"
    );
    assert!(!admin.members().unwrap().iter().any(|member| member.name == "Eve"));
}

#[tokio::test(flavor = "multi_thread")]
async fn revoked_and_expired_invites_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;

    let revoked = admin.create_test_invite("", Duration::from_secs(600)).unwrap();
    admin.revoke_invite(&revoked.token).await.unwrap();
    let _waiting = start_join(revoked.clone(), &root.path().join("bob"), &bucket, "Bob", false);
    for _ in 0..10 {
        admin.sync().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(invite_state(&admin, &revoked.token), InviteState::Revoked);
    assert!(admin.approve_invite(&revoked.token).await.is_err());

    let expired = admin.create_test_invite("", Duration::from_millis(1)).unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    let refused = start_join(
        expired.clone(),
        &root.path().join("carol"),
        &bucket,
        "Carol",
        false,
    );
    let error = refused.await.unwrap().err().unwrap();
    assert!(error.to_string().contains("expired"), "{error}");
    assert_eq!(invite_state(&admin, &expired.token), InviteState::Expired);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_admin_manages_invites() {
    let (_root, _bucket, _admin, bob) = admin_and_bob().await;
    assert!(bob.create_test_invite("", Duration::from_secs(600)).is_err());
    assert!(bob.invites().is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_sees_the_safety_code_the_joiner_sees() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob_dir = root.path().join("bob");
    let bob_code = data_dir(&bob_dir).safety_code().await.unwrap();
    let invite = admin.create_test_invite("", Duration::from_secs(600)).unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &bob_dir, &bucket, "Bob", false);
    wait_for_request(&admin, &token).await;
    let request = admin
        .invites()
        .unwrap()
        .into_iter()
        .find(|invite| invite.token == token)
        .unwrap();
    assert_eq!(request.requester_safety_code.as_deref(), Some(bob_code.as_str()));
    admin.approve_invite(&token).await.unwrap();
    let bob = joining.await.unwrap().unwrap();
    assert_eq!(bob.safety_code().unwrap(), bob_code);
    // The member list shows the same code, to tell same-named members apart.
    sync_all(&[&admin, &bob]).await;
    let listed = admin
        .members()
        .unwrap()
        .into_iter()
        .find(|member| member.id == bob.my_id())
        .unwrap();
    assert_eq!(listed.safety_code, bob_code);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_shows_a_newcomer_by_their_requested_name_right_away() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let _claude = join(&admin, &root.path().join("claude"), &bucket, "Claude", true).await;
    // The newcomer's own profile hasn't reached the admin yet.
    let newcomer = admin
        .members()
        .unwrap()
        .into_iter()
        .find(|member| !member.is_admin)
        .unwrap();
    assert_eq!(newcomer.name, "Claude");
    assert!(newcomer.is_bot);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_join_can_be_cancelled_while_it_waits_and_tried_again() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let invite = admin
        .create_test_invite("for Bob", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let bob_dir = root.path().join("bob");
    let cancel = JoinCancel::new();
    let first = start_cancellable_join(invite.clone(), &bob_dir, &bucket, "Bob", false, cancel.clone());
    wait_for_request(&admin, &token).await;

    cancel.cancel();

    let stopped = tokio::time::timeout(Duration::from_secs(1), first)
        .await
        .expect("stops right away, not at the next poll or the invite's expiry")
        .unwrap();
    let Err(error) = stopped else {
        panic!("a cancelled join must not finish")
    };
    assert!(error.to_string().contains("cancelled"), "{error:#}");
    // The admin still has the first request, which this device can still answer.
    let again = start_join(invite, &bob_dir, &bucket, "Bob", false);
    admin.approve_invite(&token).await.unwrap();
    let bob = again.await.unwrap().unwrap();
    sync_all(&[&admin, &bob]).await;
    assert!(
        admin
            .members()
            .unwrap()
            .iter()
            .any(|member| member.name == "Bob" && member.active)
    );
}

/// A name the app would refuse fails the join before the admin is asked, so
/// the invite isn't spent and no half-made workspace is left behind; trying
/// again with a good name works.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_the_app_refuses_fails_the_join_before_asking_the_admin() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let invite = admin
        .create_test_invite("for Bob", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let bob_dir = root.path().join("bob");

    let joining = start_join(invite.clone(), &bob_dir, &bucket, &"B".repeat(200), false);
    let refused = tokio::time::timeout(Duration::from_secs(10), joining)
        .await
        .expect("refused right away, not after waiting for the admin")
        .unwrap();

    assert!(refused.is_err());
    assert!(!bob_dir.exists(), "nothing was made");
    let unnamed = start_join(invite.clone(), &bob_dir, &bucket, "  ", false)
        .await
        .unwrap();
    assert!(unnamed.is_err(), "an empty name the admin would drop");
    admin.sync().await;
    let state = admin
        .invites()
        .unwrap()
        .into_iter()
        .find(|listed| listed.token == token)
        .unwrap()
        .state;
    assert_eq!(state, InviteState::Open, "the admin wasn't asked");

    let again = start_join(invite, &bob_dir, &bucket, "Bob", false);
    wait_for_request(&admin, &token).await;
    admin.approve_invite(&token).await.unwrap();
    assert!(again.await.unwrap().is_ok());
}

/// Once the admin's answer is stored, a join is finished, not undone: a name
/// that didn't get written then is written when the workspace next opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_cut_short_after_the_answer_finishes_on_the_next_open() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob_dir = root.path().join("bob");
    let bob = join(&admin, &bob_dir, &bucket, "Bob", false).await;
    assert_eq!(
        admin.state().store.meta("pending_profile").unwrap(),
        None,
        "a create finishes its own"
    );
    // As if the app stopped before the chosen name was sent.
    let chosen = serde_json::json!({ "name": "Bobby", "is_bot": false }).to_string();
    bob.state()
        .store
        .set_meta("pending_profile", chosen.as_bytes())
        .unwrap();
    bob.shutdown().await.unwrap();
    drop(bob);

    let reopened = crate::Workspace::open_with(
        &data_dir(&bob_dir),
        connector(&bucket),
        crate::Networking::Offline,
    )
    .await
    .unwrap();
    sync_all(&[&admin, &reopened]).await;

    assert!(
        admin
            .members()
            .unwrap()
            .iter()
            .any(|member| member.name == "Bobby")
    );
    assert_eq!(reopened.state().store.meta("pending_profile").unwrap(), None);
}

/// An answer goes up once; the admin doesn't put it again on every pass
/// while the joiner hasn't synced yet (only now and then, in case someone
/// with the bucket keys removed it).
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_goes_up_once_not_on_every_pass() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let invite = admin
        .create_test_invite("for Bob", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &root.path().join("bob"), &bucket, "Bob", false);
    wait_for_request(&admin, &token).await;
    admin.approve_invite(&token).await.unwrap();
    let bob = joining.await.unwrap().unwrap();
    bucket.delete_invite_answer(&token).await.unwrap();

    admin.sync().await;
    assert_eq!(
        bucket.invite_answer(&token).await.unwrap(),
        None,
        "not put again this soon"
    );

    sync_all(&[&bob, &admin]).await;
    assert!(
        admin
            .members()
            .unwrap()
            .iter()
            .any(|member| member.name == "Bob" && member.active)
    );
}

/// A create cut short after its folder is complete still gives the admin
/// their name on the next open.
#[tokio::test(flavor = "multi_thread")]
async fn a_create_cut_short_finishes_the_admins_name_on_the_next_open() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let ada_dir = root.path().join("ada");
    let cut_short = || crate::workspace::CUT_SHORT_CREATES.lock().unwrap();
    cut_short().push(ada_dir.clone());
    let created = crate::Workspace::create_with(
        &data_dir(&ada_dir),
        TEST_WORKSPACE_ID.into(),
        "Acme",
        crate::Profile {
            name: "Ada",
            is_bot: false,
        },
        test_bucket_config(),
        connector(&bucket),
        crate::Networking::Offline,
    )
    .await;
    cut_short().retain(|dir| *dir != ada_dir);
    assert!(created.is_err(), "the create was cut short");

    let reopened = crate::Workspace::open_with(
        &data_dir(&ada_dir),
        connector(&bucket),
        crate::Networking::Offline,
    )
    .await
    .unwrap();

    assert!(
        reopened
            .members()
            .unwrap()
            .iter()
            .any(|member| member.name == "Ada")
    );
}

/// A join cut short after its folder is complete still writes the
/// newcomer's name on the next open.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_cut_short_finishes_the_newcomers_name_on_the_next_open() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let dan_dir = root.path().join("dan");
    let cut_short = || crate::workspace::CUT_SHORT_JOINS.lock().unwrap();
    cut_short().push(dan_dir.clone());
    let invite = admin.create_test_invite("Dan", Duration::from_secs(600)).unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &dan_dir, &bucket, "Dan", false);
    wait_for_request(&admin, &token).await;
    admin.approve_invite(&token).await.unwrap();
    let joined = joining.await.unwrap();
    cut_short().retain(|dir| *dir != dan_dir);
    assert!(joined.is_err(), "the join was cut short");

    let reopened = crate::Workspace::open_with(
        &data_dir(&dan_dir),
        connector(&bucket),
        crate::Networking::Offline,
    )
    .await
    .unwrap();
    sync_all(&[&admin, &reopened]).await;

    assert!(admin.members().unwrap().iter().any(|member| member.name == "Dan"));
}

/// Lets `name` in through a new invite; they take the answer but don't sync
/// yet, so their answer is still owed. Returns them and the invite's token.
async fn approved_but_unsynced(
    admin: &Workspace,
    root: &Path,
    bucket: &Bucket,
    name: &str,
) -> (Workspace, String) {
    let invite = admin.create_test_invite(name, Duration::from_secs(600)).unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &root.join(name), bucket, name, false);
    wait_for_request(admin, &token).await;
    admin.approve_invite(&token).await.unwrap();
    (joining.await.unwrap().unwrap(), token)
}

/// Someone removed before they ever post doesn't keep their answer in the
/// bucket, uploaded again and again.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_joiners_answer_is_taken_down() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let (bob, token) = approved_but_unsynced(&admin, root.path(), &bucket, "Bob").await;

    admin.remove_member(&bob.my_id()).await.unwrap();
    admin.sync().await;

    assert_eq!(bucket.invite_answer(&token).await.unwrap(), None);
    assert!(admin.state().store.deliveries().unwrap().is_empty());
}

/// One answer that fails to upload doesn't hold back the others in the
/// same pass; the failure is still reported.
#[tokio::test(flavor = "multi_thread")]
async fn one_failed_answer_upload_doesnt_skip_the_rest() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let (_bob, bob_token) = approved_but_unsynced(&admin, root.path(), &bucket, "Bob").await;
    let (_cyd, cyd_token) = approved_but_unsynced(&admin, root.path(), &bucket, "Cyd").await;
    for token in [&bob_token, &cyd_token] {
        bucket.delete_invite_answer(token).await.unwrap();
    }
    // As if the refresh time had come for both.
    admin.inner.answers_sent.lock().unwrap().clear();

    admin
        .inner
        .fail_next_answer_upload
        .store(true, std::sync::atomic::Ordering::SeqCst);
    admin.sync().await;

    let mut answers_up = 0;
    for token in [&bob_token, &cyd_token] {
        answers_up += usize::from(bucket.invite_answer(token).await.unwrap().is_some());
    }
    assert_eq!(answers_up, 1, "the answer after the failed one still went up");
    assert!(admin.status().error.is_some());
}

/// Starts a join and waits until its request is in the bucket, before the
/// admin has looked.
async fn request_posted(admin: &Workspace, root: &Path, bucket: &Bucket) -> String {
    let invite = admin
        .create_test_invite("for Bob", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let _joining = start_join(invite, &root.join("bob"), bucket, "Bob", false);
    for _ in 0..200 {
        if bucket.invite_request(&token).await.unwrap().is_some() {
            return token;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the request never reached the bucket");
}

/// Takes the wake our own writes left, as the sync loop's pass would have.
async fn take_pending_wake(member: &Workspace) {
    let _ = tokio::time::timeout(Duration::from_millis(10), member.inner.wake.notified()).await;
}

/// Joiners can't nudge the admin, so the admin's long idle wait still
/// notices a join request within one short check.
#[tokio::test(flavor = "multi_thread")]
async fn a_join_request_cuts_the_admins_idle_wait_short() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let token = request_posted(&admin, root.path(), &bucket).await;
    let (_stop, mut stopped) = tokio::sync::watch::channel(false);
    take_pending_wake(&admin).await;

    let next = admin
        .wait_for_next_check(Duration::from_secs(120), &mut stopped)
        .await;

    assert!(matches!(next, crate::sync::NextCheck::Woken));
    assert_eq!(invite_state(&admin, &token), InviteState::Requested);
}

/// A revoked invite's slot isn't checked any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_invite_isnt_checked_while_waiting() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let token = request_posted(&admin, root.path(), &bucket).await;
    admin.revoke_invite(&token).await.unwrap();
    // As if the request came in after the revoke.
    bucket
        .put_invite_request(&token, b"a late request".to_vec())
        .await
        .unwrap();
    let (_stop, mut stopped) = tokio::sync::watch::channel(false);
    take_pending_wake(&admin).await;

    let next = admin
        .wait_for_next_check(Duration::from_secs(9), &mut stopped)
        .await;

    assert!(matches!(next, crate::sync::NextCheck::Due));
    assert!(
        bucket.invite_request(&token).await.unwrap().is_some(),
        "not even read"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_declined_joiner_asks_again_with_a_new_safety_code_and_keeps_their_other_files() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob_dir = root.path().join("bob");
    std::fs::create_dir_all(&bob_dir).unwrap();
    std::fs::write(bob_dir.join("notes.txt"), "mine").unwrap();

    let first_code = data_dir(&bob_dir).safety_code().await.unwrap();
    let invite = admin.create_test_invite("", Duration::from_secs(600)).unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &bob_dir, &bucket, "Bob", false);
    wait_for_request(&admin, &token).await;
    admin.reject_invite(&token).await.unwrap();
    let Err(declined) = joining.await.unwrap() else {
        panic!("a declined join must not finish")
    };
    assert!(format!("{declined:#}").contains("declined"), "{declined:#}");

    assert_eq!(
        std::fs::read_to_string(bob_dir.join("notes.txt")).unwrap(),
        "mine"
    );
    let left: Vec<String> = std::fs::read_dir(&bob_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["notes.txt"], "only what the join made is gone");
    let second_code = data_dir(&bob_dir).safety_code().await.unwrap();
    assert_ne!(first_code, second_code, "a declined request leaves no key behind");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_join_cut_short_between_cleaning_up_and_forgetting_its_key_can_join_again() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob_dir = root.path().join("bob");
    data_dir(&bob_dir).safety_code().await.unwrap();
    // As if the files went and the app stopped before the key did.
    std::fs::remove_dir_all(&bob_dir).unwrap();

    let invite = admin.create_test_invite("", Duration::from_secs(600)).unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &bob_dir, &bucket, "Bob", false);
    wait_for_request(&admin, &token).await;
    admin.approve_invite(&token).await.unwrap();
    joining.await.unwrap().unwrap();
}

/// Request keys are derived from the admin's identity, so a restored admin
/// opens a request made before the restore.
#[tokio::test(flavor = "multi_thread")]
async fn a_restored_admin_opens_a_join_request_made_before_the_restore() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let token = request_posted(&admin, root.path(), &bucket).await;
    let kit = admin.recovery_kit().await.unwrap();
    assert_eq!(
        invite_state(&admin, &token),
        InviteState::Open,
        "not yet seen before the restore"
    );
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let restored =
        crate::Workspace::restore_with(&new_device, &kit, connector(&bucket), crate::Networking::Offline)
            .await
            .unwrap();

    wait_for_request(&restored, &token).await;
}
