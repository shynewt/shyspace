//! A member the admin removed: its copy of the workspace is deleted, and
//! the command says so instead of running.

use anyhow::{Result, bail};
use shy_core::{DataDir, Networking, Workspace};

/// Opens the workspace in `data`, unless this member followed its removal.
pub async fn open(data: &DataDir, networking: Networking) -> Result<Workspace> {
    let workspace = Workspace::open(data, networking).await?;
    match workspace.is_to_be_erased()? {
        true => erase(data, workspace).await,
        false => Ok(workspace),
    }
}

/// Deletes the workspace a served agent was removed from meanwhile.
/// `workspace` is the last handle on it.
pub async fn ensure_still_in(data: &DataDir, workspace: Workspace) -> Result<()> {
    match workspace.is_to_be_erased()? {
        true => erase(data, workspace).await,
        false => Ok(()),
    }
}

async fn erase<T>(data: &DataDir, workspace: Workspace) -> Result<T> {
    let name = workspace.name().to_owned();
    drop(workspace);
    data.delete().await?;
    bail!("the admin removed this member from \"{name}\", so its data and key were deleted here");
}
