//! The admin's view of another member's devices, and removing one of them
//! at once, as when a member's laptop is stolen: even their first device.

use anyhow::{Result, ensure};
use iroh::PublicKey;

use crate::{
    Workspace,
    views::{DeviceInfo, parse_member_id},
};

const OWN_DEVICES: &str = "Those are your own devices: remove them from your own device list.";
const KEEP_ONE: &str = "To remove their last device, remove them from the workspace.";

impl Workspace {
    /// The devices of the member `member_id` names that are in the
    /// workspace, their first device first, with which the admin may remove.
    pub fn member_devices(&self, member_id: &str) -> Result<Vec<DeviceInfo>> {
        self.ensure_admin()?;
        let person = self.state().store.person_of(&parse_member_id(member_id)?)?;
        ensure!(person != self.my_person(), OWN_DEVICES);
        let in_workspace = self.devices_in_workspace(&person)?;
        ensure!(!in_workspace.is_empty(), "not a member");
        let mut devices = Vec::new();
        for device in &in_workspace {
            let linked = self.linked_among(device, &in_workspace)?;
            let mut info = self.device_info(*device, person, &linked)?;
            let is_last = in_workspace.len() == 1;
            info.may_remove = !is_last;
            info.why_not_removable = is_last.then(|| KEEP_ONE.to_owned());
            devices.push((*device, info));
        }
        self.add_presence(&mut devices)?;
        Ok(devices.into_iter().map(|(_, info)| info).collect())
    }

    /// Removes one of a member's devices in a commit of its own.
    pub async fn remove_member_device(&self, id: &str) -> Result<()> {
        let device = parse_member_id(id)?;
        // The app's own removals, acted on from requests, wait meanwhile, so
        // the two can't leave a member with no device between them.
        let _one_at_a_time = self.inner.device_actions_lock.lock().await;
        let in_workspace = self.member_devices_with(&device)?;
        self.remove_member_devices(vec![device], &in_workspace).await
    }

    /// Removes one of a member's devices together with the devices it
    /// linked, and those they linked in turn.
    pub async fn remove_member_device_and_its_links(&self, id: &str) -> Result<()> {
        let device = parse_member_id(id)?;
        let _one_at_a_time = self.inner.device_actions_lock.lock().await;
        let in_workspace = self.member_devices_with(&device)?;
        let mut devices = vec![device];
        devices.extend(self.linked_among(&device, &in_workspace)?);
        self.remove_member_devices(devices, &in_workspace).await
    }

    /// The devices in the workspace of the member `device` belongs to,
    /// checking that the admin may manage them here.
    fn member_devices_with(&self, device: &PublicKey) -> Result<Vec<PublicKey>> {
        self.ensure_admin()?;
        let person = self.state().store.person_of(device)?;
        ensure!(person != self.my_person(), OWN_DEVICES);
        let in_workspace = self.devices_in_workspace(&person)?;
        ensure!(in_workspace.contains(device), "not a member");
        Ok(in_workspace)
    }

    async fn remove_member_devices(&self, devices: Vec<PublicKey>, in_workspace: &[PublicKey]) -> Result<()> {
        ensure!(
            in_workspace.iter().any(|device| !devices.contains(device)),
            KEEP_ONE
        );
        let ids: Vec<String> = devices.iter().map(crate::views::member_id).collect();
        self.remove_devices(&ids).await
    }

    /// `person`'s devices that are in the workspace now, their first first.
    pub(crate) fn devices_in_workspace(&self, person: &PublicKey) -> Result<Vec<PublicKey>> {
        let state = self.state();
        let mut members = Vec::new();
        for device in state.store.devices_of(person)? {
            if state.mls.is_member(&device)? {
                members.push(device);
            }
        }
        Ok(members)
    }
}
