//! What a phone does with its notifications after a sync, in one call:
//! notices that waited, what still shows, and the saved alerts, none
//! twice and none sounding twice.

use std::time::Duration;

use super::{
    notice_registration::registered,
    notices::{from_notices, mention_waiting_for_bob, mentioning, notice_of_last, sealed, shown},
    support::*,
};
use crate::{
    Workspace,
    notices::format::{Notice, Reason},
    ops::now_ms,
    views::{
        AlertReceipt, AlertSubject, MessageReceipt, NoticeOutcome, NotificationsAfterSync, OnScreen,
        PendingAlert, ShownCheck,
    },
};

const MINUTE_MS: i64 = 60 * 1000;

fn channel_on_screen(channel: &str) -> OnScreen {
    OnScreen {
        channel: channel.to_owned(),
        thread_root: None,
    }
}

fn thread_on_screen(channel: &str, root: &str) -> OnScreen {
    OnScreen {
        channel: channel.to_owned(),
        thread_root: Some(root.to_owned()),
    }
}

/// Each alert's newest message, and how many more it folds in.
fn alerted_with_more(after: &NotificationsAfterSync) -> Vec<(String, u32)> {
    alerted_messages(after)
        .into_iter()
        .zip(after.alerts.alerts.iter().map(|alert| alert.more))
        .collect()
}

/// Shows and confirms every alert waiting, so only later ones count.
fn confirm_every_alert(member: &Workspace) {
    let after = member.notifications_after_sync(&[], &[], None).unwrap();
    member.confirm_alerts(&receipts_of(&after)).unwrap();
}

fn alerted_messages(after: &NotificationsAfterSync) -> Vec<String> {
    after
        .alerts
        .alerts
        .iter()
        .map(|alert| match &alert.subject {
            AlertSubject::Message { message, .. } => message.clone(),
            AlertSubject::PageMention { page, .. } => page.clone(),
        })
        .collect()
}

fn receipts_of(after: &NotificationsAfterSync) -> Vec<AlertReceipt> {
    after
        .alerts
        .alerts
        .iter()
        .map(|alert| alert.receipt.clone())
        .collect()
}

fn receipt_for(notice: &Notice) -> MessageReceipt {
    MessageReceipt {
        channel: notice.channel.clone(),
        message: notice.message.clone(),
    }
}

fn alert_in<'a>(after: &'a NotificationsAfterSync, channel: &str) -> &'a PendingAlert {
    after
        .alerts
        .alerts
        .iter()
        .find(|alert| matches!(&alert.subject, AlertSubject::Message { channel: shown_in, .. } if shown_in == channel))
        .unwrap_or_else(|| panic!("an alert in {channel}: {after:?}"))
}

/// A notice that asked for the sync is judged before the saved alerts
/// are read and confirmed, so the message shows once, as its saved alert.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_waiting_for_the_sync_gives_way_to_its_saved_alert() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    let message = admin.send_message(&dm, "lunch?", None).unwrap();
    admin.sync().await;
    let wire = sealed(&admin, &bob, &notice_of_last(&admin, &dm, &message, Reason::Dm));
    assert_eq!(bob.receive_notice(&wire).unwrap(), NoticeOutcome::Sync);
    assert!(bob.sync_once(Duration::from_secs(20)).await.unwrap());

    let after = bob.notifications_after_sync(&[wire], &[], None).unwrap();

    assert!(after.notices.is_empty());
    assert_eq!(alerted_messages(&after), vec![message]);
    assert!(after.alerts.alerts[0].is_loud);
}

/// A notice that waited for the sync is judged before the saved alerts
/// are read, so when it sounds, its conversation's alerts don't sound too.
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_notice_that_sounds_quiets_its_conversations_alerts() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    admin.send_message(&dm, "lunch?", None).unwrap();
    admin.sync().await;
    let not_uploaded = admin.send_message(&dm, "at noon", None).unwrap();
    let wire = sealed(
        &admin,
        &bob,
        &notice_of_last(&admin, &dm, &not_uploaded, Reason::Dm),
    );
    assert_eq!(bob.receive_notice(&wire).unwrap(), NoticeOutcome::Sync);
    assert!(bob.sync_once(Duration::from_secs(20)).await.unwrap());

    let after = bob.notifications_after_sync(&[wire], &[], None).unwrap();

    let [notice] = after.notices.as_slice() else {
        panic!("one notice: {after:?}");
    };
    assert!(notice.should_sound);
    assert!(!alert_in(&after, &dm).is_loud);
}

