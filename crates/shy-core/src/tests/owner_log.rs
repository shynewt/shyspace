//! A private channel's owner log: every device settles the same owner op
//! at each position, whatever order they open in (see
//! `private/owner_chain.rs`).

use super::{
    private_attacks::{forged_grant, four_members, members_of, message, newest_key, owner},
    support::*,
};
use crate::{
    Workspace,
    ops::Envelope,
    private::{
        crypto::{commitment, new_channel_key},
        ops::{Invitee, OwnerChange, PrivateOp},
    },
    storage::StoredKey,
};

/// The device and sequence number of the op that took `position`.
pub(super) fn op_at(member: &Workspace, channel: &str, position: u64) -> (iroh::PublicKey, u64) {
    member
        .state()
        .store
        .position_origin(channel, position)
        .unwrap()
        .unwrap()
}

/// The owner op that took `position`, opened.
pub(super) fn owner_op_at(member: &Workspace, channel: &str, position: u64) -> PrivateOp {
    let index = usize::try_from(position - 1).unwrap();
    let state = member.state();
    let mut opened = state
        .store
        .opened_owner_ops(channel, member.apply_context())
        .unwrap();
    opened.swap_remove(index).1.op
}

fn op_of(envelope: &Envelope, author: &Workspace) -> (iroh::PublicKey, u64) {
    (author.me(), envelope.seq)
}

fn next_key(channel: &str, generation: u64) -> StoredKey {
    StoredKey {
        channel: channel.to_owned(),
        generation,
        key: new_channel_key(),
    }
}

pub(super) fn invitee(member: &Workspace, viewer: &Workspace) -> Invitee {
    Invitee {
        member: member.me(),
        after_seq: viewer.state().store.last_seq(&member.me()).unwrap(),
    }
}

/// Only a device's earliest owner op for a position counts. One that opens
/// late, after a later one of the same device took the position, replaces
/// it, and the views catch up with one rebuild in the next pass.
#[tokio::test(flavor = "multi_thread")]
async fn a_devices_earliest_op_for_a_position_wins_even_when_it_opens_last() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    let gus = join(&admin, &root.path().join("gus"), &bucket, "Gus", false).await;
    sync_all(&[&admin, &bob, &carol, &dave, &erin, &gus]).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let first = newest_key(&bob, &channel);
    let second = next_key(&channel, 2);

    // Bob starts generation 2, handing its key to Dave only, then writes two
    // ops for position 3: the earlier sealed with the new key.
    let mut forger = Forger::new(&bob);
    let ops = [
        forger.seal(forged_grant(&bob, &dave, &channel, 2, second.key)),
        forger.seal_private(
            &first,
            PrivateOp::Rotate {
                generation: 2,
                commitment: commitment(&second.key),
                position: 2,
            },
        ),
        forger.seal_private(
            &second,
            PrivateOp::Add {
                invitee: invitee(&erin, &bob),
                from_generation: 2,
                position: 3,
            },
        ),
        forger.seal_private(
            &first,
            PrivateOp::Add {
                invitee: invitee(&gus, &bob),
                from_generation: 2,
                position: 3,
            },
        ),
    ];
    for envelope in &ops {
        carol.receive(envelope.clone()).unwrap();
        dave.receive(envelope.clone()).unwrap();
    }
    // While Carol lacks the new key, the later op takes the position.
    assert!(members_of(&carol, &channel).contains(&gus.my_id()));

    carol
        .receive(Forger::new(&dave).seal(forged_grant(&dave, &carol, &channel, 2, second.key)))
        .unwrap();
    assert!(
        carol.state().store.has_view_rebuild_pending().unwrap(),
        "owed, not done at once"
    );
    carol.finish_view_work().unwrap();

    let members = members_of(&carol, &channel);
    assert!(members.contains(&erin.my_id()));
    assert!(!members.contains(&gus.my_id()));
    assert_eq!(members_of(&dave, &channel), members);
    assert_eq!(op_at(&carol, &channel, 3), op_of(&ops[2], &bob));
}

