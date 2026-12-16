//! The check a phone runs in the background: one light pass with a
//! deadline. Alerts are saved as their ops are applied, by any pass, so
//! what shows after it doesn't depend on which pass brought them.

use std::time::Duration;

use anyhow::Result;

use super::PassKind;
use crate::workspace::Workspace;

impl Workspace {
    /// Syncs once for at most `deadline` (waiting for another pass to end
    /// counts), and says whether it finished: false when it ran out of time
    /// or couldn't read the bucket, and the rest waits for the next one. The
    /// slow duties run when due, for at most half of it.
    /// The first check that finishes lets older messages earn alerts from
    /// then on.
    pub async fn sync_once(&self, deadline: Duration) -> Result<bool> {
        // Half the deadline at most, so duties that overrun (every commit
        // slot read afresh, a padded fork listing) never keep it from the pull.
        let duties_by = tokio::time::Instant::now() + deadline / 2;
        let pass = tokio::time::timeout(
            deadline,
            self.locked_pass(PassKind::BackgroundCheck { duties_by }),
        )
        .await;
        let is_complete = pass.is_ok_and(|outcome| outcome.has_caught_up);
        if is_complete {
            self.state().store.note_checked_in_background()?;
        }
        Ok(is_complete)
    }
}
