//! The alerts a phone shows: what this device saved and its app hasn't
//! confirmed, read from what's stored now and folded per conversation. A
//! message deleted, undone or read since drops out, and an edited one shows
//! its current text.

use std::collections::HashMap;

use anyhow::Result;

use super::{State, Workspace};
use crate::{
    ops::now_ms,
    storage::PendingAlertRow,
    sync::alerts::{ALERT_WINDOW_MS, AlertNames, FollowedThreads},
    views::{AlertKind, AlertReceipt, AlertSubject, MessageReceipt, OnScreen, PendingAlert, PendingAlerts},
};

const MAX_RETURNED_CONVERSATIONS: usize = 20;

/// How long before it arrived a message may have been written and still
/// sound: a phone checks every 15 minutes or more, so most messages are
/// minutes old when a check finds them. Wider than the desktop's
/// `ALERT_WINDOW_MS`, which decides whether a message alerts at all.
const LOUD_IF_WRITTEN_WITHIN_MS: i64 = 60 * 60 * 1000;

/// One conversation's alerts while they're read.
struct Folding {
    newest: Option<(AlertSubject, i64)>,
    more: u32,
    is_loud: bool,
    receipt: AlertReceipt,
}

impl Workspace {
    /// What is waiting to alert, newest conversation first. The phone shows
    /// these (never `Change::Alert`), as
    /// [`Workspace::notifications_after_sync`] returns them, and confirms
    /// them with [`Workspace::confirm_alerts`]; until then they stay, for at
    /// most 7 days. The alert for a message in `showing`, whose notification
    /// the app reports still showing, is left out and stays until the app
    /// confirms it with [`Workspace::confirm_message_alerts`]. Those the
    /// screen `on_screen` shows are confirmed as shown quietly instead.
    pub(crate) fn pending_alerts_except(
        &self,
        showing: &[&str],
        on_screen: Option<&OnScreen>,
    ) -> Result<PendingAlerts> {
        let state = self.state();
        let now = now_ms()?;
        let mut alerts = state
            .store
            .atomically(|_| self.standing_alerts(&state, showing, on_screen, now))?;
        alerts.sort_by_key(|alert| std::cmp::Reverse(alert.received_ms));
        let more_conversations = alerts.len().saturating_sub(MAX_RETURNED_CONVERSATIONS);
        alerts.truncate(MAX_RETURNED_CONVERSATIONS);
        Ok(PendingAlerts {
            alerts,
            more_conversations: u32::try_from(more_conversations)?,
        })
    }

    /// Forgets the alerts these receipts cover: the app showed them, or
    /// chose not to.
    pub fn confirm_alerts(&self, receipts: &[AlertReceipt]) -> Result<()> {
        let state = self.state();
        let now = now_ms()?;
        state.store.atomically(|store| {
            for receipt in receipts {
                store.confirm_pending_alerts(receipt, now)?;
            }
            Ok(())
        })
    }

    /// Forgets the alerts for these messages, and any saved later: the
    /// app showed each message as stored, or it was swiped away.
    pub fn confirm_message_alerts(&self, receipts: &[MessageReceipt]) -> Result<()> {
        let state = self.state();
        let now = now_ms()?;
        state
            .store
            .atomically(|store| store.confirm_message_alerts(receipts, now))
    }

    #[cfg(test)]
    pub(crate) fn pending_alerts(&self) -> Result<PendingAlerts> {
        self.pending_alerts_except(&[], None)
    }

