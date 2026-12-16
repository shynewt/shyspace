//! Receiving notices by push: what shows before the phone syncs, how it
//! sounds, and when the phone syncs first.

use super::{
    notice_registration::{current_notice_public, registered},
    support::*,
};
use crate::{
    Workspace,
    notices::format::{Notice, Reason, Recipient, seal_notice},
    ops::now_ms,
    views::{AlertSubject, NoticeOutcome, NotifyLevel, ShownNotice, StatusUpdate},
};

const MINUTE_MS: i64 = 60 * 1000;

/// A notice from `author` about the message they wrote last, as their
/// device would send it.
pub(super) fn notice_of_last(author: &Workspace, channel: &str, message: &str, reason: Reason) -> Notice {
    Notice {
        author: author.me(),
        seq: author.state().store.last_seq(&author.me()).unwrap(),
        channel: channel.to_owned(),
        message: message.to_owned(),
        thread_root: None,
        reason,
        sent_ms: now_ms().unwrap(),
        preview: "lunch?".into(),
        more: 0,
    }
}

/// `notice`, signed by `author` and sealed to `recipient`'s notice key.
pub(super) fn sealed(author: &Workspace, recipient: &Workspace, notice: &Notice) -> Vec<u8> {
    seal_notice(
        &author.inner.identity,
        Recipient {
            workspace_id: &recipient.inner.config.workspace_id,
            device: &recipient.me(),
        },
        &current_notice_public(recipient),
        notice,
    )
    .unwrap()
}

pub(super) fn shown(outcome: NoticeOutcome) -> ShownNotice {
    match outcome {
        NoticeOutcome::Show { notice } => notice,
        other => panic!("expected a notice to show, got {other:?}"),
    }
}

/// Ada mentions Bob in #general; Bob's phone hasn't synced it.
async fn mention_waiting_for_bob() -> (tempfile::TempDir, Workspace, Workspace, Notice) {
    let (root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let general = channel_id(&admin, "general");
    let message = admin.send_message(&general, "lunch?", None).unwrap();
    let notice = notice_of_last(&admin, &general, &message, Reason::Mention);
    (root, admin, bob, notice)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_notice_from_a_teammate_shows_before_the_sync() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;

    let shown = shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());

    let AlertSubject::Message {
        channel,
        channel_name,
        message,
        author,
        author_name,
        preview,
    } = shown.subject
    else {
        panic!("a message");
    };
    assert_eq!((channel, message), (notice.channel, notice.message));
    assert_eq!(channel_name, "general");
    assert_eq!((author, author_name.as_str()), (admin.my_id(), "Ada"));
    assert_eq!(preview, "lunch?");
    assert!(shown.should_sound);
    assert!(!shown.is_place_unknown);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_sounds_once_in_half_a_minute() {
    let (_root, admin, bob, first) = mention_waiting_for_bob().await;
    bob.receive_notice(&sealed(&admin, &bob, &first)).unwrap();
    let second = admin.send_message(&first.channel, "now?", None).unwrap();

    let next = notice_of_last(&admin, &first.channel, &second, Reason::Mention);
    let shown = shown(bob.receive_notice(&sealed(&admin, &bob, &next)).unwrap());

    assert!(!shown.should_sound);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_notice_written_long_ago_shows_quietly() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    let late = Notice {
        sent_ms: notice.sent_ms - 20 * MINUTE_MS,
        ..notice
    };

    let shown = shown(bob.receive_notice(&sealed(&admin, &bob, &late)).unwrap());

    assert!(!shown.should_sound);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_notice_in_a_muted_channel_is_dropped() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    bob.set_notify_level(&notice.channel, NotifyLevel::Nothing)
        .unwrap();

    let outcome = bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap();

    assert_eq!(outcome, NoticeOutcome::Drop);
}

#[tokio::test(flavor = "multi_thread")]
async fn under_mentions_only_a_mention_shows() {
    let (_root, admin, bob, mention) = mention_waiting_for_bob().await;
    bob.set_notify_level(&mention.channel, NotifyLevel::Mentions)
        .unwrap();
    let claimed_dm = Notice {
        reason: Reason::Dm,
        ..mention.clone()
    };

    assert_eq!(
        bob.receive_notice(&sealed(&admin, &bob, &claimed_dm)).unwrap(),
        NoticeOutcome::Drop
    );
    assert!(matches!(
        bob.receive_notice(&sealed(&admin, &bob, &mention)).unwrap(),
        NoticeOutcome::Show { .. }
    ));
}

/// A DM Bob's phone doesn't know yet can't be checked: the phone syncs
/// first, and if it can't, shows who wrote without the text.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_in_a_dm_not_known_here_syncs_first_or_shows_only_who_wrote() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    let message = admin.send_message(&dm, "lunch?", None).unwrap();
    let wire = sealed(&admin, &bob, &notice_of_last(&admin, &dm, &message, Reason::Dm));

    assert_eq!(bob.receive_notice(&wire).unwrap(), NoticeOutcome::Sync);
    let shown = shown(bob.receive_notice_unsynced(&wire).unwrap());

    assert!(shown.is_place_unknown);
    let AlertSubject::Message {
        preview, author_name, ..
    } = shown.subject
    else {
        panic!("a message");
    };
    assert_eq!((preview.as_str(), author_name.as_str()), ("", "Ada"));
}