/// Bob's channel with Carol and Dave, its first key, and Bob's rotation
/// taking position 2, as Carol has it.
async fn a_rotated_channel() -> ([Workspace; 4], String, StoredKey, Envelope) {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let first = newest_key(&bob, &channel);
    let rotation = Forger::new(&bob).seal_private(
        &first,
        PrivateOp::Rotate {
            generation: 2,
            commitment: commitment(&new_channel_key()),
            position: 2,
        },
    );
    carol.receive(rotation.clone()).unwrap();
    carol.finish_view_work().unwrap();
    assert_eq!(op_at(&carol, &channel, 2), op_of(&rotation, &bob));
    ([admin, bob, carol, dave], channel, first, rotation)
}

/// `envelope`, given to `member` after `holder` took `position`, counts
/// for nothing and owes no rebuild.
fn assert_void_without_rebuild(
    member: &Workspace,
    channel: &str,
    position: u64,
    holder: (iroh::PublicKey, u64),
    envelope: Envelope,
) {
    member.receive(envelope).unwrap();
    assert!(
        !member.state().store.has_view_rebuild_pending().unwrap(),
        "no rebuild owed"
    );
    member.finish_view_work().unwrap();
    assert_eq!(op_at(member, channel, position), holder);
}

/// An op for a taken position from another device never replaces the op
/// there, however early in its own log it comes.
#[tokio::test(flavor = "multi_thread")]
async fn another_devices_op_for_a_taken_position_is_void() {
    let ([_admin, bob, carol, dave], channel, first, rotation) = a_rotated_channel().await;
    let by_dave = Forger::new(&dave).seal_private(
        &first,
        PrivateOp::Rotate {
            generation: 2,
            commitment: commitment(&new_channel_key()),
            position: 2,
        },
    );
    assert!(by_dave.seq < rotation.seq, "earlier in its own log");
    assert_void_without_rebuild(&carol, &channel, 2, op_of(&rotation, &bob), by_dave);
}

/// A later op of the device that took a position doesn't replace it.
#[tokio::test(flavor = "multi_thread")]
async fn a_later_op_of_the_same_device_for_a_taken_position_is_void() {
    let ([_admin, bob, carol, _dave], channel, first, rotation) = a_rotated_channel().await;
    let mut forger = Forger::new(&bob);
    forger.seal_private(&first, PrivateOp::Content(message(&bob, &channel, "skipped")));
    let later = forger.seal_private(
        &first,
        PrivateOp::Rotate {
            generation: 2,
            commitment: commitment(&new_channel_key()),
            position: 2,
        },
    );
    assert!(later.seq > rotation.seq);
    assert_void_without_rebuild(&carol, &channel, 2, op_of(&rotation, &bob), later);
}

/// An earlier op of the device that took a position, sealed with the key
/// that position announced, couldn't have counted there: it is void, and
/// it owes no rebuild, which would replay it into the same place for good.
#[tokio::test(flavor = "multi_thread")]
async fn an_earlier_op_under_a_key_its_position_announced_is_void() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let first = newest_key(&bob, &channel);
    let second = next_key(&channel, 2);
    let mut forger = Forger::new(&bob);
    let grant = forger.seal(forged_grant(&bob, &carol, &channel, 2, second.key));
    let early = forger.seal_private(
        &second,
        PrivateOp::Rotate {
            generation: 3,
            commitment: commitment(&new_channel_key()),
            position: 2,
        },
    );
    let rotation = forger.seal_private(
        &first,
        PrivateOp::Rotate {
            generation: 2,
            commitment: commitment(&second.key),
            position: 2,
        },
    );
    carol.receive(grant).unwrap();
    carol.receive(early).unwrap();
    for _ in 0..2 {
        carol.receive(rotation.clone()).unwrap();
        assert!(
            !carol.state().store.has_view_rebuild_pending().unwrap(),
            "no rebuild owed"
        );
        carol.finish_view_work().unwrap();
        assert_eq!(op_at(&carol, &channel, 2), op_of(&rotation, &bob));
        assert!(
            carol.state().store.waiting_in(&channel).unwrap().is_empty(),
            "settled as void"
        );
    }
}