    /// Every conversation with an alert still standing, forgetting those
    /// that no longer stand.
    fn standing_alerts(
        &self,
        state: &State,
        showing: &[&str],
        on_screen: Option<&OnScreen>,
        now: i64,
    ) -> Result<Vec<PendingAlert>> {
        let names = self.alert_names(state)?;
        let mut followed = FollowedThreads::default();
        let mut foldings: Vec<Folding> = Vec::new();
        let mut by_conversation: HashMap<(AlertKind, String), usize> = HashMap::new();
        let mut seen_on_screen = Vec::new();
        for row in state.store.pending_alert_rows(now)? {
            if self.shows_on_screen(state, &row, on_screen)? {
                seen_on_screen.push(MessageReceipt {
                    channel: row.conversation,
                    message: row.item,
                });
                continue;
            }
            let at = *by_conversation
                .entry((row.kind, row.conversation.clone()))
                .or_insert_with(|| {
                    foldings.push(Folding {
                        newest: None,
                        more: 0,
                        is_loud: false,
                        receipt: AlertReceipt {
                            kind: row.kind,
                            conversation: row.conversation.clone(),
                            through: row.id,
                            is_loud: false,
                            still_showing: Vec::new(),
                        },
                    });
                    foldings.len() - 1
                });
            let folding = &mut foldings[at];
            folding.receipt.through = folding.receipt.through.max(row.id);
            if row.kind == AlertKind::Message && showing.contains(&row.item.as_str()) {
                folding.receipt.still_showing.push(row.id);
                continue;
            }
            let Some(subject) = self.standing_subject(state, &names, &row, now, &mut followed)? else {
                state.store.forget_pending_alert(row.id)?;
                continue;
            };
            folding.is_loud |= now.saturating_sub(row.received_ms) <= ALERT_WINDOW_MS
                && row.received_ms.saturating_sub(row.written_ms) <= LOUD_IF_WRITTEN_WITHIN_MS;
            match folding.newest {
                None => folding.newest = Some((subject, row.received_ms)),
                Some(_) => folding.more += 1,
            }
        }
        state.store.confirm_message_alerts(&seen_on_screen, now)?;
        self.sound_once(state, &mut foldings, now)?;
        Ok(foldings
            .into_iter()
            .filter_map(|folding| {
                let (subject, received_ms) = folding.newest?;
                Some(PendingAlert {
                    subject,
                    more: folding.more,
                    is_loud: folding.is_loud,
                    received_ms,
                    receipt: AlertReceipt {
                        is_loud: folding.is_loud,
                        ..folding.receipt
                    },
                })
            })
            .collect())
    }

    /// Leaves the newest loud conversation the only one loud, and none if
    /// the workspace sounded lately.
    fn sound_once(&self, state: &State, foldings: &mut [Folding], now: i64) -> Result<()> {
        let sounding = if self.has_sounded_lately(state, now)? {
            None
        } else {
            foldings
                .iter()
                .enumerate()
                .filter(|(_, folding)| folding.is_loud)
                .filter_map(|(at, folding)| Some((at, folding.newest.as_ref()?.1)))
                .max_by_key(|&(_, received_ms)| received_ms)
                .map(|(at, _)| at)
        };
        for (at, folding) in foldings.iter_mut().enumerate() {
            folding.is_loud = sounding == Some(at);
        }
        Ok(())
    }

    /// Whether the screen in front shows `row`'s message: a channel's screen
    /// its top-level messages, a thread's its first message and replies.
    fn shows_on_screen(
        &self,
        state: &State,
        row: &PendingAlertRow,
        on_screen: Option<&OnScreen>,
    ) -> Result<bool> {
        let Some(on_screen) = on_screen else {
            return Ok(false);
        };
        if row.kind != AlertKind::Message || row.conversation != on_screen.channel {
            return Ok(false);
        }
        let root = state.store.thread_root(&row.item)?;
        Ok(match &on_screen.thread_root {
            Some(thread) => root.as_ref() == Some(thread),
            None => root.as_ref() == Some(&row.item),
        })
    }

    /// What `row`'s alert shows now, or `None` if it no longer stands.
    fn standing_subject(
        &self,
        state: &State,
        names: &AlertNames,
        row: &PendingAlertRow,
        now: i64,
        followed: &mut FollowedThreads,
    ) -> Result<Option<AlertSubject>> {
        match row.kind {
            AlertKind::Message => self.standing_message(state, names, row, now, followed),
            AlertKind::PageMention => self.standing_page_mention(state, names, row, now),
        }
    }

    fn standing_message(
        &self,
        state: &State,
        names: &AlertNames,
        row: &PendingAlertRow,
        now: i64,
        followed: &mut FollowedThreads,
    ) -> Result<Option<AlertSubject>> {
        let Some(message) = state.store.message(&row.item, &self.my_person())? else {
            return Ok(None);
        };
        // A thread reply is read in its thread, anything else in its channel.
        let marker = match state.store.thread_root(&message.id)? {
            Some(root) if root != message.id => root,
            _ => message.channel.clone(),
        };
        if state.store.is_read_past(&marker, &message.id)?
            || !self.wants_alert(state, &message.channel, &message.id, &message.text, now, followed)?
        {
            return Ok(None);
        }
        Ok(Some(self.message_subject(state, names, &message)?))
    }

    fn standing_page_mention(
        &self,
        state: &State,
        names: &AlertNames,
        row: &PendingAlertRow,
        now: i64,
    ) -> Result<Option<AlertSubject>> {
        let page = &row.item;
        if state.store.is_deleted(page)? || !self.status_allows_alerts(state, now)? {
            return Ok(None);
        }
        let Some((position, preview)) = state.store.unread_page_mention(page, &row.author)? else {
            return Ok(None);
        };
        let author = hex::encode(&row.author);
        Ok(Some(AlertSubject::PageMention {
            page: page.clone(),
            page_title: names.page_title(page),
            author_name: names.member_name(&author),
            author,
            preview,
            position,
        }))
    }
}
