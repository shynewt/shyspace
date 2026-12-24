//! The workspace a release keeps for later versions to check: real
//! members writing through the real code, so every table no rebuild refills
//! and every meta key holds what this version writes there.

use std::{path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{
    fixture_bucket::RefusingStore,
    fixture_forks::{sign_as_the_phone, write_what_this_version_cant_read},
    fixture_linking::link_bobs_devices,
    fixture_notices::push_notices_to_the_phone,
    fixture_passes::leave_a_move_to_passes_half_way,
    fixture_retries::leave_work_to_retry,
    fixture_snapshots::snapshot,
    fixture_stores::save_bucket,
    support::{
        channel_id, connector, create_admin_with, data_dir, join, start_cancellable_join, sync_all,
        sync_all_with_one_warned, wait_for_request,
    },
};
use crate::{
    JoinCancel, Networking, Workspace, WorkspaceOptions,
    huddle::media::{DeviceChoice, fake::FakeMedia},
    ops::tests::{KindsOf, kinds_now},
    pages::Edit,
    storage::VIEW_RULES,
    transport::bucket::Bucket,
    views::NotifyLevel,
    workspace::{CUT_SHORT_JOINS, FileSource, NewFile, StorageUpdate},
};

pub const WELCOME: &str = "Welcome to the fixture";

/// Ada makes the workspace, Bob joins, and both write; Ada loses her laptop
/// and goes on from her recovery kit. Each member's folder keeps its key
/// file beside it, as `data_dir` does.
pub async fn make_fixture(folder: &Path) -> Result<()> {
    ensure!(!folder.exists(), "{} exists already", folder.display());
    std::fs::create_dir_all(folder)?;
    let store = Arc::new(RefusingStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let with_audio = WorkspaceOptions::from(Networking::Offline).with_media(Arc::new(FakeMedia::default()));
    let lost = tempfile::tempdir()?;
    let first_laptop = create_admin_with(&lost.path().join("ada"), &bucket, with_audio.clone()).await;
    let bob = join(&first_laptop, &folder.join("bob"), &bucket, "Bob", false).await;
    let general = channel_id(&first_laptop, "general");
    let welcome = first_laptop.send_message(&general, WELCOME, None)?;
    sync_all(&[&first_laptop, &bob]).await;
    bob.send_message(&general, "Glad to be here", Some(welcome.clone()))?;
    sync_all(&[&first_laptop, &bob]).await;
    let ada = restore_on_a_new_laptop(first_laptop, &folder.join("ada"), &bucket, with_audio).await?;
    sync_all(&[&ada, &bob]).await;

    share_a_page_mentioning(&ada, &bob).await?;
    share_files(&ada, &bob, &general).await?;
    talk_privately(&ada, &bob).await?;
    come_and_go(&ada, &bob, &bucket, &general).await?;
    stop_dan_before_his_name(&ada, folder, &bucket).await?;
    let phone = link_bobs_devices(folder, &ada, &bob, &bucket).await?;
    sign_as_the_phone(&ada, &bob, &phone, &bucket).await?;
    write_what_this_version_cant_read(&ada, &bob, &phone).await?;
    push_notices_to_the_phone(&ada, &bob, &phone, &general, &welcome).await?;
    sync_all_with_one_warned(&[&ada, &bob], &phone).await;
    keep_device_settings(&ada, &bob, &general, &welcome)?;
    leave_work_to_retry(folder, &ada, &bob, &phone, &store, &bucket).await?;
    ensure!(
        bob.sync_once(Duration::from_secs(30)).await?,
        "Bob's background check didn't finish"
    );

    // Last, as a pass that works would unlock it.
    phone.lock_as_likely_removed()?;
    leave_a_move_to_passes_half_way(&ada, &bob)?;

    let kit = ada.recovery_kit().await?;
    std::fs::write(folder.join("recovery-kit"), kit.as_bytes())?;
    begin_restoring(&folder.join("ada-restoring"), &kit, &bucket).await?;
    let expected = json!({
        "admin": "ada",
        "members": {
            "ada": snapshot(&ada)?,
            "bob": snapshot(&bob)?,
            "phone": snapshot(&phone)?,
        },
        "signed_as": ["phone"],
        "moving_to_passes": { "main_key_on": "ada", "pass_on": "bob" },
        "changed_on_open": { "phone": ["meta unsettled_commit"] },
        "view_rules": VIEW_RULES,
        "kinds": kinds_as_json(&kinds_now()),
    });
    std::fs::write(
        folder.join("expected.json"),
        serde_json::to_vec_pretty(&expected)?,
    )?;
    for member in [ada, bob, phone] {
        member.shutdown().await?;
    }
    save_bucket(&store.objects, &folder.join("bucket")).await
}

/// The store Ada goes on with was restored from her kit.
async fn restore_on_a_new_laptop(
    lost: Workspace,
    folder: &Path,
    bucket: &Bucket,
    options: WorkspaceOptions,
) -> Result<Workspace> {
    let kit = lost.recovery_kit().await?;
    lost.shutdown().await?;
    Workspace::restore_with(&data_dir(folder), &kit, connector(bucket), options).await
}

/// Ada starts restoring on yet another laptop, and the app stops before it
/// has read her own changes back.
async fn begin_restoring(folder: &Path, kit: &str, bucket: &Bucket) -> Result<()> {
    let restoring = Workspace::restore_without_catching_up(
        &data_dir(folder),
        kit,
        connector(bucket),
        Networking::Offline,
    )
    .await?;
    restoring.shutdown().await
}

/// Bob writes a page mentioning Ada, which waits in her inbox.
async fn share_a_page_mentioning(ada: &Workspace, bob: &Workspace) -> Result<()> {
    let page = bob.create_page("Plan", None)?;
    let mention = format!(
        "[@Ada]({})",
        crate::links::app_link(&ada.inner.config.workspace_id, "member", &ada.my_id())
    );
    bob.edit_page(&page, Edit::Append(&format!("Ask {mention} about keys")))?;
    sync_all(&[ada, bob]).await;
    Ok(())
}

/// Ada shows her face, sends two notes in one message and puts an image
/// on a page; Bob opens a note, so his device keeps a copy.
async fn share_files(ada: &Workspace, bob: &Workspace, general: &str) -> Result<()> {
    let picture = |text: &str| [b"\x89PNG\r\n\x1a\n".as_slice(), text.as_bytes()].concat();
    ada.set_profile_picture(Some(picture("ada"))).await?;
    let note = |name: &str, text: &str| NewFile {
        name: name.into(),
        media_type: "text/plain".into(),
        source: FileSource::Bytes(text.as_bytes().to_vec()),
    };
    let notes = vec![note("first.txt", "One"), note("second.txt", "Two")];
    ada.send_files(general, "Two notes", None, notes).await?;
    let page = ada.create_page("Photos", None)?;
    let image = NewFile {
        name: "dot.png".into(),
        media_type: "image/png".into(),
        source: FileSource::Bytes(picture("dot")),
    };
    let image = ada.share_page_file(&page, image).await?;
    ada.edit_page(&page, Edit::Append(&format!("![](shy://file/{image})")))?;
    sync_all(&[ada, bob]).await;
    let first = bob
        .files()?
        .into_iter()
        .find(|file| file.name == "first.txt")
        .context("Bob doesn't see Ada's note")?;
    bob.file_bytes(&first.id).await?;
    Ok(())
}

/// Ada and Bob write where only they can read.
async fn talk_privately(ada: &Workspace, bob: &Workspace) -> Result<()> {
    let keys = ada.create_private_channel("keys", &[bob.my_id()])?;
    ada.send_message(&keys, "Only for the two of us", None)?;
    let direct = bob.open_dm(&[ada.my_id()])?;
    bob.send_message(&direct, "Just between us", None)?;
    sync_all(&[ada, bob]).await;
    Ok(())
}

/// Carol joins, writes and is removed, and Ada changes the bucket key as
/// that asks. Erin's join is approved after she stopped waiting, so her
/// answer stays owed, and Frank's invite is still open.
async fn come_and_go(ada: &Workspace, bob: &Workspace, bucket: &Bucket, general: &str) -> Result<()> {
    let elsewhere = tempfile::tempdir()?;
    let carol = join(ada, &elsewhere.path().join("carol"), bucket, "Carol", false).await;
    sync_all(&[ada, bob, &carol]).await;
    carol.send_message(general, "Carol was here", None)?;
    sync_all(&[ada, bob, &carol]).await;
    ada.remove_member(&carol.my_id()).await?;
    carol.shutdown().await?;
    sync_all(&[ada, bob]).await;
    ada.update_storage(StorageUpdate {
        region: "us-east-1",
        access_key_id: "changed-key",
        secret_access_key: "changed-key-secret",
    })
    .await?;
    approve_after_the_joiner_stopped(ada, &elsewhere.path().join("erin"), bucket).await?;
    ada.create_test_invite("Frank", Duration::from_secs(7 * 24 * 60 * 60))?;
    sync_all(&[ada, bob]).await;
    Ok(())
}

async fn approve_after_the_joiner_stopped(ada: &Workspace, folder: &Path, bucket: &Bucket) -> Result<()> {
    let invite = ada.create_test_invite("Erin", Duration::from_secs(600))?;
    let token = invite.token.clone();
    let cancel = JoinCancel::new();
    let joining = start_cancellable_join(invite, folder, bucket, "Erin", false, cancel.clone());
    wait_for_request(ada, &token).await;
    cancel.cancel();
    ensure!(
        joining.await?.is_err(),
        "Erin's join went on after she stopped it"
    );
    ada.approve_invite(&token).await
}

/// Dan's app stops just after he joins, before it writes his name, and he
/// hasn't opened it since, so his store still holds that name.
async fn stop_dan_before_his_name(ada: &Workspace, folder: &Path, bucket: &Bucket) -> Result<()> {
    let dan = folder.join("dan");
    let cut_short = || CUT_SHORT_JOINS.lock().expect("cut-short joins lock poisoned");
    cut_short().push(dan.clone());
    let invite = ada.create_test_invite("Dan", Duration::from_secs(600))?;
    let token = invite.token.clone();
    let joining = start_cancellable_join(invite, &dan, bucket, "Dan", false, JoinCancel::new());
    wait_for_request(ada, &token).await;
    ada.approve_invite(&token).await?;
    let joined = joining.await?;
    cut_short().retain(|folder| *folder != dan);
    ensure!(joined.is_err(), "Dan's join wasn't cut short");
    Ok(())
}

/// What each device keeps for itself: how it shows and sounds, and what
/// its person set aside or is writing.
fn keep_device_settings(ada: &Workspace, bob: &Workspace, general: &str, welcome: &str) -> Result<()> {
    ada.set_huddle_devices(DeviceChoice {
        input: Some("usb-mic".into()),
        output: Some("headset".into()),
    })?;
    let section = ada.create_section("Projects")?;
    ada.move_channel(general, Some(&section))?;
    bob.set_appear_offline(true)?;
    bob.set_huddle_sounds(false)?;
    bob.set_notify_level(general, NotifyLevel::Mentions)?;
    bob.set_draft(general, "Half a thought")?;
    bob.save_for_later(welcome, None)?;
    bob.set_following(welcome, true)?;
    bob.begin_notice_registration()?;
    Ok(())
}

/// The kinds an op could hold, as a fixture records them.
pub fn kinds_as_json(kinds: &[KindsOf]) -> Value {
    Value::Object(
        kinds
            .iter()
            .map(|(name, kinds)| ((*name).to_owned(), json!(kinds)))
            .collect(),
    )
}
