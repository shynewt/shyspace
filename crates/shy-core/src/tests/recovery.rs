//! Restoring a lost admin from their recovery kit.

use std::{
    fmt,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use futures_lite::stream;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, memory::InMemory, path::Path,
};

use super::support::*;
use crate::{
    Networking, Workspace,
    signing::SigningKeys,
    transport::bucket::Bucket,
    views::member_id,
    workspace::{FileSource, NewFile},
};

fn bytes_file(name: &str, content: &[u8]) -> NewFile {
    NewFile {
        name: name.into(),
        media_type: "application/octet-stream".into(),
        source: FileSource::Bytes(content.to_vec()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_admin_is_restored_from_the_recovery_kit() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let general = channel_id(&admin, "general");
    admin
        .send_message(&general, "written before the device was lost", None)
        .unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let admin_id = admin.me();
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let restored = Workspace::restore_with(&new_device, &kit, connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    assert_eq!(restored.me(), admin_id);
    assert!(restored.is_admin());
    let texts: Vec<_> = restored
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect();
    assert!(texts.contains(&"written before the device was lost".to_string()));
    let active: Vec<_> = restored
        .members()
        .unwrap()
        .into_iter()
        .filter(|m| m.active)
        .map(|m| m.name)
        .collect();
    assert!(active.contains(&"Bob".to_string()) && active.contains(&"Carol".to_string()));

    // Still the admin: it can change membership, and members follow.
    let dave = join(&restored, &root.path().join("dave"), &bucket, "Dave", false).await;
    restored
        .send_message(&general, "back on a new laptop", None)
        .unwrap();
    sync_all(&[&restored, &bob, &dave]).await;
    let bob_sees: Vec<_> = bob
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect();
    assert!(bob_sees.contains(&"back on a new laptop".to_string()));
    assert!(
        bob.members()
            .unwrap()
            .iter()
            .any(|member| member.name == "Dave" && member.active)
    );
}

/// The snapshot carries each epoch's history fold: the restored admin holds
/// the lost one's, and members follow the commits it makes with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_restored_admin_holds_the_lost_ones_history_fold_for_every_epoch() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &phone, &carol]).await;
    let folds = history_folds(&admin);
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let restored = Workspace::restore_with(&new_device, &kit, connector(&bucket), Networking::Offline)
        .await
        .unwrap();

    assert_eq!(history_folds(&restored), folds);
    let dave = join(&restored, &root.path().join("dave"), &bucket, "Dave", false).await;
    sync_all(&[&restored, &bob, &phone, &carol, &dave]).await;
    let followed = history_folds(&restored);
    assert_eq!(followed.len(), folds.len() + 1);
    for member in [&bob, &phone, &carol, &dave] {
        assert_eq!(history_folds(member), followed);
    }
}

/// Whether anyone in `members` holds two versions of one of `author`'s ops.
fn has_fork(members: &[&Workspace], author: &iroh::PublicKey) -> bool {
    members.iter().any(|member| {
        let last = member.state().store.last_seq(author).unwrap();
        (1..=last + 5).any(|seq| member.state().store.is_forked(author, seq).unwrap())
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_never_reuses_the_admins_sequence_numbers() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let general = channel_id(&admin, "general");
    admin.send_message(&general, "before", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    let admin_id = admin.me();
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let restored = Workspace::restore_with(&new_device, &kit, connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    restored.send_message(&general, "after", None).unwrap();
    sync_all(&[&restored, &bob]).await;

    assert!(!has_fork(&[&restored, &bob], &admin_id));
    let bob_sees: Vec<_> = bob
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect();
    assert!(bob_sees.contains(&"after".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_cut_short_writes_nothing_until_it_has_caught_up() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let general = channel_id(&admin, "general");
    admin.send_message(&general, "before", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    let admin_id = admin.me();
    drop(admin);

    // The app quits after laying out the restored files, before catching up.
    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let cut_short =
        Workspace::restore_without_catching_up(&new_device, &kit, connector(&bucket), Networking::Offline)
            .await
            .unwrap();
    drop(cut_short);

    let reopened = Workspace::open_with(&new_device, connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    assert!(
        reopened.send_message(&general, "too early", None).is_err(),
        "nothing is written before the device has its own changes back"
    );
    reopened.sync().await;
    reopened.send_message(&general, "after", None).unwrap();
    sync_all(&[&reopened, &bob]).await;
    assert!(!has_fork(&[&reopened, &bob], &admin_id));
}

/// A bucket in which listing keys under one prefix always fails, and so
/// does reading objects under another, as objects nobody can read would.
#[derive(Debug, Default)]
struct UnlistableStore {
    inner: InMemory,
    unlistable: Mutex<Option<String>>,
    unreadable: Mutex<Option<String>>,
}

impl UnlistableStore {
    fn is_unlistable(&self, prefix: Option<&Path>) -> bool {
        let unlistable = self.unlistable.lock().unwrap();
        matches!((unlistable.as_deref(), prefix), (Some(unlistable), Some(prefix)) if prefix.as_ref().starts_with(unlistable))
    }

    fn is_unreadable(&self, location: &Path) -> bool {
        let unreadable = self.unreadable.lock().unwrap();
        unreadable
            .as_deref()
            .is_some_and(|unreadable| location.as_ref().starts_with(unreadable))
    }

    fn refused() -> stream::Boxed<object_store::Result<ObjectMeta>> {
        Box::pin(stream::once(Err(object_store::Error::Generic {
            store: "unlistable",
            source: "this listing can't be read".into(),
        })))
    }
}

impl fmt::Display for UnlistableStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("unlistable store")
    }
}

#[async_trait]
impl ObjectStore for UnlistableStore {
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
        if self.is_unreadable(location) {
            return Err(object_store::Error::Generic {
                store: "unlistable",
                source: "this object can't be read".into(),
            });
        }
        self.inner.get_opts(location, options).await
    }
    fn delete_stream(
        &self,
        locations: stream::Boxed<object_store::Result<Path>>,
    ) -> stream::Boxed<object_store::Result<Path>> {
        self.inner.delete_stream(locations)
    }
    fn list(&self, prefix: Option<&Path>) -> stream::Boxed<object_store::Result<ObjectMeta>> {
        match self.is_unlistable(prefix) {
            true => Self::refused(),
            false => self.inner.list(prefix),
        }
    }
    fn list_with_offset(
        &self,
        prefix: Option<&Path>,
        offset: &Path,
    ) -> stream::Boxed<object_store::Result<ObjectMeta>> {
        match self.is_unlistable(prefix) {
            true => Self::refused(),
            false => self.inner.list_with_offset(prefix, offset),
        }
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn someone_elses_unreadable_log_doesnt_block_a_restore() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(UnlistableStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let kit = admin.recovery_kit().await.unwrap();
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob]).await;
    let bobs_log = format!("ops/{}", member_id(&bob.me()));
    *store.unlistable.lock().unwrap() = Some(bobs_log);
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let restored = Workspace::restore_with(&new_device, &kit, connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    restored.send_message(&general, "back", None).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_that_cant_read_its_own_log_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(UnlistableStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let kit = admin.recovery_kit().await.unwrap();
    admin.sync().await;
    let own_log = format!("ops/{}", member_id(&admin.me()));
    *store.unlistable.lock().unwrap() = Some(own_log);
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let refused = Workspace::restore_with(&new_device, &kit, connector(&bucket), Networking::Offline).await;
    assert!(refused.is_err());
    assert!(
        !new_device.path.exists(),
        "a refused restore leaves nothing behind"
    );
}

/// A snapshot whose store was made under another schema is refused like
/// any such store, and the restore takes back what it wrote.
#[tokio::test(flavor = "multi_thread")]
async fn a_snapshot_made_under_another_schema_is_refused_and_leaves_nothing() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    admin
        .state()
        .store
        .execute_for_test("UPDATE meta SET value = X'00' WHERE key = 'schema'");
    let kit = admin.recovery_kit().await.unwrap();
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let refused = Workspace::restore_with(&new_device, &kit, connector(&bucket), Networking::Offline)
        .await
        .err()
        .unwrap();

    assert!(format!("{refused:#}").contains("set it up again"), "{refused:#}");
    assert!(!new_device.path.exists(), "the restored store is gone");
    assert!(
        !root.path().join("ada-new-laptop.key").exists(),
        "and so is its device key"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forged_or_unknown_kit_is_refused() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let mut forged = kit.to_string();
    forged.truncate(forged.len() - 4);
    forged.push_str("AAAA");
    let attempt = Workspace::restore_with(
        &data_dir(&root.path().join("x")),
        &forged,
        connector(&bucket),
        Networking::Offline,
    )
    .await;
    assert!(attempt.is_err());

    let fresh_bucket = memory_bucket();
    let attempt = Workspace::restore_with(
        &data_dir(&root.path().join("y")),
        &kit,
        connector(&fresh_bucket),
        Networking::Offline,
    )
    .await;
    assert!(attempt.is_err(), "no snapshot in that bucket");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_admin_has_a_recovery_kit() {
    let (_root, _bucket, _admin, bob) = admin_and_bob().await;
    assert!(bob.recovery_kit().await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rolled_back_snapshot_is_refused() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let old_snapshot = bucket.recovery_snapshot().await.unwrap().unwrap();
    let _carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;

    // Someone with bucket access puts back the snapshot from before Carol.
    bucket.put_recovery_snapshot(old_snapshot.to_vec()).await.unwrap();
    let error = Workspace::restore_with(
        &data_dir(&root.path().join("ada-new")),
        &kit,
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .err()
    .unwrap();
    assert!(format!("{error:#}").contains("changed after"), "{error:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn restore_needs_an_empty_folder() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let busy = root.path().join("busy");
    std::fs::create_dir_all(&busy).unwrap();
    std::fs::write(busy.join("notes.txt"), "keep me").unwrap();
    assert!(
        Workspace::restore_with(&data_dir(&busy), &kit, connector(&bucket), Networking::Offline)
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(busy.join("notes.txt")).unwrap(),
        "keep me"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_commit_slots_does_not_make_a_stale_snapshot_restorable() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let old_snapshot = bucket.recovery_snapshot().await.unwrap().unwrap();
    let snapshot_epoch = admin.state().mls.epoch().unwrap();
    join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    sync_all(&[&admin, &bob]).await;

    // An attacker restores the old snapshot and deletes the next commit slot.
    bucket.put_recovery_snapshot(old_snapshot.to_vec()).await.unwrap();
    bucket.delete_commit(snapshot_epoch).await.unwrap();
    let attempt = |name: &str| {
        let dir = data_dir(&root.path().join(name));
        let bucket = bucket.clone();
        let kit = kit.to_string();
        async move { Workspace::restore_with(&dir, &kit, connector(&bucket), Networking::Offline).await }
    };
    assert!(
        attempt("try-1").await.is_err(),
        "the later commit still gives it away"
    );

    // Deleting every later slot doesn't help either: members put them back.
    bucket.delete_commit(snapshot_epoch + 1).await.unwrap();
    bob.sync().await;
    assert!(
        attempt("try-2").await.is_err(),
        "Bob re-uploaded the commits he had applied"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn shared_files_and_pictures_survive_a_restore() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let picture = [b"\x89PNG\r\n\x1a\n".as_slice(), b"ada"].concat();
    admin.set_profile_picture(Some(picture.clone())).await.unwrap();
    bob.set_profile_picture(Some(picture.clone())).await.unwrap();
    admin
        .send_files(&general, "", None, vec![bytes_file("plan.txt", b"the plan")])
        .await
        .unwrap();
    bob.send_files(&general, "", None, vec![bytes_file("notes.txt", b"bob's notes")])
        .await
        .unwrap();
    sync_all(&[&admin, &bob]).await;
    // Taken now, after the files and pictures exist.
    let kit = admin.recovery_kit().await.unwrap();
    let admin_id = admin.me();
    let pieces_before = (
        bucket.blob_ids(&admin_id).await.unwrap().len(),
        bucket.blob_ids(&bob.me()).await.unwrap().len(),
    );
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let restored = Workspace::restore_with(&new_device, &kit, connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    // Twice, so removals the replay may have queued have run.
    restored.sync().await;
    restored.sync().await;

    let mut contents = Vec::new();
    for file in restored.files().unwrap() {
        contents.push(restored.file_bytes(&file.id).await.unwrap());
    }
    contents.sort();
    assert_eq!(contents, [b"bob's notes".to_vec(), b"the plan".to_vec()]);
    assert_eq!(
        restored.profile_picture(&admin_id).await.unwrap(),
        Some(picture.clone())
    );
    assert_eq!(restored.profile_picture(&bob.me()).await.unwrap(), Some(picture));
    let pieces_after = (
        bucket.blob_ids(&admin_id).await.unwrap().len(),
        bucket.blob_ids(&bob.me()).await.unwrap().len(),
    );
    assert_eq!(pieces_after, pieces_before, "nothing left the bucket");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_sees_how_close_the_snapshot_is_to_what_restore_reads() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    assert_eq!(
        admin.storage_settings().unwrap().recovery_snapshot_bytes,
        None,
        "no kit yet"
    );

    admin.recovery_kit().await.unwrap();

    let settings = admin.storage_settings().unwrap();
    assert!(settings.recovery_snapshot_bytes.unwrap() > 0);
    assert_eq!(settings.recovery_snapshot_limit, 32 * 1024 * 1024);
    assert_eq!(
        bob.storage_settings().unwrap().recovery_snapshot_bytes,
        None,
        "members have none"
    );
}

/// The sidebar is personal, but the admin's own sections come back as the
/// snapshot had them, with their channels in them, not empty.
#[tokio::test(flavor = "multi_thread")]
async fn a_restored_admin_gets_their_sidebar_sections_with_their_channels() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let section = admin.create_section("Daily").unwrap();
    admin.move_channel(&general, Some(&section)).unwrap();
    let kit = admin.recovery_kit().await.unwrap();
    sync_all(&[&admin, &bob]).await;
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let restored = Workspace::restore_with(&new_device, &kit, connector(&bucket), Networking::Offline)
        .await
        .unwrap();

    let daily = restored
        .sidebar_sections()
        .unwrap()
        .into_iter()
        .find(|candidate| candidate.id == section)
        .expect("the section came back");
    assert_eq!(daily.channels, [general]);
}

/// A restored device numbers its next hybrid op after the last one its lost
/// device wrote, read back from the bucket, so it never repeats one.
#[tokio::test(flavor = "multi_thread")]
async fn a_restored_admin_numbers_its_hybrid_ops_after_the_lost_devices() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let general = channel_id(&admin, "general");
    admin.rename_channel(&general, "first").unwrap();
    admin.rename_channel(&general, "second").unwrap();
    sync_all(&[&admin, &bob]).await;
    let last_number = |member: &Workspace| {
        let store = &member.state().store;
        let seq = store.last_seq(&member.me()).unwrap();
        store.stored_op(&member.me(), seq).unwrap().hybrid_number.unwrap()
    };
    let lost_devices_last = last_number(&admin);
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let restored = Workspace::restore_with(&new_device, &kit, connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    restored.rename_channel(&general, "third").unwrap();

    assert_eq!(last_number(&restored), lost_devices_last + 1);
}

/// The lost device ran a newer version and wrote a hybrid op of a kind this
/// one can't read. Its number still counts, so the restored device never
/// repeats it.
#[tokio::test(flavor = "multi_thread")]
async fn a_restored_admin_numbers_its_hybrid_ops_after_one_it_cant_read() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let general = channel_id(&admin, "general");
    let (epoch, key) = current_key(&admin);
    let seq = admin.state().store.next_seq(&admin.me()).unwrap();
    let number = admin.state().store.next_hybrid_number(&admin.me()).unwrap() + 5;
    let later_kind = postcard::to_stdvec("a kind of op a newer version added").unwrap();
    let unreadable = crate::crypto::seal_bytes(
        &admin.inner.signing_keys,
        &key,
        epoch,
        seq,
        Some(number),
        later_kind,
    )
    .unwrap();
    admin
        .state()
        .store
        .insert_applied(&unreadable, Some(number), false)
        .unwrap();
    sync_all(&[&admin, &bob]).await;
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let restored = Workspace::restore_with(&new_device, &kit, connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    restored.rename_channel(&general, "renamed").unwrap();

    let state = restored.state();
    let renamed = state.store.last_seq(&restored.me()).unwrap();
    let stored = state.store.stored_op(&restored.me(), renamed).unwrap();
    assert_eq!(stored.hybrid_number, Some(number + 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_waits_for_an_own_change_it_cant_apply_yet() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    // The lost device ran a newer version: its last change is in a newer format.
    let (epoch, key) = current_key(&admin);
    let seq = admin.state().store.next_seq(&admin.me()).unwrap();
    let change = postcard::to_stdvec("a new kind of change").unwrap();
    let envelope = in_a_newer_format(seal_bytes_as(&admin.inner.identity, &key, epoch, seq, change).unwrap());
    admin
        .state()
        .store
        .insert_applied(&envelope, None, false)
        .unwrap();
    admin.sync().await;
    bob.sync().await;
    let admin_id = admin.me();
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let refused = Workspace::restore_with(&new_device, &kit, connector(&bucket), Networking::Offline).await;
    let error = format!(
        "{:#}",
        refused.err().expect("the restore can't continue the log yet")
    );
    assert!(error.contains("update"), "{error}");
    assert!(error.contains("may have planted it"), "{error}");
    assert!(!new_device.path.exists());
    assert!(!has_fork(&[&bob], &admin_id));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_tried_again_after_failing_online_doesnt_fork() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(UnlistableStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let kit = admin.recovery_kit().await.unwrap();
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob]).await;
    let admin_id = admin.me();
    *store.unlistable.lock().unwrap() = Some(format!("ops/{}", member_id(&admin_id)));
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    assert!(
        Workspace::restore_with(&new_device, &kit, connector(&bucket), Networking::Online)
            .await
            .is_err()
    );
    *store.unlistable.lock().unwrap() = None;
    let restored = Workspace::restore_with(&new_device, &kit, connector(&bucket), Networking::Online)
        .await
        .unwrap();
    restored.send_message(&general, "back", None).unwrap();
    sync_all(&[&restored, &bob]).await;
    assert!(!has_fork(&[&restored, &bob], &admin_id));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_never_gives_up_on_its_own_log() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(UnlistableStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let kit = admin.recovery_kit().await.unwrap();
    let general = channel_id(&admin, "general");
    admin.sync().await;
    let admin_id = admin.me();
    *store.unreadable.lock().unwrap() = Some(format!("ops/{}", member_id(&admin_id)));
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let restored =
        Workspace::restore_without_catching_up(&new_device, &kit, connector(&bucket), Networking::Offline)
            .await
            .unwrap();
    for _ in 0..5 {
        restored.sync().await;
    }
    assert!(restored.state().store.is_catching_up().unwrap());
    assert!(restored.send_message(&general, "too early", None).is_err());
    assert!(
        restored.status().error.is_some(),
        "the unread log shows as an error"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_names_a_change_missing_from_the_bucket() {
    use futures_lite::StreamExt;
    use object_store::ObjectStoreExt;
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(UnlistableStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let kit = admin.recovery_kit().await.unwrap();
    let general = channel_id(&admin, "general");
    admin.sync().await;
    for text in ["one", "two", "three"] {
        admin.send_message(&general, text, None).unwrap();
        admin.sync().await;
    }
    let own_log = Path::from(format!("ops/{}", member_id(&admin.me())));
    let mut segments: Vec<Path> = store
        .inner
        .list(Some(&own_log))
        .map(|meta| meta.unwrap().location)
        .collect()
        .await;
    segments.sort();
    let middle = segments[segments.len() - 2].clone();
    store.inner.delete(&middle).await.unwrap();
    drop(admin);

    let new_device = data_dir(&root.path().join("ada-new-laptop"));
    let refused = Workspace::restore_with(&new_device, &kit, connector(&bucket), Networking::Offline).await;
    let error = format!(
        "{:#}",
        refused.err().expect("a restore can't skip a missing change")
    );
    assert!(error.contains("missing from the bucket"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restored_admin_still_knows_whose_devices_are_whose_and_a_newcomer_learns_the_same_map() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &phone]).await;
    let records = admin.state().store.device_records().unwrap();
    drop(admin);

    let restored = Workspace::restore_with(
        &data_dir(&root.path().join("ada-new-laptop")),
        &kit,
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();
    assert_eq!(restored.state().store.device_records().unwrap(), records);
    assert_eq!(restored.state().store.person_of(&phone.me()).unwrap(), bob.me());

    let carol = join(&restored, &root.path().join("carol"), &bucket, "Carol", false).await;
    assert_eq!(carol.state().store.person_of(&phone.me()).unwrap(), bob.me());
    sync_all(&[&restored, &bob, &phone, &carol]).await;
}

/// Newer rules under a signature that doesn't check out are junk: they
/// don't stop a restore, and the restored admin's app clears them from the
/// slot it commits into next.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_with_a_forged_signature_does_not_stop_a_restore() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let epoch = admin.state().mls.epoch().unwrap();
    let forged = crate::membership::commit::sign_in_format(
        &SigningKeys::forged(&admin.inner.identity, &bob.inner.identity),
        epoch,
        crate::membership::commit::COMMIT_FORMAT,
        crate::membership::device::DEVICE_RULES + 1,
    )
    .unwrap();
    bucket.put_commit(epoch, forged).await.unwrap();
    drop(admin);

    let restored = Workspace::restore_with(
        &data_dir(&root.path().join("ada-new-laptop")),
        &kit,
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();

    assert_eq!(restored.state().mls.epoch().unwrap(), epoch);
    assert!(bucket.commit(epoch).await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_snapshot_followed_by_a_commit_this_version_cant_read_is_refused_with_a_request_to_update() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let epoch = admin.state().mls.epoch().unwrap();
    let newer = crate::membership::commit::sign_in_format(
        &SigningKeys::derive(&admin.inner.identity).unwrap(),
        epoch,
        crate::membership::commit::COMMIT_FORMAT,
        crate::membership::device::DEVICE_RULES + 1,
    )
    .unwrap();
    bucket.put_commit(epoch, newer).await.unwrap();
    drop(admin);

    let refused = Workspace::restore_with(
        &data_dir(&root.path().join("ada-new-laptop")),
        &kit,
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .err()
    .unwrap();

    assert!(format!("{refused:#}").contains("update shyspace"), "{refused:#}");
}
