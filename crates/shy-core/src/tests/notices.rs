//! Receiving notices by push: what shows before the phone syncs, how it
//! sounds, and when the phone syncs first.

use std::time::Duration;

use super::{
    background_check::Backdated,
    notice_registration::{current_notice_public, registered},
    private_attacks::{message, newest_key},
    support::*,
};
use crate::{
    Workspace,
    mentions::{CHANNEL_LINK_MARKDOWN, member_link},
    notices::format::{Notice, Reason, Recipient, seal_notice},
    ops::{Envelope, Op, new_owned_id, now_ms},
    private::{
        crypto::{commitment, new_channel_key},
        ids::private_channel_id,
        ops::PrivateOp,
    },
    storage::StoredKey,
    views::{
        AlertSubject, NoticeOutcome, NotifyLevel, Shown, ShownCheck, ShownFrom, ShownNotice, StatusUpdate,
    },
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

/// `text` mentioning `member`, as its author would write it.
pub(super) fn mentioning(member: &Workspace, text: &str) -> String {
    format!("{text} {}", member_link("Bob", &member.my_id()))
}

/// Ada mentions Bob in #general; Bob's phone hasn't synced it.
pub(super) async fn mention_waiting_for_bob() -> (tempfile::TempDir, Workspace, Workspace, Notice) {
    let (root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let general = channel_id(&admin, "general");
    let message = admin
        .send_message(&general, &mentioning(&bob, "lunch?"), None)
        .unwrap();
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
    assert_eq!(shown.remove_after_ms, 24 * 60 * MINUTE_MS);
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

/// A phone sounds at most once a workspace in 30 seconds, whichever
/// conversation sounded.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_right_after_a_sound_elsewhere_in_its_workspace_is_quiet() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    sync_all(&[&admin, &bob]).await;
    let general = channel_id(&admin, "general");
    let mention = admin
        .send_message(&general, &mentioning(&bob, "lunch?"), None)
        .unwrap();
    let first = notice_of_last(&admin, &general, &mention, Reason::Mention);
    assert!(shown(bob.receive_notice(&sealed(&admin, &bob, &first)).unwrap()).should_sound);
    let message = admin.send_message(&dm, "see you there", None).unwrap();

    let next = notice_of_last(&admin, &dm, &message, Reason::Dm);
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
    let shown = shown(bob.receive_notice_after_sync(&wire).unwrap());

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
    bob.sync_once(Duration::from_secs(20)).await.unwrap();
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    let message = admin.send_message(&dm, "lunch?", None).unwrap();
    admin.sync().await;
    let wire = sealed(&admin, &bob, &notice_of_last(&admin, &dm, &message, Reason::Dm));
    assert_eq!(bob.receive_notice(&wire).unwrap(), NoticeOutcome::Sync);

    bob.sync_once(Duration::from_secs(20)).await.unwrap();

    let found = bob.pending_alerts().unwrap();
    let [alert] = found.alerts.as_slice() else {
        panic!("one alert: {found:?}");
    };
    let AlertSubject::Message { message: alerted, .. } = &alert.subject else {
        panic!("a message");
    };
    assert_eq!(*alerted, message);
    assert_eq!(bob.receive_notice_after_sync(&wire).unwrap(), NoticeOutcome::Drop);
}

/// A sync that finishes without bringing the conversation leaves the
/// notice to show who wrote, as one that couldn't run does.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_that_doesnt_bring_the_conversation_leaves_only_who_wrote() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    let message = admin.send_message(&dm, "lunch?", None).unwrap();
    let wire = sealed(&admin, &bob, &notice_of_last(&admin, &dm, &message, Reason::Dm));
    assert_eq!(bob.receive_notice(&wire).unwrap(), NoticeOutcome::Sync);
    assert!(bob.sync_once(Duration::from_secs(20)).await.unwrap());

    let shown = shown(bob.receive_notice_after_sync(&wire).unwrap());

    assert!(shown.is_place_unknown);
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

    assert_eq!(bob.receive_notice_after_sync(&wire).unwrap(), NoticeOutcome::Drop);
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

/// Each message as a notice shows it, for `Workspace::check_shown`.
pub(super) fn from_notices(messages: &[&str]) -> Vec<Shown> {
    messages
        .iter()
        .map(|message| Shown::Message {
            message: (*message).to_owned(),
            from: ShownFrom::Notice,
        })
        .collect()
}

fn preview_of(check: &ShownCheck) -> &str {
    let ShownCheck::Update {
        subject: AlertSubject::Message { preview, .. },
    } = check
    else {
        panic!("an update of a message: {check:?}");
    };
    preview
}

/// After the sync, a shown notice gives way to the message as stored, with
/// its current text and nothing more claimed.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_sync_a_shown_notice_shows_the_stored_message() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    let claiming_more = Notice { more: 3, ..notice };
    shown(bob.receive_notice(&sealed(&admin, &bob, &claiming_more)).unwrap());
    admin
        .edit_message(&claiming_more.message, &mentioning(&bob, "lunch at noon?"))
        .unwrap();
    sync_all(&[&admin, &bob]).await;

    let checks = bob.check_shown(&from_notices(&[&claiming_more.message])).unwrap();

    let [check] = checks.as_slice() else {
        panic!("one check: {checks:?}");
    };
    assert_eq!(preview_of(check), "lunch at noon? @Bob");
}

/// A sync that couldn't finish may not have reached the message yet, so
/// the notice stays, however long that takes, until one that caught up.
#[tokio::test(flavor = "multi_thread")]
async fn a_shown_notice_stays_until_a_sync_catches_up() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    assert!(bob.sync_once(Duration::from_secs(20)).await.unwrap());
    let shown_ms = now_ms().unwrap() + 5_000;
    shown(
        bob.receive_notice_at(&sealed(&admin, &bob, &notice), shown_ms)
            .unwrap(),
    );
    admin.sync().await;
    let other_pass = bob.inner.sync_lock.lock().await;
    assert!(!bob.sync_once(Duration::from_millis(200)).await.unwrap());
    let shown = from_notices(&[&notice.message]);

    assert_eq!(
        bob.check_shown_at(&shown, shown_ms + 11 * MINUTE_MS).unwrap(),
        vec![ShownCheck::NotYet]
    );
    drop(other_pass);
    assert!(bob.sync_once(Duration::from_secs(20)).await.unwrap());
    assert!(matches!(
        bob.check_shown(&shown).unwrap().as_slice(),
        [ShownCheck::Update { .. }]
    ));
}

