//! The workspace a release keeps for later versions to check: real
//! members writing through the real code, so every table no rebuild refills
//! and every meta key holds what this version writes there.

use std::{path::Path, sync::Arc, time::Duration};

use anyhow::{Result, ensure};
use object_store::memory::InMemory;
use serde_json::{Value, json};

use super::{
    fixture_snapshots::snapshot,
    fixture_stores::save_bucket,
    support::{channel_id, create_admin_with, join, sync_all},
};
use crate::{
    Networking, Workspace, WorkspaceOptions,
    huddle::media::{DeviceChoice, fake::FakeMedia},
    ops::tests::{KindsOf, kinds_now},
    pages::Edit,
    storage::VIEW_RULES,
    transport::bucket::Bucket,
    views::NotifyLevel,
};

pub const WELCOME: &str = "Welcome to the fixture";

/// Ada makes the workspace, Bob joins, and both write. Each member's folder
/// keeps its key file beside it, as `data_dir` does.
pub async fn make_fixture(folder: &Path) -> Result<()> {
    ensure!(!folder.exists(), "{} exists already", folder.display());
    std::fs::create_dir_all(folder)?;
    let objects = Arc::new(InMemory::new());
    let bucket = Bucket::without_signing(objects.clone());
    let with_audio = WorkspaceOptions::from(Networking::Offline).with_media(Arc::new(FakeMedia::default()));
    let ada = create_admin_with(&folder.join("ada"), &bucket, with_audio).await;
    let bob = join(&ada, &folder.join("bob"), &bucket, "Bob", false).await;
    let general = channel_id(&ada, "general");
    let welcome = ada.send_message(&general, WELCOME, None)?;
    sync_all(&[&ada, &bob]).await;
    bob.send_message(&general, "Glad to be here", Some(welcome.clone()))?;
    sync_all(&[&ada, &bob]).await;

    share_a_page_mentioning(&ada, &bob).await?;
    keep_device_settings(&ada, &bob, &general, &welcome)?;
    ensure!(
        bob.sync_once(Duration::from_secs(30)).await?,
        "Bob's background check didn't finish"
    );

    std::fs::write(folder.join("recovery-kit"), ada.recovery_kit().await?.as_bytes())?;
    let expected = json!({
        "admin": "ada",
        "members": { "ada": snapshot(&ada)?, "bob": snapshot(&bob)? },
        "view_rules": VIEW_RULES,
        "kinds": kinds_as_json(&kinds_now()),
    });
    std::fs::write(
        folder.join("expected.json"),
        serde_json::to_vec_pretty(&expected)?,
    )?;
    for member in [ada, bob] {
        member.shutdown().await?;
    }
    save_bucket(&objects, &folder.join("bucket")).await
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
