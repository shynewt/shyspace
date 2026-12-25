//! What the sync status says when a pass fails, and trying again.

use std::{sync::Arc, time::Duration};

use object_store::{RetryConfig, aws::AmazonS3Builder, memory::InMemory};
use tokio::net::TcpSocket;

use super::{
    collaboration::GatedStore,
    linking::{handed_over, reading_device},
    support::*,
};
use crate::{
    Networking, Workspace,
    ops::now_ms,
    sync::Cadence,
    transport::bucket::{Bucket, read_only::ReadingConnector},
    views::Change,
    workspace::{JoinCancel, device_linking::ADDED_POLL},
};

/// The real S3 client, asking once at a local port that is bound but never
/// listens, so connecting is refused. The port stays taken, and refusing,
/// while the returned socket lives.
fn unreachable_bucket() -> (Bucket, TcpSocket) {
    let closed = TcpSocket::new_v4().unwrap();
    closed.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let closed_port = closed.local_addr().unwrap().port();
    let s3 = AmazonS3Builder::new()
        .with_endpoint(format!("http://127.0.0.1:{closed_port}"))
        .with_allow_http(true)
        .with_region("us-east-1")
        .with_bucket_name("shyspace")
        .with_access_key_id("key")
        .with_secret_access_key("secret")
        .with_retry(RetryConfig {
            max_retries: 0,
            retry_timeout: Duration::ZERO,
            ..RetryConfig::default()
        })
        .build()
        .unwrap();
    (Bucket::without_signing(Arc::new(s3)), closed)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_that_cant_be_reached_is_said_in_one_line() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("ada");
    drop(create_admin(&dir, &memory_bucket()).await);
    let (unreachable, _closed_port) = unreachable_bucket();
    let ada = Workspace::open_with(&data_dir(&dir), connector(&unreachable), Networking::Offline)
        .await
        .unwrap();

    ada.sync().await;

    assert_eq!(
        ada.status().error.as_deref(),
        Some("can't reach the workspace's storage: Connection refused")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reading_device_that_cant_reach_the_bucket_says_so_in_one_line() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let (_code, mut linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    let (unreachable, _closed_port) = unreachable_bucket();
    let reading = linking
        .wait_for_handover_with(
            &JoinCancel::new(),
            ReadingConnector::over(connector(&unreachable)),
        )
        .await
        .unwrap();
    assert!(reading.is_reading_only());

    reading.sync().await;

    assert_eq!(
        reading.status().error.as_deref(),
        Some("can't reach the workspace's storage: Connection refused")
    );
}

fn fail_next_apply(member: &Workspace) {
    member
        .inner
        .fail_next_apply
        .store(true, std::sync::atomic::Ordering::SeqCst);
}

/// A run of failed passes is dated from its first to its latest: a screen
/// can tell a lasting problem from a blip by how long the run spans, not by
/// the last success, which may be hours old on a device left alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_of_failed_passes_is_dated_from_its_first_to_its_latest_until_one_succeeds() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "kept back while the disk is full", None)
        .unwrap();
    bob.sync().await;
    assert_eq!(admin.status().failing_since_ms, None);

    let before = now_ms().unwrap();
    fail_next_apply(&admin);
    admin.sync().await;
    let after = now_ms().unwrap();
    let began = admin
        .status()
        .failing_since_ms
        .expect("dated at the first failed pass");
    assert!((before..=after).contains(&began));
    assert_eq!(admin.status().last_failed_ms, Some(began));

    tokio::time::sleep(Duration::from_millis(5)).await;
    fail_next_apply(&admin);
    admin.sync().await;
    assert!(admin.status().error.is_some(), "the second pass failed too");
    assert_eq!(admin.status().failing_since_ms, Some(began));
    let latest = admin
        .status()
        .last_failed_ms
        .expect("dated at the latest failed pass");
    assert!(latest > began);

    admin.sync().await;
    assert_eq!(admin.status().error, None);
    assert_eq!(admin.status().failing_since_ms, None);
    assert_eq!(admin.status().last_failed_ms, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reading_device_dates_a_run_of_failed_passes_until_one_succeeds() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let (_code, _linking, reading) = reading_device(&bob, &root.path().join("phone"), &bucket).await;
    bob.send_message(&general, "kept back while the disk is full", None)
        .unwrap();
    bob.sync().await;

    fail_next_apply(&reading);
    reading.sync().await;
    assert!(reading.status().error.is_some());
    assert!(reading.status().failing_since_ms.is_some());
    assert_eq!(reading.status().last_failed_ms, reading.status().failing_since_ms);

    reading.sync().await;
    assert_eq!(reading.status().error, None);
    assert_eq!(reading.status().failing_since_ms, None);
    assert_eq!(reading.status().last_failed_ms, None);
}

fn pretend_slept(member: &Workspace) {
    member
        .inner
        .pretend_slept
        .store(true, std::sync::atomic::Ordering::SeqCst);
}

/// A pass that failed just before the device slept and one that fails just
/// after it wakes, often while the network is still coming back, aren't one
/// run hours long: waking starts a new run. Its line stays until a pass
/// says otherwise.
#[tokio::test(flavor = "multi_thread")]
async fn waking_from_sleep_starts_a_new_run_of_failed_passes() {
    let store = Arc::new(GatedStore {
        inner: InMemory::new(),
        gate: tokio::sync::watch::Sender::new(false),
    });
    let bucket = Bucket::without_signing(store.clone());
    let root = tempfile::tempdir().unwrap();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    sync_all(&[&admin, &bob]).await;
    bob.send_message(
        &channel_id(&admin, "general"),
        "kept back while the disk is full",
        None,
    )
    .unwrap();
    bob.sync().await;
    // Checks at least five minutes apart: the pass after the first is the
    // one waking asks for.
    admin.set_cadence(Cadence::Background);
    let mut changes = admin.subscribe();
    fail_next_apply(&admin);
    admin.go_online().await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), next_pass(&mut changes))
        .await
        .expect("going online syncs at once");
    let line = admin.status().error.expect("the pass before the sleep failed");
    let failed_before_sleep = admin.status().last_failed_ms.expect("dated");
    bob.send_message(&channel_id(&admin, "general"), "sent while Ada slept", None)
        .unwrap();
    bob.sync().await;

    store.gate.send_replace(true);
    pretend_slept(&admin);
    assert!(admin.check_now());
    tokio::time::timeout(Duration::from_secs(30), async {
        while store.gate.receiver_count() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the pass after waking reads the bucket");
    assert_eq!(admin.status().error.as_ref(), Some(&line));
    assert_eq!(admin.status().failing_since_ms, None);
    assert_eq!(admin.status().last_failed_ms, None);

    fail_next_apply(&admin);
    store.gate.send_replace(false);
    tokio::time::timeout(Duration::from_secs(30), next_pass(&mut changes))
        .await
        .expect("the pass after waking ends");
    let began = admin.status().failing_since_ms.expect("a new run");
    assert!(began > failed_before_sleep);
    assert_eq!(admin.status().last_failed_ms, Some(began));
    assert_eq!(admin.status().error, Some(line));
}

/// Waits for the end of the next sync pass.
async fn next_pass(changes: &mut tokio::sync::broadcast::Receiver<Change>) {
    loop {
        match changes.recv().await {
            Ok(Change::Sync) => return,
            Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
            Err(tokio::sync::broadcast::error::RecvError::Closed) => panic!("the workspace closed"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn trying_again_starts_a_pass_without_waiting_for_the_next_check() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let dir = root.path().join("ada");
    drop(create_admin(&dir, &bucket).await);
    let ada = Workspace::open_with(&data_dir(&dir), connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    // Checks at least five minutes apart: a pass soon after the first is
    // the one asked for.
    ada.set_cadence(Cadence::Background);
    let mut changes = ada.subscribe();
    ada.go_online().await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), next_pass(&mut changes))
        .await
        .expect("going online syncs at once");

    assert!(ada.check_now());

    tokio::time::timeout(Duration::from_secs(30), next_pass(&mut changes))
        .await
        .expect("a pass soon after trying again");
}

/// Offline, or once the workspace closed, no loop runs a pass when asked,
/// so trying again says so rather than wait for a pass that never comes.
#[tokio::test(flavor = "multi_thread")]
async fn trying_again_says_whether_a_loop_will_run_the_pass() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let dir = root.path().join("ada");
    drop(create_admin(&dir, &bucket).await);
    let ada = Workspace::open_with(&data_dir(&dir), connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    assert!(!ada.check_now(), "offline");

    ada.go_online().await.unwrap();
    assert!(ada.check_now(), "online");

    ada.shutdown().await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while ada.check_now() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("closed");
}

/// Going online failed when the app opened: trying again does it then.
#[tokio::test(flavor = "multi_thread")]
async fn trying_again_while_offline_goes_online_and_syncs() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let dir = root.path().join("ada");
    drop(create_admin(&dir, &bucket).await);
    let ada = Workspace::open_with(&data_dir(&dir), connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    let mut changes = ada.subscribe();

    ada.try_again().await.unwrap();

    tokio::time::timeout(Duration::from_secs(30), next_pass(&mut changes))
        .await
        .expect("a pass once online");
}

#[tokio::test(flavor = "multi_thread")]
async fn trying_again_says_when_no_pass_will_come() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let dir = root.path().join("ada");
    drop(create_admin(&dir, &bucket).await);
    let ada = Workspace::open_with(&data_dir(&dir), connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    ada.shutdown().await.unwrap();

    let refused = ada.try_again().await.unwrap_err();

    assert_eq!(
        refused.to_string(),
        "shyspace stopped syncing this workspace. Close shyspace and open it again."
    );
}

/// The loop is in a pass, held reading the bucket, when Try again asks: the
/// pass asked for comes right after it, not at the next check.
#[tokio::test(flavor = "multi_thread")]
async fn trying_again_during_a_pass_gets_the_pass_after_it() {
    let store = Arc::new(GatedStore {
        inner: InMemory::new(),
        gate: tokio::sync::watch::Sender::new(false),
    });
    let bucket = Bucket::without_signing(store.clone());
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("ada");
    drop(create_admin(&dir, &bucket).await);
    let ada = Workspace::open_with(&data_dir(&dir), connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    ada.set_cadence(Cadence::Background);
    let mut changes = ada.subscribe();
    store.gate.send_replace(true);
    ada.go_online().await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while store.gate.receiver_count() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the first pass reads the bucket");

    assert!(ada.check_now());
    store.gate.send_replace(false);

    tokio::time::timeout(Duration::from_secs(30), next_pass(&mut changes))
        .await
        .expect("the held pass ends");
    tokio::time::timeout(Duration::from_secs(30), next_pass(&mut changes))
        .await
        .expect("the pass asked for comes after it");
}

/// A linking device has no sync loop; its wait to be added runs its passes
/// and takes Try again too.
#[tokio::test(flavor = "multi_thread")]
async fn trying_again_while_linking_wakes_the_wait_to_be_added() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let (_code, linking, reading) = reading_device(&bob, &root.path().join("phone"), &bucket).await;
    assert!(!reading.check_now(), "nothing waits yet");
    let mut changes = reading.subscribe();
    let cancel = JoinCancel::new();

    let waiting =
        linking.wait_until_added_with(reading.clone(), &cancel, connector(&bucket), Networking::Offline);
    let trying_again = async {
        next_pass(&mut changes).await;
        assert!(reading.check_now());
        let asked = tokio::time::timeout(ADDED_POLL / 2, next_pass(&mut changes)).await;
        cancel.cancel();
        asked.expect("a pass well before the next poll");
    };
    let (stopped, ()) = tokio::join!(waiting, trying_again);

    assert!(stopped.is_err(), "cancelled");
    assert!(!reading.check_now(), "the wait ended");
}
