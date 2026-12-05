//! The workspaces on this device that wouldn't open the last time they were
//! tried, and why, so a screen can say so and offer only what helps.

use serde::Serialize;
use shy_core::storage::StoreVersionRefusal;
use tauri::State;

use crate::{AppState, CommandResult};

/// The version of shyspace that made a store, when that is why it won't open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StoreVersion {
    Older,
    Newer,
    Different,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct OpenFailure {
    workspace_id: String,
    reason: String,
    /// `None` for a reason that can pass, such as a lock or storage out of
    /// reach: only then can trying again help.
    store_version: Option<StoreVersion>,
}

impl OpenFailure {
    fn new(workspace_id: &str, error: &anyhow::Error) -> Self {
        Self {
            workspace_id: workspace_id.to_owned(),
            reason: format!("{error:#}"),
            store_version: StoreVersionRefusal::of(error).map(|refusal| match refusal {
                StoreVersionRefusal::Older => StoreVersion::Older,
                StoreVersionRefusal::Newer => StoreVersion::Newer,
                StoreVersionRefusal::Different => StoreVersion::Different,
            }),
        }
    }
}

#[derive(Default)]
pub(crate) struct OpenFailures(std::sync::Mutex<Vec<OpenFailure>>);

impl OpenFailures {
    /// Replaces what the last opening left with `failed`: every workspace
    /// still closed was tried again.
    pub(crate) fn record(&self, failed: &[(String, anyhow::Error)]) -> CommandResult<()> {
        *self.locked()? = failed
            .iter()
            .map(|(workspace_id, error)| OpenFailure::new(workspace_id, error))
            .collect();
        Ok(())
    }

    /// Drops the failure of a workspace no longer on this device.
    pub(crate) fn forget(&self, workspace_id: &str) -> CommandResult<()> {
        self.locked()?
            .retain(|failure| failure.workspace_id != workspace_id);
        Ok(())
    }

    /// Why `workspace_id` wouldn't open, if it didn't.
    pub(crate) fn reason(&self, workspace_id: &str) -> CommandResult<Option<String>> {
        Ok(self
            .locked()?
            .iter()
            .find(|failure| failure.workspace_id == workspace_id)
            .map(|failure| failure.reason.clone()))
    }

    fn list(&self) -> CommandResult<Vec<OpenFailure>> {
        Ok(self.locked()?.clone())
    }

    fn locked(&self) -> CommandResult<std::sync::MutexGuard<'_, Vec<OpenFailure>>> {
        self.0
            .lock()
            .map_err(|_| "open failures lock poisoned".to_owned())
    }
}

#[tauri::command]
pub(crate) fn open_failures(state: State<'_, AppState>) -> CommandResult<Vec<OpenFailure>> {
    state.open_failures.list()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failure(error: anyhow::Error) -> (String, anyhow::Error) {
        ("w1".to_owned(), error)
    }

    #[test]
    fn a_store_from_another_version_says_which_while_other_reasons_can_pass() {
        let failures = OpenFailures::default();
        let older = anyhow::Error::new(StoreVersionRefusal::Older).context("opening the store");

        failures
            .record(&[
                failure(older),
                ("w2".to_owned(), anyhow::Error::new(StoreVersionRefusal::Newer)),
                (
                    "w3".to_owned(),
                    anyhow::Error::new(StoreVersionRefusal::Different),
                ),
                (
                    "w4".to_owned(),
                    anyhow::anyhow!("it's already open in another shyspace window"),
                ),
            ])
            .unwrap();

        let versions: Vec<_> = failures
            .list()
            .unwrap()
            .into_iter()
            .map(|failure| failure.store_version)
            .collect();
        assert_eq!(
            versions,
            [
                Some(StoreVersion::Older),
                Some(StoreVersion::Newer),
                Some(StoreVersion::Different),
                None
            ]
        );
        let reason = failures.reason("w1").unwrap().unwrap();
        assert!(reason.contains("older version of shyspace"), "{reason}");
    }

    #[test]
    fn opening_again_or_removing_a_workspace_clears_its_failure() {
        let failures = OpenFailures::default();
        failures
            .record(&[
                failure(anyhow::anyhow!("locked")),
                ("w2".to_owned(), anyhow::anyhow!("locked")),
            ])
            .unwrap();

        failures.forget("w2").unwrap();
        assert_eq!(failures.reason("w2").unwrap(), None);
        assert_eq!(failures.reason("w1").unwrap().as_deref(), Some("locked"));

        failures.record(&[]).unwrap();
        assert!(failures.list().unwrap().is_empty());
    }
}