/// A notice the sync couldn't check still shows, as who wrote it.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_the_sync_couldnt_check_shows_who_wrote() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    let message = admin.send_message(&dm, "lunch?", None).unwrap();
    let wire = sealed(&admin, &bob, &notice_of_last(&admin, &dm, &message, Reason::Dm));
    assert_eq!(bob.receive_notice(&wire).unwrap(), NoticeOutcome::Sync);

    let after = bob.notifications_after_sync(&[wire], &[], None).unwrap();

    let [notice] = after.notices.as_slice() else {
        panic!("one notice: {after:?}");
    };
    assert!(notice.is_place_unknown);
}

/// The sync confirmed what the notice showed, so the notice is updated
/// and its message's saved alert isn't shown beside it. The alert stays
/// saved until the app says the update showed.
#[tokio::test(flavor = "multi_thread")]
async fn a_saved_alert_for_a_message_a_shown_notice_stands_for_is_left_out() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());
    sync_all(&[&admin, &bob]).await;
    let has_alert = || bob.state().store.has_message_alert(&notice.message).unwrap();
    assert!(has_alert(), "the sync saved an alert for it");

    let after = bob
        .notifications_after_sync(&[], &from_notices(&[&notice.message]), None)
        .unwrap();

    assert!(matches!(after.shown.as_slice(), [ShownCheck::Update { .. }]));
    assert!(after.alerts.alerts.is_empty(), "{after:?}");
    assert!(has_alert(), "kept until the app confirms the update");
}

/// The app may fail to show a check's update (Android drops some), so a
/// showing message's alert waits for the app: if its notification is
/// gone by the next check, the alert shows the message.
#[tokio::test(flavor = "multi_thread")]
async fn a_showing_messages_alert_stays_until_the_app_confirms_it() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());
    sync_all(&[&admin, &bob]).await;
    let checked = bob
        .notifications_after_sync(&[], &from_notices(&[&notice.message]), None)
        .unwrap();
    assert!(checked.alerts.alerts.is_empty(), "{checked:?}");

    let after = bob.notifications_after_sync(&[], &[], None).unwrap();

    assert_eq!(alerted_messages(&after), vec![notice.message]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_the_app_confirms_showing_doesnt_alert_again() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());
    sync_all(&[&admin, &bob]).await;
    bob.notifications_after_sync(&[], &from_notices(&[&notice.message]), None)
        .unwrap();
    bob.confirm_message_alerts(&[receipt_for(&notice)]).unwrap();

    let after = bob.notifications_after_sync(&[], &[], None).unwrap();

    assert!(after.alerts.alerts.is_empty(), "{after:?}");
}

/// A conversation's receipt leaves alone the alert of a message whose
/// notification still shows: that one waits for its own confirmation.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_receipt_doesnt_cover_a_showing_messages_alert() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());
    let later = admin
        .send_message(&notice.channel, &mentioning(&bob, "and dessert?"), None)
        .unwrap();
    sync_all(&[&admin, &bob]).await;
    let checked = bob
        .notifications_after_sync(&[], &from_notices(&[&notice.message]), None)
        .unwrap();
    assert_eq!(alerted_messages(&checked), vec![later]);
    bob.confirm_alerts(&receipts_of(&checked)).unwrap();

    let after = bob.notifications_after_sync(&[], &[], None).unwrap();

    assert_eq!(alerted_messages(&after), vec![notice.message]);
}

/// A notice swiped away before its message came: the app confirms it, so
/// the message never alerts again.
#[tokio::test(flavor = "multi_thread")]
async fn an_alert_confirmed_before_its_message_arrives_never_shows() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());
    bob.confirm_message_alerts(&[receipt_for(&notice)]).unwrap();
    sync_all(&[&admin, &bob]).await;

    let after = bob.notifications_after_sync(&[], &[], None).unwrap();

    assert!(after.alerts.alerts.is_empty(), "{after:?}");
}

/// A notice whose claim the sync didn't confirm goes, and the message's
/// own saved alert shows it as it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_whose_claim_fails_leaves_its_saved_alert() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let general = channel_id(&admin, "general");
    let message = admin.send_message(&general, "lunch?", None).unwrap();
    let notice = notice_of_last(&admin, &general, &message, Reason::Mention);
    shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());
    sync_all(&[&admin, &bob]).await;

    let after = bob
        .notifications_after_sync(&[], &from_notices(&[&message]), None)
        .unwrap();

    assert_eq!(after.shown, vec![ShownCheck::Remove]);
    assert_eq!(alerted_messages(&after), vec![message]);
}

