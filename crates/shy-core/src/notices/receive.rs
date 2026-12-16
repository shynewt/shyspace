//! Judging a notice that arrived by push, before the phone syncs the
//! message it names and again after. Everything in it is its author's
//! claim: it shows only from a current member other than you, about a
//! message they own, in a conversation you both belong to and want to hear
//! from, within the rate limits.

use anyhow::{Context, Result};
use iroh::PublicKey;

use super::{
    format::{Notice, Reason},
    shown::MAX_CLAIM_SHOWN_MS,
};
use crate::{
    ops::{is_owned_by, now_ms},
    private::ids::{PrivateKind, is_message_in, is_private_id, private_kind},
    storage::{Ending, SEEN_NOTICE_LIFETIME_MS, SeenNotice},
    sync::alerts::{ALERT_WINDOW_MS, AlertNames, FollowedThreads},
    views::{AlertKind, AlertSubject, Message, NoticeOutcome, NotifyLevel, ShownNotice},
    workspace::{State, Workspace},
};

const MINUTE_MS: i64 = 60 * 1000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const MAX_SHOWN_PER_AUTHOR_MINUTE: u32 = 20;
/// One group mention per author per channel in this long.
const GROUP_MENTION_EVERY_MS: i64 = 10 * MINUTE_MS;
/// A conversation sounds at most once in this long.
const SOUND_EVERY_MS: i64 = 30 * 1000;
/// How far ahead of this device's clock a sender's may run.
const MAX_SENT_AHEAD_MS: i64 = 5 * MINUTE_MS;
/// A notice is too old before its record as shown expires, even one dated
/// as far ahead as allowed, so a replay always finds that record.
const MAX_NOTICE_AGE_MS: i64 = SEEN_NOTICE_LIFETIME_MS - MAX_SENT_AHEAD_MS;
const MAX_UNKNOWN_AUTHOR_SYNCS_PER_HOUR: usize = 10;

/// Whether a sync may still bring what isn't known here.
#[derive(Clone, Copy, PartialEq)]
enum Judging {
    BeforeSync,
    /// The sync ran or couldn't: a conversation still not known here shows
    /// who wrote.
    AfterSyncAttempt,
}

/// Whether this member wants the notice.
enum Wanted {
    Yes,
    No,
    /// Not by what's known here; the thread may be behind.
    AfterSync,
}

impl Workspace {
    /// Judges a notice that arrived by push. `Sync` asks the app to sync
    /// and show the saved alerts that brings.
    pub fn receive_notice(&self, wire: &[u8]) -> Result<NoticeOutcome> {
        self.receive_notice_at(wire, now_ms()?)
    }

    /// Whether a notice or a saved alert in `channel` sounded in the last
    /// 30 seconds, so whatever comes next there stays quiet.
    pub(crate) fn has_conversation_sounded_lately(
        &self,
        state: &State,
        channel: &str,
        now: i64,
    ) -> Result<bool> {
        let since = now.saturating_sub(SOUND_EVERY_MS);
        Ok(state.store.has_sounded_between(channel, since, now)?
            || state.store.has_alert_sounded_between(channel, since, now)?)
    }

    pub(crate) fn receive_notice_at(&self, wire: &[u8], now: i64) -> Result<NoticeOutcome> {
        self.judge_notice(wire, Judging::BeforeSync, now)
    }

    /// As [`Workspace::receive_notice`], once the sync it asked for ran or
    /// couldn't, before the saved alerts are confirmed. A notice whose
    /// message the sync brought is dropped if a saved alert shows it, and
    /// otherwise shows the stored message. One in a conversation still not
    /// known here shows who wrote it, without text.
    pub(crate) fn receive_notice_after_sync(&self, wire: &[u8]) -> Result<NoticeOutcome> {
        self.judge_notice(wire, Judging::AfterSyncAttempt, now_ms()?)
    }

    fn judge_notice(&self, wire: &[u8], judging: Judging, now: i64) -> Result<NoticeOutcome> {
        let Ok(notice) = self.try_open_notice_at(wire, now)? else {
            return Ok(NoticeOutcome::Drop);
        };
        let current = self.current_members()?;
        let state = self.state();
        state
            .store
            .atomically(|_| self.judge_opened_notice(&state, &current, &notice, judging, now))
    }

