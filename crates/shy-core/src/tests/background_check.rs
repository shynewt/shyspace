//! The check a phone runs in the background, and the saved alerts it
//! returns: what earns one, what still stands when it's read, and what
//! clears it.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use futures_lite::{StreamExt, stream};
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, memory::InMemory, path::Path,
};

use super::support::*;
use crate::{
    Networking, Workspace,
    ops::{Envelope, Op, OpBody, new_owned_id, now_ms},
    transport::bucket::Bucket,
    views::{AlertSubject, Change, NotifyLevel, PendingAlert, PendingAlerts},
};

const DEADLINE: Duration = Duration::from_secs(20);
const MINUTE_MS: i64 = 60 * 1000;
const HOUR_MS: i64 = 60 * MINUTE_MS;

/// Seals `author`'s next ops with the author's clock set back `age_ms`,
/// as messages written offline and sent much later.
pub(super) struct Backdated<'a> {
    author: &'a Workspace,
    next_seq: u64,
}

impl<'a> Backdated<'a> {
    pub(super) fn new(author: &'a Workspace) -> Self {
        let next_seq = author.state().store.next_seq(&author.me()).unwrap();
        Backdated { author, next_seq }
    }

    /// A message written `age_ms` ago; a negative age dates it ahead.
    pub(super) fn message(&mut self, channel: &str, text: &str, age_ms: i64) -> Envelope {
        let (epoch, key) = current_key(self.author);
        let body = OpBody {
            lamport: 9_000 + self.next_seq,
            timestamp_ms: now_ms().unwrap() - age_ms,
            op: Op::Message {
                id: new_owned_id(&self.author.me()),
                channel: channel.to_owned(),
                text: text.to_owned(),
                reply_to: None,
            },
        };
        let envelope = seal_as(&self.author.inner.identity, &key, epoch, self.next_seq, &body).unwrap();
        self.next_seq += 1;
        envelope
    }
}

pub(super) fn previews(alerts: &PendingAlerts) -> Vec<String> {
    alerts.alerts.iter().map(preview).collect()
}

fn preview(alert: &PendingAlert) -> String {
    match &alert.subject {
        AlertSubject::Message { preview, .. } | AlertSubject::PageMention { preview, .. } => preview.clone(),
    }
}

/// Admin has finished a first background check, so older messages earn
/// alerts.
pub(super) async fn checked_admin_and_bob() -> (tempfile::TempDir, Bucket, Workspace, Workspace) {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    assert!(admin.sync_once(DEADLINE).await.unwrap());
    (root, bucket, admin, bob)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_message_waits_as_a_loud_alert() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    bob.send_message(&channel_id(&admin, "general"), "lunch?", None)
        .unwrap();
    bob.sync().await;

    let is_complete = admin.sync_once(DEADLINE).await.unwrap();

    let found = admin.pending_alerts().unwrap();
    assert!(is_complete);
    assert_eq!(previews(&found), vec!["lunch?"]);
    assert!(found.alerts[0].is_loud);
    assert_eq!(found.alerts[0].more, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_written_long_before_it_arrived_waits_quietly() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    let general = channel_id(&admin, "general");

    admin
        .receive(Backdated::new(&bob).message(&general, "written offline", 3 * HOUR_MS))
        .unwrap();

    let alerts = admin.pending_alerts().unwrap();
    assert_eq!(previews(&alerts), vec!["written offline"]);
    assert!(!alerts.alerts[0].is_loud);
}

/// A phone's background check comes every 15 minutes or more, so a
/// message it finds within the hour of being written still sounds. The
/// desktop's rule doesn't change: no `Change::Alert` past 10 minutes.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_found_within_an_hour_of_being_written_waits_as_a_loud_alert() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let mut changes = admin.subscribe();

    admin
        .receive(Backdated::new(&bob).message(&general, "written a while ago", 50 * MINUTE_MS))
        .unwrap();

    let alerts = admin.pending_alerts().unwrap();
    assert_eq!(previews(&alerts), vec!["written a while ago"]);
    assert!(alerts.alerts[0].is_loud);
    while let Ok(change) = changes.try_recv() {
        assert!(!matches!(change, Change::Alert { .. }), "{change:?}");
    }
}

