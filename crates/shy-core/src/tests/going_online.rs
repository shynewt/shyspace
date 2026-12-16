//! A workspace opened without network, as a phone opens one for a push or
//! a background check, going online once its screens show.

use std::{path::Path, sync::Arc, time::Duration};

use super::support::*;
use crate::{Networking, Workspace, transport::bucket::Bucket};

async fn reopened_offline(dir: &Path, bucket: &Bucket) -> Workspace {
    Workspace::open_with(&data_dir(dir), connector(bucket), Networking::Offline)
        .await
        .unwrap()
}

async fn admin_offline() -> (tempfile::TempDir, Bucket, Workspace) {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let dir = root.path().join("ada");
    drop(create_admin(&dir, &bucket).await);
    let ada = reopened_offline(&dir, &bucket).await;
    assert!(ada.net().is_none(), "opened without network");
    (root, bucket, ada)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_opened_offline_goes_online_once_when_asked() {
    let (_root, _bucket, ada) = admin_offline().await;
    assert!(!ada.is_online());

    ada.go_online().await.unwrap();
    assert!(ada.is_online());
    let net = ada.net().expect("online once asked");
    ada.go_online().await.unwrap();

    let again = ada.net().expect("still online");
    assert!(Arc::ptr_eq(&net, &again), "asked twice, the network started once");
}

#[tokio::test(flavor = "multi_thread")]
async fn going_online_announces_the_device_in_the_bucket() {
    let (_root, bucket, ada) = admin_offline().await;

    ada.go_online().await.unwrap();

    let announced = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let peers = bucket.peers().await.unwrap();
            if !peers.is_empty() {
                return peers;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("announced soon after going online");
    assert_eq!(
        announced.iter().map(|peer| peer.peer).collect::<Vec<_>>(),
        vec![ada.me()]
    );
}

/// Fails unless `member`'s sync and heartbeat loops both end soon.
async fn assert_loops_end(member: &Workspace) {
    let ended = tokio::time::timeout(Duration::from_secs(30), async {
        while !(member.has_loop_ended("sync") && member.has_loop_ended("heartbeat")) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(
        ended.is_ok(),
        "sync loop ended: {}, heartbeat loop ended: {}",
        member.has_loop_ended("sync"),
        member.has_loop_ended("heartbeat")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn going_online_starts_the_background_work_that_closing_ends() {
    let (_root, _bucket, ada) = admin_offline().await;
    ada.go_online().await.unwrap();

    ada.shutdown().await.unwrap();

    assert_loops_end(&ada).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_closed_while_its_network_starts_ends_up_offline() {
    let (_root, _bucket, ada) = admin_offline().await;
    let (going, resume) = going_online_held(&ada).await;

    ada.shutdown().await.unwrap();
    resume.send(()).unwrap();
    going.await.unwrap().unwrap();

    assert!(ada.net().is_none());
    assert_loops_end(&ada).await;
}

/// No heartbeat goes out and nothing is announced in the bucket, so
/// nobody learns the phone was about to come online.
#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_closed_while_its_network_starts_never_says_its_around() {
    let (_root, bucket, ada) = admin_offline().await;
    let (going, resume) = going_online_held(&ada).await;

    ada.shutdown().await.unwrap();
    resume.send(()).unwrap();
    going.await.unwrap().unwrap();
    assert_loops_end(&ada).await;

    assert!(!ada.has_sent_heartbeat());
    assert!(bucket.peers().await.unwrap().is_empty(), "announced");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_removed_while_its_network_starts_ends_up_offline() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let (going, resume) = going_online_held(&bob).await;

    admin.remove_member(&bob.my_id()).await.unwrap();
    bob.sync().await;
    assert!(bob.status().removed);
    resume.send(()).unwrap();
    going.await.unwrap().unwrap();

    assert!(bob.net().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closed_workspace_stays_offline() {
    let (_root, _bucket, ada) = admin_offline().await;
    ada.shutdown().await.unwrap();

    ada.go_online().await.unwrap();

    assert!(ada.net().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_stays_offline_when_asked_to_go_online() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    admin.remove_member(&bob.my_id()).await.unwrap();
    bob.sync().await;
    assert!(bob.status().removed);

    bob.go_online().await.unwrap();

    assert!(bob.net().is_none());
}
