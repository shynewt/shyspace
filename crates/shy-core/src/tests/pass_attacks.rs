//! Attacks on write passes. The attacker is a member, a removed one whose
//! pass still has days left, or someone who still has the main key, as the
//! admin's stolen phone does until the admin replaces it.

use super::{
    passes::{Acme, DAY_MS, MAIN, reaches_through_the_bucket, two_keys},
    support::{Forger, channel_id, is_forked, sync_all, texts_in},
};
use crate::{
    StorageKey, Workspace,
    membership::storage_grant::{self, Addressee, PassGrant, StorageGrant, Terms},
    ops::{Op, new_owned_id, now_ms},
    transport::{
        bucket::{Bucket, login::WriteKey},
        heads::is_refused,
        passes::WritePass,
    },
    views::member_id,
};

const HOUR_MS: i64 = 60 * 60 * 1000;

fn key_written_with(member: &Workspace) -> String {
    match member.login().unwrap().writing {
        WriteKey::Shared => "the settings'".into(),
        WriteKey::Main(key) => key.access_key_id,
        WriteKey::Pass { pass, .. } => pass.key.access_key_id,
    }
}

fn attackers_key() -> StorageKey {
    StorageKey {
        access_key_id: "attacker".into(),
        secret_access_key: "attacker-secret".into(),
    }
}

/// A pass of the attacker's own, for `to`, signed by `issuer`.
fn attackers_grant(issuer: &Workspace, to: &Workspace, dated_ms: i64) -> Vec<u8> {
    let pass = PassGrant {
        pass: WritePass {
            key: attackers_key(),
            session_token: "the attacker's".into(),
            dated_ms,
        },
        link_slots: Vec::new(),
    };
    seal_for(issuer, to, &StorageGrant::Pass(pass), dated_ms)
}

/// `grant` sealed to `to` as a genuine one is, and signed by `issuer`.
fn seal_for(issuer: &Workspace, to: &Workspace, grant: &StorageGrant, dated_ms: i64) -> Vec<u8> {
    let to_key = {
        let state = to.state();
        let own = state.store.device_key_of(&to.me()).unwrap();
        own.or_else(|| state.store.sealing_key_of(&to.me()).unwrap())
            .unwrap()
    };
    storage_grant::seal(
        &issuer.inner.signing_keys,
        Addressee {
            workspace_id: &to.inner.config.workspace_id,
            device: &to.me(),
        },
        &to_key,
        grant,
        Terms([0; 32]),
        dated_ms,
    )
    .unwrap()
}

fn tomorrow() -> i64 {
    now_ms().unwrap() + DAY_MS
}