/// A late message arriving after a new one doesn't quiet the new one.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_is_loud_while_any_of_its_alerts_is() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let mut backdated = Backdated::new(&bob);

    admin.receive(backdated.message(&general, "just now", 0)).unwrap();
    admin
        .receive(backdated.message(&general, "written offline", 3 * HOUR_MS))
        .unwrap();

    let alerts = admin.pending_alerts().unwrap();
    assert_eq!(previews(&alerts), vec!["written offline"]);
    assert!(alerts.alerts[0].is_loud);
}

#[tokio::test(flavor = "multi_thread")]
async fn before_a_first_check_only_recent_messages_earn_alerts() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let mut backdated = Backdated::new(&bob);

    admin
        .receive(backdated.message(&general, "history", 3 * HOUR_MS))
        .unwrap();
    admin
        .receive(backdated.message(&general, "just now", MINUTE_MS))
        .unwrap();
    admin.sync_once(DEADLINE).await.unwrap();

    let alerts = admin.pending_alerts().unwrap();
    assert_eq!(previews(&alerts), vec!["just now"]);
    assert_eq!(alerts.alerts[0].more, 0, "history earned nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_older_than_a_week_never_alert() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;

    admin
        .receive(Backdated::new(&bob).message(&channel_id(&admin, "general"), "ancient", 8 * 24 * HOUR_MS))
        .unwrap();

    assert!(admin.pending_alerts().unwrap().alerts.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn alerts_from_the_apps_own_sync_wait_too() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    bob.send_message(&channel_id(&admin, "general"), "between checks", None)
        .unwrap();
    bob.sync().await;

    admin.sync().await;

    assert_eq!(previews(&admin.pending_alerts().unwrap()), vec!["between checks"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_folds_into_its_newest_alert_and_a_count() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let mut backdated = Backdated::new(&bob);

    for number in 0..25 {
        admin
            .receive(backdated.message(&general, &format!("m{number}"), HOUR_MS - number * MINUTE_MS))
            .unwrap();
    }

    let alerts = admin.pending_alerts().unwrap();
    assert_eq!(previews(&alerts), vec!["m24"]);
    assert_eq!(alerts.alerts[0].more, 19, "20 are kept per conversation");
}

#[tokio::test(flavor = "multi_thread")]
async fn at_most_twenty_conversations_come_back_and_the_rest_are_counted() {
    let (root, bucket, admin, bob) = checked_admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    // One person's alerts span at most 10 conversations.
    for (number, author) in [&bob, &carol, &dave].into_iter().cycle().take(22).enumerate() {
        let channel = author.create_channel(&format!("room-{number}")).unwrap();
        author
            .send_message(&channel, &format!("in room {number}"), None)
            .unwrap();
    }
    sync_all(&[&bob, &carol, &dave]).await;

    admin.sync_once(DEADLINE).await.unwrap();

    let alerts = admin.pending_alerts().unwrap();
    assert_eq!(alerts.alerts.len(), 20);
    assert_eq!(alerts.more_conversations, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn alerts_wait_until_the_app_confirms_them() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "first", None).unwrap();
    bob.sync().await;
    admin.sync_once(DEADLINE).await.unwrap();
    let shown = admin.pending_alerts().unwrap();
    assert_eq!(
        admin.pending_alerts().unwrap(),
        shown,
        "reading them clears nothing"
    );

    bob.send_message(&general, "after it was shown", None).unwrap();
    bob.sync().await;
    admin.sync_once(DEADLINE).await.unwrap();
    let receipts: Vec<_> = shown.alerts.iter().map(|alert| alert.receipt.clone()).collect();
    admin.confirm_alerts(&receipts).unwrap();

    let left = admin.pending_alerts().unwrap();
    assert_eq!(previews(&left), vec!["after it was shown"]);
    assert_eq!(left.alerts[0].more, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn reading_a_conversation_clears_its_alerts() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let message = bob.send_message(&general, "seen elsewhere", None).unwrap();
    bob.sync().await;
    admin.sync_once(DEADLINE).await.unwrap();

    admin.mark_read(&general, &message).unwrap();

    assert!(admin.pending_alerts().unwrap().alerts.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edited_message_alerts_with_its_current_text() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    let message = bob
        .send_message(&channel_id(&admin, "general"), "draft words", None)
        .unwrap();
    bob.edit_message(&message, "final words").unwrap();
    bob.sync().await;

    admin.sync_once(DEADLINE).await.unwrap();

    assert_eq!(previews(&admin.pending_alerts().unwrap()), vec!["final words"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn muting_a_conversation_drops_its_waiting_alerts() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "noise", None).unwrap();
    bob.sync().await;
    admin.sync_once(DEADLINE).await.unwrap();

    admin.set_notify_level(&general, NotifyLevel::Nothing).unwrap();

    assert!(admin.pending_alerts().unwrap().alerts.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_muted_conversation_earns_no_alert() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    let general = channel_id(&admin, "general");
    admin.set_notify_level(&general, NotifyLevel::Nothing).unwrap();

    admin
        .receive(Backdated::new(&bob).message(&general, "muted", HOUR_MS / 2))
        .unwrap();
    admin.set_notify_level(&general, NotifyLevel::All).unwrap();

    assert!(admin.pending_alerts().unwrap().alerts.is_empty());
}

/// A batch that fails to save takes its alerts with it, so the next sync,
/// applying it again, alerts once.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_that_fails_to_save_leaves_no_alert_behind() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    bob.send_message(&channel_id(&admin, "general"), "once", None)
        .unwrap();
    bob.sync().await;

    admin.inner.fail_segment_save.store(true, Ordering::SeqCst);
    admin.sync().await;
    assert!(admin.pending_alerts().unwrap().alerts.is_empty());

    admin.sync().await;
    let alerts = admin.pending_alerts().unwrap();
    assert_eq!(previews(&alerts), vec!["once"]);
    assert_eq!(alerts.alerts[0].more, 0);
}

/// An alert that fails to be kept leaves no row behind, and its message
/// still arrives.
#[tokio::test(flavor = "multi_thread")]
async fn an_alert_that_fails_leaves_nothing_and_the_message_still_arrives() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "still here", None).unwrap();
    bob.sync().await;

    admin.inner.fail_after_keeping_alert.store(true, Ordering::SeqCst);
    admin.sync().await;

    let rows = admin.state().store.pending_alert_rows(now_ms().unwrap()).unwrap();
    assert!(rows.is_empty());
    let texts: Vec<_> = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect();
    assert!(texts.contains(&"still here".to_string()));
}

/// A crash after an op's alert is kept but before it commits keeps neither:
/// the op waits parked and alerts once when it applies.
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_after_an_alert_is_kept_alerts_once_later() {
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    bob.send_message(&channel_id(&admin, "general"), "once", None)
        .unwrap();
    bob.sync().await;

    admin.inner.fail_apply_after_alert.store(true, Ordering::SeqCst);
    admin.sync().await;
    let rows = admin.state().store.pending_alert_rows(now_ms().unwrap()).unwrap();
    assert!(rows.is_empty());
    assert_eq!(admin.state().store.pending().unwrap().len(), 1, "parked");

    admin.sync().await;
    let alerts = admin.pending_alerts().unwrap();
    assert_eq!(previews(&alerts), vec!["once"]);
    assert_eq!(alerts.alerts[0].more, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_alerts_and_the_first_check_survive_a_reopen() {
    let (root, bucket, admin, bob) = checked_admin_and_bob().await;
    admin
        .receive(Backdated::new(&bob).message(&channel_id(&admin, "general"), "kept", HOUR_MS))
        .unwrap();
    admin.shutdown().await.unwrap();
    drop(admin);

    let reopened = Workspace::open_with(
        &data_dir(&root.path().join("ada")),
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();

    assert_eq!(previews(&reopened.pending_alerts().unwrap()), vec!["kept"]);
    assert!(reopened.state().store.has_checked_in_background().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_workspace_never_counts_as_checked() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    admin.shutdown().await.unwrap();

    let is_complete = admin.sync_once(DEADLINE).await.unwrap();

    assert!(!is_complete);
    assert!(!admin.state().store.has_checked_in_background().unwrap());
}

/// The slow duties (here, repairing a commit junk was put over) run in a
/// check when due, and only then.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_only_checks_still_runs_the_slow_duties_when_due() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let (epoch, signed) = bob.state().store.commit_records().unwrap()[0].clone();
    let holds = |bytes: Option<bytes::Bytes>, expected: &[u8]| bytes.as_deref() == Some(expected);

    bucket.put_commit(epoch, b"junk".to_vec()).await.unwrap();
    bob.make_slow_duties_due();
    bob.sync_once(DEADLINE).await.unwrap();
    assert!(
        holds(bucket.commit(epoch).await.unwrap(), &signed),
        "due: repaired"
    );

    bucket.put_commit(epoch, b"junk".to_vec()).await.unwrap();
    bob.sync_once(DEADLINE).await.unwrap();
    assert!(
        holds(bucket.commit(epoch).await.unwrap(), b"junk"),
        "not due again yet"
    );
}

/// A store whose downloads take as long as it's told to, as a slow
/// network does, and which counts the downloads still running.
#[derive(Debug, Default)]
struct SlowStore {
    inner: InMemory,
    download_delay_ms: AtomicU64,
    downloads_running: Arc<AtomicUsize>,
    is_refusing_listings: AtomicBool,
    /// How long listing fork proofs takes, a slow duty.
    forks_listing_delay_ms: AtomicU64,
}

fn refused() -> object_store::Error {
    object_store::Error::Generic {
        store: "SlowStore",
        source: "the network is down".into(),
    }
}

/// Counts a download as running until it ends or is dropped.
struct Running(Arc<AtomicUsize>);

impl Running {
    fn start(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Running(counter.clone())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl std::fmt::Display for SlowStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SlowStore")
    }
}

#[async_trait]
impl ObjectStore for SlowStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.inner.put_opts(location, payload, opts).await
    }
    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }
    async fn get_opts(&self, location: &Path, options: GetOptions) -> object_store::Result<GetResult> {
        let _running = Running::start(&self.downloads_running);
        let delay = self.download_delay_ms.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(delay)).await;
        self.inner.get_opts(location, options).await
    }
    fn delete_stream(
        &self,
        locations: stream::Boxed<object_store::Result<Path>>,
    ) -> stream::Boxed<object_store::Result<Path>> {
        self.inner.delete_stream(locations)
    }
    fn list(&self, prefix: Option<&Path>) -> stream::Boxed<object_store::Result<ObjectMeta>> {
        if self.is_refusing_listings.load(Ordering::SeqCst) {
            return stream::once(Err(refused())).boxed();
        }
        let listing = self.inner.list(prefix);
        if prefix.is_none_or(|prefix| !prefix.as_ref().starts_with("ops/forks")) {
            return listing;
        }
        let delay = Duration::from_millis(self.forks_listing_delay_ms.load(Ordering::SeqCst));
        stream::once_future(tokio::time::sleep(delay))
            .filter_map(|()| None)
            .chain(listing)
            .boxed()
    }
    fn list_with_offset(
        &self,
        prefix: Option<&Path>,
        offset: &Path,
    ) -> stream::Boxed<object_store::Result<ObjectMeta>> {
        if self.is_refusing_listings.load(Ordering::SeqCst) {
            return stream::once(Err(refused())).boxed();
        }
        self.inner.list_with_offset(prefix, offset)
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        if self.is_refusing_listings.load(Ordering::SeqCst) {
            return Err(refused());
        }
        self.inner.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

/// Admin and Bob on a slow bucket, with a message from Bob waiting in it.
async fn slow_admin_and_bob(root: &std::path::Path) -> (Arc<SlowStore>, Workspace, Workspace) {
    let store = Arc::new(SlowStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.join("ada"), &bucket).await;
    let bob = join(&admin, &root.join("bob"), &bucket, "Bob", false).await;
    sync_all(&[&admin, &bob]).await;
    bob.send_message(&channel_id(&admin, "general"), "slow news", None)
        .unwrap();
    bob.sync().await;
    store.download_delay_ms.store(5_000, Ordering::SeqCst);
    (store, admin, bob)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_stops_its_downloads_at_its_deadline_and_says_it_didnt_finish() {
    let root = tempfile::tempdir().unwrap();
    let (store, admin, _bob) = slow_admin_and_bob(root.path()).await;

    let started = std::time::Instant::now();
    let is_complete = admin.sync_once(Duration::from_millis(200)).await.unwrap();

    assert!(!is_complete);
    assert!(started.elapsed() < Duration::from_secs(2));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(store.downloads_running.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_check_that_runs_out_of_time_doesnt_count() {
    let root = tempfile::tempdir().unwrap();
    let (_store, admin, _bob) = slow_admin_and_bob(root.path()).await;

    admin.sync_once(Duration::from_millis(200)).await.unwrap();

    assert!(!admin.state().store.has_checked_in_background().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_check_that_cant_read_the_bucket_doesnt_count() {
    let root = tempfile::tempdir().unwrap();
    let (store, admin, _bob) = slow_admin_and_bob(root.path()).await;
    store.download_delay_ms.store(0, Ordering::SeqCst);
    store.is_refusing_listings.store(true, Ordering::SeqCst);

    let is_complete = admin.sync_once(DEADLINE).await.unwrap();

    assert!(!is_complete);
    assert!(!admin.state().store.has_checked_in_background().unwrap());
}

/// Checks far enough apart find the slow duties due every time; however
/// long those take, each check still gets to the pull.
#[tokio::test(flavor = "multi_thread")]
async fn checks_minutes_apart_reach_the_pull_however_slow_the_duties() {
    let root = tempfile::tempdir().unwrap();
    let (store, admin, bob) = slow_admin_and_bob(root.path()).await;
    store.download_delay_ms.store(0, Ordering::SeqCst);
    let general = channel_id(&admin, "general");

    for text in ["after a quarter hour", "after another"] {
        bob.send_message(&general, text, None).unwrap();
        bob.sync().await;
        admin.make_slow_duties_due();
        store.forks_listing_delay_ms.store(60_000, Ordering::SeqCst);

        let is_complete = admin.sync_once(Duration::from_secs(2)).await.unwrap();
        store.forks_listing_delay_ms.store(0, Ordering::SeqCst);

        assert!(is_complete, "{text}");
        let found = admin.pending_alerts().unwrap();
        assert!(previews(&found).contains(&text.to_string()), "{text}");
    }
}

/// Waiting for another pass to let go of the sync lock counts against the
/// deadline.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_waiting_for_another_pass_keeps_its_deadline() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    let _other_pass = admin.inner.sync_lock.lock().await;

    let started = std::time::Instant::now();
    let is_complete = admin.sync_once(Duration::from_millis(200)).await.unwrap();

    assert!(!is_complete);
    assert!(started.elapsed() < Duration::from_secs(2));
}
