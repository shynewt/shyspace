//! What a removal leaves on the removed device: nothing but a note saying
//! so, and only when the admin's signed commit says it was removed.

use std::path::PathBuf;

use super::support::*;
use crate::{
    DataDir, Networking, Profile, Workspace,
    transport::bucket::Bucket,
    workspace::{FileSource, NewFile},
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

    fn app(&self) -> Workspaces {
        Workspaces::with_connector(
            self.root.path().join("app"),
            DeviceKeys::Files(self.root.path().join("keys")),
            connector(&self.bucket),
        )
    }

    async fn start(&self) -> Workspaces {
        let app = self.app();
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

/// Bob's data, which the first `delete` can't finish as a folder in it is
/// closed to it.
#[cfg(unix)]
async fn half_delete(data: &DataDir) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let stuck = data.path.join("file-cache");
    std::fs::create_dir_all(stuck.join("inside")).unwrap();
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(data.delete().await.is_err());
    assert!(data.finish_deleting().await.is_err());
    std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o755)).unwrap();
    stuck
}

/// The command line has no list of what it is leaving, so the folder itself
/// says it is being deleted, until nothing else is left.
#[tokio::test(flavor = "multi_thread")]
#[cfg(unix)]
async fn a_folder_half_deleted_says_so_until_it_is_gone() {
    let (root, _bucket, _admin, bob) = admin_and_bob().await;
    drop(bob);
    let data = data_dir(&root.path().join("bob"));
    let key = data.path.with_extension("key");
    assert!(key.exists());
    assert!(!data.finish_deleting().await.unwrap(), "nothing to finish");
    assert!(Workspace::exists(&data.path) && key.exists());
    half_delete(&data).await;
    assert!(!Workspace::exists(&data.path));

    let too_early = data.safety_code().await.unwrap_err();
    assert!(
        format!("{too_early:#}").contains("still being deleted"),
        "a key made now would be deleted with the rest: {too_early:#}"
    );
    let another_shy = data.lock().unwrap();
    assert!(data.finish_deleting().await.is_err(), "it is finishing it");
    drop(another_shy);
    assert!(data.finish_deleting().await.unwrap());
    assert!(!data.path.exists() && !key.exists());
}

#[tokio::test(flavor = "multi_thread")]
#[cfg(unix)]
async fn a_workspace_made_since_isnt_deleted_for_the_note_of_the_last_one() {
    let (root, _bucket, _admin, bob) = admin_and_bob().await;
    drop(bob);
    let data = data_dir(&root.path().join("bob"));
    let marker = std::fs::read(data.path.join("workspace.json")).unwrap();
    let left = half_delete(&data).await;

    std::fs::write(data.path.join("workspace.json"), marker).unwrap();

    assert!(!data.finish_deleting().await.unwrap());
    assert!(Workspace::exists(&data.path) && left.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_says_something_is_being_deleted_deletes_nothing() {
    let (root, _bucket, _admin, bob) = admin_and_bob().await;
    drop(bob);
    let data = data_dir(&root.path().join("bob"));
    std::fs::write(data.path.join("deleting"), "my list").unwrap();

    assert!(!data.finish_deleting().await.unwrap());

    assert!(Workspace::exists(&data.path));
}

/// A mount point or a link to a folder can't be removed like one, which
/// mustn't leave it half deleted for good.
#[tokio::test(flavor = "multi_thread")]
#[cfg(unix)]
async fn a_folder_that_cant_be_removed_itself_is_free_to_use_again() {
    let (root, _bucket, _admin, bob) = admin_and_bob().await;
    drop(bob);
    let folder = data_dir(&root.path().join("bob"));
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&folder.path, &link).unwrap();
    let data = DataDir::new(link, folder.keys);

    data.delete().await.unwrap();

    assert_eq!(std::fs::read_dir(&data.path).unwrap().count(), 0);
    assert!(!data.finish_deleting().await.unwrap());
    data.safety_code().await.unwrap();
}

/// The app's own folder goes with whatever the system left in it: a restore
/// needs an empty one.
#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_erased_leaves_no_folder_in_the_app() {
    let bobs = BobsApp::new().await;
    let app = bobs.start().await;
    std::fs::write(bobs.folder().join(".DS_Store"), "icons").unwrap();
    bobs.remove_bob().await;
    app.selected().unwrap().sync().await;

    assert!(app.erase_removed().await.unwrap());

    assert!(bobs.is_erased());
}

