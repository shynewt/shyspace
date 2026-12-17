//! What the sync status says when a pass fails.

use std::{sync::Arc, time::Duration};

use object_store::{RetryConfig, aws::AmazonS3Builder};
use tokio::net::TcpSocket;

use super::{linking::handed_over, support::*};
use crate::{
    Networking, Workspace,
    transport::bucket::{Bucket, read_only::ReadingConnector},
    workspace::JoinCancel,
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
