//! What a removal does here: a workspace the admin removed this device from
//! is deleted as soon as the device follows the removal, and noted until the
//! person has read so; one that only looks removed can be checked again.

use std::time::Duration;

use serde::Serialize;
use shy_core::{
    sync::SyncStatus,
    views::{Change, RemovalNote},
};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::broadcast::error::RecvError;

use crate::{AppState, CommandResult, emit_workspaces_changed, failed, open_workspaces};

/// How long the window gets to let go of a removed workspace's screens, once
/// told: what they save as they close must not reach the workspace shown next.
const LETTING_GO: Duration = Duration::from_millis(300);

/// A workspace's sync status, with what a removal this device followed means
/// for its copy.
#[derive(Serialize)]
pub(crate) struct WorkspaceStatus {
    #[serde(flatten)]
    sync: SyncStatus,
    /// The removal left the person in on their other devices.
    is_only_this_device_removed: bool,
    /// The copy here is due to be deleted.
    is_to_be_erased: bool,
}

/// How `workspace_id`'s workspace stands; `None` while it isn't open, as
/// while it closes to be deleted or to open again.
#[tauri::command]
pub(crate) fn status(
    state: State<'_, AppState>,
    workspace_id: String,
) -> CommandResult<Option<WorkspaceStatus>> {
    let Some(workspace) = state.workspaces.find(&workspace_id) else {
        return Ok(None);
    };
    Ok(Some(WorkspaceStatus {
        sync: workspace.status(),
        is_only_this_device_removed: workspace.is_only_this_device_removed().map_err(failed)?,
        is_to_be_erased: workspace.is_to_be_erased().map_err(failed)?,
    }))
}

/// Opens a workspace again: a device that looked removed stopped syncing
/// until then. Showing it is left to `select_workspace`, as the person may
/// have gone to another meanwhile.
#[tauri::command]
pub(crate) async fn reopen_workspace(
    app: AppHandle,
    state: State<'_, AppState>,
    workspace_id: String,
) -> CommandResult<()> {
    {
        let _opening = state.opening.lock().await;
        state
            .workspaces
            .close_to_reopen(&workspace_id)
            .await
            .map_err(failed)?;
    }
    open_workspaces(&app, &state).await?;
    match state.open_failures.reason(&workspace_id)? {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

/// The workspaces deleted here after a removal, for the app to say so.
#[tauri::command]
pub(crate) fn removal_notes(state: State<'_, AppState>) -> CommandResult<Vec<RemovalNote>> {
    state.workspaces.removal_notes().map_err(failed)
}

#[tauri::command]
pub(crate) fn dismiss_removal_note(state: State<'_, AppState>, workspace_id: String) -> CommandResult<()> {
    state
        .workspaces
        .dismiss_removal_note(&workspace_id)
        .map_err(failed)
}

/// What to tell the UI for one `received` change, and whether it may be this
/// device's removal; `None` once the workspace closed.
pub(crate) fn change_to_forward(received: Result<Change, RecvError>) -> Option<(Change, bool)> {
    match received {
        Ok(change) => {
            let is_removal = change == Change::Removed;
            Some((change, is_removal))
        }
        // The removal may be among the changes missed.
        Err(RecvError::Lagged(_)) => Some((Change::Sync, true)),
        Err(RecvError::Closed) => None,
    }
}

/// Deletes the workspaces the admin removed this device from, then has the
/// UI show what's left. One that can't be deleted now is at the next start.
pub(crate) async fn erase_removed(app: &AppHandle) {
    let state = app.state::<AppState>();
    let open = state.workspaces.open_workspaces();
    if !open.iter().any(|workspace| workspace.status().removed) {
        return;
    }
    drop(open);
    tokio::time::sleep(LETTING_GO).await;
    let erased = {
        // Not alongside an open, which could reopen the folder being deleted.
        let _opening = state.opening.lock().await;
        state.workspaces.erase_removed().await
    };
    if !matches!(erased, Ok(false)) {
        crate::alerts::forget_pictures(app);
    }
    match erased {
        Ok(false) => return,
        Ok(true) => {}
        Err(error) => {
            tracing::error!("couldn't delete a workspace this device was removed from: {error:#}");
            let _ = app.emit("erase-failed", format!("{error:#}"));
        }
    }
    emit_workspaces_changed(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removal_is_acted_on_even_when_the_change_was_missed() {
        assert_eq!(
            change_to_forward(Ok(Change::Removed)),
            Some((Change::Removed, true))
        );
        assert_eq!(
            change_to_forward(Err(RecvError::Lagged(3))),
            Some((Change::Sync, true))
        );
        assert_eq!(
            change_to_forward(Ok(Change::Members)),
            Some((Change::Members, false))
        );
        assert_eq!(change_to_forward(Err(RecvError::Closed)), None);
    }

    /// The UI reads one flat object (`SyncStatus` in `lib/api.ts`).
    #[test]
    fn a_status_reaches_the_ui_as_one_flat_object() {
        let status = WorkspaceStatus {
            sync: SyncStatus {
                locked: true,
                ..SyncStatus::default()
            },
            is_only_this_device_removed: false,
            is_to_be_erased: false,
        };

        let sent = serde_json::to_value(&status).unwrap();

        assert_eq!(sent["locked"], true);
        assert_eq!(sent["is_to_be_erased"], false);
        assert_eq!(sent["is_only_this_device_removed"], false);
    }
}
