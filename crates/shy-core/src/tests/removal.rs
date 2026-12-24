//! What a removal leaves on the removed device: nothing but a note saying
//! so, and only when the admin's signed commit says it was removed.

use std::path::PathBuf;

use super::support::*;
use crate::{
    Networking, Workspace,
    transport::bucket::Bucket,
    workspaces::{DeviceKeys, LeaveStep, Workspaces},
};

/// Bob's app, with Bob joined to the workspace of an admin elsewhere.
struct BobsApp {
    root: tempfile::TempDir,
    bucket: Bucket,
    admin: Workspace,
    bob_id: String,
}

impl BobsApp {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let bucket = memory_bucket();
        let admin = create_admin(&root.path().join("admin"), &bucket).await;
        std::fs::create_dir_all(root.path().join("app/workspaces")).unwrap();
        std::fs::create_dir_all(root.path().join("keys")).unwrap();
        let folder = root.path().join("app/workspaces").join(TEST_WORKSPACE_ID);
        let bob = join(&admin, &folder, &bucket, "Bob", false).await;
        let bob_id = bob.my_id();
        drop(bob);
        std::fs::rename(folder.with_extension("key"), Self::key_in(root.path())).unwrap();
        Self {
            root,
            bucket,
            admin,
            bob_id,
        }
    }

    fn key_in(root: &std::path::Path) -> PathBuf {
        root.join("keys").join(format!("{TEST_WORKSPACE_ID}.key"))
    }

    fn folder(&self) -> PathBuf {
        self.root.path().join("app/workspaces").join(TEST_WORKSPACE_ID)
    }

    async fn start(&self) -> Workspaces {
        let app = Workspaces::with_connector(
            self.root.path().join("app"),
            DeviceKeys::Files(self.root.path().join("keys")),
            connector(&self.bucket),
        );
        let opened = app.open_all(|| Networking::Offline.into()).await.unwrap();
        assert!(opened.failed.is_empty(), "{:?}", opened.failed);
        app
    }

    async fn remove_bob(&self) {
        self.admin.sync().await;
        self.admin.remove_member(&self.bob_id).await.unwrap();
    }

    fn is_erased(&self) -> bool {
        !self.folder().exists() && !Self::key_in(self.root.path()).exists()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_members_copy_and_key_are_deleted_leaving_only_a_note() {
    let bobs = BobsApp::new().await;
    let app = bobs.start().await;
    bobs.remove_bob().await;

    app.selected().unwrap().sync().await;
    assert!(app.erase_removed().await.unwrap());

    assert!(bobs.is_erased());
    assert!(app.selected().is_none());
    let notes = app.removal_notes().unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].workspace_id, TEST_WORKSPACE_ID);
    assert_eq!(notes[0].name, TEST_WORKSPACE_NAME);
    assert!(!notes[0].is_only_this_device);
    app.dismiss_removal_note(TEST_WORKSPACE_ID).unwrap();
    assert!(app.removal_notes().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_erased_while_its_member_is_in() {
    let bobs = BobsApp::new().await;
    let app = bobs.start().await;

    app.selected().unwrap().sync().await;

    assert!(!app.erase_removed().await.unwrap());
    assert!(bobs.folder().exists());
    assert!(app.removal_notes().unwrap().is_empty());
}

/// The app was closed right after it followed the removal.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_followed_before_a_crash_is_finished_at_the_next_start() {
    let bobs = BobsApp::new().await;
    let app = bobs.start().await;
    bobs.remove_bob().await;
    app.selected().unwrap().sync().await;
    drop(app);
    assert!(bobs.folder().exists());

    let app = bobs.start().await;

    assert!(bobs.is_erased());
    assert!(app.open_workspaces().is_empty());
    assert_eq!(app.removal_notes().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_erase_cut_short_keeps_its_note_and_finishes_at_the_next_start() {
    let bobs = BobsApp::new().await;
    let app = bobs.start().await;
    bobs.remove_bob().await;
    app.selected().unwrap().sync().await;
    app.erase_removed_until(LeaveStep::MarkerDeleted).await.unwrap();
    assert!(bobs.folder().exists());
    drop(app);

    let app = bobs.start().await;

    assert!(bobs.is_erased());
    assert_eq!(app.removal_notes().unwrap().len(), 1);
}

/// One that looks removed asks again only when it opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_hidden_by_mistake_shows_again_once_it_reopens_and_syncs() {
    let bobs = BobsApp::new().await;
    let app = bobs.start().await;
    app.selected().unwrap().rehearse_likely_removal();
    app.selected().unwrap().sync().await;
    assert!(app.selected().unwrap().status().likely_removed);

    let opened = app
        .reopen(TEST_WORKSPACE_ID, || Networking::Offline.into())
        .await
        .unwrap();

    assert!(opened.failed.is_empty(), "{:?}", opened.failed);
    let bob = app.selected().unwrap();
    assert!(bob.status().locked && !bob.status().likely_removed);
    bob.sync().await;
    assert!(!bob.status().locked, "{:?}", bob.status());
}

/// Two copies open at once would fight over its folder.
#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_still_held_isnt_reopened_until_its_let_go() {
    let bobs = BobsApp::new().await;
    let app = bobs.start().await;
    let held = app.selected().unwrap();

    let reopened = app.reopen(TEST_WORKSPACE_ID, || Networking::Offline.into()).await;

    assert!(reopened.is_err());
    assert!(app.selected().is_none());
    drop(held);
    app.open_all(|| Networking::Offline.into()).await.unwrap();
    assert!(app.selected().is_some());
}

/// A device removed under 0.1.8 was told it keeps what it had.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_removed_before_this_version_keeps_its_copy() {
    let bobs = BobsApp::new().await;
    let app = bobs.start().await;
    bobs.remove_bob().await;
    let bob = app.selected().unwrap();
    bob.sync().await;
    bob.forget_it_erases_on_removal();
    drop((bob, app));

    let app = bobs.start().await;

    assert!(!app.erase_removed().await.unwrap());
    assert!(app.selected().unwrap().status().removed);
    assert!(bobs.folder().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_member_can_come_back_with_a_new_invite_and_the_note_goes() {
    let bobs = BobsApp::new().await;
    let app = bobs.start().await;
    bobs.remove_bob().await;
    app.selected().unwrap().sync().await;
    app.erase_removed().await.unwrap();

    let folder = app.folder(TEST_WORKSPACE_ID).unwrap();
    let again = join(&bobs.admin, &folder.path, &bobs.bucket, "Bob", false).await;
    drop(again);
    std::fs::rename(
        folder.path.with_extension("key"),
        BobsApp::key_in(bobs.root.path()),
    )
    .unwrap();
    app.open_all(|| Networking::Offline.into()).await.unwrap();

    assert!(app.selected().is_some());
    assert!(app.removal_notes().unwrap().is_empty());
}