/// Only a sync that caught up counts: one that stopped short says nothing
/// about the message.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_that_stops_short_leaves_a_shown_notice_waiting() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());
    bob.shutdown().await.unwrap();
    assert!(!bob.sync_once(Duration::from_secs(20)).await.unwrap());

    let checks = bob.check_shown(&from_notices(&[&notice.message])).unwrap();

    assert_eq!(checks, vec![ShownCheck::NotYet]);
}

/// A sync counts from when it starts, not from when it was asked for: one
/// that waited for another pass and started after the notice showed has
/// read the bucket since.
#[tokio::test(flavor = "multi_thread")]
async fn a_sync_counts_from_when_it_starts() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    let other_pass = bob.inner.sync_lock.lock().await;
    let waiting = tokio::spawn({
        let bob = bob.clone();
        async move { bob.sync_once(Duration::from_secs(20)).await.unwrap() }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let ahead = Notice {
        seq: notice.seq + 1_000,
        ..notice
    };
    shown(bob.receive_notice(&sealed(&admin, &bob, &ahead)).unwrap());
    drop(other_pass);
    assert!(waiting.await.unwrap());

    let checks = bob.check_shown(&from_notices(&[&ahead.message])).unwrap();

    assert_eq!(checks, vec![ShownCheck::Remove]);
}

/// Ada's message in a private channel, sealed under a key that hasn't
/// reached Bob's phone, and her notice about it.
fn private_message_waiting_for_its_key(
    admin: &Workspace,
    channel: &str,
    key: &StoredKey,
) -> (Envelope, Notice) {
    let op = message(admin, channel, &mentioning(admin, "lunch?"));
    let Op::Message { id, .. } = &op else {
        unreachable!("a message op")
    };
    let mut forger = Forger::new(admin);
    let notice = Notice {
        seq: forger.next_seq,
        ..notice_of_last(admin, channel, id, Reason::Mention)
    };
    (forger.seal_private(key, PrivateOp::Content(op.clone())), notice)
}

/// A message sealed under a key that hasn't reached this phone yet is
/// waited for, though the author's log here has reached it and a sync
/// caught up: the key may come later. Not for longer than a claim shows.
#[tokio::test(flavor = "multi_thread")]
async fn a_shown_notice_waits_while_its_message_waits_for_its_key() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let plans = admin.create_private_channel("plans", &[bob.my_id()]).unwrap();
    sync_all(&[&admin, &bob]).await;
    let key_not_here = StoredKey {
        channel: plans.clone(),
        generation: newest_key(&admin, &plans).generation + 1,
        key: new_channel_key(),
    };
    let (sealed_op, notice) = private_message_waiting_for_its_key(&admin, &plans, &key_not_here);
    shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());
    bob.receive(sealed_op).unwrap();
    assert_eq!(bob.state().store.last_seq(&admin.me()).unwrap(), notice.seq);
    assert!(bob.sync_once(Duration::from_secs(20)).await.unwrap());
    let shown = from_notices(&[&notice.message]);
    let now = now_ms().unwrap();

    assert_eq!(
        bob.check_shown_at(&shown, now + 11 * MINUTE_MS).unwrap(),
        vec![ShownCheck::NotYet]
    );
    assert_eq!(
        bob.check_shown_at(&shown, now + 25 * 60 * MINUTE_MS).unwrap(),
        vec![ShownCheck::Remove]
    );
}