    fn judge_opened_notice(
        &self,
        state: &State,
        current: &[PublicKey],
        notice: &Notice,
        judging: Judging,
        now: i64,
    ) -> Result<NoticeOutcome> {
        let author = &notice.author;
        if !current.contains(author) || state.store.was_removed(author)? {
            return match judging {
                Judging::BeforeSync => self.sync_for_unknown_author(state, author, now),
                Judging::AfterSyncAttempt => Ok(NoticeOutcome::Drop),
            };
        }
        let is_too_old = notice.sent_ms < now.saturating_sub(MAX_NOTICE_AGE_MS);
        let is_too_far_ahead = notice.sent_ms > now.saturating_add(MAX_SENT_AHEAD_MS);
        // Sealed content waiting for its key isn't stored, and no saved
        // alert can show it yet.
        let is_brought = state.store.is_applied(author, notice.seq)?
            && !state.store.is_waiting_sealed(author, notice.seq)?;
        if state.store.person_of(author)? == self.my_person()
            || is_too_old
            || is_too_far_ahead
            || state.store.has_seen_notice(author, notice.seq)?
            || !has_ids_of_its_place(notice)
            || !self.is_root_in_place(state, notice)?
            || state.store.is_deleted(&notice.message)?
            || state.store.is_deleted(&notice.channel)?
            || !is_within_rate(state, notice, now)?
        {
            return Ok(NoticeOutcome::Drop);
        }
        if is_brought {
            return self.show_brought(state, notice, judging, now);
        }
        let is_shared = self.is_place_shared_with(state, notice)?;
        if is_shared == Some(false) {
            return Ok(NoticeOutcome::Drop);
        }
        if is_shared.is_none() && judging == Judging::BeforeSync {
            return Ok(NoticeOutcome::Sync);
        }
        let content = match is_shared {
            Some(_) => Content::Claimed,
            None => Content::Hidden,
        };
        match self.wants_notice(state, notice, now)? {
            Wanted::Yes => self.show_notice(state, notice, now, content),
            Wanted::AfterSync if judging == Judging::BeforeSync => Ok(NoticeOutcome::Sync),
            Wanted::AfterSync | Wanted::No => Ok(NoticeOutcome::Drop),
        }
    }

    /// An author unknown here may be one a sync would tell us about, so a
    /// few syncs are allowed for all such notices together; a removed one
    /// never shows.
    fn sync_for_unknown_author(&self, state: &State, author: &PublicKey, now: i64) -> Result<NoticeOutcome> {
        if state.store.was_removed(author)? {
            return Ok(NoticeOutcome::Drop);
        }
        let mut syncs = state.store.unknown_author_notice_syncs()?;
        syncs.retain(|&time| time > now.saturating_sub(HOUR_MS) && time <= now);
        let is_allowed = syncs.len() < MAX_UNKNOWN_AUTHOR_SYNCS_PER_HOUR
            && syncs
                .last()
                .is_none_or(|&last| last <= now.saturating_sub(MINUTE_MS));
        if !is_allowed {
            return Ok(NoticeOutcome::Drop);
        }
        syncs.push(now);
        state.store.set_unknown_author_notice_syncs(&syncs)?;
        Ok(NoticeOutcome::Sync)
    }

    /// A thread root named is in the notice's conversation, as far as
    /// what's known here says.
    fn is_root_in_place(&self, state: &State, notice: &Notice) -> Result<bool> {
        let Some(root) = &notice.thread_root else {
            return Ok(true);
        };
        if *root == notice.message || is_private_id(root) != is_private_id(&notice.channel) {
            return Ok(false);
        }
        if is_private_id(&notice.channel) && !is_message_in(root, &notice.channel) {
            return Ok(false);
        }
        let stored = state.store.message(root, &self.my_person())?;
        Ok(stored.is_none_or(|message| message.channel == notice.channel))
    }

    /// Whether this member and the author are both in the notice's
    /// conversation; `None` when it isn't known here.
    fn is_place_shared_with(&self, state: &State, notice: &Notice) -> Result<Option<bool>> {
        let me = self.my_person();
        let author = state.store.person_of(&notice.author)?;
        let people = match private_kind(&notice.channel) {
            None => {
                let is_known = state
                    .store
                    .channels()?
                    .iter()
                    .any(|channel| channel.id == notice.channel);
                return Ok(is_known.then_some(true));
            }
            Some(PrivateKind::Dm) => state.store.dm_members(&notice.channel)?,
            Some(PrivateKind::Channel) => state.store.private_members(&notice.channel, Ending::Left)?,
        };
        if people.is_empty() {
            return Ok(None);
        }
        Ok(Some(people.contains(&me) && people.contains(&author)))
    }

    fn wants_notice(&self, state: &State, notice: &Notice, now: i64) -> Result<Wanted> {
        let is_dm = private_kind(&notice.channel) == Some(PrivateKind::Dm);
        if notice.reason == Reason::Dm && !is_dm {
            return Ok(Wanted::No);
        }
        match self.alert_level(state, &notice.channel, now)? {
            NotifyLevel::All => Ok(Wanted::Yes),
            NotifyLevel::Nothing => Ok(Wanted::No),
            NotifyLevel::Mentions => match notice.reason {
                Reason::Mention | Reason::GroupMention => Ok(Wanted::Yes),
                Reason::Dm => Ok(Wanted::No),
                Reason::ThreadReply => self.wants_thread_reply(state, notice),
            },
        }
    }

