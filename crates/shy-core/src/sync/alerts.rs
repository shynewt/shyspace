//! Deciding which arriving messages alert this member: new ones from someone
//! else that the channel's level allows (mentions also covers replies in
//! threads you follow). Each earns a saved alert (`storage/pending_alerts`)
//! in the transaction that applied it, and a recent one also raises
//! `Change::Alert`. Until this device finishes a background check only
//! recent messages earn one, so catching up on history never alerts.

use std::collections::HashMap;

use anyhow::Result;

use crate::{
    markdown::{LinkNames, preview_text},
    mentions::mentions,
    ops::{MAX_MESSAGE_CHARS, Op, VerifiedOp, cut_to},
    storage::{EarnedAlert, PENDING_ALERT_LIFETIME_MS, StoredFile},
    views::{AlertKind, AlertSubject, Change, Message, NotifyLevel},
    workspace::{State, Workspace, follows_by_default},
};

pub(crate) const ALERT_WINDOW_MS: i64 = 10 * 60 * 1000;
pub(crate) const PREVIEW_CHARS: usize = 140;

/// The names alerts show, read once for a batch of them.
pub(crate) struct AlertNames {
    channels: HashMap<String, String>,
    links: LinkNames,
}

impl AlertNames {
    pub(crate) fn page_title(&self, page: &str) -> String {
        self.links.pages.get(page).cloned().unwrap_or_default()
    }

    pub(crate) fn channel_name(&self, channel: &str) -> String {
        self.channels.get(channel).cloned().unwrap_or_default()
    }

    pub(crate) fn member_name(&self, member: &str) -> String {
        self.links.members.get(member).cloned().unwrap_or_default()
    }
}

/// Whether this member follows each thread asked about, each read once.
#[derive(Default)]
pub(crate) struct FollowedThreads(HashMap<String, bool>);

impl From<AlertSubject> for Change {
    fn from(subject: AlertSubject) -> Self {
        match subject {
            AlertSubject::Message {
                channel,
                channel_name,
                message,
                author,
                author_name,
                preview,
            } => Change::Alert {
                channel,
                channel_name,
                message,
                author,
                author_name,
                preview,
            },
            AlertSubject::PageMention {
                page,
                page_title,
                author,
                author_name,
                preview,
                position,
            } => Change::PageAlert {
                page,
                page_title,
                preview,
                author,
                author_name,
                position,
            },
        }
    }
}

/// How old, by its author's clock, a message or page mention arriving now
/// may be and still earn an alert.
pub(crate) fn earning_window_ms(state: &State) -> Result<i64> {
    Ok(match state.store.has_checked_in_background()? {
        true => PENDING_ALERT_LIFETIME_MS,
        false => ALERT_WINDOW_MS,
    })
}