/// Bob was just added to a private channel: the sync brought Ada's message
/// but not yet its key, so no saved alert can show it and the notice shows
/// who wrote.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_whose_message_waits_for_its_key_shows_who_wrote() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let key = new_channel_key();
    let plans = private_channel_id(&admin.me(), &commitment(&key), "plans", &[], &[]).unwrap();
    let key_not_here = StoredKey {
        channel: plans.clone(),
        generation: 0,
        key,
    };
    let (sealed_op, notice) = private_message_waiting_for_its_key(&admin, &plans, &key_not_here);
    let wire = sealed(&admin, &bob, &notice);
    bob.receive(sealed_op).unwrap();

    assert_eq!(bob.receive_notice(&wire).unwrap(), NoticeOutcome::Sync);
    let shown = shown(bob.receive_notice_after_sync(&wire).unwrap());

    assert!(shown.is_place_unknown);
}

/// A device's first finished sync lets no older message alert, so a
/// notice about one shows it after the sync, as stored.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_too_old_to_alert_shows_from_its_notice_after_the_sync() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let general = channel_id(&admin, "general");
    let seq = admin.state().store.next_seq(&admin.me()).unwrap();
    let written =
        Backdated::new(&admin).message(&general, &mentioning(&bob, "written offline"), 15 * MINUTE_MS);
    bob.receive(written).unwrap();
    assert!(bob.pending_alerts().unwrap().alerts.is_empty());
    let message = bob.state().store.latest_message(&general).unwrap().unwrap();
    let notice = Notice {
        seq,
        sent_ms: now_ms().unwrap() - 15 * MINUTE_MS,
        more: 3,
        ..notice_of_last(&admin, &general, &message, Reason::Mention)
    };
    let wire = sealed(&admin, &bob, &notice);

    let shown = shown(bob.receive_notice_after_sync(&wire).unwrap());

    let AlertSubject::Message { preview, .. } = &shown.subject else {
        panic!("a message");
    };
    assert_eq!(preview, "written offline @Bob");
    assert_eq!(shown.more, 0);
    assert!(!shown.should_sound);
    assert!(!shown.is_place_unknown);
}

/// A message a sync brought before its notice arrived showed as a saved
/// alert already, and the app may have confirmed it since.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_for_a_message_whose_saved_alert_showed_is_dropped() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    sync_all(&[&admin, &bob]).await;
    let shown = bob.pending_alerts().unwrap();
    assert_eq!(shown.alerts.len(), 1);
    let receipts: Vec<_> = shown.alerts.iter().map(|alert| alert.receipt.clone()).collect();
    bob.confirm_alerts(&receipts).unwrap();

    let outcome = bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap();

    assert_eq!(outcome, NoticeOutcome::Drop);
}