/// Owner ops listing device cuts give every member the same channel
/// whatever order they open in, and when each arrives twice.
#[tokio::test(flavor = "multi_thread")]
async fn owner_ops_listing_devices_end_the_same_in_any_order_and_twice() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    let gus = join(&admin, &root.path().join("gus"), &bucket, "Gus", false).await;
    sync_all(&[&admin, &bob, &carol, &dave, &erin, &gus]).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id(), gus.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &gus]).await;
    let first = newest_key(&bob, &channel);
    let second = next_key(&channel, 2);

    // Carol and Gus get the new key before the ops sealed with it; Dave
    // only after them.
    let mut forger = Forger::new(&bob);
    let early_grants = [
        forger.seal(forged_grant(&bob, &carol, &channel, 2, second.key)),
        forger.seal(forged_grant(&bob, &gus, &channel, 2, second.key)),
    ];
    let rotate = forger.seal_private(
        &first,
        PrivateOp::Owner {
            position: 2,
            change: OwnerChange::Rotate {
                generation: 2,
                commitment: commitment(&second.key),
            },
        },
    );
    let add = forger.seal_private(
        &second,
        PrivateOp::Owner {
            position: 3,
            change: OwnerChange::Add {
                invitee: invitee(&erin, &bob),
                from_generation: 2,
                siblings: Vec::new(),
            },
        },
    );
    let hand_over = forger.seal_private(
        &second,
        PrivateOp::Owner {
            position: 4,
            change: OwnerChange::HandOver {
                to: carol.me(),
                old_siblings: Vec::new(),
                new_devices: vec![crate::private::ops::DeviceCut {
                    device: carol.me(),
                    seq: 0,
                }],
            },
        },
    );
    let late_grant = forger.seal(forged_grant(&bob, &dave, &channel, 2, second.key));
    let log: Vec<Envelope> = early_grants
        .into_iter()
        .chain([rotate, add, hand_over, late_grant])
        .collect();

    for envelope in &log {
        carol.receive(envelope.clone()).unwrap();
        dave.receive(envelope.clone()).unwrap();
    }
    for envelope in log.iter().chain(&log) {
        gus.receive(envelope.clone()).unwrap();
    }

    for member in [&carol, &dave, &gus] {
        assert_eq!(owner(member, &channel), Some(carol.my_id()));
        assert!(members_of(member, &channel).contains(&erin.my_id()));
        assert_eq!(member.state().store.latest_generation(&channel).unwrap(), 2);
        assert_eq!(member.state().store.next_position(&channel).unwrap(), 5);
    }
}

/// Settling ends whatever order the keys come in: a chain of 30 new keys,
/// each op sealed with the one before, opens all at once when its first key
/// arrives last, and a rebuild finds the same chain.
#[tokio::test(flavor = "multi_thread")]
async fn a_chain_whose_keys_arrive_backwards_settles_and_rebuilds_the_same() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let mut sealing = newest_key(&bob, &channel);
    let mut forger = Forger::new(&bob);
    let mut keys = Vec::new();
    for generation in 2..=31 {
        let key = next_key(&channel, generation);
        let rotate = forger.seal_private(
            &sealing,
            PrivateOp::Owner {
                position: generation,
                change: OwnerChange::Rotate {
                    generation,
                    commitment: commitment(&key.key),
                },
            },
        );
        carol.receive(rotate).unwrap();
        keys.push(key.clone());
        sealing = key;
    }
    assert_eq!(carol.state().store.latest_generation(&channel).unwrap(), 2);

    let mut granter = Forger::new(&dave);
    for key in keys.iter().rev() {
        carol
            .receive(granter.seal(forged_grant(&dave, &carol, &channel, key.generation, key.key)))
            .unwrap();
    }
    assert_eq!(carol.state().store.latest_generation(&channel).unwrap(), 31);

    {
        let state = carol.state();
        state
            .store
            .atomically(|store| store.rebuild_views(carol.apply_context()))
            .unwrap();
    }
    assert_eq!(carol.state().store.latest_generation(&channel).unwrap(), 31);
    assert!(carol.state().store.holds_newest_key(&channel).unwrap());
}

