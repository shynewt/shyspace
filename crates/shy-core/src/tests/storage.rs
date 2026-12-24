//! The admin changing the bucket's region or keys.

use std::sync::Arc;

use super::support::*;
use crate::{
    ops::{Op, OpBody},
    transport::bucket::{
        BucketConfig, Connector, Login, MAX_ACCESS_KEY_ID_CHARS, MAX_BUCKET_CHARS, MAX_REGION_CHARS,
    },
    workspace::StorageUpdate,
};

fn rotated() -> StorageUpdate<'static> {
    StorageUpdate {
        region: "us-west-000",
        access_key_id: "NEWKEY",
        secret_access_key: "new-secret",
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn new_storage_settings_reach_every_member() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    admin.update_storage(rotated()).await.unwrap();
    sync_all(&[&admin, &bob]).await;
    for member in [&admin, &bob] {
        let settings = member.storage_settings().unwrap();
        assert_eq!(settings.access_key_id, "NEWKEY");
        assert_eq!(settings.region, "us-west-000");
        assert_eq!(
            settings.endpoint,
            test_bucket_config().endpoint,
            "the endpoint can't change"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_admin_changes_storage_settings() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    assert!(bob.update_storage(rotated()).await.is_err());

    // A forged settings op from Bob is skipped, and doesn't block his later messages.
    let (epoch, key) = current_key(&bob);
    let seq = bob.state().store.next_seq(&bob.me()).unwrap();
    let number = bob.state().store.next_hybrid_number(&bob.me()).unwrap();
    let forged = OpBody {
        lamport: 50_000,
        timestamp_ms: 0,
        op: Op::StorageSettings {
            bucket: BucketConfig {
                access_key_id: "BOBS".into(),
                ..test_bucket_config()
            },
        },
    };
    admin
        .receive(seal_numbered_as(&bob.inner.identity, &key, epoch, seq, number, &forged).unwrap())
        .unwrap();
    assert_eq!(
        admin.storage_settings().unwrap().access_key_id,
        test_bucket_config().access_key_id
    );

    let general = channel_id(&admin, "general");
    let next = OpBody {
        lamport: 50_001,
        timestamp_ms: 0,
        op: Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: "still heard".into(),
            reply_to: None,
        },
    };
    admin
        .receive(seal_as(&bob.inner.identity, &key, epoch, seq + 1, &next).unwrap())
        .unwrap();
    assert!(
        admin
            .messages(&general, None, 50)
            .unwrap()
            .iter()
            .any(|m| m.text == "still heard")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn removed_members_never_get_new_keys() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    admin.remove_member(&bob.my_id()).await.unwrap();
    admin.update_storage(rotated()).await.unwrap();
    sync_all(&[&admin]).await;
    bob.sync().await;
    assert_eq!(
        bob.storage_settings().unwrap().access_key_id,
        test_bucket_config().access_key_id
    );
}

/// Refused before the bucket is tried, whose own error would hide why.
#[tokio::test(flavor = "multi_thread")]
async fn a_region_or_key_past_its_limit_is_refused_before_the_bucket_is_tried() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counting: Connector = {
        let connections = connections.clone();
        Arc::new(move |_: &str, _: &Login| {
            connections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(bucket.clone())
        })
    };
    let admin = create_admin_connected(&root.path().join("ada"), counting).await;
    let tried = || connections.load(std::sync::atomic::Ordering::SeqCst);
    let before = tried();

    let long_region = "r".repeat(MAX_REGION_CHARS + 1);
    let long_key = "K".repeat(MAX_ACCESS_KEY_ID_CHARS + 1);
    let past_limits = [
        StorageUpdate {
            region: &long_region,
            ..rotated()
        },
        StorageUpdate {
            access_key_id: &long_key,
            ..rotated()
        },
    ];
    for update in past_limits {
        let error = admin.update_storage(update).await.unwrap_err();
        assert!(format!("{error:#}").contains("too long"), "{error:#}");
        assert_eq!(tried(), before);
        assert_eq!(admin.bucket_config().unwrap(), test_bucket_config());
    }

    let at_limits = ("r".repeat(MAX_REGION_CHARS), "K".repeat(MAX_ACCESS_KEY_ID_CHARS));
    admin
        .update_storage(StorageUpdate {
            region: &at_limits.0,
            access_key_id: &at_limits.1,
            ..rotated()
        })
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_with_settings_past_their_limits_is_not_created() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let error = crate::Workspace::create_with(
        &data_dir(&root.path().join("ada")),
        TEST_WORKSPACE_ID.into(),
        "Acme",
        crate::Profile {
            name: "Ada",
            is_bot: false,
        },
        BucketConfig {
            bucket: "b".repeat(MAX_BUCKET_CHARS + 1),
            ..test_bucket_config()
        },
        connector(&bucket),
        crate::Networking::Offline,
    )
    .await
    .err()
    .unwrap();
    assert!(format!("{error:#}").contains("bucket name"), "{error:#}");
    assert!(!root.path().join("ada").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_that_fail_the_check_change_nothing() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let working = bucket.clone();
    let rejects_bad_keys: Connector = Arc::new(move |_: &str, login: &Login| {
        anyhow::ensure!(
            login.settings.access_key_id != "BADKEY",
            "403 Forbidden: not entitled"
        );
        Ok(working.clone())
    });
    let admin = crate::Workspace::create_with(
        &data_dir(&root.path().join("ada")),
        TEST_WORKSPACE_ID.into(),
        "Acme",
        crate::Profile {
            name: "Ada",
            is_bot: false,
        },
        test_bucket_config(),
        rejects_bad_keys,
        crate::Networking::Offline,
    )
    .await
    .unwrap();
    let bad = StorageUpdate {
        region: "us-east-1",
        access_key_id: "BADKEY",
        secret_access_key: "x",
    };
    assert!(admin.update_storage(bad).await.is_err());
    assert_eq!(
        admin.storage_settings().unwrap().access_key_id,
        test_bucket_config().access_key_id
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn newcomers_keep_the_newest_settings_over_older_changes() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    admin
        .update_storage(StorageUpdate {
            region: "r1",
            access_key_id: "FIRST",
            secret_access_key: "s1",
        })
        .await
        .unwrap();
    admin
        .update_storage(StorageUpdate {
            region: "r2",
            access_key_id: "SECOND",
            secret_access_key: "s2",
        })
        .await
        .unwrap();
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;

    let stamp =
        |workspace: &crate::Workspace| crate::config::bucket_lamport(&workspace.state().store).unwrap();
    assert_eq!(
        stamp(&carol),
        stamp(&admin),
        "the grant carries when the settings last changed"
    );
    carol.sync().await;
    assert_eq!(carol.storage_settings().unwrap().access_key_id, "SECOND");
}
