//! Asking for a sync pass now, as Try again after a failure does, and
//! whether anything will run it: the sync loop while online, or a linking
//! device's wait to be added.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use anyhow::{Context, Result, ensure};

use crate::workspace::Workspace;

/// Counts a loop among those that run a pass when woken, while it lives.
pub(crate) struct TakingWakes(Arc<AtomicUsize>);

impl TakingWakes {
    pub(crate) fn new(workspace: &Workspace) -> Self {
        let takers = workspace.inner.wake_takers.clone();
        takers.fetch_add(1, Ordering::SeqCst);
        Self(takers)
    }
}

impl Drop for TakingWakes {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Workspace {
    /// Asks for a pass now, as Try again after a failure does, going online
    /// first when nothing runs passes because that failed before. Its end
    /// is a `Change::Sync`; an error says why none will come.
    pub async fn try_again(&self) -> Result<()> {
        if self.check_now() {
            return Ok(());
        }
        // The loop this starts runs a pass at once.
        self.go_online().await.context("couldn't go online")?;
        ensure!(
            self.wakes_are_taken(),
            "shyspace stopped syncing this workspace. Close shyspace and open it again."
        );
        Ok(())
    }

    /// Asks for a pass now: at once while the loop waits, or right after
    /// the pass it is running. False when no loop runs to take the ask
    /// (offline, or going online failed): no pass comes of it.
    pub(crate) fn check_now(&self) -> bool {
        if !self.wakes_are_taken() {
            return false;
        }
        self.inner.wake.notify_one();
        true
    }

    fn wakes_are_taken(&self) -> bool {
        self.inner.wake_takers.load(Ordering::SeqCst) > 0
    }
}