/// A numbered owner op at position 0 is void, from anyone, whether it
/// arrives at once or waits behind an owed rebuild.
#[tokio::test(flavor = "multi_thread")]
async fn a_numbered_owner_op_at_position_zero_is_void() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let key = newest_key(&carol, &channel);
    let rotate_at_zero = || PrivateOp::Rotate {
        generation: 2,
        commitment: commitment(&new_channel_key()),
        position: 0,
    };

    let mut forger = Forger::new(&dave);
    carol
        .receive(forger.seal_private(&key, rotate_at_zero()))
        .unwrap();
    carol.state().store.owe_view_rebuild().unwrap();
    carol
        .receive(forger.seal_private(&key, rotate_at_zero()))
        .unwrap();
    carol
        .receive(Forger::new(&bob).seal(forged_grant(&bob, &carol, &channel, 1, key.key)))
        .unwrap();
    carol.finish_view_work().unwrap();

    assert_eq!(carol.state().store.latest_generation(&channel).unwrap(), 1);
    assert!(carol.state().store.waiting_in(&channel).unwrap().is_empty());
}

/// An owner op from someone who doesn't manage the channel, waiting for a
/// key, fails nothing when the key comes: the owner's grant still lands,
/// and the member holds the newest key.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_op_from_someone_else_waiting_for_a_key_doesnt_stop_the_key() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let plans = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let first = newest_key(&carol, &plans);
    let second = next_key(&plans, 2);

    let mut owner = Forger::new(&bob);
    carol
        .receive(owner.seal_private(
            &first,
            PrivateOp::Rotate {
                generation: 2,
                commitment: commitment(&second.key),
                position: 2,
            },
        ))
        .unwrap();
    carol
        .receive(Forger::new(&dave).seal_private(
            &second,
            PrivateOp::Owner {
                position: 3,
                change: OwnerChange::Rotate {
                    generation: 3,
                    commitment: commitment(&new_channel_key()),
                },
            },
        ))
        .unwrap();

    carol
        .receive(owner.seal(forged_grant(&bob, &carol, &plans, 2, second.key)))
        .unwrap();

    assert!(carol.state().store.holds_newest_key(&plans).unwrap());
    assert_eq!(carol.state().store.latest_generation(&plans).unwrap(), 2);
    assert!(carol.state().store.waiting_in(&plans).unwrap().is_empty());
}

/// A creation naming a member twice doesn't count, and doesn't hold up what
/// its creator writes next on that device.
#[tokio::test(flavor = "multi_thread")]
async fn a_creation_naming_a_member_twice_is_void_and_holds_nothing_up() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let key = new_channel_key();
    let invitees = vec![invitee(&carol, &bob), invitee(&carol, &bob)];
    let channel =
        crate::private::ids::private_channel_id(&bob.me(), &commitment(&key), "twice", &invitees).unwrap();
    let first = StoredKey {
        channel: channel.clone(),
        generation: 1,
        key,
    };
    let mut forger = Forger::new(&bob);
    carol
        .receive(forger.seal(forged_grant(&bob, &carol, &channel, 1, key)))
        .unwrap();
    carol
        .receive(forger.seal_private(
            &first,
            PrivateOp::Create {
                name: "twice".into(),
                commitment: commitment(&key),
                members: invitees,
            },
        ))
        .unwrap();

    assert!(
        carol
            .channels()
            .unwrap()
            .iter()
            .all(|listed| listed.id != channel)
    );
    assert!(carol.state().store.waiting_in(&channel).unwrap().is_empty());
}

/// An owner op sealed in an epoch before the op at the position before it
/// doesn't count, so a backdated op can't slip in after one written after
/// someone joined.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_op_sealed_before_the_previous_ops_epoch_doesnt_count() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let old_epoch = current_key(&carol).0;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;
    assert!(current_key(&bob).0 > old_epoch);
    let key = newest_key(&dave, &channel);

    let hand_over = Forger::new(&bob).seal_private(
        &key,
        PrivateOp::Owner {
            position: 2,
            change: OwnerChange::HandOver {
                to: carol.me(),
                old_siblings: Vec::new(),
                new_devices: vec![crate::private::ops::DeviceCut {
                    device: carol.me(),
                    seq: 0,
                }],
            },
        },
    );
    let rotate_under = |forger: &mut Forger<'_>| {
        forger.seal_private(
            &key,
            PrivateOp::Owner {
                position: 3,
                change: OwnerChange::Rotate {
                    generation: 2,
                    commitment: commitment(&new_channel_key()),
                },
            },
        )
    };
    let backdated = rotate_under(&mut Forger::new(&carol).in_epoch(old_epoch));
    let mut current = Forger::new(&carol);
    current.next_seq += 1;
    let in_its_epoch = rotate_under(&mut current);

    dave.receive(hand_over).unwrap();
    dave.receive(backdated).unwrap();
    assert_eq!(dave.state().store.latest_generation(&channel).unwrap(), 1);
    dave.receive(in_its_epoch.clone()).unwrap();
    assert_eq!(op_at(&dave, &channel, 3), op_of(&in_its_epoch, &carol));
}

