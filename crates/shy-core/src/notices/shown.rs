//! Checking what a phone shows against what a sync brought. A notice was
//! its author's claim, so once a sync could have brought its message it
//! gives way to the stored message or goes: words that aren't in the log
//! under someone's name stay at most until a sync that caught up. A page
//! mention follows its line until the page is read or deleted.

use anyhow::{Context, Result};

use super::format::Reason;
use crate::{
    mentions::mentions,
    ops::now_ms,
    storage::SeenNoticeClaim,
    sync::alerts::{AlertNames, FollowedThreads},
    views::{AlertSubject, Message, Shown, ShownCheck, ShownFrom},
    workspace::{State, Workspace},
};

const MINUTE_MS: i64 = 60 * 1000;
/// How long a notice may show its author's claim when no sync could check
/// it.
pub(crate) const MAX_CLAIM_SHOWN_MS: i64 = 24 * 60 * MINUTE_MS;
/// How far this device's clock may go back past when a notice showed
/// before that notice goes: a sync started since can't be told by time.
const CLOCK_BACK_SLACK_MS: i64 = MINUTE_MS;

/// What checking one batch reads once.
struct Batch<'a> {
    state: &'a State,
    names: AlertNames,
    followed: FollowedThreads,
    caught_up_pass_started_ms: Option<i64>,
    now: i64,
}

impl Workspace {
    /// For each message whose notification still shows, after a sync: show
    /// the stored message instead, remove it, or check again after the next
    /// sync. In the order given.
    pub(crate) fn check_shown(&self, shown: &[Shown]) -> Result<Vec<ShownCheck>> {
        self.check_shown_at(shown, now_ms()?)
    }

    pub(crate) fn check_shown_at(&self, shown: &[Shown], now: i64) -> Result<Vec<ShownCheck>> {
        let state = self.state();
        let mut batch = Batch {
            state: &state,
            names: self.alert_names(&state)?,
            followed: FollowedThreads::default(),
            caught_up_pass_started_ms: self.caught_up_pass_started_ms(),
            now,
        };
        shown
            .iter()
            .map(|shown| match shown {
                Shown::Message { message, from } => self.check_shown_message(&mut batch, message, *from),
                Shown::PageMention { page, author } => check_shown_page_mention(&batch, page, author),
            })
            .collect()
    }

    fn check_shown_message(&self, batch: &mut Batch, message: &str, from: ShownFrom) -> Result<ShownCheck> {
        let claim = match from {
            ShownFrom::Notice => batch.state.store.seen_notice_of(message)?,
            ShownFrom::SavedAlert => None,
        };
        match claim {
            Some(claim) => self.check_shown_claim(batch, message, &claim),
            None => self.check_shown_stored(batch, message),
        }
    }

    /// Once the stored message confirms the claim, it shows whatever this
    /// person did since (muting, a status, the author unlinking a device):
    /// those quiet what comes next, as for saved alerts.
    fn check_shown_claim(
        &self,
        batch: &mut Batch,
        message: &str,
        claim: &SeenNoticeClaim,
    ) -> Result<ShownCheck> {
        let store = &batch.state.store;
        if store.is_deleted(message)? || store.is_deleted(&claim.channel)? {
            return Ok(ShownCheck::Remove);
        }
        let Some(stored) = store.message(message, &self.my_person())? else {
            return check_waiting_claim(batch, claim);
        };
        if !self.is_claim_confirmed(batch.state, &stored, claim, &mut batch.followed)? {
            return Ok(ShownCheck::Remove);
        }
        Ok(ShownCheck::Update {
            subject: self.message_subject(batch.state, &batch.names, &stored)?,
        })
    }

    /// A saved alert, or a notice whose claim is no longer kept, follows its
    /// stored message until that is deleted or undone.
    fn check_shown_stored(&self, batch: &Batch, message: &str) -> Result<ShownCheck> {
        let Some(stored) = batch.state.store.message(message, &self.my_person())? else {
            return Ok(ShownCheck::Remove);
        };
        Ok(ShownCheck::Update {
            subject: self.message_subject(batch.state, &batch.names, &stored)?,
        })
    }

    fn is_claim_confirmed(
        &self,
        state: &State,
        stored: &Message,
        claim: &SeenNoticeClaim,
        followed: &mut FollowedThreads,
    ) -> Result<bool> {
        Ok(state
            .store
            .is_message_at(&stored.id, &claim.author, claim.seq, &claim.channel)?
            && self.is_reason_true(state, stored, claim.reason, followed)?)
    }

    fn is_reason_true(
        &self,
        state: &State,
        stored: &Message,
        reason: Reason,
        followed: &mut FollowedThreads,
    ) -> Result<bool> {
        Ok(match reason {
            // Checked as a DM before it showed, and the stored message is
            // in it.
            Reason::Dm => true,
            Reason::Mention | Reason::GroupMention => {
                mentions(&stored.text, &self.inner.config.workspace_id, &self.my_id())
            }
            Reason::ThreadReply => self.follows_thread_of(state, &stored.id, followed)?,
        })
    }
}

/// A page mention shows its line as it stands until the page is read or
/// deleted.
fn check_shown_page_mention(batch: &Batch, page: &str, author: &str) -> Result<ShownCheck> {
    let store = &batch.state.store;
    let author_bytes = hex::decode(author).context("a shown page mention's author")?;
    if store.is_deleted(page)? {
        return Ok(ShownCheck::Remove);
    }
    let Some((position, preview)) = store.unread_page_mention(page, &author_bytes)? else {
        return Ok(ShownCheck::Remove);
    };
    Ok(ShownCheck::Update {
        subject: AlertSubject::PageMention {
            page: page.to_owned(),
            page_title: batch.names.page_title(page),
            author_name: batch.names.member_name(author),
            author: author.to_owned(),
            preview,
            position,
        },
    })
}

/// A message not stored here yet: an honest author uploads it before
/// notifying, so a sync that caught up since it showed would have brought
/// it, unless its content waits for a key that may come later.
fn check_waiting_claim(batch: &Batch, claim: &SeenNoticeClaim) -> Result<ShownCheck> {
    let store = &batch.state.store;
    let is_expired = batch.now.saturating_sub(claim.shown_ms) > MAX_CLAIM_SHOWN_MS
        || claim.shown_ms > batch.now.saturating_add(CLOCK_BACK_SLACK_MS);
    if store.is_waiting_sealed(&claim.author, claim.seq)? {
        return Ok(match is_expired {
            true => ShownCheck::Remove,
            false => ShownCheck::NotYet,
        });
    }
    let is_reached = store.last_seq(&claim.author)? >= claim.seq;
    let has_caught_up_since = batch
        .caught_up_pass_started_ms
        .is_some_and(|started_ms| started_ms >= claim.shown_ms);
    Ok(match is_reached || has_caught_up_since || is_expired {
        true => ShownCheck::Remove,
        false => ShownCheck::NotYet,
    })
}
