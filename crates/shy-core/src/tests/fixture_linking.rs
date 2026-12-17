//! Bob's other devices in the kept workspace, each stopped where a link can
//! stop: joined with what it read still on disk, refused while the app
//! still held what it read, and waiting to open its hand-over.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use iroh::PublicKey;

use super::support::{BucketLinkMailbox, channel_id, connector, data_dir, sync_all};
use crate::{
    JoinCancel, Networking, Workspace,
    membership::link::{LinkCode, Platform},
    transport::bucket::{Bucket, read_only::ReadingConnector},
    views::member_id,
    workspace::{CheckOnNewDevice, DeviceLinking, device_linking::STOPS_BEFORE_FORGETTING_READING},
};

/// Links Bob's phone, then refuses his watch, so the phone hears of it.
/// Returns the phone.
pub async fn link_bobs_devices(
    folder: &Path,
    ada: &Workspace,
    bob: &Workspace,
    bucket: &Bucket,
) -> Result<Workspace> {
    let phone = link_a_phone(&folder.join("phone"), ada, bob, bucket).await?;
    refuse_a_watch(&folder.join("watch"), ada, bob, bucket).await?;
    sync_all(&[ada, bob, &phone]).await;
    Ok(phone)
}

/// Bob confirms his tablet, which hasn't opened its hand-over yet; quitting
/// the app, as dropping the link here does, keeps the link. Returns the
/// tablet's device key.
pub async fn wait_on_a_tablet(folder: &Path, bob: &Workspace, bucket: &Bucket) -> Result<PublicKey> {
    let code = bob.create_test_link_code().await?;
    let tablet = begin_linking(&code, folder, bucket, Platform::Ios).await?;
    confirm(bob, &tablet).await?;
    Ok(tablet.request_device())
}

/// The phone joins, and the app stops before it deletes what the phone
/// read while it waited.
async fn link_a_phone(folder: &Path, ada: &Workspace, bob: &Workspace, bucket: &Bucket) -> Result<Workspace> {
    let code = bob.create_test_link_code().await?;
    let mut linking = begin_linking(&code, folder, bucket, Platform::Android).await?;
    confirm(bob, &linking).await?;
    let reading = read_the_handover(&mut linking, bucket).await?;
    bob.sync().await;
    ada.sync().await;
    STOPS_BEFORE_FORGETTING_READING
        .lock()
        .map_err(|_| anyhow::anyhow!("the stops list is poisoned"))?
        .push(data_dir(folder).linking().path);
    let phone = linking
        .wait_until_added_with(
            reading,
            &JoinCancel::new(),
            connector(bucket),
            Networking::Offline,
        )
        .await?;
    sync_all(&[ada, bob, &phone]).await;
    Ok(phone)
}

/// Bob removes the watch while it reads. The admin's app refuses it with
/// new keys, so what Ada writes next waits unread on the watch. The refusal
/// wipes the link while the app still holds the watch's reading, and the
/// app stops before it lets go: the store stays, marked as ended.
async fn refuse_a_watch(folder: &Path, ada: &Workspace, bob: &Workspace, bucket: &Bucket) -> Result<()> {
    let code = bob.create_test_link_code().await?;
    let mut linking = begin_linking(&code, folder, bucket, Platform::Linux).await?;
    confirm(bob, &linking).await?;
    let reading = read_the_handover(&mut linking, bucket).await?;
    bob.remove_my_device(&member_id(&reading.me())).await?;
    bob.sync().await;
    ada.sync().await;
    ada.send_message(&channel_id(ada, "general"), "Past the watch's keys", None)?;
    ada.sync().await;
    reading.sync().await;
    let held_by_the_app = reading.clone();
    let refused = linking
        .wait_until_added_with(
            reading,
            &JoinCancel::new(),
            connector(bucket),
            Networking::Offline,
        )
        .await;
    ensure!(refused.is_err(), "the watch was added though Bob removed it");
    held_by_the_app.inner.forget_on_close.disarm();
    Ok(())
}

async fn begin_linking(
    code: &LinkCode,
    folder: &Path,
    bucket: &Bucket,
    platform: Platform,
) -> Result<DeviceLinking<BucketLinkMailbox>> {
    let mailbox = BucketLinkMailbox {
        bucket: bucket.clone(),
        token: code.token,
    };
    DeviceLinking::begin_with(data_dir(folder), code.clone(), platform, mailbox).await
}

/// Bob picks the check code the new device shows.
async fn confirm(bob: &Workspace, linking: &DeviceLinking<BucketLinkMailbox>) -> Result<()> {
    bob.pending_link()
        .await?
        .context("Bob's device doesn't see the new device's request")?;
    let Some(CheckOnNewDevice::Code(shown)) = linking.check_now().await? else {
        bail!("the check doesn't answer this device");
    };
    bob.confirm_link(&shown).await?;
    Ok(())
}

async fn read_the_handover(
    linking: &mut DeviceLinking<BucketLinkMailbox>,
    bucket: &Bucket,
) -> Result<Workspace> {
    linking
        .wait_for_handover_with(&JoinCancel::new(), ReadingConnector::over(connector(bucket)))
        .await
}
