//! Which devices already use the storage keys the admin changed to, as the
//! head each writes to the bucket says.

use anyhow::Result;

use super::{Workspace, key_rotation, passes};
use crate::{
    config,
    storage::Store,
    transport::heads::key_tag,
    views::{DeviceMove, PassStage, member_id},
};

/// What the head of a device names once it uses the newest keys; `None`
/// while the admin has yet to make them.
fn newest_keys_tag(store: &Store) -> Result<Option<[u8; 8]>> {
    let settings = config::current_bucket(store)?;
    let main = passes::main_key(store)?;
    let is_moving_over = passes::stage(store)? == PassStage::MovingOver;
    if !is_moving_over && key_rotation::is_key_in_use_compromised(store)? {
        return Ok(None);
    }
    Ok(Some(match main {
        Some(main) => passes::tag_with_passes(&main.access_key_id, &settings.access_key_id),
        None => key_tag(&settings.access_key_id),
    }))
}

impl Workspace {
    /// Every device but the admin's own, and whether it uses the newest
    /// keys. Reads each one's head, so it costs a request per device.
    pub async fn storage_moves(&self) -> Result<Vec<DeviceMove>> {
        self.ensure_admin()?;
        let moves = self.read_storage_moves().await?;
        if have_all_moved(&moves) {
            self.finish_moving_to_passes_soon()?;
        }
        Ok(moves)
    }

    pub(super) async fn read_storage_moves(&self) -> Result<Vec<DeviceMove>> {
        let newest = newest_keys_tag(&self.state().store)?;
        let me = self.me();
        let mut moves = Vec::new();
        for device in self.current_members()? {
            if device == me {
                continue;
            }
            let head = self.bucket().head(&device).await?;
            moves.push(DeviceMove {
                device: member_id(&device),
                member: member_id(&self.state().store.person_of(&device)?),
                has_moved: newest.is_some() && head.map(|head| head.key) == newest,
            });
        }
        Ok(moves)
    }
}

pub(super) fn have_all_moved(moves: &[DeviceMove]) -> bool {
    moves.iter().all(|device| device.has_moved)
}