async fn put_for(bucket: &Bucket, device: &Workspace, grant: Vec<u8>) {
    bucket.put_storage_grant(&device.me(), grant).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_writes_nowhere_but_in_its_devices_places() {
    let acme = Acme::with_passes().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;
    let (me, them) = (member_id(&bob.me()), member_id(&carol.me()));

    let elsewhere = [
        format!("ops/{them}"),
        format!("ops/{me}-look-alike"),
        format!("ops/forks/{me}"),
        format!("ops/forks/by/{them}"),
        format!("files/{them}"),
        format!("relays/by/{them}"),
        format!("links/by/{them}"),
        "links".into(),
        "invites".into(),
        "mls/commit".into(),
        "passes".into(),
        "heads".into(),
        "peers".into(),
        "recovery".into(),
    ];

    bob.bucket().try_writing_in(&format!("ops/{me}")).await.unwrap();
    for folder in elsewhere {
        let refused = bob.bucket().try_writing_in(&folder).await;
        assert!(refused.is_err_and(|error| is_refused(&error)), "{folder}");
    }
}

/// Members hold a key and a pass each, so whatever they can read must not
/// give away the key that signs passes.
#[tokio::test(flavor = "multi_thread")]
async fn the_main_key_never_leaves_the_admins_devices() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    let phone = acme.link(&acme.admin, "Ada's phone").await;
    acme.admin.recovery_kit().await.unwrap();
    sync_all(&[&acme.admin, &phone, &bob]).await;
    assert_eq!(key_written_with(&phone), MAIN);

    let secret = b"main-secret";
    let has_secret = |bytes: &[u8]| bytes.windows(secret.len()).any(|window| window == secret);

    let everything = acme.r2.everything().await;
    assert!(everything.iter().any(|(key, _)| key.contains("/passes/")));
    for (key, bytes) in &everything {
        assert!(!has_secret(bytes), "{key}");
    }
    let held = bob.state().store.every_meta_for_test().unwrap();
    assert!(!held.is_empty());
    for (key, value) in held {
        assert!(!has_secret(&value), "{key}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_grant_from_a_member_who_isnt_the_admin_is_ignored() {
    let acme = Acme::with_passes().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;

    let forged = attackers_grant(&carol, &bob, tomorrow());
    put_for(&acme.r2.bucket(), &bob, forged).await;
    bob.sync().await;

    assert_eq!(key_written_with(&bob), MAIN);
    assert_eq!(bob.status().error, None);
}

/// The main key writes anywhere, so a member's app never takes one, whoever
/// signed it.
#[tokio::test(flavor = "multi_thread")]
async fn a_main_key_sent_to_a_member_is_ignored() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;
    let before = bob.login().unwrap();

    let grant = seal_for(
        &acme.admin,
        &bob,
        &StorageGrant::MainKey(attackers_key()),
        tomorrow(),
    );
    put_for(&acme.r2.bucket(), &bob, grant).await;
    bob.sync().await;

    assert_eq!(bob.login().unwrap(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_grant_from_a_removed_admin_device_is_ignored() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    let phone = acme.link(&acme.admin, "Ada's phone").await;
    sync_all(&[&acme.admin, &phone, &bob]).await;
    let stolen = attackers_grant(&phone, &bob, tomorrow());
    acme.admin
        .remove_my_device(&member_id(&phone.me()))
        .await
        .unwrap();
    sync_all(&[&acme.admin, &bob]).await;

    // It still has the main key, so it can put anything in the bucket.
    put_for(&acme.r2.bucket(), &bob, stolen).await;
    bob.sync().await;

    assert_eq!(key_written_with(&bob), MAIN);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_devices_grant_and_junk_are_ignored() {
    let acme = Acme::with_passes().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;
    let bucket = acme.r2.bucket();
    let before = bob.login().unwrap();
    let carols = bucket.storage_grant(&carol.me()).await.unwrap().unwrap();

    for put_there in [carols.to_vec(), Vec::new(), vec![0xff; 1024]] {
        put_for(&bucket, &bob, put_there).await;
        bob.sync().await;
        assert_eq!(bob.login().unwrap(), before);
    }
    assert!(reaches_through_the_bucket(&bob, &carol, "still writing").await);
}

/// Someone with the main key could keep a device on a pass about to run
/// out by putting back the grant it had.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_grant_put_back_is_ignored() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;
    let bucket = acme.r2.bucket();
    let older = bucket.storage_grant(&bob.me()).await.unwrap().unwrap();
    acme.let_time_pass(&[&acme.admin], DAY_MS).await;
    sync_all(&[&acme.admin, &bob]).await;
    let newer = bob.login().unwrap();

    put_for(&bucket, &bob, older.to_vec()).await;
    bob.sync().await;

    assert_eq!(bob.login().unwrap(), newer);
}

/// Deleting a device's grant sends it back to the key in the settings,
/// which can't write. It waits for the next grant, and nothing is lost.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_grant_only_makes_a_device_wait_for_the_next() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;
    let general = channel_id(&bob, "general");
    acme.r2.bucket().delete_storage_grant(&bob.me()).await.unwrap();

    bob.send_message(&general, "held back", None).unwrap();
    bob.sync().await;
    assert!(bob.status().waiting_for_pass);
    acme.admin.let_time_pass_for_passes(HOUR_MS).await;
    acme.admin.sync().await;
    bob.sync().await;
    bob.sync().await;
    acme.admin.sync().await;

    assert_eq!(bob.status().error, None);
    assert!(texts_in(&acme.admin, &general).contains(&"held back".to_owned()));
}

/// The admin restored on a new laptop and removed Bob there, while the old
/// one still runs with everything as it was, Bob included.
#[tokio::test(flavor = "multi_thread")]
async fn an_old_admin_laptop_left_running_renews_no_removed_members_pass() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;
    let kit = acme.admin.recovery_kit().await.unwrap();
    let new_laptop = acme.restore(&kit).await;
    new_laptop.sync().await;
    new_laptop.remove_member(&member_id(&bob.me())).await.unwrap();
    new_laptop.sync().await;
    let bobs_grant = async || acme.r2.bucket().storage_grant_versioned(&bob.me()).await.unwrap();
    assert!(bobs_grant().await.is_none());

    acme.admin.let_time_pass_for_passes(2 * DAY_MS).await;
    acme.admin.sync().await;

    assert!(bobs_grant().await.is_none(), "no new pass for Bob");
}

/// The old laptop is from before the workspace had passes, and would clear
/// them all as left over.
#[tokio::test(flavor = "multi_thread")]
async fn an_old_admin_laptop_from_before_passes_deletes_nobodys() {
    let acme = Acme::sharing_a_key().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;
    let kit = acme.admin.recovery_kit().await.unwrap();
    let new_laptop = acme.restore(&kit).await;
    new_laptop.sync().await;
    new_laptop.start_using_passes(&two_keys(&acme.r2)).await.unwrap();
    new_laptop.remove_member(&member_id(&carol.me())).await.unwrap();
    new_laptop.sync().await;

    acme.admin.look_at_passes_again().await;
    acme.admin.sync().await;

    let bobs = acme.r2.bucket().storage_grant_versioned(&bob.me()).await.unwrap();
    assert!(bobs.is_some());
}

pub(super) fn message(author: &Workspace, channel: &str, text: &str) -> Op {
    Op::Message {
        id: new_owned_id(&author.me()),
        channel: channel.to_owned(),
        text: text.into(),
        reply_to: None,
    }
}

/// Bob shows the admin and Carol two versions of one op, and a device with
/// a pass is the only one that has both.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_with_a_pass_shows_everyone_a_fork() {
    let acme = Acme::with_passes().await;
    let (bob, carol, dan) = (
        acme.join("Bob").await,
        acme.join("Carol").await,
        acme.join("Dan").await,
    );
    sync_all(&[&acme.admin, &bob, &carol, &dan]).await;
    let general = channel_id(&bob, "general");
    let versions = ["one", "two"].map(|text| Forger::new(&bob).seal(message(&bob, &general, text)));
    acme.admin.receive(versions[0].clone()).unwrap();
    dan.receive(versions[1].clone()).unwrap();
    for version in &versions {
        carol.receive(version.clone()).unwrap();
    }

    sync_all(&[&carol, &acme.admin, &dan]).await;

    for member in [&acme.admin, &carol, &dan] {
        assert!(is_forked(member, &bob.me(), versions[0].seq));
        assert!(texts_in(member, &general).is_empty());
    }
}

