//! What a kept workspace holds once someone signed as a device, and once
//! newer versions wrote what this one can't read: a fork proof of each kind,
//! a place kept with its rival, proofs waiting for a newer version, and
//! changes parked or kept unread.

use anyhow::{Context, Result};

use super::support::{
    Forger, channel_id, current_key, in_a_newer_format, seal_bytes_as, sync_all, sync_all_with_one_warned,
};
use crate::{
    Workspace, crypto,
    ops::{Envelope, Op, new_owned_id},
    storage::FORK_PROOF_FORMAT,
    sync::encode_fork_proof,
    transport::bucket::Bucket,
};

/// Someone holding the phone's keys signs other versions of four of its
/// changes: two Ed25519 versions of a message, an Ed25519 version beside a
/// hybrid one, two hybrid versions, and a hybrid version numbered out of
/// turn beside an Ed25519 one, which is kept as its rival. Proofs in a
/// newer format, or holding an op in one, wait in the bucket. The phone is
/// warned for good.
pub async fn sign_as_the_phone(
    ada: &Workspace,
    bob: &Workspace,
    phone: &Workspace,
    bucket: &Bucket,
) -> Result<()> {
    let general = channel_id(phone, "general");
    phone.send_message(&general, "Sent from the phone", None)?;
    let message_at = last_seq(phone)?;
    let notes = phone.create_channel("phone-notes")?;
    let created_at = last_seq(phone)?;
    let (epoch, _) = current_key(phone);
    let number = phone.state().store.next_hybrid_number(&phone.me())?;
    phone.rename_channel(&notes, "phone-ideas")?;
    let renamed_at = last_seq(phone)?;
    phone.send_message(&general, "Also from the phone", None)?;
    let later_at = last_seq(phone)?;
    phone.send_message(&general, "Last from the phone", None)?;
    let last_at = last_seq(phone)?;
    sync_all(&[ada, bob, phone]).await;

    let other_versions = [
        at(Forger::new(phone), message_at).seal(message(phone, &general, "Another version")),
        at(Forger::new(phone), created_at).seal(message(phone, &general, "Not a channel")),
        at(Forger::new(phone).in_epoch(epoch).numbered(number), renamed_at).seal(Op::ChannelRename {
            id: notes.clone(),
            name: "phone-other".into(),
        }),
        at(Forger::new(phone).numbered(number + 2), last_at).seal(Op::ChannelRename {
            id: notes,
            name: "phone-out-of-turn".into(),
        }),
    ];
    for version in other_versions {
        ada.receive(version)?;
    }
    let newer =
        at(Forger::new(phone), later_at).seal(message(phone, &general, "A version in a newer format"));
    let proofs = [
        postcard::to_stdvec(&(FORK_PROOF_FORMAT + 1, b"a proof this version can't read"))?,
        encode_fork_proof(&stored(phone, later_at)?, &in_a_newer_format(newer))?,
    ];
    for proof in proofs {
        bucket.put_fork_proof(&phone.me(), later_at, proof).await?;
    }
    sync_all_with_one_warned(&[ada, bob], phone).await;
    Ok(())
}

/// Ada's device ran a newer version for a while and wrote a hybrid change
/// of a kind this one can't read, whose number still counts. The phone,
/// on a newer version, wrote its next change in a format this one can't
/// read, which Bob keeps parked.
pub async fn write_what_this_version_cant_read(
    ada: &Workspace,
    bob: &Workspace,
    phone: &Workspace,
) -> Result<()> {
    let (epoch, key) = current_key(ada);
    {
        let state = ada.state();
        let seq = state.store.next_seq(&ada.me())?;
        let number = state.store.next_hybrid_number(&ada.me())?;
        let new_kind = postcard::to_stdvec("a kind of change a newer version added")?;
        let unreadable =
            crypto::seal_bytes(&ada.inner.signing_keys, &key, epoch, seq, Some(number), new_kind)?;
        state.store.atomically(|store| {
            store.insert_applied(&unreadable, Some(number), false)?;
            store.place_new_op(&ada.me(), seq, Some(number))
        })?;
    }

    let (epoch, key) = current_key(phone);
    let next = phone.state().store.next_seq(&phone.me())?;
    let change = postcard::to_stdvec("a change in a newer format")?;
    let sealed = seal_bytes_as(&phone.inner.identity, &key, epoch, next, change)?;
    bob.receive(in_a_newer_format(sealed))
}

fn at(mut forger: Forger<'_>, seq: u64) -> Forger<'_> {
    forger.next_seq = seq;
    forger
}

fn message(author: &Workspace, channel: &str, text: &str) -> Op {
    Op::Message {
        id: new_owned_id(&author.me()),
        channel: channel.to_owned(),
        text: text.into(),
        reply_to: None,
    }
}

fn last_seq(author: &Workspace) -> Result<u64> {
    author.state().store.last_seq(&author.me())
}

fn stored(author: &Workspace, seq: u64) -> Result<Envelope> {
    author
        .state()
        .store
        .envelopes_between(&author.me(), seq, seq)?
        .pop()
        .context("the author's own change isn't stored")
}