/// `shy --dir` takes any folder, which may hold someone's own files too.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_deleted_leaves_only_what_isnt_its_own() {
    let (root, _bucket, _admin, bob) = admin_and_bob().await;
    let general = channel_id(&bob, "general");
    let plan = NewFile {
        name: "plan.txt".into(),
        media_type: "text/plain".into(),
        source: FileSource::Bytes(b"the plan".to_vec()),
    };
    bob.send_files(&general, "", None, vec![plan]).await.unwrap();
    bob.set_profile_picture(Some(b"\x89PNG\r\n\x1a\n".to_vec()))
        .await
        .unwrap();
    drop(bob);
    let data = data_dir(&root.path().join("bob"));
    std::fs::write(data.path.join("notes.txt"), "mine").unwrap();

    data.delete().await.unwrap();

    let left: Vec<_> = std::fs::read_dir(&data.path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["notes.txt"]);
    assert!(!data.path.with_extension("key").exists());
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

/// What couldn't be deleted at a start mustn't keep the other workspaces
/// from opening; the next start deletes it.
#[tokio::test(flavor = "multi_thread")]
async fn an_erase_that_fails_at_a_start_still_opens_the_other_workspaces() {
    let bobs = BobsApp::new().await;
    let app = bobs.start().await;
    let bob = Profile {
        name: "Bob",
        is_bot: false,
    };
    let own = app
        .create("Own", bob, test_bucket_config(), Networking::Offline)
        .await
        .unwrap()
        .workspace_id()
        .to_owned();
    bobs.remove_bob().await;
    app.find(TEST_WORKSPACE_ID).unwrap().sync().await;
    drop(app);
    let blocker = bobs.root.path().join("app/workspaces.json.partial");
    std::fs::create_dir(&blocker).unwrap();

    let app = bobs.app();
    let opened = app.open_all(|| Networking::Offline.into()).await.unwrap();

    assert!(
        opened
            .workspaces
            .iter()
            .any(|workspace| workspace.workspace_id() == own)
    );
    assert!(app.erase_removed().await.is_err(), "the app can ask why");
    assert!(bobs.folder().exists());
    drop((opened, app));
    std::fs::remove_dir(&blocker).unwrap();
    bobs.start().await;
    assert!(bobs.is_erased());
}

/// Checking again whether it was removed means opening it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_closed_to_reopen_opens_again_at_once() {
    let bobs = BobsApp::new().await;
    let app = bobs.start().await;
    app.go_online().await.unwrap();

    app.close_to_reopen(TEST_WORKSPACE_ID).await.unwrap();
    assert!(app.find(TEST_WORKSPACE_ID).is_none());
    let opened = app.open_all(|| Networking::Offline.into()).await.unwrap();

    assert!(opened.failed.is_empty(), "{:?}", opened.failed);
    assert!(app.find(TEST_WORKSPACE_ID).is_some());
}

/// A device that only looks removed shows nothing of the workspace, outside
/// its screens either, and gets it all back once a pass works.
#[tokio::test(flavor = "multi_thread")]
async fn a_hidden_workspace_holds_back_its_alerts_reminders_and_counts() {
    let bobs = BobsApp::new().await;
    let app = bobs.start().await;
    let bob = app.selected().unwrap();
    let general = channel_id(&bobs.admin, "general");
    let bob_link = format!("[@Bob](shy://member/{}) look", bobs.bob_id);
    let mention = bobs.admin.send_message(&general, &bob_link, None).unwrap();
    bobs.admin.sync().await;
    bob.sync().await;
    let now = crate::ops::now_ms().unwrap();
    bob.save_for_later(&mention, Some(now - 1_000)).unwrap();
    assert!(bob.badge().unwrap().unread);

    bob.lock_as_likely_removed().unwrap();

    let badge = bob.badge().unwrap();
    assert_eq!((badge.unread, badge.mentions, badge.attention), (false, 0, 0));
    assert!(!app.may_notify(TEST_WORKSPACE_ID).unwrap());
    assert!(app.take_due_reminders().unwrap().is_empty());
    assert_eq!(app.next_reminder_ms().unwrap(), None);

    bob.sync().await;

    assert!(!bob.status().locked);
    assert!(bob.badge().unwrap().unread);
    assert!(app.may_notify(TEST_WORKSPACE_ID).unwrap());
    assert_eq!(app.take_due_reminders().unwrap().len(), 1, "still due");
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
