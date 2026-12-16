//! A private channel whose owner is removed from the workspace passes to the
//! member its owner added earliest, the same on every device.

use super::{forged_ops::claim_op, support::*};
use crate::{
    Workspace,
    ops::{Op, SignatureKind},
    private::ops::{DeviceCut, OwnerChange, PrivateOp},
    storage::{Ending, WaitingSealed},
    transport::bucket::Bucket,
};

/// Admin, Bob, Carol and Dave, all synced. Bob owns a private channel that
/// he made with Carol and then added Dave to, so Carol was added first.
async fn bobs_channel() -> (tempfile::TempDir, Bucket, [Workspace; 4], String) {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    (root, bucket, [admin, bob, carol, dave], channel)
}

fn owner_seen_by(member: &Workspace, channel: &str) -> Option<iroh::PublicKey> {
    member.state().store.current_owner(channel).unwrap()
}

fn members_seen_by(member: &Workspace, channel: &str) -> Vec<iroh::PublicKey> {
    member
        .state()
        .store
        .private_members(channel, Ending::Left)
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn when_the_owner_is_removed_the_member_added_first_takes_over() {
    let (_root, _bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;

    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &carol, &dave]).await;

    for member in [&carol, &dave] {
        assert_eq!(owner_seen_by(member, &channel), Some(carol.me()));
        assert_eq!(members_seen_by(member, &channel), [carol.me(), dave.me()]);
    }
    carol.add_to_private_channel(&channel, &admin.my_id()).unwrap();
    sync_all(&[&admin, &carol, &dave]).await;
    assert!(
        admin
            .channels()
            .unwrap()
            .iter()
            .any(|listed| listed.id == channel)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_member_takes_over_when_the_first_in_line_is_removed_too() {
    let (_root, _bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;

    admin.remove_member(&bob.my_id()).await.unwrap();
    admin.remove_member(&carol.my_id()).await.unwrap();
    sync_all(&[&admin, &dave]).await;

    assert_eq!(owner_seen_by(&dave, &channel), Some(dave.me()));
    assert_eq!(members_seen_by(&dave, &channel), [dave.me()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_successor_who_had_left_passes_the_channel_on() {
    let (_root, _bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;
    carol.leave_private_channel(&channel).unwrap();
    // Bob is offline, so he never removes her as owners do.
    sync_all(&[&admin, &carol, &dave]).await;

    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &carol, &dave]).await;
    sync_all(&[&admin, &carol, &dave]).await;

    for member in [&carol, &dave] {
        assert_eq!(owner_seen_by(member, &channel), Some(dave.me()));
    }
    assert_eq!(members_seen_by(&dave, &channel), [dave.me()]);
    // A rebuild replays the owner logs before the leave: the leave mustn't
    // ask for another rebuild because of the claim and hand-over after it.
    for member in [&carol, &dave] {
        member.state().store.owe_view_rebuild().unwrap();
        member.finish_view_work().unwrap();
        assert_eq!(
            owner_seen_by(member, &channel),
            Some(dave.me()),
            "and after a rebuild"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_keeps_the_successor() {
    let (_root, _bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;
    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &carol, &dave]).await;
    let before = (owner_seen_by(&dave, &channel), members_seen_by(&dave, &channel));

    dave.state().store.rebuild_views(dave.apply_context()).unwrap();

    assert_eq!(
        (owner_seen_by(&dave, &channel), members_seen_by(&dave, &channel)),
        before
    );
    assert_eq!(before.0, Some(carol.me()));
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_takes_over_while_the_owner_is_still_in_the_workspace() {
    let (_root, _bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;

    sync_all(&[&admin, &bob, &carol, &dave]).await;

    assert_eq!(owner_seen_by(&carol, &channel), Some(bob.me()));
    assert!(carol.add_to_private_channel(&channel, &admin.my_id()).is_err());
}

fn newest_key(member: &Workspace, channel: &str) -> crate::storage::StoredKey {
    member
        .state()
        .store
        .channel_keys(Some(channel))
        .unwrap()
        .pop()
        .unwrap()
}

fn next_position(member: &Workspace, channel: &str) -> u64 {
    member.state().store.next_position(channel).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claim_from_someone_not_next_in_line_never_counts() {
    let (_root, _bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;
    let position = next_position(&carol, &channel);
    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &dave]).await;
    // Written after the removal, so only the order of succession stops it.
    let jumping_the_queue = Forger::new(&dave).seal_private(&newest_key(&dave, &channel), claim_op(position));

    carol.receive(jumping_the_queue).unwrap();
    sync_all(&[&admin, &carol]).await;

    assert_eq!(owner_seen_by(&carol, &channel), Some(carol.me()));
    assert!(
        carol.state().store.waiting_in(&channel).unwrap().is_empty(),
        "the claim is settled as void"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claim_planted_before_the_owner_was_removed_never_counts() {
    let (_root, _bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;
    // Carol, first in line, plants a claim and a delete of the whole channel
    // while Bob still owns it. Both are in her log when she is removed.
    let position = next_position(&carol, &channel);
    let key = newest_key(&carol, &channel);
    let mut forger = Forger::new(&carol);
    let planted = [
        forger.seal_private(&key, claim_op(position)),
        forger.seal_private(&key, PrivateOp::OwnerDelete { id: channel.clone() }),
    ];
    for envelope in &planted {
        admin.receive(envelope.clone()).unwrap();
        dave.receive(envelope.clone()).unwrap();
    }

    admin.remove_member(&carol.my_id()).await.unwrap();
    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &dave]).await;

    assert_eq!(owner_seen_by(&dave, &channel), Some(dave.me()));
    assert!(dave.channels().unwrap().iter().any(|listed| listed.id == channel));
}

/// What `member` wrote since their log stood at `before`.
fn written_since(member: &Workspace, before: u64) -> Vec<crate::ops::Envelope> {
    member
        .state()
        .store
        .envelopes_after(&member.me(), before)
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_claim_waits_until_the_removed_owner_s_last_ops_arrive() {
    let (_root, _bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;
    let before = bob.state().store.last_seq(&bob.me()).unwrap();
    bob.send_message(&channel, "last words", None).unwrap();
    // Sent live to Ada and Carol only, never to the bucket, so it counts in
    // Bob's log (he is removed after it) but Dave doesn't have it yet.
    let last_words = written_since(&bob, before);
    for envelope in &last_words {
        admin.receive(envelope.clone()).unwrap();
        carol.receive(envelope.clone()).unwrap();
    }
    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &carol]).await;
    sync_all(&[&admin, &carol, &dave]).await;
    assert_eq!(
        owner_seen_by(&dave, &channel),
        Some(bob.me()),
        "Bob's log isn't complete on Dave"
    );

    for envelope in last_words {
        dave.receive(envelope).unwrap();
    }

    assert_eq!(owner_seen_by(&dave, &channel), Some(carol.me()));
}

/// An owner op signed with Ed25519 alone can never take its position, so
/// while it waits it doesn't hold a claim back. Bob's waits on Dave matched
/// to the channel but not yet retried, as it does between a key arriving
/// and the retry that voids it.
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_owner_op_of_the_wrong_kind_doesnt_hold_a_claim_back() {
    let (_root, _bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;
    let key = newest_key(&dave, &channel);
    let position = next_position(&dave, &channel);
    let wrong_kind = Forger::new(&bob)
        .signing_as(SignatureKind::Ed25519)
        .seal_private(&key, claim_op(position));
    admin.receive(wrong_kind.clone()).unwrap();
    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &dave]).await;
    {
        let store = &dave.state().store;
        store.insert_applied(&wrong_kind, None, true).unwrap();
        let Op::Sealed { payload } = store.stored_op(&bob.me(), wrong_kind.seq).unwrap().body.op else {
            panic!("Bob's op is sealed");
        };
        store
            .put_waiting_sealed(&WaitingSealed {
                author: bob.me(),
                seq: wrong_kind.seq,
                hint: payload.hint,
                channel: Some(channel.clone()),
            })
            .unwrap();
    }
    let (epoch, epoch_key) = current_key(&admin);
    let claim = Forger::new(&carol)
        .in_epoch_with(epoch, epoch_key)
        .seal_private(&key, claim_op(position));

    dave.receive(claim).unwrap();

    assert_eq!(owner_seen_by(&dave, &channel), Some(carol.me()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_lets_the_removed_owner_s_last_change_beat_a_claim_for_its_position() {
    let (_root, _bucket, [admin, bob, carol, dave], _) = bobs_channel().await;
    // Carol made this channel and handed it to Bob, so in a rebuild her own
    // ops bring the owner log right up to Bob's last change.
    let channel = carol.create_private_channel("ops", &[bob.my_id()]).unwrap();
    carol.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    carol.hand_over_private_channel(&channel, &bob.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let bobs_last_position = next_position(&bob, &channel);
    bob.add_to_private_channel(&channel, &admin.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &carol, &dave]).await;
    let live = (owner_seen_by(&dave, &channel), members_seen_by(&dave, &channel));
    assert_eq!(live.0, Some(carol.me()));
    // Carol, first in line, also claims the position Bob's add took, under
    // the key in use then, so a rebuild can judge it right at that position.
    let key_then = carol
        .state()
        .store
        .channel_keys(Some(&channel))
        .unwrap()
        .remove(0);
    dave.receive(Forger::new(&carol).seal_private(&key_then, claim_op(bobs_last_position)))
        .unwrap();

    dave.state().store.rebuild_views(dave.apply_context()).unwrap();

    assert_eq!(
        (owner_seen_by(&dave, &channel), members_seen_by(&dave, &channel)),
        live
    );
    assert!(live.1.contains(&admin.me()), "Bob's add still counts");
}

#[tokio::test(flavor = "multi_thread")]
async fn someone_the_owner_removed_from_the_channel_cannot_take_over() {
    let (_root, _bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;
    bob.remove_from_private_channel(&channel, &carol.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let position = next_position(&dave, &channel);
    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &carol]).await;
    let claim = Forger::new(&carol).seal_private(&newest_key(&carol, &channel), claim_op(position));

    dave.receive(claim).unwrap();
    sync_all(&[&admin, &dave]).await;

    assert_eq!(owner_seen_by(&dave, &channel), Some(dave.me()));
}

/// A successor's claim starts the claiming device's ownership just before
/// the claim.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_starts_the_claiming_devices_ownership_at_the_claim() {
    let (_root, _bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;
    admin.remove_member(&bob.my_id()).await.unwrap();
    for _ in 0..3 {
        sync_all(&[&admin, &carol, &dave]).await;
    }
    assert_eq!(owner_seen_by(&dave, &channel), Some(carol.me()));
    let claim = {
        let store = &dave.state().store;
        let last = store.next_position(&channel).unwrap() - 1;
        (1..=last)
            .map(|position| store.position_origin(&channel, position).unwrap().unwrap())
            .find(|(device, _)| *device == carol.me())
            .unwrap()
            .1
    };
    let owned = |seq| dave.state().store.owned_when(&channel, &carol.me(), seq).unwrap();
    assert!(!owned(claim - 1));
    assert!(owned(claim));
}

/// A successor doesn't take over while the owner still has a device: losing
/// the first one leaves the owner in the workspace as a person.
#[tokio::test(flavor = "multi_thread")]
async fn a_successor_cannot_claim_while_the_owner_still_has_a_device() {
    let (root, bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;
    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;

    admin.remove_devices(&[bob.my_device_id()]).await.unwrap();
    for _ in 0..3 {
        sync_all(&[&admin, &carol, &dave, &phone]).await;
    }

    for member in [&carol, &dave] {
        assert_eq!(
            owner_seen_by(member, &channel),
            Some(bob.me()),
            "Bob still owns it"
        );
    }
}

/// A successor who had left passes the channel on to the next person in
/// line even when that person's first device is gone and only their phone
/// remains: a hand-over names a person, who belongs while any device does.
#[tokio::test(flavor = "multi_thread")]
async fn a_channel_passes_to_someone_whose_first_device_is_gone() {
    let (root, bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;
    let phone = link_device(&admin, &dave, &root.path().join("daves-phone"), &bucket).await;
    sync_all(&[&admin, &carol, &dave, &phone]).await;
    admin.remove_devices(&[dave.my_device_id()]).await.unwrap();
    carol.leave_private_channel(&channel).unwrap();
    sync_all(&[&admin, &carol, &phone]).await;

    admin.remove_member(&bob.my_id()).await.unwrap();
    for _ in 0..3 {
        sync_all(&[&admin, &carol, &phone]).await;
    }

    assert_eq!(owner_seen_by(&carol, &channel), Some(dave.me()));
}

/// A claim from someone ranked later waits while a claim of an earlier,
/// removed successor's for the same position is still waiting, even when
/// it is judged first: the earlier one takes the position. The same for a
/// claim in the form listing the claimer's other devices, in either retry
/// order, and after a rebuild.
#[tokio::test(flavor = "multi_thread")]
async fn an_earlier_successors_waiting_claim_holds_a_later_ones_back() {
    for has_linked_device in [false, true] {
        for is_later_tried_first in [true, false] {
            an_earlier_waiting_claim_holds_a_later_one_back(has_linked_device, is_later_tried_first).await;
        }
    }
}

async fn an_earlier_waiting_claim_holds_a_later_one_back(
    has_linked_device: bool,
    is_later_tried_first: bool,
) {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;
    // Waiting ops are tried by author.
    let [first, second] = match (carol.me().as_bytes() > dave.me().as_bytes()) == is_later_tried_first {
        true => [&carol, &dave],
        false => [&dave, &carol],
    };
    let mut siblings = Vec::new();
    if has_linked_device {
        let phone = link_device(&admin, first, &root.path().join("phone"), &bucket).await;
        sync_all(&[&admin, first, &phone]).await;
        siblings.push(DeviceCut {
            device: phone.me(),
            seq: phone.state().store.last_seq(&phone.me()).unwrap(),
        });
    }
    let channel = bob.create_private_channel("plans", &[first.my_id()]).unwrap();
    bob.add_to_private_channel(&channel, &second.my_id()).unwrap();
    bob.add_to_private_channel(&channel, &erin.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;
    let key = newest_key(&erin, &channel);
    let position = next_position(&erin, &channel);

    // Bob's last op reaches only the admin before his removal.
    let before = bob.state().store.last_seq(&bob.me()).unwrap();
    bob.send_message(&channel, "last words", None).unwrap();
    let last_words = written_since(&bob, before);
    for envelope in &last_words {
        admin.receive(envelope.clone()).unwrap();
    }
    admin.remove_member(&bob.my_id()).await.unwrap();
    let claim = |member: &Workspace, siblings: Vec<DeviceCut>| {
        let (epoch, epoch_key) = current_key(&admin);
        let op = match siblings.is_empty() {
            true => claim_op(position),
            false => PrivateOp::Owner {
                position,
                change: OwnerChange::Claim { siblings },
            },
        };
        Forger::new(member)
            .in_epoch_with(epoch, epoch_key)
            .seal_private(&key, op)
    };
    let by_first = claim(first, siblings);
    admin.receive(by_first.clone()).unwrap();
    admin.remove_member(&first.my_id()).await.unwrap();
    let by_second = claim(second, Vec::new());
    sync_all(&[&admin, &erin]).await;

    for envelope in [by_second, by_first] {
        erin.receive(envelope).unwrap();
    }
    assert_eq!(
        next_position(&erin, &channel),
        position,
        "both wait for Bob's log"
    );
    for envelope in last_words {
        erin.receive(envelope).unwrap();
    }
    erin.finish_view_work().unwrap();

    for moment in ["settled", "after a rebuild"] {
        assert_eq!(
            owner_seen_by(&erin, &channel),
            Some(first.me()),
            "with a linked device: {has_linked_device}, later tried first: {is_later_tried_first}, {moment}"
        );
        erin.state().store.owe_view_rebuild().unwrap();
        erin.finish_view_work().unwrap();
    }
}

/// The successor's device that claims is the one designated as of the
/// epoch after the last of the owner and those ranked earlier left, not
/// after the owner alone: here the successor's first device is removed
/// between the owner's removal and that of the member ranked earlier, so
/// only their phone may claim.
#[tokio::test(flavor = "multi_thread")]
async fn the_claim_comes_from_the_device_designated_once_everyone_ranked_earlier_left() {
    let (root, bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;
    let phone = link_device(&admin, &dave, &root.path().join("daves-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;

    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &dave, &phone]).await;
    admin.remove_devices(&[dave.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &phone]).await;
    admin.remove_member(&carol.my_id()).await.unwrap();
    for _ in 0..3 {
        sync_all(&[&admin, &phone]).await;
    }

    assert_eq!(claimer_seen_by(&phone, &channel), Some(phone.me()));
}

/// The same when the successor's first device goes in the very commit that
/// removes the member ranked earlier: that commit's own epoch still counts
/// that device, the next one doesn't.
#[tokio::test(flavor = "multi_thread")]
async fn the_claim_comes_from_the_device_designated_after_the_removing_commit() {
    let (root, bucket, [admin, bob, carol, dave], channel) = bobs_channel().await;
    let phone = link_device(&admin, &dave, &root.path().join("daves-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;

    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &dave, &phone]).await;
    admin
        .remove_devices(&[carol.my_device_id(), dave.my_device_id()])
        .await
        .unwrap();
    for _ in 0..3 {
        sync_all(&[&admin, &phone]).await;
    }

    assert_eq!(claimer_seen_by(&phone, &channel), Some(phone.me()));
}

/// The device whose claim took `channel`'s latest position.
fn claimer_seen_by(member: &Workspace, channel: &str) -> Option<iroh::PublicKey> {
    let store = &member.state().store;
    let latest = store.next_position(channel).unwrap() - 1;
    store
        .position_origin(channel, latest)
        .unwrap()
        .map(|(author, _)| author)
}
