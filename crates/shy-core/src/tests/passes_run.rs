//! A workspace moving from one shared key to write passes on a real
//! Cloudflare R2 bucket: what the stand-in in `r2.rs` can only imitate.
//! Ignored by default; run it against a bucket you may write to:
//!
//! ```sh
//! SHY_PASSES_RUN=/path/to/r2.env cargo test -p shy-core --lib \
//!     passes_run -- --ignored --nocapture
//! ```
//!
//! The file is the bucket probe's (`transport/bucket/probe.rs`), with
//! `SHY_S3_READING_ACCESS_KEY_ID` and `SHY_S3_READING_SECRET_ACCESS_KEY`, a
//! key that only reads. No secret from it is printed, though a failure can
//! name the bucket's address and a key's ID. Everything is written in a new
//! workspace's folder and deleted afterwards, also when a step fails; a
//! failure while the keys are tried out can leave a small object under
//! `access-check-<random>/`.

use std::{path::Path, sync::Arc};

use super::{
    passes::reaches_through_the_bucket,
    support::{TEST_WORKSPACE_NAME, channel_id, data_dir, join_connected, sync_all},
};
use crate::{
    BucketConfig, Networking, NewStorage, Profile, StorageKey, TwoKeys, Workspace,
    transport::{
        bucket::{
            Connector,
            login::{Login, Reach, WriteKey},
            probe::{read_reading_key, read_settings},
        },
        heads::is_refused,
    },
    views::{PassStage, StorageProtection, member_id},
    workspace::{FileSource, NewFile},
};

const SHARED: &str = "shared";
const SYNCS_TO_MOVE_OVER: usize = 5;

/// Connects as the app does. The shared key would be a third one to make at
/// Cloudflare, so the main key does its part under another name.
fn real_connector(main: &BucketConfig) -> Connector {
    let main = main.clone();
    Arc::new(move |workspace_id: &str, login: &Login| {
        let mut login = login.clone();
        if login.settings.access_key_id == SHARED {
            login.settings = main.clone();
        }
        login.connect(workspace_id)
    })
}

fn sharing_a_key(main: &BucketConfig) -> BucketConfig {
    BucketConfig {
        access_key_id: SHARED.into(),
        secret_access_key: "stands for the main key".into(),
        ..main.clone()
    }
}

async fn move_over(admin: &Workspace, members: &[&Workspace], keys: &TwoKeys) {
    admin.start_using_passes(keys).await.unwrap();
    for _ in 0..SYNCS_TO_MOVE_OVER {
        for member in members {
            member.sync().await;
            member.check().await;
        }
        admin.finish_moving_to_passes_soon().unwrap();
        admin.sync().await;
        if admin.storage_passes().unwrap().stage == PassStage::On {
            let everyone: Vec<&Workspace> = [admin].into_iter().chain(members.iter().copied()).collect();
            sync_all(&everyone).await;
            return;
        }
    }
    panic!("not every device moved over: {:?}", admin.storage_moves().await);
}

async fn a_file_reaches(writer: &Workspace, reader: &Workspace) {
    let general = channel_id(writer, "general");
    let file = NewFile {
        name: "plan.txt".into(),
        media_type: "text/plain".into(),
        source: FileSource::Bytes(vec![7; 300_000]),
    };
    let message = writer
        .send_files(&general, "the plan", None, vec![file])
        .await
        .unwrap();
    sync_all(&[writer, reader]).await;
    let messages = reader.messages(&general, None, 50).unwrap();
    let shared = messages.iter().find(|candidate| candidate.id == message).unwrap();
    assert_eq!(
        reader.file_bytes(&shared.files[0].id).await.unwrap(),
        vec![7; 300_000]
    );
}

/// With the pass the app was given, past the app's own checks.
async fn a_pass_writes_only_in(owner: &Workspace, other: &Workspace) {
    let (me, them) = (member_id(&owner.me()), member_id(&other.me()));
    for folder in ["ops", "files", "relays/by", "links/by", "ops/forks/by"] {
        let own = format!("{folder}/{me}");
        owner.bucket().try_writing_in(&own).await.expect(&own);
        for elsewhere in [format!("{folder}/{them}"), format!("{folder}/{me}-look-alike")] {
            let refused = owner.bucket().try_writing_in(&elsewhere).await;
            assert!(refused.is_err_and(|error| is_refused(&error)), "{elsewhere}");
        }
    }
    for folder in [
        "mls",
        "mls/commit",
        "heads",
        "peers",
        "passes",
        "recovery",
        "links",
        "invites",
    ] {
        let refused = owner.bucket().try_writing_in(folder).await;
        assert!(refused.is_err_and(|error| is_refused(&error)), "{folder}");
    }
}