/// The honest case never stalls for good: the owner starts a new key, a
/// member gets it a bit later, and meanwhile what was sealed with it waits,
/// then settles.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_who_gets_a_new_key_late_waits_then_settles() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let first = newest_key(&bob, &channel);
    let second = next_key(&channel, 2);

    let mut forger = Forger::new(&bob);
    let ops = [
        forger.seal(forged_grant(&bob, &dave, &channel, 2, second.key)),
        forger.seal_private(
            &first,
            PrivateOp::Rotate {
                generation: 2,
                commitment: commitment(&second.key),
                position: 2,
            },
        ),
        forger.seal_private(
            &second,
            PrivateOp::Add {
                invitee: invitee(&erin, &bob),
                from_generation: 2,
                position: 3,
            },
        ),
    ];
    for envelope in &ops {
        carol.receive(envelope.clone()).unwrap();
    }
    assert_eq!(carol.state().store.latest_generation(&channel).unwrap(), 2);
    assert!(
        !members_of(&carol, &channel).contains(&erin.my_id()),
        "waiting for the key"
    );

    carol
        .receive(Forger::new(&dave).seal(forged_grant(&dave, &carol, &channel, 2, second.key)))
        .unwrap();

    assert!(members_of(&carol, &channel).contains(&erin.my_id()));
    assert!(!carol.state().store.has_view_rebuild_pending().unwrap());
}

/// A person with a linked device writes owner ops listing device cuts, as
/// their numbered ones no longer count; those count as usual.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_with_a_linked_device_writes_owner_ops_listing_devices() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let _phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    assert!(members_of(&carol, &channel).contains(&dave.my_id()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_numbered_owner_op_from_a_person_with_a_linked_device_doesnt_count() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let _phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let key = newest_key(&carol, &channel);

    carol
        .receive(Forger::new(&bob).seal_private(
            &key,
            PrivateOp::Add {
                invitee: invitee(&dave, &bob),
                from_generation: 1,
                position: 2,
            },
        ))
        .unwrap();

    assert!(!members_of(&carol, &channel).contains(&dave.my_id()));
}

/// An owner with a linked device deletes others' messages, as one with a
/// single device does: the delete takes no place in the owner log and
/// counts by ownership, for every member.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_with_a_linked_device_deletes_others_messages() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let bobs = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    let carols = carol.create_private_channel("notes", &[dave.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.send_message(&bobs, "in Bob's channel", None).unwrap();
    dave.send_message(&carols, "in Carol's channel", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let _phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let first_message =
        |member: &Workspace, channel: &str| member.messages(channel, None, 1).unwrap()[0].id.clone();

    bob.delete_message(&first_message(&bob, &bobs)).unwrap();
    carol.delete_message(&first_message(&carol, &carols)).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    assert!(carol.messages(&bobs, None, 10).unwrap().is_empty());
    assert!(dave.messages(&carols, None, 10).unwrap().is_empty());
    carol.state().store.owe_view_rebuild().unwrap();
    carol.finish_view_work().unwrap();
    assert!(
        carol.messages(&bobs, None, 10).unwrap().is_empty(),
        "and after a rebuild"
    );
}

