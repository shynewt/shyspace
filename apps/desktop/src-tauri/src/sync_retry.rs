//! Try again on a lasting sync problem.

use tauri::State;

use crate::{AppState, CommandResult, current, failed};

/// Asks the shown workspace for a sync pass now; its end is a "sync" change.
#[tauri::command]
pub(crate) async fn try_syncing_again(state: State<'_, AppState>) -> CommandResult<()> {
    current(&state).await?.try_again().await.map_err(failed)
}
