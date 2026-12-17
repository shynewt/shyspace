//! What the kept workspace's stores hold to try again, left by requests
//! the bucket refused, so later versions must finish what this one started.

use std::path::Path;

use anyhow::{Context, Result, ensure};

use super::{
    fixture_bucket::RefusingStore,
    fixture_linking::wait_on_a_tablet,
    support::{allow_epoch_key_writes, fail_epoch_key_writes, sync_all_with_one_warned},
};
use crate::{Workspace, transport::bucket::Bucket, views::member_id};

const UNSETTLED_COMMIT: &str = "unsettled_commit";

/// Ada removes a file of hers, but the bucket refuses to delete its
/// pieces, and a proof object someone archived can't be downloaded by
/// anyone. Ada's app then changes the group's keys while the phone's disk
/// is full, so the phone applies that commit without settling it and
/// doesn't sync again. Last, Bob cancels his tablet's link: Ada's next pass
/// refuses the tablet, but the bucket refuses to take the tablet's answer,
/// so the key-only commit the refusal owes waits too. Ada doesn't sync
/// again.
pub async fn leave_work_to_retry(
    folder: &Path,
    ada: &Workspace,
    bob: &Workspace,
    phone: &Workspace,
    store: &RefusingStore,
    bucket: &Bucket,
) -> Result<()> {
    let note = ada
        .files()?
        .into_iter()
        .find(|file| file.name == "second.txt")
        .context("Ada's second note is gone")?;
    ada.delete_file(&note.id)?;
    let place = phone.state().store.last_seq(&phone.me())?;
    let (archived, _) = bucket
        .put_fork_proof(&phone.me(), place, b"a proof no one can download".to_vec())
        .await?;
    store.refuse_downloads_of(&archived);
    store.refuse_deletes_under("files/");
    ada.sync().await;
    sync_all_with_one_warned(&[bob], phone).await;
    leave_a_commit_unsettled(ada, phone).await?;

    let tablet = wait_on_a_tablet(&folder.join("tablet"), bob, bucket).await?;
    bob.remove_my_device(&member_id(&tablet)).await?;
    bob.sync().await;
    store.refuse_puts_ending_with("/outcome");
    ada.sync().await;
    ensure!(ada.status().error.is_some(), "Ada's pass did all it had to");
    Ok(())
}

/// Everything the phone shows came before this commit, which changes no
/// one's view, so settling it when a later version opens the phone changes
/// nothing it shows.
async fn leave_a_commit_unsettled(ada: &Workspace, phone: &Workspace) -> Result<()> {
    fail_epoch_key_writes(phone);
    ada.commit_keys_only().await?;
    phone.sync().await;
    allow_epoch_key_writes(phone);
    ensure!(
        phone.state().store.meta(UNSETTLED_COMMIT)?.is_some(),
        "the phone settled Ada's commit"
    );
    Ok(())
}