/// The sync a notice asks for brings the message as a saved alert, with
/// the full rules and the real text.
#[tokio::test(flavor = "multi_thread")]
async fn the_sync_a_notice_asks_for_brings_its_saved_alert() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    bob.sync_once(std::time::Duration::from_secs(20)).await.unwrap();
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    let message = admin.send_message(&dm, "lunch?", None).unwrap();
    admin.sync().await;
    let wire = sealed(&admin, &bob, &notice_of_last(&admin, &dm, &message, Reason::Dm));
    assert_eq!(bob.receive_notice(&wire).unwrap(), NoticeOutcome::Sync);

    let found = bob.sync_once(std::time::Duration::from_secs(20)).await.unwrap();

    let [alert] = found.alerts.alerts.as_slice() else {
        panic!("one alert: {found:?}");
    };
    let AlertSubject::Message { message: alerted, .. } = &alert.subject else {
        panic!("a message");
    };
    assert_eq!(*alerted, message);
}

/// Under Mentions, a reply in a thread the phone doesn't know it follows
/// may be one it does once synced; one it chose to follow shows at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_reply_in_a_thread_not_known_as_followed_syncs_first() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let general = channel_id(&admin, "general");
    let root = admin.send_message(&general, "plans", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    bob.set_notify_level(&general, NotifyLevel::Mentions).unwrap();
    let reply = admin
        .send_message(&general, "more plans", Some(root.clone()))
        .unwrap();
    let notice = Notice {
        thread_root: Some(root.clone()),
        ..notice_of_last(&admin, &general, &reply, Reason::ThreadReply)
    };
    let wire = sealed(&admin, &bob, &notice);

    assert_eq!(bob.receive_notice(&wire).unwrap(), NoticeOutcome::Sync);
    bob.set_following(&root, true).unwrap();
    assert!(matches!(
        bob.receive_notice(&wire).unwrap(),
        NoticeOutcome::Show { .. }
    ));
}

/// When the sync can't run, a notice in a conversation not known here is
/// still quieted by this person's status.
#[tokio::test(flavor = "multi_thread")]
async fn a_status_quiets_a_notice_in_a_conversation_not_known_here() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    bob.set_status(StatusUpdate {
        emoji: "🎧",
        text: "Focus",
        until_ms: None,
        alerts: NotifyLevel::Nothing,
    })
    .unwrap();
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    let message = admin.send_message(&dm, "lunch?", None).unwrap();
    let wire = sealed(&admin, &bob, &notice_of_last(&admin, &dm, &message, Reason::Dm));

    assert_eq!(bob.receive_notice_unsynced(&wire).unwrap(), NoticeOutcome::Drop);
}

/// Without a registration nothing could have been sealed to this device,
/// so receiving says so rather than dropping the notice.
#[tokio::test(flavor = "multi_thread")]
async fn receiving_without_a_registration_is_an_error() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    let wire = sealed(&admin, &bob, &notice);
    bob.withdraw_notices().unwrap();

    let error = bob.receive_notice(&wire).unwrap_err();

    assert!(
        format!("{error:#}").contains("no notice registration"),
        "{error:#}"
    );
}