/// Someone next in line who has a linked device takes over a channel whose
/// owner was removed: their first device claims it and manages it.
#[tokio::test(flavor = "multi_thread")]
async fn a_successor_with_a_linked_device_takes_over() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let _phone = link_device(&admin, &carol, &root.path().join("carols-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    admin.remove_member(&bob.my_id()).await.unwrap();
    for _ in 0..3 {
        sync_all(&[&admin, &carol, &dave]).await;
    }

    for member in [&carol, &dave] {
        assert_eq!(owner(member, &channel), Some(carol.my_id()));
        assert_eq!(
            member.state().store.managing_device(&channel).unwrap(),
            Some(carol.me())
        );
    }
}

/// After the chain holds owner ops listing device cuts, a successor with one
/// device still takes over.
#[tokio::test(flavor = "multi_thread")]
async fn a_one_device_successor_takes_over_after_owner_ops_listing_devices() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    // Bob links a phone, so his add lists device cuts.
    let _phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    assert!(members_of(&carol, &channel).contains(&dave.my_id()));

    admin.remove_member(&bob.my_id()).await.unwrap();
    for _ in 0..3 {
        sync_all(&[&admin, &carol, &dave]).await;
    }

    for member in [&carol, &dave] {
        assert_eq!(owner(member, &channel), Some(carol.my_id()));
    }
}

/// A take-over after an earlier one: the owner is removed and the first in
/// line takes over, then that successor is removed and the next takes over.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_successor_takes_over_after_the_first_is_removed() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    bob.add_to_private_channel(&channel, &erin.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;

    admin.remove_member(&bob.my_id()).await.unwrap();
    for _ in 0..3 {
        sync_all(&[&admin, &carol, &dave, &erin]).await;
    }
    assert_eq!(owner(&dave, &channel), Some(carol.my_id()));

    admin.remove_member(&carol.my_id()).await.unwrap();
    for _ in 0..3 {
        sync_all(&[&admin, &dave, &erin]).await;
    }

    for member in [&dave, &erin] {
        assert_eq!(owner(member, &channel), Some(dave.my_id()));
    }
}

/// A hand-over to someone no longer in the workspace doesn't count.
#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_to_someone_no_longer_in_the_workspace_doesnt_count() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let key = newest_key(&dave, &channel);
    admin.remove_member(&carol.my_id()).await.unwrap();
    sync_all(&[&admin, &dave]).await;

    // Sealed after Carol's removal, before Bob's app takes her out of the
    // channel.
    let (epoch, epoch_key) = current_key(&dave);
    dave.receive(Forger::new(&bob).in_epoch_with(epoch, epoch_key).seal_private(
        &key,
        PrivateOp::Owner {
            position: 2,
            change: OwnerChange::HandOver {
                to: carol.me(),
                old_siblings: Vec::new(),
                new_devices: vec![crate::private::ops::DeviceCut {
                    device: carol.me(),
                    seq: 0,
                }],
            },
        },
    ))
    .unwrap();

    assert_eq!(owner(&dave, &channel), Some(bob.my_id()));
}

/// What does hold a take-over back: part of the removed owner's log not
/// here yet. Once it arrives, the successor takes over.
#[tokio::test(flavor = "multi_thread")]
async fn a_take_over_waits_for_the_rest_of_the_owners_log_then_settles() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    // Only the admin has Bob's last op, so the removal ends his log after it.
    let last = Forger::new(&bob).seal(crate::ops::Op::Profile {
        name: "Bob B".into(),
        is_bot: false,
    });
    admin.receive(last.clone()).unwrap();

    admin.remove_member(&bob.my_id()).await.unwrap();
    for _ in 0..3 {
        sync_all(&[&admin, &carol, &dave]).await;
    }
    assert_eq!(
        owner(&dave, &channel),
        Some(bob.my_id()),
        "waits for the rest of his log"
    );

    for member in [&carol, &dave] {
        member.receive(last.clone()).unwrap();
    }
    for _ in 0..3 {
        sync_all(&[&admin, &carol, &dave]).await;
    }

    for member in [&carol, &dave] {
        assert_eq!(owner(member, &channel), Some(carol.my_id()));
    }
}

