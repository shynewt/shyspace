//! This device's registration for notices: the keys it makes, what the
//! push service reports back, the weekly notice key and opening notices.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

use super::support::*;
use crate::{
    Workspace,
    notices::format::{Notice, Reason, Recipient, seal_notice},
    storage::PushEndpoint,
};

const ENDPOINT: &str = "https://fcm.googleapis.com/fcm/send/abc:APA91b-token";
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const WEEK_MS: i64 = 7 * DAY_MS;

/// A valid RFC 8291 receiver key and auth secret, as the push service
/// reports them.
fn push_keys() -> (Vec<u8>, Vec<u8>) {
    let key = hex::decode(concat!(
        "04",
        "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296",
        "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"
    ))
    .unwrap();
    (key, vec![7; 16])
}

pub(super) fn registered(member: &Workspace) {
    member.begin_notice_registration().unwrap();
    let (key, auth) = push_keys();
    member.finish_notice_registration(ENDPOINT, &key, &auth).unwrap();
}

pub(super) fn notice_from(author: &Workspace) -> Notice {
    Notice {
        author: author.me(),
        seq: 1,
        channel: "general".into(),
        message: "m1".into(),
        thread_root: None,
        reason: Reason::Dm,
        sent_ms: 1_700_000_000_000,
        preview: "hi".into(),
        more: 0,
    }
}

/// Seals a notice from `author` to `recipient`'s current notice key.
fn sealed_to(author: &Workspace, recipient: &Workspace) -> Vec<u8> {
    let notice_key = current_notice_public(recipient);
    seal_notice(
        &author.inner.identity,
        Recipient {
            workspace_id: &recipient.inner.config.workspace_id,
            device: &recipient.me(),
        },
        &notice_key,
        &notice_from(author),
    )
    .unwrap()
}

pub(super) fn current_notice_public(member: &Workspace) -> Vec<u8> {
    member
        .state()
        .store
        .notice_registration()
        .unwrap()
        .unwrap()
        .notice_key
        .public
}

#[tokio::test(flavor = "multi_thread")]
async fn a_registration_hands_the_push_service_a_vapid_key() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;

    let vapid = admin.begin_notice_registration().unwrap();

    assert_eq!(vapid.len(), 87);
    let bytes = URL_SAFE_NO_PAD.decode(&vapid).unwrap();
    assert_eq!((bytes.len(), bytes[0]), (65, 4), "an uncompressed P-256 point");
}

#[tokio::test(flavor = "multi_thread")]
async fn finishing_keeps_where_the_push_service_delivers() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;

    registered(&admin);

    let (key, auth) = push_keys();
    let endpoint = admin
        .state()
        .store
        .notice_registration()
        .unwrap()
        .unwrap()
        .endpoint;
    assert_eq!(
        endpoint,
        Some(PushEndpoint {
            url: ENDPOINT.into(),
            key,
            auth
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn finishing_refuses_what_the_push_service_couldnt_have_meant() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    let (key, auth) = push_keys();
    assert!(
        admin.finish_notice_registration(ENDPOINT, &key, &auth).is_err(),
        "nothing was started"
    );
    admin.begin_notice_registration().unwrap();

    let not_a_point = [vec![4], vec![0; 64]].concat();
    let compressed = key[..33].to_vec();
    for (bad_key, bad_auth) in [
        (not_a_point, auth.clone()),
        (compressed, auth.clone()),
        (key.clone(), vec![7; 15]),
    ] {
        assert!(
            admin
                .finish_notice_registration(ENDPOINT, &bad_key, &bad_auth)
                .is_err()
        );
    }
    assert!(
        admin
            .finish_notice_registration("http://push.example/x", &key, &auth)
            .is_err()
    );
    assert!(
        admin
            .state()
            .store
            .notice_registration()
            .unwrap()
            .unwrap()
            .endpoint
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_notice_sealed_to_this_device_opens() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&admin);

    let opened = admin.open_notice(&sealed_to(&bob, &admin)).unwrap();

    assert_eq!(opened, notice_from(&bob));
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_without_a_registration_says_so() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&admin);
    let wire = sealed_to(&bob, &admin);
    admin.withdraw_notices().unwrap();

    let error = admin.open_notice(&wire).unwrap_err();

    assert!(
        format!("{error:#}").contains("no notice registration"),
        "{error:#}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_notice_key_turns_weekly_and_the_old_one_opens_for_a_day() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&admin);
    let wire = sealed_to(&bob, &admin);
    let made = admin
        .state()
        .store
        .notice_registration()
        .unwrap()
        .unwrap()
        .notice_made_ms;

    assert!(
        !admin.rotate_notice_key_if_due_at(made + 1).unwrap(),
        "not within the week"
    );
    assert!(admin.rotate_notice_key_if_due_at(made + WEEK_MS).unwrap());
    assert!(
        !admin.rotate_notice_key_if_due_at(made + WEEK_MS + 1).unwrap(),
        "once a week"
    );

    assert!(admin.open_notice_at(&wire, made + WEEK_MS + DAY_MS - 1).is_ok());
    assert!(admin.open_notice_at(&wire, made + WEEK_MS + DAY_MS).is_err());
    let fresh = sealed_to(&bob, &admin);
    assert!(admin.open_notice_at(&fresh, made + WEEK_MS + DAY_MS).is_ok());
}

/// A key made while the clock ran ahead is replaced once the clock is back,
/// so one jump forward can't stop the weekly turn or keep the old key open.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_made_while_the_clock_ran_ahead_turns_once_it_is_back() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    registered(&admin);
    let made = admin
        .state()
        .store
        .notice_registration()
        .unwrap()
        .unwrap()
        .notice_made_ms;

    let back = made - 30 * DAY_MS;
    assert!(admin.rotate_notice_key_if_due_at(back).unwrap());
    assert!(
        !admin.rotate_notice_key_if_due_at(back + 1).unwrap(),
        "then weekly again"
    );
}

/// Rotation keeps the endpoint and push keys: only the notice key changes.
#[tokio::test(flavor = "multi_thread")]
async fn rotating_keeps_the_rest_of_the_registration() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    registered(&admin);
    let before = admin.state().store.notice_registration().unwrap().unwrap();

    admin
        .rotate_notice_key_if_due_at(before.notice_made_ms + WEEK_MS)
        .unwrap();

    let after = admin.state().store.notice_registration().unwrap().unwrap();
    assert_ne!(after.notice_key.public, before.notice_key.public);
    assert_eq!(after.endpoint, before.endpoint);
    assert_eq!(after.vapid_secret, before.vapid_secret);
    assert_eq!(after.rotation_offset_ms, before.rotation_offset_ms);
}

