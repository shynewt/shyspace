//! Whether this device's copy of the workspace goes once the admin removes
//! the device, and the lock while it only looks removed.
//!
//! A copy is deleted on one proof only: the admin's signed commit removing
//! this device, followed by the device itself. Being refused by the bucket
//! and the admin's device is a guess, so it hides the workspace and deletes
//! nothing; a pass that works again lifts it.

use std::{io::ErrorKind, path::PathBuf};

use anyhow::{Context, Result, ensure};

use super::{
    DataDir, Workspace,
    files::{FILE_CACHE, PICTURE_CACHE},
    lifecycle::remove_if_there,
};
use crate::{config::CONFIG_FILE, storage::Store, views::Change};

/// Set on a device that is in: once removed, its copy is deleted. A device
/// removed before versions did this was told it keeps what it had, and does.
const ERASES_ON_REMOVAL_META: &str = "erases_on_removal";
/// Set while this device looks removed but has no proof.
const LOCKED_META: &str = "locked_as_likely_removed";
/// In a folder while its workspace is being deleted, and the last to go.
const DELETING_FILE: &str = "shyspace.deleting";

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

/// Deletes a cache off the async threads: it may be large.
async fn delete_cache(folder: PathBuf) -> Result<()> {
    let deleted = tokio::task::spawn_blocking({
        let folder = folder.clone();
        move || std::fs::remove_dir_all(folder)
    })
    .await?;
    match deleted {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(error).with_context(|| format!("deleting {}", folder.display()))
        }
        _ => Ok(()),
    }
}

impl DataDir {
    /// Deletes this workspace's copy: its files, the device key they were
    /// locked with, then the folder, unless someone keeps other files there.
    /// Close the workspace first; one still held after a while is deleted
    /// anyway, as far as the system lets files in use go. One cut short
    /// leaves a note in the folder: nothing opens or starts a workspace
    /// there until `finish_deleting`.
    pub async fn delete(&self) -> Result<()> {
        if !self.path.try_exists()? {
            return self.keys.forget(&self.path).await;
        }
        let lock = self.lock_once_closed().await.inspect_err(|error| {
            tracing::warn!("deleting a workspace's copy that is still in use: {error:#}");
        });
        let deleted = self.delete_files().await;
        drop(lock);
        deleted
    }

    async fn delete_files(&self) -> Result<()> {
        let note = self.path.join(DELETING_FILE);
        std::fs::write(&note, b"").with_context(|| format!("writing {}", note.display()))?;
        // Before the rest: a folder with a `workspace.json` is in use.
        remove_if_there(&self.path.join(CONFIG_FILE))?;
        // The messages and the key go even if a cache can't.
        let mut caches = Ok(());
        for cache in [FILE_CACHE, PICTURE_CACHE] {
            caches = caches.and(delete_cache(self.path.join(cache)).await);
        }
        self.forget_unfinished().await?;
        caches?;
        remove_if_there(&note)?;
        self.remove_if_empty();
        Ok(())
    }

    /// Finishes a `delete` that was cut short. Returns whether there was one.
    pub async fn finish_deleting(&self) -> Result<bool> {
        if !self.is_half_deleted()? {
            return Ok(false);
        }
        let _lock = self.lock_once_closed().await?;
        // Whoever held it may have finished, and made a workspace here since.
        if !self.is_half_deleted()? {
            return Ok(false);
        }
        self.delete_files().await?;
        Ok(true)
    }

    /// A key made in such a folder would be forgotten with the last one.
    pub(super) fn ensure_not_half_deleted(&self) -> Result<()> {
        ensure!(
            !self.is_half_deleted()?,
            "the last workspace in {} is still being deleted; restart shyspace, or run `shy` there, to finish",
            self.path.display()
        );
        Ok(())
    }

    fn is_half_deleted(&self) -> Result<bool> {
        let note = self.path.join(DELETING_FILE);
        let is_noted = note
            .try_exists()
            .with_context(|| format!("checking {}", note.display()))?;
        Ok(is_noted && !self.is_marked()?)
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
