//! Deleting the workspaces the admin removed this device from, the notes
//! that say so, and trying one that only looks removed again. Only the
//! admin's signed commit, followed by the device itself, gets one deleted
//! ([`Workspace::is_to_be_erased`]).

use anyhow::{Result, ensure};

use super::{LeaveStep, Opened, Workspaces};
use crate::{Workspace, WorkspaceOptions, views::RemovalNote};

impl Workspaces {
    /// Deletes every open workspace whose removal this device followed: its
    /// folder, then its device key, leaving a note. Returns whether there was
    /// one. An app calls it at each [`Change::Removed`](crate::views::Change);
    /// `open_all` does it too, for a removal followed just before the app
    /// closed. One cut short finishes at the next `open_all`.
    pub async fn erase_removed(&self) -> Result<bool> {
        self.erase_removed_until(LeaveStep::Done).await
    }

    pub(crate) async fn erase_removed_until(&self, stop_after: LeaveStep) -> Result<bool> {
        let mut has_erased = false;
        for workspace in self.open_workspaces() {
            if workspace.is_to_be_erased()? {
                self.erase(workspace, stop_after).await?;
                has_erased = true;
            }
        }
        if has_erased && stop_after == LeaveStep::Done {
            self.finish_leaving().await?;
        }
        Ok(has_erased)
    }

    /// Recorded before anything is deleted, so a crash at any point after
    /// can't bring the workspace back.
    async fn erase(&self, workspace: Workspace, stop_after: LeaveStep) -> Result<()> {
        let workspace_id = workspace.workspace_id().to_owned();
        let note = RemovalNote {
            workspace_id: workspace_id.clone(),
            name: workspace.name().to_owned(),
            is_only_this_device: workspace.is_only_this_device_removed()?,
        };
        drop(workspace);
        self.update_settings(|settings| {
            settings
                .removal_notes
                .retain(|kept| kept.workspace_id != workspace_id);
            settings.removal_notes.push(note);
            if !settings.leaving.contains(&workspace_id) {
                settings.leaving.push(workspace_id.clone());
            }
        })?;
        self.close(&workspace_id).await;
        let data = self.folder(&workspace_id)?;
        data.delete_marker()?;
        if stop_after == LeaveStep::MarkerDeleted {
            return Ok(());
        }
        // A screen that still holds it doesn't keep it here: where files in
        // use can't be deleted (Windows), the next start finishes.
        if let Err(error) = self.wait_until_closed(&data).await {
            tracing::warn!(
                "deleting a workspace the admin removed this device from, still in use: {error:#}"
            );
        }
        Ok(())
    }

    /// Closes one workspace as `close` does, then waits until nothing holds
    /// its folder, so `open_all` can open it again at once.
    pub async fn close_to_reopen(&self, workspace_id: &str) -> Result<()> {
        let data = self.folder(workspace_id)?;
        self.close(workspace_id).await;
        self.wait_until_closed(&data).await.map(drop)
    }

    /// Closes an open workspace and opens it again, since one that looks
    /// removed asks its bucket and the admin's device anew only when it
    /// opens. Fails while something still holds it; it stays closed then,
    /// and `open_all` opens it.
    pub async fn reopen(&self, workspace_id: &str, options: impl Fn() -> WorkspaceOptions) -> Result<Opened> {
        ensure!(self.find(workspace_id).is_some(), "that workspace isn't open");
        self.close_to_reopen(workspace_id).await?;
        self.open_all(options).await
    }

    /// The workspaces deleted here after a removal, for the app to say so.
    pub fn removal_notes(&self) -> Result<Vec<RemovalNote>> {
        Ok(self.settings()?.removal_notes)
    }

    pub fn dismiss_removal_note(&self, workspace_id: &str) -> Result<()> {
        self.update_settings(|settings| {
            settings
                .removal_notes
                .retain(|note| note.workspace_id != workspace_id);
        })
    }

    /// A workspace this device is back in needs no note that it left.
    pub(super) fn forget_notes_of_open_workspaces(&self) -> Result<()> {
        let is_back = |note: &RemovalNote| self.find(&note.workspace_id).is_some();
        if !self.settings()?.removal_notes.iter().any(is_back) {
            return Ok(());
        }
        self.update_settings(|settings| settings.removal_notes.retain(|note| !is_back(note)))
    }
}
