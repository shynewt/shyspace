//! Who hands out passes, and when: devices that are behind, a move stopped
//! or finished while something else is under way.

use super::{
    passes::{Acme, MAIN, READING, reaches_through_the_bucket, two_keys},
    support::{channel_id, sync_all, texts_in},
};
use crate::{transport::bucket::login::Reach, views::PassStage};

/// A phone that missed the commit letting Bob in must not take his pass for
/// one a removal left over.
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_that_is_behind_leaves_a_newcomers_pass() {
    let acme = Acme::with_passes().await;
    let phone = acme.link(&acme.admin, "Ada's phone").await;
    sync_all(&[&acme.admin, &phone]).await;
    let bob = acme.join("Bob").await;

    phone.let_time_pass_for_passes(0).await;
    phone.tend_storage_grants().await.unwrap();

    assert!(acme.r2.bucket().storage_grant(&bob.me()).await.unwrap().is_some());
    assert!(reaches_through_the_bucket(&bob, &acme.admin, "hello").await);
}

/// The phone was issuing passes when the admin stopped the move, so one
/// lands after everything was cleared, signed with a key that goes away.
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_that_lands_after_the_move_was_stopped_strands_nobody() {
    let acme = Acme::sharing_a_key().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;
    acme.admin.start_using_passes(&two_keys(&acme.r2)).await.unwrap();
    bob.sync().await;
    let bucket = acme.r2.bucket();
    let late = bucket.storage_grant(&bob.me()).await.unwrap().unwrap();
    acme.admin.stop_moving_to_passes().await.unwrap();
    bucket.put_storage_grant(&bob.me(), late.to_vec()).await.unwrap();
    acme.r2.delete_key(MAIN);
    let general = channel_id(&bob, "general");
    bob.send_message(&general, "still here", None).unwrap();

    acme.admin.sync().await;
    for _ in 0..2 {
        bob.sync().await;
    }
    acme.admin.sync().await;

    assert_eq!(bob.bucket().reach(), Reach::Everywhere);
    assert_eq!(bob.status().error, None);
    assert!(texts_in(&acme.admin, &general).contains(&"still here".to_owned()));
}

/// Stopping would take away the only key that writes.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_whose_settings_went_out_cant_be_stopped() {
    let acme = Acme::sharing_a_key().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;
    let keys = two_keys(&acme.r2);
    acme.admin.start_using_passes(&keys).await.unwrap();

    // All of finishing that is saved: a crash right after leaves this.
    acme.admin
        .replace_bucket_key(acme.r2.settings(&keys.reading))
        .unwrap();

    assert_eq!(acme.admin.storage_passes().unwrap().stage, PassStage::On);
    assert!(acme.admin.stop_moving_to_passes().await.is_err());
    assert_eq!(acme.admin.storage_settings().unwrap().access_key_id, READING);
    assert!(reaches_through_the_bucket(&acme.admin, &bob, "still writing").await);
}

/// A code shown before the device had a pass has its slots where the pass
/// doesn't reach.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_code_from_before_the_move_is_forgotten_once_it_ran_out() {
    let acme = Acme::sharing_a_key().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;
    bob.create_link_code().await.unwrap();
    acme.admin.start_using_passes(&two_keys(&acme.r2)).await.unwrap();
    bob.sync().await;
    assert_eq!(bob.bucket().reach(), Reach::OwnPlaces(bob.me()));

    bob.state()
        .store
        .execute_for_test("UPDATE shown_link_codes SET answer_until_ms = 0");
    bob.sync().await;

    assert_eq!(bob.state().store.shown_link_code_count().unwrap(), 0);
    assert_eq!(bob.status().error, None);
}