/// The app showed and confirmed the saved alert, then stopped before
/// letting go of the notice that waited for the sync: judged again, the
/// notice shows nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_notice_whose_alert_was_already_confirmed_shows_nothing() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    let message = admin.send_message(&dm, "lunch?", None).unwrap();
    admin.sync().await;
    let wire = sealed(&admin, &bob, &notice_of_last(&admin, &dm, &message, Reason::Dm));
    assert_eq!(bob.receive_notice(&wire).unwrap(), NoticeOutcome::Sync);
    bob.sync_once(Duration::from_secs(20)).await.unwrap();
    let shown = bob.pending_alerts().unwrap();
    assert_eq!(shown.alerts.len(), 1);
    let receipts: Vec<_> = shown.alerts.iter().map(|alert| alert.receipt.clone()).collect();
    bob.confirm_alerts(&receipts).unwrap();

    assert_eq!(bob.receive_notice_after_sync(&wire).unwrap(), NoticeOutcome::Drop);
}

/// The app's own sync brought the message before its notice was judged,
/// and its saved alert hasn't shown yet: the notice shows the stored
/// message at once instead of leaving it to the next check.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_for_a_stored_message_whose_alert_waits_shows_it_at_once() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    sync_all(&[&admin, &bob]).await;
    assert!(bob.state().store.has_message_alert(&notice.message).unwrap());

    let shown = shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());

    let AlertSubject::Message { preview, .. } = &shown.subject else {
        panic!("a message");
    };
    assert_eq!(preview, "lunch? @Bob");
    assert!(shown.should_sound);
    assert!(!shown.is_place_unknown);
}

/// A message the sync brought shows from its notice only where the notice
/// said and only if this person wants it.
#[tokio::test(flavor = "multi_thread")]
async fn a_brought_message_shows_from_its_notice_only_as_claimed_and_wanted() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let general = channel_id(&admin, "general");
    let random = admin.create_channel("random").unwrap();
    sync_all(&[&admin, &bob]).await;
    let seq = admin.state().store.next_seq(&admin.me()).unwrap();
    let written =
        Backdated::new(&admin).message(&general, &mentioning(&bob, "written offline"), 15 * MINUTE_MS);
    bob.receive(written).unwrap();
    let message = bob.state().store.latest_message(&general).unwrap().unwrap();
    let notice = Notice {
        seq,
        ..notice_of_last(&admin, &general, &message, Reason::Mention)
    };
    let elsewhere = Notice {
        channel: random,
        ..notice.clone()
    };

    assert_eq!(
        bob.receive_notice_after_sync(&sealed(&admin, &bob, &elsewhere))
            .unwrap(),
        NoticeOutcome::Drop
    );
    bob.set_notify_level(&general, NotifyLevel::Nothing).unwrap();
    assert_eq!(
        bob.receive_notice_after_sync(&sealed(&admin, &bob, &notice))
            .unwrap(),
        NoticeOutcome::Drop
    );
}

/// A saved alert isn't held to the claim of a notice about the same
/// message: the level earned it, not the notice.
#[tokio::test(flavor = "multi_thread")]
async fn a_saved_alert_is_not_held_to_a_notice_claim() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let general = channel_id(&admin, "general");
    let message = admin.send_message(&general, "lunch?", None).unwrap();
    let notice = notice_of_last(&admin, &general, &message, Reason::Mention);
    shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());
    sync_all(&[&admin, &bob]).await;
    let as_saved_alert = Shown::Message {
        message: message.clone(),
        from: ShownFrom::SavedAlert,
    };

    let checks = bob
        .check_shown(&[as_saved_alert, from_notices(&[&message]).remove(0)])
        .unwrap();

    assert_eq!(preview_of(&checks[0]), "lunch?");
    assert_eq!(checks[1], ShownCheck::Remove);
}

/// A saved alert the app showed follows its message: edits show, and it
/// goes once the message is deleted.
#[tokio::test(flavor = "multi_thread")]
async fn a_shown_saved_alert_follows_its_message() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let message = admin
        .send_message(&channel_id(&admin, "general"), "lunch?", None)
        .unwrap();
    admin.edit_message(&message, "lunch at noon?").unwrap();
    sync_all(&[&admin, &bob]).await;
    let shown = [Shown::Message {
        message: message.clone(),
        from: ShownFrom::SavedAlert,
    }];

    let checks = bob.check_shown(&shown).unwrap();

    assert_eq!(preview_of(&checks[0]), "lunch at noon?");
    admin.delete_message(&message).unwrap();
    sync_all(&[&admin, &bob]).await;
    assert_eq!(bob.check_shown(&shown).unwrap(), vec![ShownCheck::Remove]);
}