/// A removed member's pass lasts out its week, but the admin's commit froze
/// their log where it was.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_removed_member_still_uploads_reaches_nobody() {
    let acme = Acme::with_passes().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;
    let general = channel_id(&carol, "general");
    acme.admin.remove_member(&carol.my_id()).await.unwrap();

    let late = Forger::new(&carol).seal(message(&carol, &general, "one last thing"));
    carol.bucket().put_segment(&[late]).await.unwrap();
    sync_all(&[&acme.admin, &bob]).await;

    for member in [&acme.admin, &bob] {
        assert!(!texts_in(member, &general).contains(&"one last thing".to_owned()));
    }
    acme.let_time_pass(&[&acme.admin], 8 * DAY_MS).await;
    let refused = carol
        .bucket()
        .try_writing_in(&format!("ops/{}", member_id(&carol.me())))
        .await;
    assert!(
        refused.is_err_and(|error| is_refused(&error)),
        "a week later it is over"
    );
}

/// 0.1.8 reads fork proofs only where devices without a pass put them, so
/// the admin's device puts a copy there.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_from_before_passes_learns_of_a_fork_too() {
    let acme = Acme::with_passes().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;
    let general = channel_id(&bob, "general");
    for text in ["one", "two"] {
        let version = Forger::new(&bob).seal(message(&bob, &general, text));
        carol.receive(version).unwrap();
    }

    sync_all(&[&carol, &acme.admin]).await;

    let where_0_1_8_looks = format!("/ops/forks/{}/", member_id(&bob.me()));
    let everything = acme.r2.everything().await;
    assert!(everything.iter().any(|(key, _)| key.contains(&where_0_1_8_looks)));
}
