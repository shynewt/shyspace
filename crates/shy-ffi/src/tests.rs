use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use shy_core::{
    Networking,
    private::person_secrets::PrivateAccess,
    sync::SyncStatus,
    views::{
        AlertSubject, Change, Management, MessageReceipt, NoticeOutcome, NotifyLevel, Shown, ShownCheck,
        ShownFrom,
    },
};
use tokio::sync::mpsc;

use crate::{
    BucketSettings, ChangeListener, DeviceKeyStore, DeviceKeyStoreError, ShyApp, ShyError, SyncProblems,
};

#[derive(Default)]
struct AppKeystore {
    secrets: Mutex<BTreeMap<String, Vec<u8>>>,
    is_locked: bool,
}

impl DeviceKeyStore for AppKeystore {
    fn read(&self, account: String) -> Result<Option<Vec<u8>>, DeviceKeyStoreError> {
        if self.is_locked {
            return Err(DeviceKeyStoreError::Failed {
                reason: "the keystore is locked".into(),
            });
        }
        Ok(self.secrets.lock().unwrap().get(&account).cloned())
    }

    fn create(&self, account: String, secret: Vec<u8>) -> Result<(), DeviceKeyStoreError> {
        let mut secrets = self.secrets.lock().unwrap();
        if secrets.contains_key(&account) {
            return Err(DeviceKeyStoreError::Failed {
                reason: format!("{account} already has a secret"),
            });
        }
        secrets.insert(account, secret);
        Ok(())
    }

    fn delete(&self, account: String) -> Result<(), DeviceKeyStoreError> {
        self.secrets.lock().unwrap().remove(&account);
        Ok(())
    }
}

struct ChangeChannel(mpsc::UnboundedSender<Change>);

impl ChangeListener for ChangeChannel {
    fn on_change(&self, change: Change) {
        let _ = self.0.send(change);
    }

    fn on_closed(&self) {}
}

struct ClosedSignal(Arc<tokio::sync::Notify>);

impl ChangeListener for ClosedSignal {
    fn on_change(&self, _change: Change) {}

    fn on_closed(&self) {
        self.0.notify_one();
    }
}

fn app_in(dir: &tempfile::TempDir, keystore: &Arc<AppKeystore>) -> Arc<ShyApp> {
    ShyApp::with_memory_bucket(
        dir.path().to_string_lossy().into_owned(),
        keystore.clone(),
        Networking::Offline,
    )
}

fn unused_bucket() -> Arc<BucketSettings> {
    BucketSettings::new(
        "http://unused".into(),
        "us-east-1".into(),
        "unused".into(),
        "unused".into(),
        "unused-secret".into(),
    )
}

