//! A device's own places in the bucket: everything it writes when all is
//! well, and all that its write pass reaches.

use iroh::PublicKey;

use super::{forks_folder_of, links, relays, segments_folder_of};
use crate::transport::{blobs, heads, passes::Places};

/// Where `device` may write in the workspace.
pub fn places_of(workspace_id: &str, device: &PublicKey) -> Places {
    let folders = [
        segments_folder_of(device),
        forks_folder_of(device),
        links::folder_of(device),
        relays::folder_of(device),
        blobs::folder_of(device),
    ]
    .map(|folder| format!("{workspace_id}/{folder}"))
    .to_vec();
    let objects = [heads::head_path(device), super::peer_path(device)]
        .map(|object| format!("{workspace_id}/{object}"))
        .to_vec();
    Places { folders, objects }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;
    use crate::views::member_id;

    #[test]
    fn a_devices_places_are_its_own() {
        let phone = SecretKey::from_bytes(&[1; 32]).public();
        let phone_id = member_id(&phone);

        let places = places_of("ws", &phone);

        assert_eq!(
            places.folders,
            [
                format!("ws/ops/{phone_id}/"),
                format!("ws/ops/forks/by/{phone_id}/"),
                format!("ws/links/by/{phone_id}/"),
                format!("ws/relays/by/{phone_id}/"),
                format!("ws/files/{phone_id}/"),
            ]
        );
        assert_eq!(
            places.objects,
            [format!("ws/heads/{phone_id}"), format!("ws/peers/{phone_id}")]
        );
    }
}
