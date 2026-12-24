//! Whether this device's copy of the workspace goes once the admin removes
//! the device, and the lock while it only looks removed.
//!
//! A copy is deleted on one proof only: the admin's signed commit removing
//! this device, followed by the device itself. Being refused by the bucket
//! and the admin's device is a guess, so it hides the workspace and deletes
//! nothing; a pass that works again lifts it.

use anyhow::{Context, Result};

use super::{DataDir, Workspace};
use crate::{config::CONFIG_FILE, storage::Store, views::Change};

/// Set on a device that is in: once removed, its copy is deleted. A device
/// removed before versions did this was told it keeps what it had, and does.
const ERASES_ON_REMOVAL_META: &str = "erases_on_removal";
/// Set while this device looks removed but has no proof.
const LOCKED_META: &str = "locked_as_likely_removed";

/// Notes, as a workspace opens, that a later removal deletes it here.
pub(super) fn note_it_erases_on_removal(store: &Store) -> Result<()> {
    match store.meta(ERASES_ON_REMOVAL_META)? {
        Some(_) => Ok(()),
        None => store.set_meta(ERASES_ON_REMOVAL_META, b""),
    }
}

pub(super) fn is_locked(store: &Store) -> Result<bool> {
    Ok(store.meta(LOCKED_META)?.is_some())
}

impl DataDir {
    /// Deletes this workspace's folder (off the async threads: it may be
    /// large), then the device key it was locked with. Close the workspace
    /// first.
    pub async fn delete(&self) -> Result<()> {
        let path = self.path.clone();
        let deleted = tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(anyhow::Error::new(error).context(format!("deleting {}", path.display()))),
        })
        .await?;
        deleted?;
        self.keys.forget(&self.path).await
    }

    /// Deletes the folder's `workspace.json`, without which nothing opens it.
    pub(crate) fn delete_marker(&self) -> Result<()> {
        let marker = self.path.join(CONFIG_FILE);
        std::fs::remove_file(&marker).with_context(|| format!("deleting {}", marker.display()))
    }
}

impl Workspace {
    /// Whether this device followed its own removal and its copy is due to be
    /// deleted ([`Workspaces::erase_removed`](crate::workspaces::Workspaces::erase_removed)).
    pub fn is_to_be_erased(&self) -> Result<bool> {
        Ok(self.status().removed && self.state().store.meta(ERASES_ON_REMOVAL_META)?.is_some())
    }

    /// Hidden here, so nothing of it may show anywhere: no alerts, reminders,
    /// counts or rings either.
    pub(crate) fn is_locked(&self) -> bool {
        self.status_lock().locked
    }

    /// Hides the workspace here, past restarts, until a pass works again.
    pub(crate) fn lock_as_likely_removed(&self) -> Result<()> {
        self.status_lock().locked = true;
        // Its counts go with it.
        self.emit(Change::Channels);
        self.state().store.set_meta(LOCKED_META, b"")
    }

    pub(crate) fn unlock(&self) -> Result<()> {
        if !self.is_locked() {
            return Ok(());
        }
        self.state().store.delete_meta(LOCKED_META)?;
        self.status_lock().locked = false;
        self.emit(Change::Channels);
        Ok(())
    }

    /// Leaves this device as following its removal does, with no admin to
    /// remove it, for the apps' tests. A device alone in its workspace still
    /// has its person in, so its note says only the device was removed.
    #[cfg(any(test, feature = "memory-bucket"))]
    pub fn rehearse_removal(&self) {
        self.mark_removed();
        self.emit(Change::Removed);
    }

    /// Leaves this device as being turned away by the bucket and the
    /// admin's device does, for the apps' tests.
    #[cfg(any(test, feature = "memory-bucket"))]
    pub fn rehearse_likely_removal(&self) {
        self.mark_likely_removed();
        self.emit(Change::Sync);
    }

    /// As a store written before versions deleted a removed device's copy.
    #[cfg(test)]
    pub(crate) fn forget_it_erases_on_removal(&self) {
        self.state()
            .store
            .delete_meta(ERASES_ON_REMOVAL_META)
            .expect("test stores accept writes");
    }
}