async fn create_acme(app: &ShyApp) -> Arc<crate::ShyWorkspace> {
    app.create_workspace("Acme".into(), "Ada".into(), unused_bucket())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_app_has_no_workspaces() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    assert!(app.open_all().await.unwrap().is_empty());
    assert!(app.workspaces().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_went_online_keeps_its_workspaces_working_and_makes_more() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    assert!(!acme.is_online(), "the app starts offline");

    app.go_online().await.unwrap();
    let beta = app
        .create_workspace("Beta".into(), "Ada".into(), unused_bucket())
        .await
        .unwrap();

    assert!(acme.is_online() && beta.is_online());

    for workspace in [&acme, &beta] {
        let general = general_of(workspace).await;
        workspace
            .send_message(general, "hello".into(), None)
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_created_workspace_has_a_general_channel_to_write_in() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;

    let channels = acme.channels().await.unwrap();
    let general = channels.iter().find(|channel| channel.name == "general").unwrap();
    acme.send_message(general.id.clone(), "hello from a phone".into(), None)
        .await
        .unwrap();

    let messages = acme.messages(general.id.clone(), None, 50).await.unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].text, "hello from a phone");
    assert_eq!(messages[0].author_name, "Ada");
    let listed = app.workspaces().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "Acme");
    assert_eq!(listed[0].workspace_id, acme.workspace_id());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_device_key_lives_in_the_apps_keystore_and_opens_the_workspace_again() {
    let dir = tempfile::tempdir().unwrap();
    let keystore = Arc::new(AppKeystore::default());
    let app = app_in(&dir, &keystore);
    let workspace_id = create_acme(&app).await.workspace_id();
    assert_eq!(
        keystore
            .secrets
            .lock()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        [format!("device-key-{workspace_id}")]
    );
    app.close_all().await.unwrap();
    drop(app);

    let reopened = app_in(&dir, &keystore);
    assert!(reopened.open_all().await.unwrap().is_empty());
    let acme = reopened.workspace(workspace_id.clone()).unwrap();
    assert_eq!(acme.name(), "Acme");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_that_fails_to_open_can_be_removed_from_this_device() {
    let dir = tempfile::tempdir().unwrap();
    let keystore = Arc::new(AppKeystore::default());
    let app = app_in(&dir, &keystore);
    let workspace_id = create_acme(&app).await.workspace_id();
    app.close_all().await.unwrap();
    drop(app);
    keystore.secrets.lock().unwrap().clear();

    let reopened = app_in(&dir, &keystore);
    let failures = reopened.open_all().await.unwrap();
    assert_eq!(
        failures
            .iter()
            .map(|failure| &failure.workspace_id)
            .collect::<Vec<_>>(),
        [&workspace_id]
    );
    assert_eq!(reopened.workspaces().await.unwrap()[0].name, "Acme");
    let folders_here =
        || std::fs::read_dir(dir.path().join("workspaces")).map_or(0, |entries| entries.count());
    assert_eq!(folders_here(), 1);

    reopened.leave(workspace_id).await.unwrap();

    assert!(reopened.open_all().await.unwrap().is_empty());
    assert!(reopened.workspaces().await.unwrap().is_empty());
    assert_eq!(folders_here(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_keystore_is_an_error_the_app_can_show() {
    let dir = tempfile::tempdir().unwrap();
    let keystore = Arc::new(AppKeystore {
        is_locked: true,
        ..AppKeystore::default()
    });
    let app = app_in(&dir, &keystore);
    let error = app
        .create_workspace("Acme".into(), "Ada".into(), unused_bucket())
        .await
        .err()
        .unwrap();
    let ShyError::Failed { reason } = error;
    assert!(reason.contains("the keystore is locked"), "{reason}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_listener_hears_its_workspace_close() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    let closed = Arc::new(tokio::sync::Notify::new());
    let _subscription = acme.subscribe(Arc::new(ClosedSignal(closed.clone())));
    drop(acme);

    app.close_all().await.unwrap();

    tokio::time::timeout(Duration::from_secs(5), closed.notified())
        .await
        .expect("the listener heard the workspace close");
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_reach_the_listener_until_the_subscription_ends() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    let general = acme.channels().await.unwrap()[0].id.clone();
    let (sender, mut changes) = mpsc::unbounded_channel();
    let subscription = acme.subscribe(Arc::new(ChangeChannel(sender)));

    acme.send_message(general.clone(), "hi".into(), None)
        .await
        .unwrap();
    let expected = Change::Messages {
        channel: general.clone(),
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while changes.recv().await.unwrap() != expected {}
    })
    .await
    .expect("the message's change reached the listener");

    subscription.cancel();
    tokio::time::sleep(Duration::from_millis(50)).await;
    while changes.try_recv().is_ok() {}
    acme.send_message(general, "again".into(), None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        changes.try_recv().is_err(),
        "a cancelled subscription stays quiet"
    );
}

async fn general_of(acme: &crate::ShyWorkspace) -> String {
    let channels = acme.channels().await.unwrap();
    channels
        .into_iter()
        .find(|channel| channel.name == "general")
        .unwrap()
        .id
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_can_be_shown_as_plain_text() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;

    let plain = acme.plain_texts(vec!["**ship** it `now`".into()]).await.unwrap();

    assert_eq!(plain, ["ship it now"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_can_be_reacted_to_edited_and_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    let general = general_of(&acme).await;
    let id = acme
        .send_message(general.clone(), "hello".into(), None)
        .await
        .unwrap();
    let only_message = || async { acme.messages(general.clone(), None, 50).await.unwrap() };

    acme.react(id.clone(), "👍".into(), true).await.unwrap();
    let reactions = &only_message().await[0].reactions;
    assert_eq!(reactions.len(), 1);
    assert_eq!(
        (reactions[0].emoji.as_str(), reactions[0].count, reactions[0].mine),
        ("👍", 1, true)
    );

    acme.react(id.clone(), "👍".into(), false).await.unwrap();
    assert!(only_message().await[0].reactions.is_empty());

    acme.edit_message(id.clone(), "hello, again".into())
        .await
        .unwrap();
    let edited = &only_message().await[0];
    assert_eq!((edited.text.as_str(), edited.is_edited), ("hello, again", true));

    acme.delete_message(id).await.unwrap();
    assert!(only_message().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn reading_up_to_a_message_moves_the_channels_read_position_to_it() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    let general = general_of(&acme).await;
    acme.send_message(general.clone(), "first".into(), None)
        .await
        .unwrap();
    let second = acme
        .send_message(general.clone(), "second".into(), None)
        .await
        .unwrap();

    acme.mark_read(general.clone(), second.clone()).await.unwrap();

    let messages = acme.messages(general.clone(), None, 50).await.unwrap();
    let read_up_to = messages.iter().find(|message| message.id == second).unwrap();
    let channel = acme
        .channels()
        .await
        .unwrap()
        .into_iter()
        .find(|channel| channel.id == general)
        .unwrap();
    let last_read = channel.last_read.unwrap();
    assert_eq!(
        (last_read.lamport, last_read.device.as_str()),
        (read_up_to.lamport, read_up_to.device.as_str())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_channels_notification_level_can_be_set_here() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    let general = general_of(&acme).await;

    acme.set_notify_level(general.clone(), NotifyLevel::Mentions)
        .await
        .unwrap();

    let channel = acme
        .channels()
        .await
        .unwrap()
        .into_iter()
        .find(|channel| channel.id == general)
        .unwrap();
    assert_eq!(channel.notify, NotifyLevel::Mentions);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_members_are_listed_with_their_names() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    let general = general_of(&acme).await;
    acme.send_message(general.clone(), "mine".into(), None)
        .await
        .unwrap();
    let me = acme.messages(general, None, 1).await.unwrap()[0].author.clone();

    let members = acme.members().await.unwrap();

    assert_eq!(members.len(), 1);
    assert_eq!(
        (members[0].id.as_str(), members[0].name.as_str()),
        (me.as_str(), "Ada")
    );
    assert!(members[0].is_admin);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thread_lists_its_first_message_then_its_replies() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    let general = general_of(&acme).await;
    let root = acme
        .send_message(general.clone(), "lunch?".into(), None)
        .await
        .unwrap();
    let reply = acme
        .send_message(general.clone(), "yes".into(), Some(root.clone()))
        .await
        .unwrap();

    let thread = acme.thread(root.clone()).await.unwrap();
    assert_eq!(
        thread.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
        ["lunch?", "yes"]
    );
    let found = acme.linked_message(reply).await.unwrap().unwrap();
    assert_eq!(found.thread_root, Some(root));
}

#[tokio::test(flavor = "multi_thread")]
async fn marking_a_thread_read_refreshes_its_channel() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    let general = general_of(&acme).await;
    let root = acme
        .send_message(general.clone(), "lunch?".into(), None)
        .await
        .unwrap();
    let reply = acme
        .send_message(general.clone(), "yes".into(), Some(root.clone()))
        .await
        .unwrap();
    let (sender, mut changes) = mpsc::unbounded_channel();
    let _subscription = acme.subscribe(Arc::new(ChangeChannel(sender)));

    acme.mark_thread_read(root, reply).await.unwrap();

    let expected = Change::Messages { channel: general };
    tokio::time::timeout(Duration::from_secs(5), async {
        while changes.recv().await.unwrap() != expected {}
    })
    .await
    .expect("the thread's channel was told to refresh");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_message_is_no_longer_found() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    let general = general_of(&acme).await;
    let root = acme.send_message(general, "lunch?".into(), None).await.unwrap();
    assert!(acme.linked_message(root.clone()).await.unwrap().is_some());

    acme.delete_message(root.clone()).await.unwrap();

    assert!(acme.linked_message(root).await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_inbox_reaches_the_phones_and_has_nothing_from_yourself() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    let general = general_of(&acme).await;
    let root = acme
        .send_message(general.clone(), "lunch?".into(), None)
        .await
        .unwrap();
    acme.send_message(general, "yes".into(), Some(root))
        .await
        .unwrap();

    let inbox = acme.inbox().await.unwrap();

    assert!(inbox.attention.is_empty());
    assert!(inbox.channels.is_empty());
    assert!(inbox.page_mentions.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn marking_a_channel_read_refreshes_the_channels() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    let general = general_of(&acme).await;
    acme.send_message(general.clone(), "hello".into(), None)
        .await
        .unwrap();
    let (sender, mut changes) = mpsc::unbounded_channel();
    let _subscription = acme.subscribe(Arc::new(ChangeChannel(sender)));

    acme.mark_channel_read(general).await.unwrap();

    tokio::time::timeout(Duration::from_secs(5), async {
        while changes.recv().await.unwrap() != Change::Channels {}
    })
    .await
    .expect("the channel list was told to refresh");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_screens_opening_at_once_open_each_workspace_once() {
    let dir = tempfile::tempdir().unwrap();
    let keystore = Arc::new(AppKeystore::default());
    let app = app_in(&dir, &keystore);
    let workspace_id = create_acme(&app).await.workspace_id();
    app.close_all().await.unwrap();
    drop(app);

    for _ in 0..8 {
        let reopened = app_in(&dir, &keystore);
        let (first, second) = tokio::join!(reopened.open_all(), reopened.open_all());
        assert!(first.unwrap().is_empty(), "the first opening failed");
        assert!(second.unwrap().is_empty(), "the second opening failed");
        assert!(reopened.workspace(workspace_id.clone()).is_some());
        reopened.close_all().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pasted_text_that_is_no_link_code_says_so_in_plain_words() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));

    let error = app.read_link_code("hello there".into()).unwrap_err();

    assert_eq!(
        error.to_string(),
        "This isn't a link code. Copy it again from your other device."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn with_no_link_there_is_nothing_to_resume_or_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    app.open_all().await.unwrap();

    assert!(app.resume_link().await.unwrap().is_none());
    assert!(app.cancel_link().await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_made_here_is_not_reading_only() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;

    assert!(!acme.is_reading_only());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_made_here_is_neither_removed_nor_likely_removed() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;

    assert!(!acme.is_removed());
    assert!(!acme.is_likely_removed());
    assert!(!acme.is_only_this_device_removed().await.unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_followed_removal_deletes_the_workspace_and_its_key_leaving_a_note() {
    let dir = tempfile::tempdir().unwrap();
    let keystore = Arc::new(AppKeystore::default());
    let app = app_in(&dir, &keystore);
    let acme = create_acme(&app).await;
    let workspace_id = acme.workspace_id();
    assert!(!acme.is_to_be_erased().await.unwrap());
    assert!(!app.erase_removed().await.unwrap(), "nothing to delete yet");

    acme.rehearse_removal();

    assert!(acme.is_removed());
    assert!(acme.is_to_be_erased().await.unwrap());
    drop(acme);
    assert!(app.erase_removed().await.unwrap());
    assert!(app.workspaces().await.unwrap().is_empty());
    assert!(keystore.secrets.lock().unwrap().is_empty());
    let notes = app.removal_notes().await.unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(
        (notes[0].workspace_id.as_str(), notes[0].name.as_str()),
        (workspace_id.as_str(), "Acme")
    );

    let restarted = app_in(&dir, &keystore);
    restarted.open_all().await.unwrap();
    assert_eq!(restarted.removal_notes().await.unwrap(), notes);
    restarted.dismiss_removal_note(workspace_id).await.unwrap();
    assert!(restarted.removal_notes().await.unwrap().is_empty());
}

/// Opening and erasing at once would open the folder being deleted.
#[tokio::test(flavor = "multi_thread")]
async fn erasing_and_opening_take_turns() {
    let dir = tempfile::tempdir().unwrap();
    let keystore = Arc::new(AppKeystore::default());
    let app = app_in(&dir, &keystore);

    for _ in 0..8 {
        create_acme(&app).await.rehearse_removal();

        let (erased, opened) = tokio::join!(app.erase_removed(), app.open_all());

        erased.unwrap();
        assert_eq!(opened.unwrap().len(), 0);
        assert!(app.workspaces().await.unwrap().is_empty());
        assert!(keystore.secrets.lock().unwrap().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_likely_removed_workspace_is_locked_until_it_reopens_and_a_sync_works() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    let workspace_id = acme.workspace_id();
    assert!(!acme.is_locked());

    acme.rehearse_likely_removal();

    assert!(acme.is_locked() && acme.is_likely_removed());
    assert!(!acme.is_to_be_erased().await.unwrap());
    drop(acme);
    assert!(app.reopen(workspace_id.clone()).await.unwrap().is_empty());
    let acme = app.workspace(workspace_id).unwrap();
    assert!(acme.is_locked() && !acme.is_likely_removed());
    assert!(acme.sync_once(20_000).await.unwrap());
    assert!(!acme.is_locked());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_made_here_has_no_sync_problems() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;

    assert_eq!(
        acme.sync_problems(),
        SyncProblems {
            error: None,
            failing_since_ms: None,
            last_failed_ms: None,
            needs_update: false,
            needs_update_from: Vec::new(),
            signed_as_this_device: false,
            waiting_for_pass: false,
        }
    );
}

#[test]
fn sync_problems_carry_everything_the_core_says_stands_in_the_way() {
    let status = SyncStatus {
        error: Some("The bucket can't be reached.".into()),
        failing_since_ms: Some(1_000),
        last_failed_ms: Some(2_000),
        needs_update: true,
        needs_update_from: vec!["bob".into()],
        signed_as_this_device: true,
        waiting_for_pass: true,
        ..SyncStatus::default()
    };

    assert_eq!(
        SyncProblems::from(status),
        SyncProblems {
            error: Some("The bucket can't be reached.".into()),
            failing_since_ms: Some(1_000),
            last_failed_ms: Some(2_000),
            needs_update: true,
            needs_update_from: vec!["bob".into()],
            signed_as_this_device: true,
            waiting_for_pass: true,
        }
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn your_only_device_is_listed_and_the_core_says_why_it_cant_be_removed() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::default());
    let acme = create_acme(&app).await;

    let devices = acme.my_devices().await.unwrap();

    assert_eq!(devices.len(), 1);
    assert!(devices[0].is_this_device);
    assert!(!devices[0].may_remove);
    let Err(ShyError::Failed { reason }) = acme.remove_my_device(devices[0].id.clone()).await else {
        panic!("removing your only device must fail");
    };
    assert_eq!(Some(reason), devices[0].why_not_removable);
    let Err(ShyError::Failed { .. }) = acme.remove_my_device_and_its_links(devices[0].id.clone()).await
    else {
        panic!("removing your only device with its links must fail");
    };
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_made_here_has_private_access_and_manages_its_private_channels() {
    let dir = tempfile::tempdir().unwrap();
    let keystore = Arc::new(AppKeystore::default());
    let app = app_in(&dir, &keystore);
    let acme = create_acme(&app).await;
    assert_eq!(acme.private_access().await.unwrap(), PrivateAccess::Ready);

    let me = acme.members().await.unwrap()[0].id.clone();
    let plans = acme
        .inner
        .create_private_channel("plans", std::slice::from_ref(&me))
        .unwrap();
    let members = acme.private_members(plans.to_string()).await.unwrap();

    assert_eq!(members.members, std::slice::from_ref(&me));
    assert_eq!(members.owner, Some(me));
    assert!(members.is_owner);
    assert_eq!(members.management, Some(Management::Here));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_background_check_finishes_then_says_what_to_show() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;

    assert!(acme.sync_once(20_000).await.unwrap());

    let after = acme
        .notifications_after_sync(Vec::new(), Vec::new(), None)
        .await
        .unwrap();
    assert!(after.notices.is_empty() && after.shown.is_empty());
    assert!(after.alerts.alerts.is_empty());
    acme.confirm_alerts(Vec::new()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_can_be_confirmed_as_shown_before_and_after_they_arrive() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    let general = general_of(&acme).await;
    let stored = acme
        .send_message(general.clone(), "hi".into(), None)
        .await
        .unwrap();
    let receipt = |message: String| MessageReceipt {
        channel: general.clone(),
        message,
    };

    acme.confirm_message_alerts(vec![
        receipt(stored.clone()),
        receipt(format!("{stored}-to-come")),
    ])
    .await
    .unwrap();
}

/// A push that isn't a notice sealed to this device is dropped, whichever
/// way it is judged.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_that_isnt_a_notice_for_this_device_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    acme.inner.begin_notice_registration().unwrap();

    let junk = vec![1; shy_core::notices::format::NOTICE_WIRE_LEN];

    assert_eq!(
        acme.receive_notice(junk.clone()).await.unwrap(),
        NoticeOutcome::Drop
    );
    let after = acme
        .notifications_after_sync(vec![junk], Vec::new(), None)
        .await
        .unwrap();
    assert!(after.notices.is_empty());
}

/// An RFC 8291 receiver key (the P-256 base point) and auth secret, as a
/// push service reports them.
fn push_keys() -> (Vec<u8>, Vec<u8>) {
    let hex = concat!(
        "04",
        "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296",
        "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"
    );
    let key = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect();
    (key, vec![7; 16])
}

/// A phone registers each workspace with its push service in two halves:
/// the VAPID key to register with, then where the service delivers.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_registration_is_begun_finished_and_withdrawn() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    assert_eq!(acme.notice_vapid_key().await.unwrap(), None);

    let vapid = acme.begin_notice_registration().await.unwrap();
    let (key, auth) = push_keys();
    let endpoint = "https://fcm.googleapis.com/fcm/send/abc:APA91b-token".to_owned();

    assert_eq!(acme.notice_vapid_key().await.unwrap(), Some(vapid));
    let Err(ShyError::Failed { .. }) = acme
        .finish_notice_registration("http://push.example/x".into(), key.clone(), auth.clone())
        .await
    else {
        panic!("an endpoint that isn't https must be refused");
    };
    assert!(
        acme.finish_notice_registration(endpoint.clone(), key.clone(), auth.clone())
            .await
            .unwrap()
    );
    assert!(
        !acme
            .finish_notice_registration(endpoint, key, auth)
            .await
            .unwrap()
    );
    assert!(!acme.rotate_notice_key_if_due().await.unwrap());
    acme.withdraw_notices().await.unwrap();
    assert_eq!(acme.notice_vapid_key().await.unwrap(), None);
}

/// A shown message is checked by id and by what showed it: one stored
/// here shows as stored, one never stored goes.
#[tokio::test(flavor = "multi_thread")]
async fn shown_messages_are_checked_after_a_sync() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_in(&dir, &Arc::new(AppKeystore::default()));
    let acme = create_acme(&app).await;
    let general = acme.channels().await.unwrap()[0].id.clone();
    let stored = acme
        .send_message(general.clone(), "hi".into(), None)
        .await
        .unwrap();
    let never_stored = format!("{stored}-never");
    let shown = |message: &str, from| Shown::Message {
        message: message.to_owned(),
        from,
    };

    let checks = acme
        .notifications_after_sync(
            Vec::new(),
            vec![
                shown(&stored, ShownFrom::SavedAlert),
                shown(&stored, ShownFrom::Notice),
                shown(&never_stored, ShownFrom::Notice),
            ],
            None,
        )
        .await
        .unwrap()
        .shown;

    let previews: Vec<Option<&str>> = checks
        .iter()
        .map(|check| match check {
            ShownCheck::Update {
                subject: AlertSubject::Message { preview, .. },
            } => Some(preview.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(previews, vec![Some("hi"), Some("hi"), None]);
    assert_eq!(checks[2], ShownCheck::Remove);
}
