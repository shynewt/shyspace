//! Asking for a sync pass now, as Try again after a failure does, and
//! whether anything will run it: the sync loop while online, or a linking
//! device's wait to be added.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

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
    /// Asks for a pass now: at once while the loop waits, or right after
    /// the pass it is running. False when no loop runs to take the ask
    /// (offline, or going online failed): no pass comes of it.
    pub fn check_now(&self) -> bool {
        if self.inner.wake_takers.load(Ordering::SeqCst) == 0 {
            return false;
        }
        self.inner.wake.notify_one();
        true
    }
}