/// Bob's grant of a new key, Carol's message sealed with it and Bob's op
/// announcing it, in `order`: the message counts once all have arrived,
/// and after a rebuild too.
async fn a_message_under_a_key_announced_late_counts(order: [usize; 3]) {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let first = newest_key(&bob, &channel);
    let second = next_key(&channel, 2);
    let mut owner = Forger::new(&bob);
    let grant = owner.seal(forged_grant(&bob, &dave, &channel, 2, second.key));
    let rotate = owner.seal_private(
        &first,
        PrivateOp::Rotate {
            generation: 2,
            commitment: commitment(&second.key),
            position: 2,
        },
    );
    let message = Forger::new(&carol).seal_private(
        &second,
        PrivateOp::Content(message(&carol, &channel, "under the new key")),
    );
    let parts = [grant, message, rotate];
    for index in order {
        dave.receive(parts[index].clone()).unwrap();
    }
    // An op received before an earlier one of its author's applies on the
    // next pass.
    dave.sync().await;
    let texts_of = |member: &Workspace| -> Vec<String> {
        member
            .messages(&channel, None, 10)
            .unwrap()
            .into_iter()
            .map(|message| message.text)
            .collect()
    };
    assert_eq!(texts_of(&dave), ["under the new key"], "order {order:?}");

    {
        let state = dave.state();
        state
            .store
            .atomically(|store| store.rebuild_views(dave.apply_context()))
            .unwrap();
    }
    assert_eq!(
        texts_of(&dave),
        ["under the new key"],
        "order {order:?}, after a rebuild"
    );
}

/// Every arrival order of a new key's grant, a message sealed with it and
/// the op announcing it ends with the message counting.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_under_a_new_key_counts_in_every_arrival_order() {
    for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
        a_message_under_a_key_announced_late_counts(order).await;
    }
}

/// An owner's upkeep failing in one channel doesn't hold up the others.
#[tokio::test(flavor = "multi_thread")]
async fn one_channels_failed_owner_upkeep_doesnt_stop_the_others() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    for name in ["plans", "trips"] {
        bob.create_private_channel(name, &[carol.my_id(), dave.my_id()])
            .unwrap();
    }
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    // The channel upkeep reaches first can't be written to: Bob lost its keys.
    let [first, second]: [String; 2] = bob
        .state()
        .store
        .private_channel_ids()
        .unwrap()
        .try_into()
        .unwrap();
    bob.state()
        .store
        .execute_for_test(&format!("DELETE FROM private_keys WHERE channel = '{first}'"));

    admin.remove_member(&carol.my_id()).await.unwrap();
    admin.sync().await;
    bob.sync().await;

    assert!(members_of(&bob, &first).contains(&carol.my_id()));
    assert!(
        !members_of(&bob, &second).contains(&carol.my_id()),
        "the next channel's upkeep still runs"
    );
    assert!(bob.status().error.is_some(), "the pass reports the failure");
    // The failing removal leaves nothing behind, pass after pass.
    let grants = || {
        let state = bob.state();
        (1..=state.store.last_seq(&bob.me()).unwrap())
            .filter(|seq| {
                matches!(
                    state.store.stored_op(&bob.me(), *seq).unwrap().body.op,
                    crate::ops::Op::KeyGrant { .. }
                )
            })
            .count()
    };
    let before = grants();
    bob.sync().await;
    bob.sync().await;
    assert_eq!(grants(), before);
}

/// A removal's new key and the removal go out together: one refused takes
/// the other back, so no key is left granted to nobody's purpose.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_removal_leaves_no_key_granted() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let last_seq = bob.state().store.last_seq(&bob.me()).unwrap();

    bob.inner
        .refuse_next_sealed_write
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(bob.remove_from_private_channel(&channel, &carol.my_id()).is_err());

    assert_eq!(
        bob.state().store.last_seq(&bob.me()).unwrap(),
        last_seq,
        "nothing was written"
    );
    assert!(members_of(&bob, &channel).contains(&carol.my_id()));
}

/// An owner op in a form no release wrote counts for nothing and doesn't
/// wait, from the channel's managing device too.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_op_in_a_retired_form_counts_for_nothing() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let key = newest_key(&carol, &channel);
    let members = members_of(&carol, &channel);

    carol
        .receive(Forger::new(&bob).seal_private(&key, PrivateOp::RetiredOwnerForm))
        .unwrap();

    {
        let state = carol.state();
        assert!(state.store.waiting_in(&channel).unwrap().is_empty());
        assert_eq!(state.store.next_position(&channel).unwrap(), 2);
    }
    assert_eq!(members_of(&carol, &channel), members);
}