impl Workspace {
    /// Keeps the alert `verified` earns, if any, and returns the
    /// `Change::Alert` it raises if it's recent. Call only after it was
    /// applied, inside its transaction.
    pub(super) fn earn_alert(
        &self,
        state: &State,
        verified: &VerifiedOp,
        now: i64,
    ) -> Result<Option<Change>> {
        let Op::Message {
            id, channel, text, ..
        } = &verified.body.op
        else {
            return Ok(None);
        };
        let person = state.store.person_of(&verified.author)?;
        // The author's time can be anything: a future one counts as now.
        let written_ms = verified.body.timestamp_ms.min(now);
        let age = now.saturating_sub(written_ms);
        // Nothing from any of my own devices alerts me, and old messages
        // are dropped before the lookups below, so catching up stays cheap.
        if person == self.my_person() || age > earning_window_ms(state)? {
            return Ok(None);
        }
        // Only what was stored counts, and the scans below stay bounded.
        let text = cut_to(text, MAX_MESSAGE_CHARS);
        if !self.wants_alert(state, channel, id, text, now, &mut FollowedThreads::default())?
            || state.store.was_alert_shown(AlertKind::Message, id)?
        {
            return Ok(None);
        }
        state.store.keep_pending_alert(EarnedAlert {
            kind: AlertKind::Message,
            conversation: channel,
            item: id,
            author: person.as_bytes(),
            received_ms: now,
            written_ms,
        })?;
        #[cfg(test)]
        if self
            .inner
            .fail_after_keeping_alert
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            anyhow::bail!("a simulated failure after keeping an alert");
        }
        if age > ALERT_WINDOW_MS {
            return Ok(None);
        }
        let Some(message) = state.store.message(id, &self.my_person())? else {
            return Ok(None);
        };
        let names = self.alert_names(state)?;
        Ok(Some(self.message_subject(state, &names, &message)?.into()))
    }

    /// Whether this member wants to hear about the message `id` in
    /// `channel` saying `text`, by the channel's level and their status.
    pub(crate) fn wants_alert(
        &self,
        state: &State,
        channel: &str,
        id: &str,
        text: &str,
        now: i64,
        followed: &mut FollowedThreads,
    ) -> Result<bool> {
        Ok(match self.alert_level(state, channel, now)? {
            NotifyLevel::All => true,
            NotifyLevel::Mentions => {
                mentions(text, &self.inner.config.workspace_id, &self.my_id())
                    || self.follows_thread_of(state, id, followed)?
            }
            NotifyLevel::Nothing => false,
        })
    }

    /// How much this member wants to hear from `channel` now: its level,
    /// quieted further by their status, never made louder by it.
    pub(crate) fn alert_level(&self, state: &State, channel: &str, now: i64) -> Result<NotifyLevel> {
        let my_status = state.store.member_status(self.my_person().as_bytes(), now)?;
        let status_level = my_status.map_or(NotifyLevel::All, |status| status.alerts);
        Ok(state.store.notify_level(channel)?.stricter(status_level))
    }

    pub(crate) fn alert_names(&self, state: &State) -> Result<AlertNames> {
        let channels = state
            .store
            .channels()?
            .into_iter()
            .map(|channel| (channel.id, channel.name))
            .collect();
        let links = state
            .store
            .link_names(&self.inner.config.admin, &self.inner.config.workspace_id)?;
        Ok(AlertNames { channels, links })
    }

    /// What an alert about the stored `message` shows.
    pub(crate) fn message_subject(
        &self,
        state: &State,
        names: &AlertNames,
        message: &Message,
    ) -> Result<AlertSubject> {
        let text = preview_text(cut_to(&message.text, MAX_MESSAGE_CHARS), &names.links);
        // Files go out before their message, so they are here already.
        let files = state.store.files_of_message(&message.id, &message.channel)?;
        let preview: String = match (files.as_slice(), text.is_empty()) {
            ([], _) => text,
            ([file], true) => format!("{} {}", icon_of(&files), file.name),
            (_, true) => format!("{} {} files", icon_of(&files), files.len()),
            (_, false) => format!("{} {text}", icon_of(&files)),
        }
        .chars()
        .take(PREVIEW_CHARS)
        .collect();
        Ok(AlertSubject::Message {
            channel: message.channel.clone(),
            channel_name: names.channel_name(&message.channel),
            message: message.id.clone(),
            author: message.author.clone(),
            author_name: message.author_name.clone(),
            preview,
        })
    }

    /// Whether `message` is a reply in a thread this member follows.
    pub(crate) fn follows_thread_of(
        &self,
        state: &State,
        message: &str,
        followed: &mut FollowedThreads,
    ) -> Result<bool> {
        let Some(root) = state.store.thread_root(message)?.filter(|root| root != message) else {
            return Ok(false);
        };
        if let Some(follows) = followed.0.get(&root) {
            return Ok(*follows);
        }
        let follows = self.follows_thread(state, &root)?;
        followed.0.insert(root, follows);
        Ok(follows)
    }

    /// Counts every reply, the one alerting too: it is never this member's,
    /// and one that mentions them alerts anyway, so it can't change whether
    /// it alerts.
    pub(crate) fn follows_thread(&self, state: &State, root: &str) -> Result<bool> {
        if let Some(choice) = state.store.following_choice(root)? {
            return Ok(choice);
        }
        let thread = state.store.thread(root, &self.my_person())?;
        let Some((first, replies)) = thread.split_first() else {
            return Ok(false);
        };
        Ok(follows_by_default(
            &self.inner.config.workspace_id,
            &self.my_id(),
            (&first.author, &first.text),
            replies
                .iter()
                .map(|reply| (reply.author.as_str(), reply.text.as_str())),
        ))
    }
}

/// The icon a notification shows for a message's files, as chat apps do:
/// their kind when they share one, a paperclip otherwise. The kind comes
/// from the sender's media type, which only picks the icon.
fn icon_of(files: &[StoredFile]) -> &'static str {
    let icon = |file: &StoredFile| match file.media_type.split_once('/').map(|(kind, _)| kind) {
        Some("image") => "📷",
        Some("video") => "🎥",
        Some("audio") => "🎵",
        _ => "📎",
    };
    let mut icons = files.iter().map(icon);
    let first = icons.next().unwrap_or("📎");
    if icons.all(|other| other == first) {
        first
    } else {
        "📎"
    }
}