/// A notice whose record as shown is gone (expired, or pushed out by
/// newer ones) has no claim left to check: it shows the stored message if
/// there is one.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_without_its_record_shows_the_stored_message_or_goes() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let message = admin
        .send_message(&channel_id(&admin, "general"), "lunch?", None)
        .unwrap();
    sync_all(&[&admin, &bob]).await;
    let never_stored = new_owned_id(&admin.me());

    let checks = bob
        .check_shown(&from_notices(&[&message, &never_stored]))
        .unwrap();

    assert_eq!(preview_of(&checks[0]), "lunch?");
    assert_eq!(checks[1], ShownCheck::Remove);
}

/// Once its message is confirmed, a notice stays whatever this person did
/// since: muting the channel or turning on do-not-disturb quiets what
/// comes next, not what already shows.
#[tokio::test(flavor = "multi_thread")]
async fn a_confirmed_notice_stays_through_muting_and_do_not_disturb() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());
    bob.set_notify_level(&notice.channel, NotifyLevel::Nothing)
        .unwrap();
    bob.set_status(StatusUpdate {
        emoji: "🎧",
        text: "Focus",
        until_ms: None,
        alerts: NotifyLevel::Nothing,
    })
    .unwrap();
    sync_all(&[&admin, &bob]).await;

    let checks = bob.check_shown(&from_notices(&[&notice.message])).unwrap();

    assert_eq!(preview_of(&checks[0]), "lunch? @Bob");
}

/// A real message stays shown after its author is removed, as its saved
/// alert would.
#[tokio::test(flavor = "multi_thread")]
async fn a_confirmed_notice_stays_after_its_author_is_removed() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob, &carol]).await;
    let message = carol
        .send_message(&general, &mentioning(&bob, "bye"), None)
        .unwrap();
    let notice = notice_of_last(&carol, &general, &message, Reason::Mention);
    shown(bob.receive_notice(&sealed(&carol, &bob, &notice)).unwrap());
    carol.sync().await;
    admin.remove_member(&carol.my_id()).await.unwrap();
    sync_all(&[&admin, &bob]).await;
    assert!(bob.state().store.was_removed(&carol.me()).unwrap());

    let checks = bob.check_shown(&from_notices(&[&message])).unwrap();

    assert_eq!(preview_of(&checks[0]), "bye @Bob");
}

/// Under Mentions, a notice that claimed a mention shows until the sync,
/// then goes if the message doesn't mention this person.
#[tokio::test(flavor = "multi_thread")]
async fn a_claimed_mention_that_isnt_one_goes_after_the_sync() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let general = channel_id(&admin, "general");
    bob.set_notify_level(&general, NotifyLevel::Mentions).unwrap();
    let message = admin.send_message(&general, "lunch?", None).unwrap();
    let notice = notice_of_last(&admin, &general, &message, Reason::Mention);
    shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());
    sync_all(&[&admin, &bob]).await;

    let checks = bob.check_shown(&from_notices(&[&message])).unwrap();

    assert_eq!(checks, vec![ShownCheck::Remove]);
}

/// A reply in a thread this person follows stays after the sync; a
/// message that claimed to be one and isn't goes.
#[tokio::test(flavor = "multi_thread")]
async fn a_claimed_reply_stays_only_if_it_is_one_in_a_followed_thread() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let general = channel_id(&admin, "general");
    let root = admin
        .send_message(&general, &mentioning(&bob, "plans"), None)
        .unwrap();
    sync_all(&[&admin, &bob]).await;
    let reply = admin
        .send_message(&general, "more plans", Some(root.clone()))
        .unwrap();
    let reply_notice = Notice {
        thread_root: Some(root.clone()),
        ..notice_of_last(&admin, &general, &reply, Reason::ThreadReply)
    };
    shown(bob.receive_notice(&sealed(&admin, &bob, &reply_notice)).unwrap());
    let not_a_reply = admin.send_message(&general, "elsewhere", None).unwrap();
    let not_a_reply_notice = Notice {
        thread_root: Some(root),
        ..notice_of_last(&admin, &general, &not_a_reply, Reason::ThreadReply)
    };
    shown(
        bob.receive_notice(&sealed(&admin, &bob, &not_a_reply_notice))
            .unwrap(),
    );
    sync_all(&[&admin, &bob]).await;

    let checks = bob.check_shown(&from_notices(&[&reply, &not_a_reply])).unwrap();

    assert_eq!(preview_of(&checks[0]), "more plans");
    assert_eq!(checks[1], ShownCheck::Remove);
}