/// A check took the notice down before its message came (a sync caught
/// up without it, as one that couldn't download it does): when the
/// message comes, its saved alert shows it.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_removed_before_its_message_came_doesnt_hide_its_alert() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());
    assert!(bob.sync_once(Duration::from_secs(20)).await.unwrap());
    let removed = bob
        .notifications_after_sync(&[], &from_notices(&[&notice.message]), None)
        .unwrap();
    assert_eq!(removed.shown, vec![ShownCheck::Remove]);
    admin.sync().await;
    assert!(bob.sync_once(Duration::from_secs(20)).await.unwrap());

    let after = bob.notifications_after_sync(&[], &[], None).unwrap();

    assert_eq!(alerted_messages(&after), vec![notice.message]);
}

/// A notice shown more than a day before its message arrived was taken
/// down by then, so the message alerts as usual.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_shown_a_day_before_its_message_leaves_its_saved_alert() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    let shown_ms = now_ms().unwrap() - 25 * 60 * MINUTE_MS;
    let early = Notice {
        sent_ms: shown_ms,
        ..notice
    };
    shown(
        bob.receive_notice_at(&sealed(&admin, &bob, &early), shown_ms)
            .unwrap(),
    );
    sync_all(&[&admin, &bob]).await;

    let after = bob.notifications_after_sync(&[], &[], None).unwrap();

    assert_eq!(alerted_messages(&after), vec![early.message]);
}

/// Right after a notice sounded, alerts anywhere in its workspace show
/// quietly: a phone sounds at most once a workspace in 30 seconds.
#[tokio::test(flavor = "multi_thread")]
async fn alerts_right_after_a_notice_sounded_are_quiet() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    assert!(shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap()).should_sound);
    admin
        .send_message(&notice.channel, &mentioning(&bob, "and dessert?"), None)
        .unwrap();
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    admin.send_message(&dm, "see you there", None).unwrap();
    sync_all(&[&admin, &bob]).await;

    let after = bob
        .notifications_after_sync(&[], &from_notices(&[&notice.message]), None)
        .unwrap();

    assert!(!alert_in(&after, &notice.channel).is_loud);
    assert!(!alert_in(&after, &dm).is_loud);
}

/// Alerts a check finds in several conversations sound once, for the
/// newest.
#[tokio::test(flavor = "multi_thread")]
async fn alerts_in_several_conversations_sound_once_for_the_newest() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let general = channel_id(&admin, "general");
    admin
        .send_message(&general, &mentioning(&bob, "lunch?"), None)
        .unwrap();
    sync_all(&[&admin, &bob]).await;
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    admin.send_message(&dm, "see you there", None).unwrap();
    sync_all(&[&admin, &bob]).await;

    let after = bob.notifications_after_sync(&[], &[], None).unwrap();

    assert!(alert_in(&after, &dm).is_loud);
    assert!(!alert_in(&after, &general).is_loud);
}

/// A saved alert that sounded counts as a notice that did: a notice right
/// after it in the same conversation shows quietly.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_right_after_a_loud_saved_alert_is_quiet() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    admin.send_message(&dm, "lunch?", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    let after = bob.notifications_after_sync(&[], &[], None).unwrap();
    assert!(alert_in(&after, &dm).is_loud);
    bob.confirm_alerts(&receipts_of(&after)).unwrap();
    let next = admin.send_message(&dm, "at noon", None).unwrap();
    let notice = notice_of_last(&admin, &dm, &next, Reason::Dm);

    let shown = shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());

    assert!(!shown.should_sound);
}

/// The app confirms what its notifications show after every check, saved
/// alerts too; one that sounded still counts as sounding.
#[tokio::test(flavor = "multi_thread")]
async fn a_loud_saved_alert_confirmed_again_as_shown_still_quiets_the_next_notice() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    let message = admin.send_message(&dm, "lunch?", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    let after = bob.notifications_after_sync(&[], &[], None).unwrap();
    assert!(alert_in(&after, &dm).is_loud);
    bob.confirm_alerts(&receipts_of(&after)).unwrap();
    bob.confirm_message_alerts(&[MessageReceipt {
        channel: dm.clone(),
        message,
    }])
    .unwrap();
    let next = admin.send_message(&dm, "at noon", None).unwrap();
    let notice = notice_of_last(&admin, &dm, &next, Reason::Dm);

    let shown = shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());

    assert!(!shown.should_sound);
}

