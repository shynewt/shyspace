//! Attacks through `relays/`, where a member with a write pass puts others'
//! ops for the admin's devices to file: each member can fill its own folder
//! with anything.

use super::{
    hardening::{let_relays_happen, see_each_other_online},
    pass_attacks::message,
    passes::{Acme, reaches_through_the_bucket},
    support::{Forger, TEST_WORKSPACE_ID, channel_id, data_dir, is_forked, sync_all, texts_in},
};
use crate::{
    Networking, Workspace,
    ops::Envelope,
    transport::bucket::{SEGMENT_FORMAT, segment_name_for},
    views::member_id,
};

/// Puts `count` segments in `attacker`'s relay folder that say they start
/// `author`'s log and hold nothing the author signed.
async fn pad(attacker: &Workspace, author: &Workspace, count: usize) {
    let general = channel_id(attacker, "general");
    let mut junk: Envelope = Forger::new(attacker).seal(message(attacker, &general, "junk"));
    junk.author = author.me();
    junk.seq = 1;
    for _ in 0..count {
        attacker
            .bucket()
            .put_relayed_segment(&attacker.me(), std::slice::from_ref(&junk))
            .await
            .unwrap();
    }
}

/// What a member leaves in its relay folder goes through the same checks as
/// anything else in the bucket.
#[tokio::test(flavor = "multi_thread")]
async fn relayed_ops_nobody_signed_and_junk_are_thrown_away() {
    let acme = Acme::with_passes().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;
    let general = channel_id(&bob, "general");
    let mut forged = Forger::new(&bob).seal(message(&bob, &general, "I never said this"));
    let last = forged.ciphertext.len() - 1;
    forged.ciphertext[last] ^= 1;
    let last_seq = bob.state().store.last_seq(&bob.me()).unwrap();

    let relay_folder = format!("relays/by/{}", member_id(&carol.me()));
    carol
        .bucket()
        .put_relayed_segment(&carol.me(), &[forged])
        .await
        .unwrap();
    for name in ["junk", "junk/deeper/still", "junk~[%7E]"] {
        let key = format!("{TEST_WORKSPACE_ID}/{relay_folder}/{name}");
        acme.r2.put_object(&key, b"junk".to_vec()).await;
    }
    acme.admin.sync().await;

    let left = acme.r2.relayed_keys().await;
    assert!(left.iter().all(|key| !key.contains("junk")), "{left:?}");
    assert!(!texts_in(&acme.admin, &general).contains(&"I never said this".to_owned()));
    assert_eq!(acme.admin.state().store.last_seq(&bob.me()).unwrap(), last_seq);
    assert_eq!(acme.admin.status().error, None);
    assert!(reaches_through_the_bucket(&bob, &carol, "this I did").await);
}

/// The admin's device dies right after sending something live. If its
/// restored one missed what Bob kept of that, it would write another op
/// with its number, and everyone would see the admin's log fork.
#[tokio::test(flavor = "multi_thread")]
async fn a_padded_relay_folder_cant_make_a_restored_admin_fork_its_log() {
    let acme = Acme::with_passes().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;
    let kit = acme.admin.recovery_kit().await.unwrap();
    let live_only = acme.lose_the_admins_device("only sent live", &[&bob]).await;
    see_each_other_online(&[&bob]);
    let_relays_happen(&[&bob]).await;
    pad(&carol, &acme.admin, 210).await;

    let restored = acme.restore(&kit).await;

    let me = restored.me();
    assert_eq!(restored.state().store.last_seq(&me).unwrap(), live_only.seq);
    assert!(reaches_through_the_bucket(&restored, &bob, "after the restore").await);
    assert!(!is_forked(&bob, &me, live_only.seq + 1));
}

