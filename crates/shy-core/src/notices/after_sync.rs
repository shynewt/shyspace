//! What a phone does with its notifications after a sync, in one call, so
//! the order lives here: the notices that waited for the sync are judged
//! while their saved alerts are still unconfirmed, what still shows is
//! checked, and the saved alerts are read last, without those for
//! messages whose notifications still show and the check keeps.

use anyhow::Result;

use crate::{
    views::{NoticeOutcome, NotificationsAfterSync, OnScreen, Shown, ShownCheck},
    workspace::Workspace,
};

impl Workspace {
    /// After a sync, whether it ran or not: `waiting` are the notices that
    /// asked for it, `shown` what the notifications still showing stand
    /// for, as the app reports them. A saved alert counts as shown only for
    /// a message reported there whose check keeps it, never because a notice
    /// showed it once: that notification may be gone. `on_screen` is the
    /// channel or thread in front of the person, if any: as on the desktop,
    /// nothing alerts for what it shows, so those saved alerts are
    /// confirmed, quietly, rather than returned.
    pub fn notifications_after_sync(
        &self,
        waiting: &[Vec<u8>],
        shown: &[Shown],
        on_screen: Option<&OnScreen>,
    ) -> Result<NotificationsAfterSync> {
        let mut notices = Vec::new();
        for wire in waiting {
            if let NoticeOutcome::Show { notice } = self.receive_notice_after_sync(wire)? {
                notices.push(notice);
            }
        }
        let checks = self.check_shown(shown)?;
        let showing: Vec<&str> = shown
            .iter()
            .zip(&checks)
            .filter_map(|reported| match reported {
                (Shown::Message { message, .. }, ShownCheck::Update { .. }) => Some(message.as_str()),
                _ => None,
            })
            .collect();
        Ok(NotificationsAfterSync {
            notices,
            alerts: self.pending_alerts_except(&showing, on_screen)?,
            shown: checks,
        })
    }
}
