//! Setting up a new workspace's storage at Cloudflare with a code the
//! person made there. The code and what was made so far stay in memory
//! until the setup is done or cancelled.

use serde::Serialize;
use shy_core::cloudflare::{CloudflareSetup, Place};
use tauri::{AppHandle, Emitter, State};

use crate::{AppState, CommandResult, Session, failed, install};

#[derive(Serialize)]
pub(crate) struct CloudflareResult {
    session: Session,
    is_code_deleted: bool,
}

/// Starts a setup, after removing what one left behind by a closed screen
/// made. That one is dropped either way, so going on never means the old one.
#[tauri::command]
pub(crate) async fn start_cloudflare_setup(
    app: AppHandle,
    state: State<'_, AppState>,
    code: String,
    place: Place,
    workspace_name: String,
    name: String,
) -> CommandResult<CloudflareResult> {
    let mut setup = state.cloudflare_setup.lock().await;
    if let Some(mut earlier) = setup.take()
        && !earlier.undo(&state.workspaces).await.map_err(failed)?
    {
        return Err(
            "Your earlier code may still be in Cloudflare. Delete “shyspace setup” there, then start again."
                .to_owned(),
        );
    }
    *setup = Some(CloudflareSetup::new(&code, place, workspace_name.trim(), name.trim()).map_err(failed)?);
    run(&app, &state, &mut setup).await
}

/// Goes on with a setup that failed, from where it stopped.
#[tauri::command]
pub(crate) async fn continue_cloudflare_setup(
    app: AppHandle,
    state: State<'_, AppState>,
) -> CommandResult<CloudflareResult> {
    let mut setup = state.cloudflare_setup.lock().await;
    run(&app, &state, &mut setup).await
}

/// Removes what a setup that failed made; whether the code is known to be gone too.
#[tauri::command]
pub(crate) async fn cancel_cloudflare_setup(state: State<'_, AppState>) -> CommandResult<bool> {
    let mut setup = state.cloudflare_setup.lock().await;
    let Some(unfinished) = setup.as_mut() else {
        return Ok(false);
    };
    let undone = unfinished.undo(&state.workspaces).await;
    // Nothing more can be removed with a code that stopped working.
    if undone.is_ok() || !unfinished.can_go_on() {
        *setup = None;
    }
    undone.map_err(failed)
}

async fn run(
    app: &AppHandle,
    state: &State<'_, AppState>,
    setup: &mut Option<CloudflareSetup>,
) -> CommandResult<CloudflareResult> {
    let Some(unfinished) = setup.as_mut() else {
        return Err("This setup is over. Cancel, and start again with a new code.".to_owned());
    };
    let done = {
        let _opening = state.opening.lock().await;
        unfinished
            .run(&state.workspaces, state.online(), |step| {
                let _ = app.emit("cloudflare-step", step);
            })
            .await
            .map_err(failed)?
    };
    *setup = None;
    Ok(CloudflareResult {
        session: install(app, &done.workspace),
        is_code_deleted: done.is_code_deleted,
    })
}