/// As on the desktop, the channel in front of the person alerts for
/// nothing: its saved alerts are confirmed, so they don't show once it's
/// gone either. Other conversations' alerts show as usual.
#[tokio::test(flavor = "multi_thread")]
async fn the_channel_on_screen_shows_no_alerts_now_or_later() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    admin.send_message(&dm, "lunch?", None).unwrap();
    let standup = admin
        .send_message(&channel_id(&admin, "general"), "standup moved", None)
        .unwrap();
    sync_all(&[&admin, &bob]).await;

    let on_screen = bob
        .notifications_after_sync(&[], &[], Some(&channel_on_screen(&dm)))
        .unwrap();
    let after = bob.notifications_after_sync(&[], &[], None).unwrap();

    assert_eq!(alerted_messages(&on_screen), vec![standup.clone()]);
    assert_eq!(alerted_messages(&after), vec![standup]);
}

/// A thread on screen leaves out its own messages only: the channel's
/// other messages still alert, now and later.
#[tokio::test(flavor = "multi_thread")]
async fn a_thread_on_screen_shows_no_alerts_for_its_replies_now_or_later() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let plan = admin.send_message(&general, "plan", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    confirm_every_alert(&bob);
    admin.send_message(&general, "on it", Some(plan.clone())).unwrap();
    let news = admin.send_message(&general, "news", None).unwrap();
    sync_all(&[&admin, &bob]).await;

    let in_thread = bob
        .notifications_after_sync(&[], &[], Some(&thread_on_screen(&general, &plan)))
        .unwrap();
    let after = bob.notifications_after_sync(&[], &[], None).unwrap();

    assert_eq!(alerted_with_more(&in_thread), vec![(news.clone(), 0)]);
    assert_eq!(alerted_with_more(&after), vec![(news, 0)]);
}

/// The channel on screen leaves out its top-level messages only: a reply
/// in one of its threads, which shows only in the thread, still alerts.
#[tokio::test(flavor = "multi_thread")]
async fn the_channel_on_screen_still_alerts_for_replies_in_its_threads() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let plan = admin.send_message(&general, "plan", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    confirm_every_alert(&bob);
    admin.send_message(&general, "news", None).unwrap();
    let reply = admin.send_message(&general, "on it", Some(plan)).unwrap();
    sync_all(&[&admin, &bob]).await;

    let in_channel = bob
        .notifications_after_sync(&[], &[], Some(&channel_on_screen(&general)))
        .unwrap();
    let after = bob.notifications_after_sync(&[], &[], None).unwrap();

    assert_eq!(alerted_with_more(&in_channel), vec![(reply.clone(), 0)]);
    assert_eq!(alerted_with_more(&after), vec![(reply, 0)]);
}

/// Nothing sounded for the channel on screen, so a notice right after
/// still sounds there.
#[tokio::test(flavor = "multi_thread")]
async fn alerts_left_out_on_screen_dont_quiet_the_next_notice() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    admin.send_message(&dm, "lunch?", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    bob.notifications_after_sync(&[], &[], Some(&channel_on_screen(&dm)))
        .unwrap();
    let next = admin.send_message(&dm, "at noon", None).unwrap();
    let notice = notice_of_last(&admin, &dm, &next, Reason::Dm);

    let shown = shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());

    assert!(shown.should_sound);
}

#[tokio::test(flavor = "multi_thread")]
async fn alerts_a_while_after_a_notice_sounded_are_loud() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    let shown_ms = now_ms().unwrap() - MINUTE_MS;
    let earlier = Notice {
        sent_ms: shown_ms,
        ..notice
    };
    assert!(
        shown(
            bob.receive_notice_at(&sealed(&admin, &bob, &earlier), shown_ms)
                .unwrap()
        )
        .should_sound
    );
    admin
        .send_message(&earlier.channel, &mentioning(&bob, "and dessert?"), None)
        .unwrap();
    sync_all(&[&admin, &bob]).await;

    let after = bob
        .notifications_after_sync(&[], &from_notices(&[&earlier.message]), None)
        .unwrap();

    assert!(alert_in(&after, &earlier.channel).is_loud);
}
