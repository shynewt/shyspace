//! Going online after opening without network. A phone opens its
//! workspaces that way for a push or a background check, which has only
//! seconds and shouldn't tell anyone the phone is around, and brings them
//! online once its screens show.

use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::sync::mpsc;

use super::{
    Workspace, WorkspaceMode,
    lifecycle::{INCOMING_QUEUE, gossip_topic},
};
use crate::transport::gossip::Net;

impl Workspace {
    /// Starts what opening online would have: gossip with the other members,
    /// and the background syncing, uploads and heartbeats. Does nothing once
    /// online, or for a workspace that may talk to nobody: a device still
    /// linking, a removed one, or one closing.
    pub async fn go_online(&self) -> Result<()> {
        let _turn = self.inner.going_online.lock().await;
        if self.net().is_some() || !self.may_go_online() {
            return Ok(());
        }
        let (incoming_sender, incoming) = mpsc::channel(INCOMING_QUEUE);
        let net = Net::start(
            self.inner.identity.clone(),
            gossip_topic(self.workspace_id()),
            incoming_sender,
            self.inner.protocols.as_ref(),
            &self.current_members()?,
        )
        .await
        .context("starting the network")?;
        #[cfg(test)]
        self.pause_going_online();
        *self.net_lock() = Some(Arc::new(net));
        self.spawn_background(incoming);
        // Closed or removed while the network started. Stopping again
        // reaches the loops that started after the first stop.
        if *self.inner.stopped.borrow() {
            self.stop_background();
        }
        if !self.may_go_online() {
            self.close_net();
            return Ok(());
        }
        // Someone removed while the network started gets no connection.
        self.refresh_gossip_members()
    }

    /// Whether its network is up, so it talks with the other members'
    /// devices.
    pub fn is_online(&self) -> bool {
        self.net().is_some()
    }

    fn may_go_online(&self) -> bool {
        self.inner.mode == WorkspaceMode::Member
            && !self.status().has_stopped()
            && !*self.inner.stopped.borrow()
    }

    #[cfg(test)]
    fn pause_going_online(&self) {
        let pause = self.inner.online_pause.lock().expect("online pause lock").take();
        if let Some((paused, resume)) = pause {
            let _ = paused.send(());
            let _ = resume.recv();
        }
    }
}