    fn wants_thread_reply(&self, state: &State, notice: &Notice) -> Result<Wanted> {
        let Some(root) = &notice.thread_root else {
            return Ok(Wanted::No);
        };
        Ok(match state.store.following_choice(root)? {
            Some(true) => Wanted::Yes,
            Some(false) => Wanted::No,
            None if self.follows_thread(state, root)? => Wanted::Yes,
            None => Wanted::AfterSync,
        })
    }

    /// A message already stored shows from its notice as stored, if wanted,
    /// and never once its saved alert showed. Before a sync, it shows even
    /// if its saved alert still waits (the app's own sync brought it), so it
    /// shows at once; after one, that saved alert shows it instead. One
    /// that never earned a saved alert (too old on a device's first sync)
    /// shows either way.
    fn show_brought(
        &self,
        state: &State,
        notice: &Notice,
        judging: Judging,
        now: i64,
    ) -> Result<NoticeOutcome> {
        let is_alert_waiting = state.store.has_message_alert(&notice.message)?;
        if state.store.was_alert_shown(AlertKind::Message, &notice.message)?
            || (is_alert_waiting && judging == Judging::AfterSyncAttempt)
            || !state
                .store
                .is_message_at(&notice.message, &notice.author, notice.seq, &notice.channel)?
        {
            return Ok(NoticeOutcome::Drop);
        }
        let stored = state
            .store
            .message(&notice.message, &self.my_person())?
            .context("a message stored at its place can be read")?;
        let followed = &mut FollowedThreads::default();
        if !self.wants_alert(state, &stored.channel, &stored.id, &stored.text, now, followed)? {
            return Ok(NoticeOutcome::Drop);
        }
        self.show_notice(state, notice, now, Content::Stored(&stored))
    }

    fn show_notice(
        &self,
        state: &State,
        notice: &Notice,
        now: i64,
        content: Content<'_>,
    ) -> Result<NoticeOutcome> {
        let sent_ms = notice.sent_ms.min(now);
        let should_sound = now.saturating_sub(sent_ms) <= ALERT_WINDOW_MS
            && !self.has_conversation_sounded_lately(state, &notice.channel, now)?;
        state.store.note_seen_notice(SeenNotice {
            author: &notice.author,
            seq: notice.seq,
            message: &notice.message,
            channel: &notice.channel,
            reason: notice.reason,
            is_sounded: should_sound,
            shown_ms: now,
        })?;
        let names = self.alert_names(state)?;
        let (subject, more) = match content {
            Content::Stored(message) => (self.message_subject(state, &names, message)?, 0),
            Content::Claimed => (
                claimed_subject(state, &names, notice, &notice.preview)?,
                notice.more,
            ),
            Content::Hidden => (claimed_subject(state, &names, notice, "")?, notice.more),
        };
        Ok(NoticeOutcome::Show {
            notice: ShownNotice {
                subject,
                more,
                should_sound,
                sent_ms,
                is_place_unknown: matches!(content, Content::Hidden),
                remove_after_ms: MAX_CLAIM_SHOWN_MS,
            },
        })
    }
}

/// What a shown notice shows of its message.
#[derive(Clone, Copy)]
enum Content<'a> {
    /// The author's preview.
    Claimed,
    /// Who wrote, not what: the conversation isn't known here.
    Hidden,
    Stored(&'a Message),
}

/// What `notice` says of its message, with `preview`.
fn claimed_subject(
    state: &State,
    names: &AlertNames,
    notice: &Notice,
    preview: &str,
) -> Result<AlertSubject> {
    let author = hex::encode(state.store.person_of(&notice.author)?.as_bytes());
    Ok(AlertSubject::Message {
        channel: notice.channel.clone(),
        channel_name: names.channel_name(&notice.channel),
        message: notice.message.clone(),
        author_name: names.member_name(&author),
        author,
        preview: preview.to_owned(),
    })
}

/// Within an author device's 20 shown a minute, and one group mention per
/// channel in 10 minutes.
fn is_within_rate(state: &State, notice: &Notice, now: i64) -> Result<bool> {
    let shown_this_minute =
        state
            .store
            .notices_shown_between(&notice.author, now.saturating_sub(MINUTE_MS), now)?;
    let is_repeated_group_mention = notice.reason == Reason::GroupMention
        && state.store.has_shown_group_mention_between(
            &notice.author,
            &notice.channel,
            now.saturating_sub(GROUP_MENTION_EVERY_MS),
            now,
        )?;
    Ok(shown_this_minute < MAX_SHOWN_PER_AUTHOR_MINUTE && !is_repeated_group_mention)
}

/// The message is the author's own and belongs to the notice's channel.
fn has_ids_of_its_place(notice: &Notice) -> bool {
    let is_in_channel = match is_private_id(&notice.channel) {
        true => is_message_in(&notice.message, &notice.channel),
        false => !is_private_id(&notice.message),
    };
    is_in_channel && is_owned_by(&notice.message, &notice.author)
}