/// Like a segment of the admin's own log, one a member relayed stops the
/// restore if it claims a newer format. Any member can leave one, so the
/// admin is told where it is and how to go on without it.
#[tokio::test(flavor = "multi_thread")]
async fn a_planted_newer_segment_that_stops_a_restore_says_how_to_go_on() {
    let acme = Acme::with_passes().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;
    let kit = acme.admin.recovery_kit().await.unwrap();
    let admin_id = acme.admin.me();
    acme.admin.shutdown().await.unwrap();
    let newer = postcard::to_stdvec(&(SEGMENT_FORMAT + 1, "a later layout")).unwrap();
    let in_log = segment_name_for(&admin_id, 900, 900, &[9; 16], &newer);
    let in_folder = in_log.trim_start_matches("ops/");
    let (admins, _) = in_folder.split_once('/').unwrap();
    // Not all of Carol's, which holds what others wrote too.
    let folder = format!(
        "{TEST_WORKSPACE_ID}/relays/by/{}/{admins}",
        member_id(&carol.me())
    );
    let planted = format!(
        "{TEST_WORKSPACE_ID}/relays/by/{}/{in_folder}",
        member_id(&carol.me())
    );
    acme.r2.put_object(&planted, newer).await;

    let laptop = data_dir(&acme.dir("new laptop"));
    let stopped = Workspace::restore_with(&laptop, &kit, acme.r2.connector(), Networking::Offline).await;

    let Err(stopped) = stopped else {
        panic!("the restore stops at the newer segment");
    };
    let reason = format!("{stopped:#}");
    assert!(reason.contains("update shyspace, then restore"), "{reason}");
    assert!(
        reason.contains(&format!("delete the folder {folder}/ in the bucket")),
        "{reason}"
    );

    acme.r2.delete_folder(&folder).await;
    let restored = acme.restore(&kit).await;
    assert!(reaches_through_the_bucket(&restored, &bob, "after the restore").await);
}

/// Carol's app fills its folder; the admin's still files what Bob's kept at
/// the first pass, and handles only so much of Carol's.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_relay_folder_holds_up_nobody_elses_ops() {
    let acme = Acme::with_passes().await;
    let (bob, carol, dan) = (
        acme.join("Bob").await,
        acme.join("Carol").await,
        acme.join("Dan").await,
    );
    sync_all(&[&acme.admin, &bob, &carol, &dan]).await;
    let general = channel_id(&dan, "general");
    let last_words = Forger::new(&dan).seal(message(&dan, &general, "only Bob got this"));
    bob.receive(last_words).unwrap();
    see_each_other_online(&[&bob]);
    let_relays_happen(&[&bob]).await;
    let folder = format!("{TEST_WORKSPACE_ID}/relays/by/{}", member_id(&carol.me()));
    for number in 0..120 {
        acme.r2
            .put_object(&format!("{folder}/{number:03}"), b"junk".to_vec())
            .await;
    }

    acme.admin.sync().await;

    assert!(texts_in(&acme.admin, &general).contains(&"only Bob got this".to_owned()));
    let left = acme.r2.relayed_keys().await;
    assert!(left.iter().all(|key| key.starts_with(&folder)), "{left:?}");
    assert!((70..120).contains(&left.len()), "{} left", left.len());
    for _ in 0..2 {
        acme.admin.sync().await;
    }
    assert!(acme.r2.relayed_keys().await.is_empty());
}

/// An app that doesn't know an author yet, or the format, may be the one
/// that is behind.
#[tokio::test(flavor = "multi_thread")]
async fn relayed_ops_the_admins_app_cant_judge_are_kept() {
    let acme = Acme::with_passes().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;
    let stranger = iroh::SecretKey::generate().public();
    let newer = postcard::to_stdvec(&(SEGMENT_FORMAT + 1, "a later layout")).unwrap();
    for author in [stranger, bob.me()] {
        let in_log = segment_name_for(&author, 900, 900, &[9; 16], &newer);
        let name = in_log.trim_start_matches("ops/");
        let folder = format!("{TEST_WORKSPACE_ID}/relays/by/{}", member_id(&carol.me()));
        acme.r2
            .put_object(&format!("{folder}/{name}"), newer.clone())
            .await;
    }

    for _ in 0..2 {
        acme.admin.sync().await;
    }

    assert_eq!(acme.r2.relayed_keys().await.len(), 2);
    assert_eq!(acme.admin.status().error, None);
}

/// A removal freezes the member's log, so what others kept of it is read
/// first.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_members_last_live_messages_stay() {
    let acme = Acme::with_passes().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;
    let general = channel_id(&bob, "general");
    let last_words = Forger::new(&bob).seal(message(&bob, &general, "only sent live"));
    carol.receive(last_words).unwrap();
    see_each_other_online(&[&carol]);
    let_relays_happen(&[&carol]).await;
    assert!(!texts_in(&acme.admin, &general).contains(&"only sent live".to_owned()));

    acme.admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&acme.admin, &carol]).await;

    for member in [&acme.admin, &carol] {
        assert!(texts_in(member, &general).contains(&"only sent live".to_owned()));
    }
}