/// Each workspace turns its key at its own point in the week, so two
/// workspaces on one phone never rotate together.
#[tokio::test(flavor = "multi_thread")]
async fn each_registration_turns_at_its_own_point_in_the_week() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&admin);
    registered(&bob);

    let offset = |member: &Workspace| {
        member
            .state()
            .store
            .notice_registration()
            .unwrap()
            .unwrap()
            .rotation_offset_ms
    };
    assert!((0..WEEK_MS).contains(&offset(&admin)));
    assert_ne!(offset(&admin), offset(&bob));
}

/// A whole new registration (a new endpoint, VAPID pair and notice key)
/// still opens what was sent to the old key for a day, and keeps its point
/// in the week.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_registration_keeps_the_old_key_for_a_day() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&admin);
    let wire = sealed_to(&bob, &admin);
    let before = admin.state().store.notice_registration().unwrap().unwrap();

    registered(&admin);

    let after = admin.state().store.notice_registration().unwrap().unwrap();
    assert_ne!(after.vapid_secret, before.vapid_secret);
    assert_eq!(after.rotation_offset_ms, before.rotation_offset_ms);
    assert!(admin.open_notice(&wire).is_ok());
    assert!(
        admin
            .open_notice_at(&wire, after.notice_made_ms + DAY_MS)
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn withdrawing_forgets_the_registration() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    registered(&admin);

    admin.withdraw_notices().unwrap();

    assert!(admin.state().store.notice_registration().unwrap().is_none());
}

/// The push service asks to register again at every start; the app does
/// so with the same VAPID key, without making a new registration.
#[tokio::test(flavor = "multi_thread")]
async fn the_vapid_key_stays_the_same_until_a_new_registration() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    assert_eq!(admin.notice_vapid_key().unwrap(), None);

    let begun = admin.begin_notice_registration().unwrap();
    assert_eq!(admin.notice_vapid_key().unwrap().as_deref(), Some(begun.as_str()));

    let again = admin.begin_notice_registration().unwrap();
    assert_ne!(again, begun);
    assert_eq!(admin.notice_vapid_key().unwrap(), Some(again));
}

/// The push service may report the same endpoint at every start; only a
/// changed one counts as new.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_changed_endpoint_counts_as_new() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    admin.begin_notice_registration().unwrap();
    let (key, auth) = push_keys();

    assert!(admin.finish_notice_registration(ENDPOINT, &key, &auth).unwrap());
    assert!(!admin.finish_notice_registration(ENDPOINT, &key, &auth).unwrap());
    let moved = format!("{ENDPOINT}-moved");
    assert!(admin.finish_notice_registration(&moved, &key, &auth).unwrap());
    assert!(admin.finish_notice_registration(&moved, &key, &[8; 16]).unwrap());
}
