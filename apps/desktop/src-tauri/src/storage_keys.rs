//! The keys of the workspace's bucket, for the admin: the one everyone
//! shares or, where each device has its own access, the main key and the
//! members' key.

use shy_core::{
    BucketConfig, NewStorage, StorageKey, TwoKeys,
    views::{DeviceMove, OldKeyCheck, StoragePasses, StorageRotation},
    workspace::StorageUpdate,
};
use tauri::State;

use crate::{AppState, CommandResult, current, failed};

/// The admin's recovery kit after the keys it holds changed; none if they
/// never made one. Apart from the changes themselves: they are made even
/// when the kit can't be right now.
#[tauri::command]
pub(crate) async fn updated_recovery_kit(state: State<'_, AppState>) -> CommandResult<Option<String>> {
    let workspace = current(&state).await?;
    if !workspace.has_recovery_kit().map_err(failed)? {
        return Ok(None);
    }
    let kit = workspace.recovery_kit().await.map_err(failed)?;
    Ok(Some(kit.as_str().to_owned()))
}

/// Checks bucket settings before a workspace is created with them. With
/// `reading`, the key in `bucket` is the main one.
#[tauri::command]
pub(crate) async fn test_bucket(bucket: BucketConfig, reading: Option<StorageKey>) -> CommandResult<()> {
    let storage = NewStorage::entered(bucket, reading).map_err(failed)?;
    storage.check().await.map_err(failed)
}

#[tauri::command]
pub(crate) async fn update_storage(
    state: State<'_, AppState>,
    region: String,
    access_key_id: String,
    secret_access_key: String,
) -> CommandResult<()> {
    let update = StorageUpdate {
        region: &region,
        access_key_id: &access_key_id,
        secret_access_key: &secret_access_key,
    };
    current(&state)
        .await?
        .update_storage(update)
        .await
        .map_err(failed)
}

#[tauri::command]
pub(crate) async fn storage_rotation(state: State<'_, AppState>) -> CommandResult<Option<StorageRotation>> {
    current(&state).await?.storage_rotation().map_err(failed)
}

#[tauri::command]
pub(crate) async fn check_old_key_deleted(state: State<'_, AppState>) -> CommandResult<OldKeyCheck> {
    current(&state)
        .await?
        .check_old_key_deleted()
        .await
        .map_err(failed)
}

#[tauri::command]
pub(crate) async fn cancel_storage_rotation(state: State<'_, AppState>) -> CommandResult<()> {
    current(&state).await?.cancel_storage_rotation().map_err(failed)
}

#[tauri::command]
pub(crate) async fn storage_passes(state: State<'_, AppState>) -> CommandResult<StoragePasses> {
    current(&state).await?.storage_passes().map_err(failed)
}

/// Which devices use the newest keys.
#[tauri::command]
pub(crate) async fn storage_moves(state: State<'_, AppState>) -> CommandResult<Vec<DeviceMove>> {
    current(&state).await?.storage_moves().await.map_err(failed)
}

#[tauri::command]
pub(crate) async fn start_using_passes(
    state: State<'_, AppState>,
    main: StorageKey,
    reading: StorageKey,
) -> CommandResult<()> {
    let keys = TwoKeys { main, reading };
    current(&state)
        .await?
        .start_using_passes(&keys)
        .await
        .map_err(failed)
}

#[tauri::command]
pub(crate) async fn finish_moving_to_passes(state: State<'_, AppState>) -> CommandResult<()> {
    current(&state)
        .await?
        .finish_moving_to_passes()
        .await
        .map_err(failed)
}

#[tauri::command]
pub(crate) async fn stop_moving_to_passes(state: State<'_, AppState>) -> CommandResult<()> {
    current(&state)
        .await?
        .stop_moving_to_passes()
        .await
        .map_err(failed)
}

/// The recovery kit stays: it finds the main key in the recovery snapshot.
#[tauri::command]
pub(crate) async fn replace_main_key(state: State<'_, AppState>, key: StorageKey) -> CommandResult<()> {
    current(&state)
        .await?
        .replace_main_key(&key)
        .await
        .map_err(failed)
}
