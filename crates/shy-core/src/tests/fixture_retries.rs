//! What the kept workspace's stores hold to try again, left by requests
//! the bucket refused, so later versions must finish what this one started.

use std::path::Path;

use anyhow::{Context, Result, ensure};

use super::{
    fixture_bucket::RefusingStore, fixture_linking::wait_on_a_tablet, support::sync_all_with_one_warned,
};
use crate::{Workspace, transport::bucket::Bucket, views::member_id};

/// Bob cancels his tablet's link and Ada removes a file of hers. Her next
/// pass refuses the tablet, but the bucket refuses to take the tablet's
/// answer, so the key-only commit the refusal owes waits too, and refuses
/// to delete the file's pieces. A proof object someone archived can't be
/// downloaded by anyone. Ada doesn't sync again.
pub async fn leave_work_to_retry(
    folder: &Path,
    ada: &Workspace,
    bob: &Workspace,
    phone: &Workspace,
    store: &RefusingStore,
    bucket: &Bucket,
) -> Result<()> {
    let tablet = wait_on_a_tablet(&folder.join("tablet"), bob, bucket).await?;
    bob.remove_my_device(&member_id(&tablet)).await?;
    bob.sync().await;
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
    store.refuse_puts_ending_with("/outcome");

    ada.sync().await;
    ensure!(ada.status().error.is_some(), "Ada's pass did all it had to");
    sync_all_with_one_warned(&[bob], phone).await;
    Ok(())
}