/// A DM notice gives way to the stored DM.
#[tokio::test(flavor = "multi_thread")]
async fn a_shown_dm_notice_shows_the_stored_message() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let dm = admin.open_dm(&[bob.my_id()]).unwrap();
    sync_all(&[&admin, &bob]).await;
    let message = admin.send_message(&dm, "lunch at noon?", None).unwrap();
    shown(
        bob.receive_notice(&sealed(
            &admin,
            &bob,
            &notice_of_last(&admin, &dm, &message, Reason::Dm),
        ))
        .unwrap(),
    );
    sync_all(&[&admin, &bob]).await;

    let checks = bob.check_shown(&from_notices(&[&message])).unwrap();

    assert_eq!(preview_of(&checks[0]), "lunch at noon?");
}

/// A notice in a private channel gives way to the message as opened here.
#[tokio::test(flavor = "multi_thread")]
async fn a_shown_private_notice_shows_the_stored_message() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let plans = admin.create_private_channel("plans", &[bob.my_id()]).unwrap();
    sync_all(&[&admin, &bob]).await;
    let message = admin
        .send_message(&plans, &format!("lunch? {CHANNEL_LINK_MARKDOWN}"), None)
        .unwrap();
    let notice = notice_of_last(&admin, &plans, &message, Reason::GroupMention);
    shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());
    sync_all(&[&admin, &bob]).await;

    let checks = bob.check_shown(&from_notices(&[&message])).unwrap();

    assert_eq!(preview_of(&checks[0]), "lunch? @channel");
}

/// A notice naming a message its author's log doesn't hold goes as soon
/// as that log here reaches its place, even without a sync.
#[tokio::test(flavor = "multi_thread")]
async fn a_shown_notice_goes_once_the_log_reaches_it_without_its_message() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let general = channel_id(&admin, "general");
    let mut forger = Forger::new(&admin);
    let invented = Notice {
        seq: forger.next_seq,
        ..notice_of_last(&admin, &general, &new_owned_id(&admin.me()), Reason::Mention)
    };
    shown(bob.receive_notice(&sealed(&admin, &bob, &invented)).unwrap());
    let real = forger.seal(Op::Message {
        id: new_owned_id(&admin.me()),
        channel: general,
        text: mentioning(&bob, "real words"),
        reply_to: None,
    });
    bob.receive(real).unwrap();
    assert_eq!(bob.state().store.last_seq(&admin.me()).unwrap(), invented.seq);

    let checks = bob.check_shown(&from_notices(&[&invented.message])).unwrap();

    assert_eq!(checks, vec![ShownCheck::Remove]);
}

/// A notice in a channel deleted since goes, even before its message
/// arrives.
#[tokio::test(flavor = "multi_thread")]
async fn a_shown_notice_in_a_channel_deleted_since_goes() {
    let (_root, admin, bob, notice) = mention_waiting_for_bob().await;
    let plans = admin.create_channel("plans").unwrap();
    sync_all(&[&admin, &bob]).await;
    let message = new_owned_id(&admin.me());
    let notice = Notice {
        channel: plans.clone(),
        message: message.clone(),
        seq: notice.seq + 100,
        ..notice
    };
    shown(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap());
    bob.receive(Forger::new(&admin).seal(Op::Delete { id: plans }))
        .unwrap();

    let checks = bob.check_shown(&from_notices(&[&message])).unwrap();

    assert_eq!(checks, vec![ShownCheck::Remove]);
}

/// A notice whose message an admin deleted goes at once, even before the
/// message itself arrives.
#[tokio::test(flavor = "multi_thread")]
async fn a_shown_notice_for_a_message_deleted_since_goes() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob, &carol]).await;
    let message = carol
        .send_message(&general, &mentioning(&bob, "lunch?"), None)
        .unwrap();
    let notice = notice_of_last(&carol, &general, &message, Reason::Mention);
    shown(bob.receive_notice(&sealed(&carol, &bob, &notice)).unwrap());
    bob.receive(Forger::new(&admin).seal(Op::Delete { id: message.clone() }))
        .unwrap();
    assert!(bob.state().store.last_seq(&carol.me()).unwrap() < notice.seq);

    let checks = bob.check_shown(&from_notices(&[&message])).unwrap();

    assert_eq!(checks, vec![ShownCheck::Remove]);
}
