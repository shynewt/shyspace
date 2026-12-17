//! The fixture's push notices: Bob's phone shows one for each reason before
//! it syncs, asks for a sync on one from an author it doesn't know, and
//! confirms an alert its app showed.

use anyhow::{Result, ensure};
use iroh::SecretKey;

use super::{
    notice_registration::{current_notice_public, registered},
    notices::{mentioning, notice_of_last, sealed},
};
use crate::{
    Workspace,
    mentions::CHANNEL_LINK_MARKDOWN,
    notices::format::{Reason, Recipient, seal_notice},
    ops::new_owned_id,
    views::{MessageReceipt, NoticeOutcome},
};

pub async fn push_notices_to_the_phone(
    ada: &Workspace,
    bob: &Workspace,
    phone: &Workspace,
    general: &str,
    welcome: &str,
) -> Result<()> {
    registered(phone);
    phone.set_following(welcome, true)?;
    let direct = ada.open_dm(&[bob.my_id()])?;
    let written = [
        (direct.clone(), None, "Are you around?".to_owned(), Reason::Dm),
        (
            general.to_owned(),
            None,
            mentioning(phone, "Look at this"),
            Reason::Mention,
        ),
        (
            general.to_owned(),
            Some(welcome),
            "Glad you're here".to_owned(),
            Reason::ThreadReply,
        ),
        (
            general.to_owned(),
            None,
            format!("{CHANNEL_LINK_MARKDOWN} we ship today"),
            Reason::GroupMention,
        ),
    ];
    let mut mention = None;
    for (channel, thread_root, text, reason) in written {
        let message = ada.send_message(&channel, &text, thread_root.map(str::to_owned))?;
        let mut notice = notice_of_last(ada, &channel, &message, reason);
        notice.thread_root = thread_root.map(str::to_owned);
        let outcome = phone.receive_notice(&sealed(ada, phone, &notice))?;
        ensure!(
            matches!(outcome, NoticeOutcome::Show { .. }),
            "the phone didn't show Ada's {reason:?} notice: {outcome:?}"
        );
        if reason == Reason::Mention {
            mention = Some(MessageReceipt { channel, message });
        }
    }
    ensure_unknown_author_asks_for_a_sync(ada, phone, general)?;
    ada.sync().await;
    phone.sync().await;
    let mention = mention.expect("one of the messages above mentions Bob");
    phone.confirm_message_alerts(&[mention])
}

/// Someone who joined since the phone last synced is unknown to it, so
/// their notice asks for a sync first.
fn ensure_unknown_author_asks_for_a_sync(ada: &Workspace, phone: &Workspace, general: &str) -> Result<()> {
    let stranger = SecretKey::generate();
    let mut notice = notice_of_last(ada, general, &new_owned_id(&stranger.public()), Reason::Mention);
    notice.author = stranger.public();
    let recipient = Recipient {
        workspace_id: &phone.inner.config.workspace_id,
        device: &phone.me(),
    };
    let wire = seal_notice(&stranger, recipient, &current_notice_public(phone), &notice)?;
    let outcome = phone.receive_notice(&wire)?;
    ensure!(
        outcome == NoticeOutcome::Sync,
        "a notice from an author the phone doesn't know showed {outcome:?}"
    );
    Ok(())
}
