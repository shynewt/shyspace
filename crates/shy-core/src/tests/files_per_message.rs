//! A crafted message carrying more files than any app attaches: every device
//! shows only its earliest ones in its author's log, whatever order their
//! ops arrive or open in.

use super::{
    file_attacks::forged_file,
    forged_ops::rotation_op,
    private_attacks::{forged_grant, four_members, newest_key},
    support::*,
};
use crate::{
    Workspace,
    files::MAX_FILES_PER_MESSAGE,
    ops::{Op, new_owned_id},
    private::{crypto::commitment, crypto::new_channel_key, ids::new_private_message_id, ops::PrivateOp},
    storage::StoredKey,
    transport::bucket::Bucket,
    views::Change,
};

/// A file of `author`'s, attached to `message` in `place`.
async fn attached_file(author: &Workspace, bucket: &Bucket, id: String, place: &str, message: &str) -> Op {
    let Op::File { mut file } = forged_file(author, bucket, id, place).await else {
        unreachable!()
    };
    file.message = Some(message.to_owned());
    Op::File { file }
}

fn empty_message(id: &str, channel: &str) -> Op {
    Op::Message {
        id: id.to_owned(),
        channel: channel.to_owned(),
        text: String::new(),
        reply_to: None,
    }
}

/// The ids of the files `member` shows with `message`, in order.
fn files_shown_with(member: &Workspace, channel: &str, message: &str) -> Vec<String> {
    member
        .messages(channel, None, 50)
        .unwrap()
        .into_iter()
        .find(|shown| shown.id == message)
        .unwrap()
        .files
        .into_iter()
        .map(|file| file.id)
        .collect()
}

/// A message carrying more files than any app attaches shows only the
/// earliest ones in its author's log, the same in any arrival order and
/// when replayed: in the message, the file list and the notification, and
/// the rest can't be fetched.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_shows_only_its_earliest_files_in_any_order_and_applied_twice() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let general = channel_id(&admin, "general");
    let message = new_owned_id(&bob.me());
    let mut forger = Forger::new(&bob);
    let mut ids = Vec::new();
    let mut envelopes = Vec::new();
    for _ in 0..MAX_FILES_PER_MESSAGE + 5 {
        let id = new_owned_id(&bob.me());
        envelopes.push(forger.seal(attached_file(&bob, &bucket, id.clone(), &general, &message).await));
        ids.push(id);
    }
    envelopes.push(forger.seal(empty_message(&message, &general)));
    let mut shuffled = envelopes.clone();
    shuffled.reverse();
    shuffled.rotate_left(4);
    let mut alerts = admin.subscribe();

    for envelope in &envelopes {
        carol.receive(envelope.clone()).unwrap();
    }
    for envelope in shuffled.iter().chain(shuffled.iter()) {
        admin.receive(envelope.clone()).unwrap();
    }
    sync_all(&[&admin, &carol]).await;

    let earliest = &ids[..MAX_FILES_PER_MESSAGE];
    for member in [&admin, &carol] {
        assert_eq!(files_shown_with(member, &general, &message), earliest);
        let mut listed: Vec<String> = member
            .files()
            .unwrap()
            .into_iter()
            .filter(|file| file.message.as_ref() == Some(&message))
            .map(|file| file.id)
            .collect();
        listed.sort_by_key(|id| ids.iter().position(|kept| kept == id));
        assert_eq!(listed, earliest);
        assert_eq!(member.file_bytes(&ids[0]).await.unwrap(), b"forged");
        for hidden in &ids[MAX_FILES_PER_MESSAGE..] {
            assert!(member.file_bytes(hidden).await.is_err());
        }
    }
    let mut previews = Vec::new();
    while let Ok(change) = alerts.try_recv() {
        if let Change::Alert { preview, .. } = change {
            previews.push(preview);
        }
    }
    assert_eq!(previews.len(), 1, "{previews:?}");
    assert!(
        previews[0].ends_with(&format!(" {MAX_FILES_PER_MESSAGE} files")),
        "{previews:?}"
    );
}

/// Deleting one of the files a message shows makes room for the next
/// earliest, the same in any arrival order and when replayed.
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_shown_file_shows_the_next_earliest() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let general = channel_id(&admin, "general");
    let message = new_owned_id(&bob.me());
    let mut forger = Forger::new(&bob);
    let mut ids = Vec::new();
    let mut envelopes = Vec::new();
    for _ in 0..MAX_FILES_PER_MESSAGE + 2 {
        let id = new_owned_id(&bob.me());
        envelopes.push(forger.seal(attached_file(&bob, &bucket, id.clone(), &general, &message).await));
        ids.push(id);
    }
    envelopes.push(forger.seal(empty_message(&message, &general)));
    envelopes.push(forger.seal(Op::Delete { id: ids[3].clone() }));
    let mut shuffled = envelopes.clone();
    shuffled.reverse();

    for envelope in &envelopes {
        carol.receive(envelope.clone()).unwrap();
    }
    for envelope in shuffled.iter().chain(shuffled.iter()) {
        admin.receive(envelope.clone()).unwrap();
    }
    sync_all(&[&admin, &carol]).await;

    let mut expected = ids[..=MAX_FILES_PER_MESSAGE].to_vec();
    expected.remove(3);
    for member in [&admin, &carol] {
        assert_eq!(files_shown_with(member, &general, &message), expected);
        let next = &ids[MAX_FILES_PER_MESSAGE];
        assert_eq!(member.file_bytes(next).await.unwrap(), b"forged");
    }
}

/// Files that open late, sealed with a key the channel's owner announces
/// only after the rest, still take their places among the earliest.
#[tokio::test(flavor = "multi_thread")]
async fn files_that_open_late_still_count_among_the_earliest() {
    let (_root, bucket, _admin, bob, carol, _dave) = four_members().await;
    let plans = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&bob, &carol]).await;
    let first = newest_key(&bob, &plans);
    let second = StoredKey {
        channel: plans.clone(),
        generation: 2,
        key: new_channel_key(),
    };
    let position = bob.state().store.next_position(&plans).unwrap();
    let message = new_private_message_id(&plans, &bob.me());
    let mut forger = Forger::new(&bob);
    let mut ids = Vec::new();
    let mut before_announcing = vec![forger.seal(forged_grant(&bob, &carol, &plans, 2, second.key))];
    let late = 5;
    for index in 0..MAX_FILES_PER_MESSAGE + late {
        let id = new_private_message_id(&plans, &bob.me());
        let key = if index < late { &second } else { &first };
        let file = attached_file(&bob, &bucket, id.clone(), &plans, &message).await;
        before_announcing.push(forger.seal_private(key, PrivateOp::Content(file)));
        ids.push(id);
    }
    before_announcing.push(forger.seal_private(&first, PrivateOp::Content(empty_message(&message, &plans))));
    let announcing = forger.seal_private(&first, rotation_op(position, 2, commitment(&second.key)));

    for envelope in &before_announcing {
        carol.receive(envelope.clone()).unwrap();
    }
    assert_eq!(files_shown_with(&carol, &plans, &message), ids[late..]);
    for envelope in before_announcing.iter().chain([&announcing, &announcing]) {
        carol.receive(envelope.clone()).unwrap();
    }
    assert_eq!(
        files_shown_with(&carol, &plans, &message),
        ids[..MAX_FILES_PER_MESSAGE]
    );
}