fn pass_header_length(member: &Workspace) -> usize {
    match member.login().unwrap().writing {
        WriteKey::Pass { pass, .. } => pass.session_token.len(),
        _ => panic!("the device has no pass"),
    }
}

async fn a_workspace_moves_over(root: &Path, workspace_id: &str, main: BucketConfig, reading: StorageKey) {
    let connect = real_connector(&main);
    let admin = Workspace::create_with(
        &data_dir(&root.join("ada")),
        workspace_id.into(),
        TEST_WORKSPACE_NAME,
        Profile {
            name: "Ada",
            is_bot: false,
        },
        NewStorage::from(sharing_a_key(&main)),
        connect.clone(),
        Networking::Offline,
    )
    .await
    .unwrap();
    let mailbox = main.connect(workspace_id).unwrap();
    let bob = join_connected(&admin, &root.join("bob"), &mailbox, connect.clone(), "Bob").await;
    let carol = join_connected(&admin, &root.join("carol"), &mailbox, connect.clone(), "Carol").await;
    sync_all(&[&admin, &bob, &carol]).await;
    println!("ok  a workspace shares one key");

    let keys = TwoKeys {
        main: StorageKey {
            access_key_id: main.access_key_id.clone(),
            secret_access_key: main.secret_access_key.clone(),
        },
        reading,
    };
    move_over(&admin, &[&bob, &carol], &keys).await;
    for member in [&bob, &carol] {
        assert_eq!(member.bucket().reach(), Reach::OwnPlaces(member.me()));
        assert_eq!(
            member.storage_settings().unwrap().access_key_id,
            keys.reading.access_key_id
        );
    }
    println!(
        "ok  every device moved to its own pass, {} bytes in a header",
        pass_header_length(&bob)
    );

    assert!(reaches_through_the_bucket(&bob, &carol, "with my pass").await);
    a_file_reaches(&carol, &bob).await;
    println!("ok  messages and files go through with passes");

    a_pass_writes_only_in(&bob, &carol).await;
    println!("ok  a pass writes nowhere but in its device's places");

    admin.check_storage_protection().await.unwrap();
    assert_eq!(
        admin.storage_protection().unwrap().state,
        StorageProtection::Unprotected
    );
    println!("ok  a bucket with no lock on the new folder counts as unprotected");

    let dan = join_connected(&admin, &root.join("dan"), &mailbox, connect.clone(), "Dan").await;
    assert!(reaches_through_the_bucket(&dan, &bob, "new here").await);
    println!("ok  a newcomer writes with a pass from the start");

    admin.remove_member(&carol.my_id()).await.unwrap();
    sync_all(&[&admin, &bob, &dan]).await;
    carol.sync().await;
    assert!(carol.is_to_be_erased().unwrap());
    assert!(reaches_through_the_bucket(&bob, &admin, "without a new key").await);
    println!("ok  a removed member's device follows it, and the others need no new key");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a real Cloudflare R2 bucket: set SHY_PASSES_RUN to a settings file"]
async fn passes_run() {
    let file = std::env::var("SHY_PASSES_RUN").expect("SHY_PASSES_RUN names a settings file");
    let (main, reading) = (read_settings(&file).unwrap(), read_reading_key(&file).unwrap());
    let workspace_id = hex::encode(rand::random::<[u8; 8]>());
    let root = tempfile::tempdir().unwrap();

    let run = {
        let (main, dir, workspace_id) = (main.clone(), root.path().to_owned(), workspace_id.clone());
        tokio::spawn(async move { a_workspace_moves_over(&dir, &workspace_id, main, reading).await }).await
    };

    let deleted = main.connect(&workspace_id).unwrap().delete_everything().await;
    run.unwrap();
    println!("cleaned up {} objects", deleted.unwrap());
}
