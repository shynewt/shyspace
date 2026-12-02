//! A private channel's owner tree: every device keeps the same owner ops
//! and picks the same chain, whatever order they open in (see
//! `private/owner_tree.rs`).

use super::{
    private_attacks::{forged_grant, four_members, members_of, message, newest_key, owner},
    support::*,
};
use crate::{
    Workspace,
    ops::Envelope,
    private::{
        crypto::{commitment, new_channel_key},
        ops::{Invitee, OpRef, OwnerChange, PrivateOp},
    },
    storage::StoredKey,
};

/// The op at `position` of the chain `member` chose.
pub(super) fn chosen_op(member: &Workspace, channel: &str, position: u64) -> OpRef {
    let (device, seq) = member
        .state()
        .store
        .position_origin(channel, position)
        .unwrap()
        .unwrap();
    OpRef { device, seq }
}

/// Keeps `op` (some other op of `member`'s store) as an owner try making
/// `change` after `parent`, as if a valid branch had written it.
pub(super) fn keep_by_hand(member: &Workspace, channel: &str, op: OpRef, parent: OpRef, change: OwnerChange) {
    let state = member.state();
    let stored = state.store.stored_op(&op.device, op.seq).unwrap();
    let body = crate::private::ops::PrivateBody {
        channel: channel.to_owned(),
        generation: 1,
        op: PrivateOp::Owner {
            after: parent,
            change,
        },
    };
    state
        .store
        .record_owner_try(channel, &stored, &body, Some(parent), false, None)
        .unwrap();
}

pub(super) fn op_of(envelope: &Envelope, author: &Workspace) -> OpRef {
    OpRef {
        device: author.me(),
        seq: envelope.seq,
    }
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

/// Every kept owner op builds, step by step, on the creation.
fn assert_every_kept_op_reaches_the_creation(member: &Workspace, channel: &str) {
    let nodes = member.state().store.owner_tree(channel).unwrap();
    let parents: std::collections::HashMap<OpRef, Option<OpRef>> =
        nodes.iter().map(|node| (node.op, node.parent)).collect();
    for node in &nodes {
        let mut at = node.parent;
        for _ in 0..=nodes.len() {
            let Some(op) = at else { break };
            at = *parents
                .get(&op)
                .unwrap_or_else(|| panic!("{:?} builds on an op no longer kept", node.op));
        }
        assert!(at.is_none(), "{:?} loops", node.op);
    }
}

fn kept_owner_ops(member: &Workspace, channel: &str) -> usize {
    member.state().store.owner_try_count(channel).unwrap()
}

/// Only a device's earliest owner op under one parent counts. One that
/// opens late, after a later one of the same device was kept, replaces it,
/// and the views catch up with one rebuild in the next pass.
#[tokio::test(flavor = "multi_thread")]
async fn a_devices_earliest_owner_op_under_a_parent_wins_even_when_it_opens_last() {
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
    // Nothing past the new key is chosen while Carol lacks it.
    let waiting = members_of(&carol, &channel);
    assert!(!waiting.contains(&gus.my_id()) && !waiting.contains(&erin.my_id()));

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
    assert_eq!(chosen_op(&carol, &channel, 3), op_of(&ops[2], &bob));
    assert_every_kept_op_reaches_the_creation(&carol, &channel);
}

/// Owner ops that never count aren't kept, and a device's owner ops under
/// one parent are kept once, so flooding them can't grow the owner tree.
#[tokio::test(flavor = "multi_thread")]
async fn flooding_owner_ops_keeps_at_most_one_per_device_and_parent() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let key = newest_key(&carol, &channel);
    let creation = chosen_op(&carol, &channel, 1);
    let rotate = || OwnerChange::Rotate {
        generation: 2,
        commitment: commitment(&new_channel_key()),
    };

    let [mut owner_forger, mut member_forger] = [Forger::new(&bob), Forger::new(&dave)];
    let first_try = OpRef {
        device: bob.me(),
        seq: bob.state().store.next_seq(&bob.me()).unwrap(),
    };
    for _ in 0..20 {
        for forger in [&mut owner_forger, &mut member_forger] {
            carol
                .receive(forger.seal_private(
                    &key,
                    PrivateOp::Owner {
                        after: creation,
                        change: rotate(),
                    },
                ))
                .unwrap();
        }
        carol
            .receive(owner_forger.seal_private(
                &key,
                PrivateOp::Rotate {
                    generation: 2,
                    commitment: commitment(&new_channel_key()),
                    position: 2,
                },
            ))
            .unwrap();
    }

    assert_eq!(
        kept_owner_ops(&carol, &channel),
        2,
        "the creation and Bob's first try"
    );
    assert_eq!(chosen_op(&carol, &channel, 2), first_try);
    assert!(!carol.state().store.has_view_rebuild_pending().unwrap());
    assert_eq!(carol.state().store.latest_generation(&channel).unwrap(), 2);
}

/// Once the chosen chain holds an op that names its parent, numbered ops
/// no longer count after it.
#[tokio::test(flavor = "multi_thread")]
async fn numbered_owner_ops_stop_counting_after_one_that_names_its_parent() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let key = newest_key(&carol, &channel);
    let creation = chosen_op(&carol, &channel, 1);

    let mut forger = Forger::new(&bob);
    let named = forger.seal_private(
        &key,
        PrivateOp::Owner {
            after: creation,
            change: OwnerChange::Add {
                invitee: invitee(&dave, &bob),
                from_generation: 1,
                siblings: Vec::new(),
            },
        },
    );
    let numbered = forger.seal_private(
        &key,
        PrivateOp::Add {
            invitee: invitee(&erin, &bob),
            from_generation: 1,
            position: 3,
        },
    );
    carol.receive(named.clone()).unwrap();
    carol.receive(numbered).unwrap();

    let members = members_of(&carol, &channel);
    assert!(members.contains(&dave.my_id()));
    assert!(!members.contains(&erin.my_id()));
    assert_eq!(chosen_op(&carol, &channel, 2), op_of(&named, &bob));
}

/// A chain of owner ops naming their parents gives every member the same
/// channel whatever order they open in, and when each arrives twice.
#[tokio::test(flavor = "multi_thread")]
async fn owner_ops_naming_their_parents_end_the_same_in_any_order_and_twice() {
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
    let creation = chosen_op(&carol, &channel, 1);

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
            after: creation,
            change: OwnerChange::Rotate {
                generation: 2,
                commitment: commitment(&second.key),
            },
        },
    );
    let add = forger.seal_private(
        &second,
        PrivateOp::Owner {
            after: op_of(&rotate, &bob),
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
            after: op_of(&add, &bob),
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
        assert_eq!(kept_owner_ops(member, &channel), 4);
        assert_every_kept_op_reaches_the_creation(member, &channel);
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
    let mut after = chosen_op(&carol, &channel, 1);
    let mut forger = Forger::new(&bob);
    let mut keys = Vec::new();
    for generation in 2..=31 {
        let key = next_key(&channel, generation);
        let rotate = forger.seal_private(
            &sealing,
            PrivateOp::Owner {
                after,
                change: OwnerChange::Rotate {
                    generation,
                    commitment: commitment(&key.key),
                },
            },
        );
        after = op_of(&rotate, &bob);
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

/// A claim, like any owner op, counts only if sealed with a key its branch
/// announced, so the claimant can't pick who sees her as owner.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_sealed_with_a_key_its_branch_didnt_announce_doesnt_count() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let position = dave.state().store.next_position(&channel).unwrap();
    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &dave]).await;

    // Carol seals in the epoch after Bob's removal, as she could once her
    // device catches up, without her own app's honest claim.
    let (epoch, epoch_key) = current_key(&dave);
    let mut forger = Forger::new(&carol).in_epoch_with(epoch, epoch_key);
    for generation in [1, 9] {
        let junk = next_key(&channel, generation);
        dave.receive(forger.seal(forged_grant(&carol, &dave, &channel, generation, junk.key)))
            .unwrap();
        dave.receive(forger.seal_private(&junk, PrivateOp::Succeed { position }))
            .unwrap();
    }

    assert_eq!(
        dave.state().store.current_owner(&channel).unwrap(),
        Some(bob.me())
    );
    assert!(
        dave.state().store.waiting_in(&channel).unwrap().is_empty(),
        "void, not waiting"
    );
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

/// An earlier op replacing a later one takes what built on the later one
/// with it, so every kept op still reaches the creation and the rebuild
/// this owes goes through.
#[tokio::test(flavor = "multi_thread")]
async fn replacing_an_op_takes_what_built_on_it_and_the_rebuild_goes_through() {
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

    let mut forger = Forger::new(&bob);
    let mut ops = vec![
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
    // Built on the later add by naming it, so it's kept whatever the chain
    // has chosen so far.
    let later_add = op_of(&ops[3], &bob);
    ops.push(forger.seal_private(
        &first,
        PrivateOp::Owner {
            after: later_add,
            change: OwnerChange::Rotate {
                generation: 3,
                commitment: commitment(&new_channel_key()),
            },
        },
    ));
    for envelope in &ops {
        carol.receive(envelope.clone()).unwrap();
    }
    assert_eq!(kept_owner_ops(&carol, &channel), 4, "built on the later add");

    carol
        .receive(Forger::new(&dave).seal(forged_grant(&dave, &carol, &channel, 2, second.key)))
        .unwrap();
    assert_every_kept_op_reaches_the_creation(&carol, &channel);
    carol.finish_view_work().unwrap();

    assert_every_kept_op_reaches_the_creation(&carol, &channel);
    assert!(!carol.state().store.has_view_rebuild_pending().unwrap());
    assert!(members_of(&carol, &channel).contains(&erin.my_id()));
    assert!(!members_of(&carol, &channel).contains(&gus.my_id()));
}

/// An owner op builds only on a kept op of its own channel. One naming an op
/// of another channel, even one whose owner announced this channel's key
/// there, is void and isn't kept, and nothing fails, a rebuild included.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_op_building_on_another_channels_op_is_void() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let plans = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let plans_key = newest_key(&carol, &plans);

    // Dave starts a channel of his own announcing the plans key, with Carol.
    let invitees = vec![invitee(&carol, &dave)];
    let decoy =
        crate::private::ids::private_channel_id(&dave.me(), &commitment(&plans_key.key), "decoy", &invitees)
            .unwrap();
    let decoy_key = StoredKey {
        channel: decoy.clone(),
        generation: 1,
        key: plans_key.key,
    };
    let mut forger = Forger::new(&dave);
    carol
        .receive(forger.seal(forged_grant(&dave, &carol, &decoy, 1, plans_key.key)))
        .unwrap();
    let decoy_creation = forger.seal_private(
        &decoy_key,
        PrivateOp::Create {
            name: "decoy".into(),
            commitment: commitment(&plans_key.key),
            members: invitees,
        },
    );
    let decoy_op = op_of(&decoy_creation, &dave);
    carol.receive(decoy_creation).unwrap();
    assert_eq!(kept_owner_ops(&carol, &decoy), 1);

    carol
        .receive(forger.seal_private(
            &plans_key,
            PrivateOp::Owner {
                after: decoy_op,
                change: OwnerChange::Rotate {
                    generation: 2,
                    commitment: commitment(&new_channel_key()),
                },
            },
        ))
        .unwrap();

    assert_eq!(kept_owner_ops(&carol, &plans), 1);
    assert_eq!(carol.state().store.latest_generation(&plans).unwrap(), 1);
    {
        let state = carol.state();
        state
            .store
            .atomically(|store| store.rebuild_views(carol.apply_context()))
            .unwrap();
    }
    for channel in [&plans, &decoy] {
        assert_every_kept_op_reaches_the_creation(&carol, channel);
    }
}

/// Such an op waiting for a key fails nothing when the key comes: the
/// owner's grant still lands, and the member holds the newest key.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_op_on_another_channel_waiting_for_a_key_doesnt_stop_the_key() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let plans = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    let decoy = dave.create_private_channel("decoy", &[carol.my_id()]).unwrap();
    // A branch longer than the plans channel's whole tree.
    for _ in 0..3 {
        dave.rotate_private_channel_key(&decoy).unwrap();
    }
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let first = newest_key(&carol, &plans);
    let second = next_key(&plans, 2);
    let decoy_end = chosen_op(&carol, &decoy, 4);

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
                after: decoy_end,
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
    assert_every_kept_op_reaches_the_creation(&carol, &plans);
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

/// A better branch arriving owes a rebuild, and after it the tables end on
/// that branch. Meanwhile an op building on the tables' stale end isn't
/// added to them.
#[tokio::test(flavor = "multi_thread")]
async fn a_better_branch_owes_a_rebuild_that_ends_the_tables_on_it() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.send_message(&channel, "an op of Carol's", None).unwrap();
    let key = newest_key(&carol, &channel);
    let creation = chosen_op(&carol, &channel, 1);
    // Changes that announce no key, so no branch hides one (rule 6).
    let add_dave = || OwnerChange::Add {
        invitee: invitee(&dave, &bob),
        from_generation: 1,
        siblings: Vec::new(),
    };
    let hand_to_carol = || OwnerChange::HandOver {
        to: carol.me(),
        old_siblings: Vec::new(),
        new_devices: vec![crate::private::ops::DeviceCut {
            device: carol.me(),
            seq: 0,
        }],
    };
    let mut owner = Forger::new(&bob);
    let first_branch = owner.seal_private(
        &key,
        PrivateOp::Owner {
            after: creation,
            change: add_dave(),
        },
    );
    let first_branch_op = op_of(&first_branch, &bob);
    carol.receive(first_branch).unwrap();

    // One device per person can't fork for real yet, so a rival try under
    // the creation is kept by hand, on one of Carol's ops in the log.
    let carols_op = OpRef {
        device: carol.me(),
        seq: carol.state().store.last_seq(&carol.me()).unwrap(),
    };
    {
        let state = carol.state();
        let mut rival = state.store.stored_op(&carols_op.device, carols_op.seq).unwrap();
        rival.body.lamport = u64::MAX / 2;
        let body = crate::private::ops::PrivateBody {
            channel: channel.clone(),
            generation: 1,
            op: PrivateOp::Owner {
                after: creation,
                change: add_dave(),
            },
        };
        state
            .store
            .record_owner_try(&channel, &rival, &body, Some(creation), false, None)
            .unwrap();
    }
    let better = owner.seal_private(
        &key,
        PrivateOp::Owner {
            after: carols_op,
            change: hand_to_carol(),
        },
    );
    let better_op = op_of(&better, &bob);
    carol.receive(better).unwrap();
    assert!(carol.state().store.has_view_rebuild_pending().unwrap());

    carol
        .receive(owner.seal_private(
            &key,
            PrivateOp::Owner {
                after: first_branch_op,
                change: hand_to_carol(),
            },
        ))
        .unwrap();
    assert_eq!(carol.state().store.position_origin(&channel, 3).unwrap(), None);

    carol.finish_view_work().unwrap();
    assert_eq!(chosen_op(&carol, &channel, 2), carols_op);
    assert_eq!(chosen_op(&carol, &channel, 3), better_op);
    assert_every_kept_op_reaches_the_creation(&carol, &channel);
}

/// An owner op sealed in an epoch before its parent's doesn't count, so a
/// backdated op can't slip in under one written after someone joined.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_op_sealed_before_its_parents_epoch_doesnt_count() {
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
    let creation = chosen_op(&dave, &channel, 1);

    let hand_over = Forger::new(&bob).seal_private(
        &key,
        PrivateOp::Owner {
            after: creation,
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
                after: op_of(&hand_over, &bob),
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
    assert_eq!(chosen_op(&dave, &channel, 3), op_of(&in_its_epoch, &carol));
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

/// A person with a linked device writes owner ops naming their parent, as
/// their numbered ones no longer count; those count as usual.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_with_a_linked_device_writes_owner_ops_that_name_their_parent() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let _phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    assert!(members_of(&carol, &channel).contains(&dave.my_id()));
    assert!(
        carol
            .state()
            .store
            .chain_names_parents_before(&channel, 3)
            .unwrap()
    );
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

/// A key arriving lets the chain go on at once, even past an op that was
/// kept already: one sealed with an older key its branch announced.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_arriving_lets_the_chain_go_on_past_ops_kept_already() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let first = newest_key(&carol, &channel);
    let second = next_key(&channel, 2);
    let creation = chosen_op(&carol, &channel, 1);

    let mut owner = Forger::new(&bob);
    let rotate = owner.seal_private(
        &first,
        PrivateOp::Owner {
            after: creation,
            change: OwnerChange::Rotate {
                generation: 2,
                commitment: commitment(&second.key),
            },
        },
    );
    let add = owner.seal_private(
        &first,
        PrivateOp::Owner {
            after: op_of(&rotate, &bob),
            change: OwnerChange::Add {
                invitee: invitee(&dave, &bob),
                from_generation: 2,
                siblings: Vec::new(),
            },
        },
    );
    carol.receive(rotate).unwrap();
    carol.receive(add).unwrap();
    assert_eq!(kept_owner_ops(&carol, &channel), 3);
    assert!(
        !members_of(&carol, &channel).contains(&dave.my_id()),
        "stopped at the new key"
    );

    carol
        .receive(owner.seal(forged_grant(&bob, &carol, &channel, 2, second.key)))
        .unwrap();

    assert!(members_of(&carol, &channel).contains(&dave.my_id()));
    assert!(!carol.state().store.has_view_rebuild_pending().unwrap());
}

/// At a fork where one branch announced a key this device lacks, nothing
/// is chosen; once the key arrives, the longer branch is.
#[tokio::test(flavor = "multi_thread")]
async fn a_fork_hiding_a_key_chooses_once_the_key_arrives() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.send_message(&channel, "an op of Carol's", None).unwrap();
    let first = newest_key(&carol, &channel);
    let second = next_key(&channel, 2);
    let creation = chosen_op(&carol, &channel, 1);

    // One device per person can't fork for real yet, so a rival try under
    // the creation is kept by hand, on one of Carol's ops in the log.
    let carols_op = OpRef {
        device: carol.me(),
        seq: carol.state().store.last_seq(&carol.me()).unwrap(),
    };
    {
        let state = carol.state();
        let rival = state.store.stored_op(&carols_op.device, carols_op.seq).unwrap();
        let body = crate::private::ops::PrivateBody {
            channel: channel.clone(),
            generation: 1,
            op: PrivateOp::Owner {
                after: creation,
                change: OwnerChange::HandOver {
                    to: carol.me(),
                    old_siblings: Vec::new(),
                    new_devices: vec![crate::private::ops::DeviceCut {
                        device: carol.me(),
                        seq: 0,
                    }],
                },
            },
        };
        state
            .store
            .record_owner_try(&channel, &rival, &body, Some(creation), false, None)
            .unwrap();
    }
    let mut owner = Forger::new(&bob);
    let rotate = owner.seal_private(
        &first,
        PrivateOp::Owner {
            after: creation,
            change: OwnerChange::Rotate {
                generation: 2,
                commitment: commitment(&second.key),
            },
        },
    );
    let add = owner.seal_private(
        &first,
        PrivateOp::Owner {
            after: op_of(&rotate, &bob),
            change: OwnerChange::Add {
                invitee: invitee(&dave, &bob),
                from_generation: 2,
                siblings: Vec::new(),
            },
        },
    );
    carol.receive(rotate.clone()).unwrap();
    carol.receive(add.clone()).unwrap();
    carol.finish_view_work().unwrap();
    assert_eq!(
        carol.state().store.next_position(&channel).unwrap(),
        2,
        "nothing chosen at the fork"
    );

    carol
        .receive(owner.seal(forged_grant(&bob, &carol, &channel, 2, second.key)))
        .unwrap();
    carol.finish_view_work().unwrap();

    assert_eq!(chosen_op(&carol, &channel, 2), op_of(&rotate, &bob));
    assert_eq!(chosen_op(&carol, &channel, 3), op_of(&add, &bob));
    assert_every_kept_op_reaches_the_creation(&carol, &channel);
}

/// With a fork above the chain's end, an op at the end announcing a key
/// this device lacks makes that fork choose nothing; the tables follow, as
/// a rebuild would.
#[tokio::test(flavor = "multi_thread")]
async fn an_op_hiding_a_key_below_a_fork_stops_the_chain_at_the_fork() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.send_message(&channel, "an op of Carol's", None).unwrap();
    let key = newest_key(&carol, &channel);
    let creation = chosen_op(&carol, &channel, 1);
    let carols_op = OpRef {
        device: carol.me(),
        seq: carol.state().store.last_seq(&carol.me()).unwrap(),
    };
    {
        let state = carol.state();
        let rival = state.store.stored_op(&carols_op.device, carols_op.seq).unwrap();
        let body = crate::private::ops::PrivateBody {
            channel: channel.clone(),
            generation: 1,
            op: PrivateOp::Owner {
                after: creation,
                change: OwnerChange::HandOver {
                    to: carol.me(),
                    old_siblings: Vec::new(),
                    new_devices: vec![crate::private::ops::DeviceCut {
                        device: carol.me(),
                        seq: 0,
                    }],
                },
            },
        };
        state
            .store
            .record_owner_try(&channel, &rival, &body, Some(creation), false, None)
            .unwrap();
    }
    let mut owner = Forger::new(&bob);
    let add = owner.seal_private(
        &key,
        PrivateOp::Owner {
            after: creation,
            change: OwnerChange::Add {
                invitee: invitee(&dave, &bob),
                from_generation: 1,
                siblings: Vec::new(),
            },
        },
    );
    let add_op = op_of(&add, &bob);
    let hand_back = owner.seal_private(
        &key,
        PrivateOp::Owner {
            after: add_op,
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
    carol.receive(add).unwrap();
    carol.receive(hand_back.clone()).unwrap();
    carol.finish_view_work().unwrap();
    assert_eq!(
        chosen_op(&carol, &channel, 3),
        op_of(&hand_back, &bob),
        "the longer branch"
    );

    // Carol, now its owner there, starts a key she then loses: her device
    // never got it, as if it were someone else's.
    let lost = next_key(&channel, 2);
    carol
        .receive(Forger::new(&carol).seal_private(
            &key,
            PrivateOp::Owner {
                after: op_of(&hand_back, &bob),
                change: OwnerChange::Rotate {
                    generation: 2,
                    commitment: commitment(&lost.key),
                },
            },
        ))
        .unwrap();
    carol.finish_view_work().unwrap();

    assert_eq!(
        carol.state().store.next_position(&channel).unwrap(),
        2,
        "nothing chosen at the fork"
    );
    assert_every_kept_op_reaches_the_creation(&carol, &channel);
}

/// A link landing between reading an owner op's form and sealing it leaves
/// a numbered op that doesn't count; the write reads the form again once
/// and succeeds with an op naming its parent.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_op_written_in_a_stale_form_is_written_again_and_counts() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let _phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let stale_next = || {
        bob.inner
            .stale_owner_op_form_once
            .store(true, std::sync::atomic::Ordering::SeqCst);
    };

    stale_next();
    bob.rotate_private_channel_key(&channel).unwrap();
    stale_next();
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    assert_eq!(carol.state().store.latest_generation(&channel).unwrap(), 2);
    assert!(members_of(&carol, &channel).contains(&dave.my_id()));
    assert!(
        carol
            .state()
            .store
            .chain_names_parents_before(&channel, 4)
            .unwrap()
    );
}

/// Someone next in line who has a linked device takes over a channel whose
/// owner was removed: their device claims with an op naming its parent.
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
    }
}

/// After the chain holds an op naming its parent, a successor with one
/// device still takes over: their claim names its parent too.
#[tokio::test(flavor = "multi_thread")]
async fn a_one_device_successor_takes_over_after_a_chain_naming_parents() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    // Bob links a phone, so his add names its parent.
    let _phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    assert!(
        carol
            .state()
            .store
            .chain_names_parents_before(&channel, 3)
            .unwrap()
    );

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

/// An op the removed owner wrote beforehand, naming a parent that never
/// arrives, doesn't hold the take-over back.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_op_naming_a_parent_that_never_arrives_doesnt_block_a_take_over() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let key = newest_key(&carol, &channel);
    let never = OpRef {
        device: carol.me(),
        seq: 1_000_000_000,
    };
    let blocker = Forger::new(&bob).seal_private(
        &key,
        PrivateOp::Owner {
            after: never,
            change: OwnerChange::Rotate {
                generation: 2,
                commitment: commitment(&new_channel_key()),
            },
        },
    );
    for member in [&admin, &carol, &dave] {
        member.receive(blocker.clone()).unwrap();
    }

    admin.remove_member(&bob.my_id()).await.unwrap();
    for _ in 0..3 {
        sync_all(&[&admin, &carol, &dave]).await;
    }

    for member in [&carol, &dave] {
        assert_eq!(owner(member, &channel), Some(carol.my_id()));
    }
}

/// An op of the removed owner building on one of theirs nobody can open (a
/// key nobody was given) doesn't hold the take-over back either.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_op_building_on_one_nobody_can_open_doesnt_block_a_take_over() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let key = newest_key(&carol, &channel);
    let creation = chosen_op(&carol, &channel, 1);
    let nobodys = next_key(&channel, 2);
    let mut forger = Forger::new(&bob);
    let waiting = forger.seal_private(
        &nobodys,
        PrivateOp::Owner {
            after: creation,
            change: OwnerChange::HandOver {
                to: dave.me(),
                old_siblings: Vec::new(),
                new_devices: vec![crate::private::ops::DeviceCut {
                    device: dave.me(),
                    seq: 0,
                }],
            },
        },
    );
    let building_on_it = forger.seal_private(
        &key,
        PrivateOp::Owner {
            after: op_of(&waiting, &bob),
            change: OwnerChange::Rotate {
                generation: 2,
                commitment: commitment(&new_channel_key()),
            },
        },
    );
    for member in [&admin, &carol, &dave] {
        member.receive(waiting.clone()).unwrap();
        member.receive(building_on_it.clone()).unwrap();
    }

    admin.remove_member(&bob.my_id()).await.unwrap();
    for _ in 0..3 {
        sync_all(&[&admin, &carol, &dave]).await;
    }

    for member in [&carol, &dave] {
        assert_eq!(owner(member, &channel), Some(carol.my_id()));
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
    let creation = chosen_op(&dave, &channel, 1);
    admin.remove_member(&carol.my_id()).await.unwrap();
    sync_all(&[&admin, &dave]).await;

    // Sealed after Carol's removal, before Bob's app takes her out of the
    // channel.
    let (epoch, epoch_key) = current_key(&dave);
    dave.receive(Forger::new(&bob).in_epoch_with(epoch, epoch_key).seal_private(
        &key,
        PrivateOp::Owner {
            after: creation,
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

/// Nor does a chain of such ops: one naming a parent that never arrives,
/// and one naming that.
#[tokio::test(flavor = "multi_thread")]
async fn a_chain_of_owner_ops_on_a_missing_parent_doesnt_block_a_take_over() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let key = newest_key(&carol, &channel);
    let rotate = |generation| OwnerChange::Rotate {
        generation,
        commitment: commitment(&new_channel_key()),
    };
    let mut forger = Forger::new(&bob);
    let first = forger.seal_private(
        &key,
        PrivateOp::Owner {
            after: OpRef {
                device: carol.me(),
                seq: 1_000_000_000,
            },
            change: rotate(2),
        },
    );
    let second = forger.seal_private(
        &key,
        PrivateOp::Owner {
            after: op_of(&first, &bob),
            change: rotate(3),
        },
    );
    for member in [&admin, &carol, &dave] {
        member.receive(first.clone()).unwrap();
        member.receive(second.clone()).unwrap();
    }

    admin.remove_member(&bob.my_id()).await.unwrap();
    for _ in 0..3 {
        sync_all(&[&admin, &carol, &dave]).await;
    }

    for member in [&carol, &dave] {
        assert_eq!(owner(member, &channel), Some(carol.my_id()));
    }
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

/// A store from before kept owner ops recorded the key each announced comes
/// back whole: the migration forgets the kept ops, and the rebuild at open
/// keeps them again with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_from_before_kept_ops_recorded_their_keys_still_works() {
    let (root, bucket, admin, bob, carol, _dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.rotate_private_channel_key(&channel).unwrap();
    bob.send_message(&channel, "before", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    {
        let state = carol.state();
        state
            .store
            .execute_for_test("DROP INDEX private_owner_ops_announcing");
        state
            .store
            .execute_for_test("ALTER TABLE private_owner_ops DROP COLUMN announces");
        // And the migrations after it, which these steps run again.
        for column in ["key_commitment", "lost_position"] {
            state
                .store
                .execute_for_test(&format!("ALTER TABLE private_applied DROP COLUMN {column}"));
        }
        for table in ["private_add_cuts", "private_closure_cuts", "private_owner_cuts"] {
            state.store.execute_for_test(&format!("DROP TABLE {table}"));
        }
        for table in ["private_owners", "private_adds", "private_closures"] {
            state
                .store
                .execute_for_test(&format!("ALTER TABLE {table} DROP COLUMN epoch"));
        }
        state
            .store
            .execute_for_test("ALTER TABLE sealing_secrets DROP COLUMN kind");
        for table in [
            "device_keys",
            "person_publics",
            "secrets_given",
            "person_keys",
            "rekeyed_for",
        ] {
            state.store.execute_for_test(&format!("DROP TABLE {table}"));
        }
        state.store.execute_for_test(&format!(
            "PRAGMA user_version = {}",
            crate::storage::migration_count() - 5
        ));
        state
            .store
            .set_meta(crate::storage::VIEW_RULES_META, &[crate::storage::VIEW_RULES - 1])
            .unwrap();
    }
    drop(carol);

    let carol = Workspace::open_with(
        &data_dir(&root.path().join("carol")),
        connector(&bucket),
        crate::Networking::Offline,
    )
    .await
    .unwrap();
    bob.send_message(&channel, "after", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    carol.send_message(&channel, "carol writes", None).unwrap();

    let texts: Vec<String> = carol
        .messages(&channel, None, 10)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect();
    assert_eq!(texts, ["before", "after", "carol writes"]);
}

/// A key from a branch that lost still reads what was said under it before
/// its author moved on: a message counts, a leave doesn't, and once the
/// author has used a newer key of the chosen chain, the lost key no longer
/// adds anything.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_key_reads_what_was_said_before_its_author_moved_on() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.send_message(&channel, "an op of Carol's", None).unwrap();
    let first = newest_key(&carol, &channel);
    let creation = chosen_op(&carol, &channel, 1);
    let [lost, chain, newer] = [
        next_key(&channel, 2),
        next_key(&channel, 2),
        next_key(&channel, 3),
    ];
    let rotate = |key: &StoredKey| OwnerChange::Rotate {
        generation: key.generation,
        commitment: commitment(&key.key),
    };

    let mut owner = Forger::new(&bob);
    for key in [&lost, &chain, &newer] {
        carol
            .receive(owner.seal(forged_grant(&bob, &carol, &channel, key.generation, key.key)))
            .unwrap();
    }
    let losing = owner.seal_private(
        &first,
        PrivateOp::Owner {
            after: creation,
            change: rotate(&lost),
        },
    );
    carol.receive(losing).unwrap();
    // One device per person can't fork for real yet: the winning branch's
    // start is kept by hand, on Carol's op in the log.
    let carols_op = OpRef {
        device: carol.me(),
        seq: carol.state().store.last_seq(&carol.me()).unwrap(),
    };
    {
        let state = carol.state();
        let rival = state.store.stored_op(&carols_op.device, carols_op.seq).unwrap();
        let body = crate::private::ops::PrivateBody {
            channel: channel.clone(),
            generation: 1,
            op: PrivateOp::Owner {
                after: creation,
                change: rotate(&chain),
            },
        };
        state
            .store
            .record_owner_try(&channel, &rival, &body, Some(creation), false, None)
            .unwrap();
    }
    let winning = owner.seal_private(
        &first,
        PrivateOp::Owner {
            after: carols_op,
            change: rotate(&newer),
        },
    );
    carol.receive(winning.clone()).unwrap();
    carol.finish_view_work().unwrap();
    assert_eq!(chosen_op(&carol, &channel, 2), carols_op, "the rival branch won");

    let mut member = Forger::new(&dave);
    let say = |forger: &mut Forger<'_>, key: &StoredKey, text: &str| {
        forger.seal_private(key, PrivateOp::Content(message(&dave, &channel, text)))
    };
    let under_lost = message(&dave, &channel, "under the lost key");
    let crate::ops::Op::Message {
        id: under_lost_id, ..
    } = &under_lost
    else {
        unreachable!("a message")
    };
    let under_lost_id = under_lost_id.clone();
    carol
        .receive(member.seal_private(&lost, PrivateOp::Content(under_lost)))
        .unwrap();
    carol
        .receive(member.seal_private(&lost, PrivateOp::Leave))
        .unwrap();
    carol
        .receive(say(&mut member, &newer, "under the newer key"))
        .unwrap();
    carol
        .receive(say(&mut member, &lost, "lost key, too late"))
        .unwrap();
    // Its message's own key always may edit it; another key may not.
    let edit = |text: &str| {
        PrivateOp::Content(crate::ops::Op::MessageEdit {
            id: under_lost_id.clone(),
            text: text.into(),
        })
    };
    carol
        .receive(member.seal_private(&lost, edit("edited under its own key")))
        .unwrap();
    carol
        .receive(member.seal_private(&newer, edit("edited under another key")))
        .unwrap();

    let expected = [
        "an op of Carol's",
        "edited under its own key",
        "under the newer key",
    ];
    assert_eq!(texts_in(&carol, &channel), expected);
    carol.state().store.owe_view_rebuild().unwrap();
    carol.finish_view_work().unwrap();
    assert_eq!(texts_in(&carol, &channel), expected, "and after a rebuild");
    // A newcomer's history grant takes the chosen chain's keys only.
    let handed_on: Vec<[u8; 32]> = carol
        .state()
        .store
        .vouched_keys(&channel)
        .unwrap()
        .into_iter()
        .map(|key| key.key)
        .collect();
    assert!(!handed_on.contains(&lost.key), "a lost key is never handed on");
    assert!(
        members_of(&carol, &channel).contains(&dave.my_id()),
        "the lost-key leave didn't count"
    );
}

/// A leave sealed with a key that turns out lost doesn't count; the
/// leaver's device writes it again under a key of the chosen chain.
#[tokio::test(flavor = "multi_thread")]
async fn a_leave_sealed_with_a_key_that_turned_out_lost_is_written_again() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.send_message(&channel, "an op of Carol's", None).unwrap();
    sync_all(&[&carol, &dave]).await;
    let first = newest_key(&dave, &channel);
    let creation = chosen_op(&dave, &channel, 1);
    let [lost, chain] = [next_key(&channel, 2), next_key(&channel, 2)];
    let rotate = |key: &StoredKey| OwnerChange::Rotate {
        generation: key.generation,
        commitment: commitment(&key.key),
    };
    let mut owner = Forger::new(&bob);
    for key in [&lost, &chain] {
        dave.receive(owner.seal(forged_grant(&bob, &dave, &channel, key.generation, key.key)))
            .unwrap();
    }
    dave.receive(owner.seal_private(
        &first,
        PrivateOp::Owner {
            after: creation,
            change: rotate(&lost),
        },
    ))
    .unwrap();

    dave.leave_private_channel(&channel).unwrap();
    assert!(!members_of(&dave, &channel).contains(&dave.my_id()));

    // A rival branch wins (kept by hand, on Carol's op), so the key Dave's
    // leave was sealed with is lost.
    let carols_op = OpRef {
        device: carol.me(),
        seq: dave.state().store.last_seq(&carol.me()).unwrap(),
    };
    {
        let state = dave.state();
        let rival = state.store.stored_op(&carols_op.device, carols_op.seq).unwrap();
        let body = crate::private::ops::PrivateBody {
            channel: channel.clone(),
            generation: 1,
            op: PrivateOp::Owner {
                after: creation,
                change: rotate(&chain),
            },
        };
        state
            .store
            .record_owner_try(&channel, &rival, &body, Some(creation), false, None)
            .unwrap();
    }
    dave.receive(owner.seal_private(
        &first,
        PrivateOp::Owner {
            after: carols_op,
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
    dave.finish_view_work().unwrap();
    assert!(
        members_of(&dave, &channel).contains(&dave.my_id()),
        "the leave didn't count"
    );
    assert_eq!(
        dave.state().store.owed_leaves().unwrap(),
        std::slice::from_ref(&channel)
    );

    dave.sync().await;

    assert!(!members_of(&dave, &channel).contains(&dave.my_id()), "left again");
    assert!(dave.state().store.owed_leaves().unwrap().is_empty());
    // A rebuild judges the first leave again; the next pass sees Dave is out
    // and writes nothing more.
    dave.state().store.owe_view_rebuild().unwrap();
    dave.finish_view_work().unwrap();
    assert!(
        !members_of(&dave, &channel).contains(&dave.my_id()),
        "and after a rebuild"
    );
    let last_seq = dave.state().store.last_seq(&dave.me()).unwrap();
    dave.tend_private_channels().unwrap();
    assert!(dave.state().store.owed_leaves().unwrap().is_empty());
    assert_eq!(dave.state().store.last_seq(&dave.me()).unwrap(), last_seq);
}

/// A device that sees its person removed on a branch it can't read past
/// stops writing in the channel, until the chosen branch is strictly longer
/// than that one, counting only ops by others.
#[tokio::test(flavor = "multi_thread")]
async fn someone_a_branch_removed_stops_writing_until_the_chain_is_clearly_longer() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;
    dave.send_message(&channel, "an op of Dave's", None).unwrap();
    carol.send_message(&channel, "an op of Carol's", None).unwrap();
    sync_all(&[&carol, &dave]).await;
    let first = newest_key(&carol, &channel);
    let creation = chosen_op(&carol, &channel, 1);
    let daves_op = OpRef {
        device: dave.me(),
        seq: carol.state().store.last_seq(&dave.me()).unwrap(),
    };
    let carols_op = OpRef {
        device: carol.me(),
        seq: carol.state().store.last_seq(&carol.me()).unwrap(),
    };

    // A rival branch under the creation, kept by hand on one of Dave's ops
    // and then one of Carol's own.

    keep_by_hand(
        &carol,
        &channel,
        daves_op,
        creation,
        OwnerChange::Add {
            invitee: invitee(&erin, &bob),
            from_generation: 1,
            siblings: Vec::new(),
        },
    );
    keep_by_hand(
        &carol,
        &channel,
        carols_op,
        daves_op,
        OwnerChange::HandOver {
            to: bob.me(),
            old_siblings: Vec::new(),
            new_devices: vec![crate::private::ops::DeviceCut {
                device: bob.me(),
                seq: 0,
            }],
        },
    );

    // Bob's removal of Carol beside it, under a key she never gets.
    let unseen = next_key(&channel, 2);
    let mut owner = Forger::new(&bob);
    carol
        .receive(owner.seal_private(
            &first,
            PrivateOp::Owner {
                after: creation,
                change: OwnerChange::Remove {
                    member: carol.me(),
                    last_seq: carols_op.seq,
                    generation: 2,
                    commitment: commitment(&unseen.key),
                    siblings: Vec::new(),
                },
            },
        ))
        .unwrap();
    carol.finish_view_work().unwrap();
    assert_eq!(chosen_op(&carol, &channel, 3), carols_op, "the rival is chosen");
    assert!(members_of(&carol, &channel).contains(&carol.my_id()));

    // Counting others only, the chosen branch is as long as the removal.
    let refused = carol.send_message(&channel, "too soon", None).unwrap_err();
    assert!(
        format!("{refused:#}").contains("You may have been removed"),
        "{refused:#}"
    );
    // Its upkeep there waits too, without failing the pass.
    carol.state().store.owe_leave(&channel).unwrap();
    carol.tend_private_channels().unwrap();
    assert_eq!(
        carol.state().store.owed_leaves().unwrap(),
        std::slice::from_ref(&channel)
    );
    carol.state().store.forget_owed_leave(&channel).unwrap();

    carol
        .receive(owner.seal_private(
            &first,
            PrivateOp::Owner {
                after: carols_op,
                change: OwnerChange::Add {
                    invitee: invitee(&admin, &bob),
                    from_generation: 1,
                    siblings: Vec::new(),
                },
            },
        ))
        .unwrap();
    carol.finish_view_work().unwrap();

    carol.send_message(&channel, "now it's clear", None).unwrap();
}

/// A removal on a branch Carol's device can read past doesn't stop her
/// writing: what follows it there is in view.
#[tokio::test(flavor = "multi_thread")]
async fn a_branch_removal_one_can_read_past_doesnt_stop_writing() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;
    dave.send_message(&channel, "an op of Dave's", None).unwrap();
    carol.send_message(&channel, "an op of Carol's", None).unwrap();
    sync_all(&[&carol, &dave]).await;
    let first = newest_key(&carol, &channel);
    let creation = chosen_op(&carol, &channel, 1);
    let daves_op = OpRef {
        device: dave.me(),
        seq: carol.state().store.last_seq(&dave.me()).unwrap(),
    };
    let carols_op = OpRef {
        device: carol.me(),
        seq: carol.state().store.last_seq(&carol.me()).unwrap(),
    };

    // A rival branch under the creation, kept by hand on one of Dave's ops
    // and then one of Carol's own.

    keep_by_hand(
        &carol,
        &channel,
        daves_op,
        creation,
        OwnerChange::Add {
            invitee: invitee(&erin, &bob),
            from_generation: 1,
            siblings: Vec::new(),
        },
    );
    keep_by_hand(
        &carol,
        &channel,
        carols_op,
        daves_op,
        OwnerChange::HandOver {
            to: bob.me(),
            old_siblings: Vec::new(),
            new_devices: vec![crate::private::ops::DeviceCut {
                device: bob.me(),
                seq: 0,
            }],
        },
    );

    // Bob's removal of Carol beside it, under a key she holds.
    let held = next_key(&channel, 2);
    let mut owner = Forger::new(&bob);
    carol
        .receive(owner.seal(forged_grant(&bob, &carol, &channel, 2, held.key)))
        .unwrap();
    carol
        .receive(owner.seal_private(
            &first,
            PrivateOp::Owner {
                after: creation,
                change: OwnerChange::Remove {
                    member: carol.me(),
                    last_seq: carols_op.seq,
                    generation: 2,
                    commitment: commitment(&held.key),
                    siblings: Vec::new(),
                },
            },
        ))
        .unwrap();
    carol.finish_view_work().unwrap();
    assert_eq!(chosen_op(&carol, &channel, 3), carols_op, "the rival is chosen");

    carol.send_message(&channel, "allowed", None).unwrap();
}

fn texts_in(member: &Workspace, channel: &str) -> Vec<String> {
    member
        .messages(channel, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect()
}

/// Someone only a dropped branch added may hold the channel's key; the
/// chain's owner rotates, so they can't read what comes next.
#[tokio::test(flavor = "multi_thread")]
async fn someone_only_a_dropped_add_named_cannot_read_what_comes_next() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    // Erin gets the key, as the dropped add's grant would hand it to her.
    let first = newest_key(&bob, &channel);
    let origin = crate::storage::Origin {
        author: &bob.me(),
        seq: 1,
    };
    erin.state().store.put_channel_key(&first, origin).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;
    carol.send_message(&channel, "an op of Carol's", None).unwrap();
    sync_all(&[&bob, &carol]).await;
    let creation = chosen_op(&bob, &channel, 1);
    let carols_op = OpRef {
        device: carol.me(),
        seq: bob.state().store.last_seq(&carol.me()).unwrap(),
    };
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    bob.add_to_private_channel(&channel, &admin.my_id()).unwrap();

    // A shorter branch added Erin.
    keep_by_hand(
        &bob,
        &channel,
        carols_op,
        creation,
        OwnerChange::Add {
            invitee: invitee(&erin, &bob),
            from_generation: 1,
            siblings: Vec::new(),
        },
    );
    bob.send_message(&channel, "before the rotation", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;
    assert!(texts_in(&erin, &channel).contains(&"before the rotation".to_owned()));

    bob.tend_private_channels().unwrap();
    bob.send_message(&channel, "after the rotation", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;

    assert!(texts_in(&carol, &channel).contains(&"after the rotation".to_owned()));
    assert!(!texts_in(&erin, &channel).contains(&"after the rotation".to_owned()));
}

/// The rotation fires from a dropped add naming someone who isn't a member
/// at the chain's end, not from a dropped rotation or a dropped add of
/// someone added again, and once the chain has rotated it stops.
#[tokio::test(flavor = "multi_thread")]
async fn the_dropped_add_rotation_fires_from_the_add_op_and_ends() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    let frank = join(&admin, &root.path().join("frank"), &bucket, "Frank", false).await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &erin, &frank]).await;
    for member in [&dave, &admin, &erin] {
        bob.add_to_private_channel(&channel, &member.my_id()).unwrap();
    }
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;
    for member in [&carol, &dave, &admin] {
        member.send_message(&channel, "an op to keep", None).unwrap();
    }
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let creation = chosen_op(&bob, &channel, 1);
    let op_of_member = |member: &Workspace| OpRef {
        device: member.me(),
        seq: bob.state().store.last_seq(&member.me()).unwrap(),
    };
    let [carols_op, daves_op, admins_op] = [&carol, &dave, &admin].map(op_of_member);
    let generation = || bob.state().store.latest_generation(&channel).unwrap();

    let dropped_key = next_key(&channel, 2);
    let origin = crate::storage::Origin {
        author: &bob.me(),
        seq: 1,
    };
    bob.state().store.put_channel_key(&dropped_key, origin).unwrap();
    keep_by_hand(
        &bob,
        &channel,
        carols_op,
        creation,
        OwnerChange::Rotate {
            generation: 2,
            commitment: commitment(&dropped_key.key),
        },
    );
    bob.tend_private_channels().unwrap();
    assert_eq!(generation(), 1, "a dropped rotation doesn't fire it");

    keep_by_hand(
        &bob,
        &channel,
        daves_op,
        creation,
        OwnerChange::Add {
            invitee: invitee(&erin, &bob),
            from_generation: 1,
            siblings: Vec::new(),
        },
    );
    bob.tend_private_channels().unwrap();
    assert_eq!(generation(), 1, "Erin is in the channel on the chain");

    erin.send_message(&channel, "an op of Erin's", None).unwrap();
    sync_all(&[&bob, &erin]).await;
    keep_by_hand(
        &bob,
        &channel,
        op_of_member(&erin),
        creation,
        OwnerChange::Add {
            invitee: Invitee {
                member: iroh::SecretKey::generate().public(),
                after_seq: 0,
            },
            from_generation: 1,
            siblings: Vec::new(),
        },
    );
    bob.tend_private_channels().unwrap();
    assert_eq!(
        generation(),
        1,
        "a dropped add naming a key that never belonged added nobody"
    );

    keep_by_hand(
        &bob,
        &channel,
        admins_op,
        creation,
        OwnerChange::Add {
            invitee: invitee(&frank, &bob),
            from_generation: 1,
            siblings: Vec::new(),
        },
    );
    bob.tend_private_channels().unwrap();
    assert_eq!(generation(), 2, "Frank's dropped add fires it");

    bob.tend_private_channels().unwrap();
    assert_eq!(generation(), 2, "and it ends");

    // An add under the chain's end hasn't lost: no rotation for it.
    carol.send_message(&channel, "another op to keep", None).unwrap();
    sync_all(&[&bob, &carol]).await;
    let end = chosen_op(&bob, &channel, 5);
    keep_by_hand(
        &bob,
        &channel,
        op_of_member(&carol),
        end,
        OwnerChange::Add {
            invitee: invitee(&frank, &bob),
            from_generation: 2,
            siblings: Vec::new(),
        },
    );
    bob.tend_private_channels().unwrap();
    assert_eq!(generation(), 2, "an add that hasn't lost doesn't fire it");
}

/// While a fork waits for a key, neither branch has lost: a message under
/// one of their keys waits too, and settles in its author's order once the
/// chain goes on, so it doesn't count after the author's newer key.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_under_a_waiting_forks_key_settles_once_the_chain_goes_on() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.send_message(&channel, "an op of Carol's", None).unwrap();
    let first = newest_key(&carol, &channel);
    let creation = chosen_op(&carol, &channel, 1);
    let [lost, chain, newer] = [
        next_key(&channel, 2),
        next_key(&channel, 2),
        next_key(&channel, 3),
    ];
    let rotate = |key: &StoredKey| OwnerChange::Rotate {
        generation: key.generation,
        commitment: commitment(&key.key),
    };
    let mut owner = Forger::new(&bob);
    for key in [&lost, &chain] {
        carol
            .receive(owner.seal(forged_grant(&bob, &carol, &channel, key.generation, key.key)))
            .unwrap();
    }
    carol
        .receive(owner.seal_private(
            &first,
            PrivateOp::Owner {
                after: creation,
                change: rotate(&lost),
            },
        ))
        .unwrap();
    let carols_op = OpRef {
        device: carol.me(),
        seq: carol.state().store.last_seq(&carol.me()).unwrap(),
    };
    keep_by_hand(&carol, &channel, carols_op, creation, rotate(&chain));
    // Under the rival, a key Carol lacks: the fork waits.
    carol
        .receive(owner.seal_private(
            &first,
            PrivateOp::Owner {
                after: carols_op,
                change: rotate(&newer),
            },
        ))
        .unwrap();
    carol.finish_view_work().unwrap();

    let mut member = Forger::new(&dave);
    let say = |forger: &mut Forger<'_>, key: &StoredKey, text: &str| {
        forger.seal_private(key, PrivateOp::Content(message(&dave, &channel, text)))
    };
    carol
        .receive(say(&mut member, &newer, "under the newer key"))
        .unwrap();
    carol.receive(say(&mut member, &lost, "lost key, after")).unwrap();
    assert_eq!(texts_in(&carol, &channel), ["an op of Carol's"]);

    carol
        .receive(owner.seal(forged_grant(&bob, &carol, &channel, newer.generation, newer.key)))
        .unwrap();

    assert_eq!(
        texts_in(&carol, &channel),
        ["an op of Carol's", "under the newer key"]
    );
}

/// A lost key on a branch that never stalls a fork (one rule 8 leaves out)
/// waits while the chain stops at a key this device lacks: the author's
/// earlier op under that key may be waiting for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_key_waits_while_the_chain_stops_at_a_missing_key() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.send_message(&channel, "an op of Carol's", None).unwrap();
    dave.send_message(&channel, "an op of Dave's", None).unwrap();
    sync_all(&[&carol, &dave]).await;
    let first = newest_key(&carol, &channel);
    let creation = chosen_op(&carol, &channel, 1);
    let [lost, chain, newer] = [
        next_key(&channel, 2),
        next_key(&channel, 2),
        next_key(&channel, 3),
    ];
    let rotate = |key: &StoredKey| OwnerChange::Rotate {
        generation: key.generation,
        commitment: commitment(&key.key),
    };
    let op_of_member = |member: &Workspace| OpRef {
        device: member.me(),
        seq: carol.state().store.last_seq(&member.me()).unwrap(),
    };
    let [carols_op, daves_op] = [&carol, &dave].map(op_of_member);

    // A claim replacing Bob under the creation, while Bob's own chain goes
    // on, never counts (rule 8); a key announced under it is lost.
    {
        let state = carol.state();
        let stored = state.store.stored_op(&carols_op.device, carols_op.seq).unwrap();
        let body = crate::private::ops::PrivateBody {
            channel: channel.clone(),
            generation: 1,
            op: PrivateOp::Owner {
                after: creation,
                change: OwnerChange::Claim { siblings: Vec::new() },
            },
        };
        state
            .store
            .record_owner_try(&channel, &stored, &body, Some(creation), false, Some(bob.me()))
            .unwrap();
    }
    keep_by_hand(&carol, &channel, daves_op, carols_op, rotate(&lost));
    let mut owner = Forger::new(&bob);
    for key in [&lost, &chain] {
        carol
            .receive(owner.seal(forged_grant(&bob, &carol, &channel, key.generation, key.key)))
            .unwrap();
    }
    let rotation = owner.seal_private(
        &first,
        PrivateOp::Owner {
            after: creation,
            change: rotate(&chain),
        },
    );
    let rotation_op = op_of(&rotation, &bob);
    carol.receive(rotation).unwrap();
    let add = owner.seal_private(
        &chain,
        PrivateOp::Owner {
            after: rotation_op,
            change: OwnerChange::Add {
                invitee: invitee(&admin, &bob),
                from_generation: 2,
                siblings: Vec::new(),
            },
        },
    );
    let add_op = op_of(&add, &bob);
    carol.receive(add).unwrap();
    carol
        .receive(owner.seal_private(
            &chain,
            PrivateOp::Owner {
                after: add_op,
                change: rotate(&newer),
            },
        ))
        .unwrap();
    carol.finish_view_work().unwrap();
    assert_eq!(chosen_op(&carol, &channel, 4).device, bob.me(), "Bob's chain");

    let mut member = Forger::new(&dave);
    let say = |forger: &mut Forger<'_>, key: &StoredKey, text: &str| {
        forger.seal_private(key, PrivateOp::Content(message(&dave, &channel, text)))
    };
    carol
        .receive(say(&mut member, &newer, "under the newer key"))
        .unwrap();
    carol.receive(say(&mut member, &lost, "lost key, after")).unwrap();
    let says = |text: &str| texts_in(&carol, &channel).contains(&text.to_owned());
    assert!(!says("lost key, after"));

    carol
        .receive(owner.seal(forged_grant(&bob, &carol, &channel, newer.generation, newer.key)))
        .unwrap();

    assert!(says("under the newer key"));
    assert!(!says("lost key, after"));
}

/// The removing branch is measured from where it leaves the chain: ops by
/// others between the fork and the removal count too.
#[tokio::test(flavor = "multi_thread")]
async fn a_branch_removal_counts_the_ops_above_it_on_its_branch() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;
    dave.send_message(&channel, "an op of Dave's", None).unwrap();
    admin.send_message("general", "an op of the admin's", None).ok();
    sync_all(&[&admin, &carol, &dave]).await;
    let first = newest_key(&carol, &channel);
    let creation = chosen_op(&carol, &channel, 1);
    let op_of_member = |member: &Workspace| OpRef {
        device: member.me(),
        seq: carol.state().store.last_seq(&member.me()).unwrap(),
    };
    let [daves_op, admins_op] = [&dave, &admin].map(op_of_member);
    let carols_last_seq = carol.state().store.last_seq(&carol.me()).unwrap();

    // The chain's side: a rival on Dave's op with a high clock, so it wins
    // the tie at the fork.
    {
        let state = carol.state();
        let mut rival = state.store.stored_op(&daves_op.device, daves_op.seq).unwrap();
        rival.body.lamport = u64::MAX / 2;
        let body = crate::private::ops::PrivateBody {
            channel: channel.clone(),
            generation: 1,
            op: PrivateOp::Owner {
                after: creation,
                change: OwnerChange::Add {
                    invitee: invitee(&erin, &bob),
                    from_generation: 1,
                    siblings: Vec::new(),
                },
            },
        };
        state
            .store
            .record_owner_try(&channel, &rival, &body, Some(creation), false, None)
            .unwrap();
    }
    // The removing side: an op by someone else, then Bob's removal of Carol
    // under a key she never gets.
    keep_by_hand(
        &carol,
        &channel,
        admins_op,
        creation,
        OwnerChange::Add {
            invitee: invitee(&admin, &bob),
            from_generation: 1,
            siblings: Vec::new(),
        },
    );
    let unseen = next_key(&channel, 2);
    let mut owner = Forger::new(&bob);
    carol
        .receive(owner.seal_private(
            &first,
            PrivateOp::Owner {
                after: admins_op,
                change: OwnerChange::Remove {
                    member: carol.me(),
                    last_seq: carols_last_seq,
                    generation: 2,
                    commitment: commitment(&unseen.key),
                    siblings: Vec::new(),
                },
            },
        ))
        .unwrap();
    carol
        .receive(owner.seal_private(
            &first,
            PrivateOp::Owner {
                after: daves_op,
                change: OwnerChange::Add {
                    invitee: invitee(&admin, &bob),
                    from_generation: 1,
                    siblings: Vec::new(),
                },
            },
        ))
        .unwrap();
    carol.finish_view_work().unwrap();
    assert_eq!(
        chosen_op(&carol, &channel, 2),
        daves_op,
        "the rival side is chosen"
    );

    // Two ops by others on each side: not strictly longer.
    let refused = carol.send_message(&channel, "too soon", None).unwrap_err();
    assert!(
        format!("{refused:#}").contains("You may have been removed"),
        "{refused:#}"
    );
}

/// A private channel's upkeep failing doesn't hold up the others'; it's
/// tried again on the next pass.
#[tokio::test(flavor = "multi_thread")]
async fn one_channels_failed_upkeep_doesnt_stop_the_others() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channels = ["plans", "trips"].map(|name| {
        bob.create_private_channel(name, &[carol.my_id(), dave.my_id()])
            .unwrap()
    });
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    for channel in &channels {
        carol.state().store.owe_leave(channel).unwrap();
    }
    let is_in = |channel: &str| members_of(&carol, channel).contains(&carol.my_id());

    carol
        .inner
        .refuse_next_sealed_write
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(carol.tend_private_channels().is_err(), "the failure is reported");
    assert_eq!(channels.iter().filter(|channel| is_in(channel)).count(), 1);
    assert_eq!(carol.state().store.owed_leaves().unwrap().len(), 1);

    carol.tend_private_channels().unwrap();
    assert!(channels.iter().all(|channel| !is_in(channel)));
    assert!(carol.state().store.owed_leaves().unwrap().is_empty());
}

#[derive(Clone, Copy)]
enum Announcement {
    First,
    Last,
}

/// What Carol shows when Dave writes under a newer chain key and then under
/// a lost key from earlier in the tree, with the newer key's announcement
/// arriving before or after both; then again after a rebuild.
async fn a_lost_key_message_after_a_newer_key(announcement: Announcement) -> [Vec<String>; 2] {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.send_message(&channel, "an op of Carol's", None).unwrap();
    let first = newest_key(&carol, &channel);
    let creation = chosen_op(&carol, &channel, 1);
    let [lost, chain, newer] = [
        next_key(&channel, 2),
        next_key(&channel, 2),
        next_key(&channel, 3),
    ];
    let rotate = |key: &StoredKey| OwnerChange::Rotate {
        generation: key.generation,
        commitment: commitment(&key.key),
    };
    let mut owner = Forger::new(&bob);
    for key in [&lost, &chain, &newer] {
        carol
            .receive(owner.seal(forged_grant(&bob, &carol, &channel, key.generation, key.key)))
            .unwrap();
    }
    carol
        .receive(owner.seal_private(
            &first,
            PrivateOp::Owner {
                after: creation,
                change: rotate(&lost),
            },
        ))
        .unwrap();
    let carols_op = OpRef {
        device: carol.me(),
        seq: carol.state().store.last_seq(&carol.me()).unwrap(),
    };
    keep_by_hand(&carol, &channel, carols_op, creation, rotate(&chain));
    let add = owner.seal_private(
        &chain,
        PrivateOp::Owner {
            after: carols_op,
            change: OwnerChange::Add {
                invitee: invitee(&admin, &bob),
                from_generation: 2,
                siblings: Vec::new(),
            },
        },
    );
    let add_op = op_of(&add, &bob);
    carol.receive(add).unwrap();
    // The add makes the rival branch the chosen one: the views follow it.
    carol.finish_view_work().unwrap();
    let announcing = owner.seal_private(
        &chain,
        PrivateOp::Owner {
            after: add_op,
            change: rotate(&newer),
        },
    );

    let mut member = Forger::new(&dave);
    let say = |forger: &mut Forger<'_>, key: &StoredKey, text: &str| {
        forger.seal_private(key, PrivateOp::Content(message(&dave, &channel, text)))
    };
    let messages = [
        say(&mut member, &newer, "under the newer key"),
        say(&mut member, &lost, "lost key, after"),
    ];
    match announcement {
        Announcement::First => {
            carol.receive(announcing).unwrap();
            for envelope in messages {
                carol.receive(envelope).unwrap();
            }
        }
        Announcement::Last => {
            for envelope in messages {
                carol.receive(envelope).unwrap();
            }
            carol.receive(announcing).unwrap();
        }
    }
    let shown = texts_in(&carol, &channel);
    carol.state().store.owe_view_rebuild().unwrap();
    carol.finish_view_work().unwrap();
    [shown, texts_in(&carol, &channel)]
}

/// A lost-key message after its author's op under a newer chain key never
/// counts, whichever arrives first, and a rebuild agrees.
#[tokio::test(flavor = "multi_thread")]
async fn the_lost_key_limit_holds_whenever_the_newer_keys_announcement_arrives() {
    let expected = ["an op of Carol's", "under the newer key"];
    for announcement in [Announcement::First, Announcement::Last] {
        let [shown, rebuilt] = a_lost_key_message_after_a_newer_key(announcement).await;
        assert_eq!(shown, expected);
        assert_eq!(rebuilt, expected);
    }
}

/// A channel Bob made with Carol and Dave in which Carol's device chose a
/// branch announcing `chain` (its start kept by hand on her op, as one device
/// per person can't fork for real yet), over Bob's rotation to `lost` under
/// the creation; Bob then added the admin on the chosen branch.
struct DecidedFork<'a> {
    channel: String,
    lost: StoredKey,
    chain: StoredKey,
    owner: Forger<'a>,
}

async fn a_decided_fork<'a>(
    admin: &Workspace,
    bob: &'a Workspace,
    carol: &Workspace,
    dave: &Workspace,
) -> DecidedFork<'a> {
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[admin, bob, carol, dave]).await;
    carol.send_message(&channel, "an op of Carol's", None).unwrap();
    let first = newest_key(carol, &channel);
    let creation = chosen_op(carol, &channel, 1);
    let [lost, chain] = [next_key(&channel, 2), next_key(&channel, 2)];
    let rotate = |key: &StoredKey| OwnerChange::Rotate {
        generation: key.generation,
        commitment: commitment(&key.key),
    };
    let mut owner = Forger::new(bob);
    for key in [&lost, &chain] {
        carol
            .receive(owner.seal(forged_grant(bob, carol, &channel, key.generation, key.key)))
            .unwrap();
    }
    carol
        .receive(owner.seal_private(
            &first,
            PrivateOp::Owner {
                after: creation,
                change: rotate(&lost),
            },
        ))
        .unwrap();
    let carols_op = OpRef {
        device: carol.me(),
        seq: carol.state().store.last_seq(&carol.me()).unwrap(),
    };
    keep_by_hand(carol, &channel, carols_op, creation, rotate(&chain));
    carol
        .receive(owner.seal_private(
            &chain,
            PrivateOp::Owner {
                after: carols_op,
                change: OwnerChange::Add {
                    invitee: invitee(admin, bob),
                    from_generation: 2,
                    siblings: Vec::new(),
                },
            },
        ))
        .unwrap();
    carol.finish_view_work().unwrap();
    assert_eq!(chosen_op(carol, &channel, 2), carols_op, "the rival branch won");
    DecidedFork {
        channel,
        lost,
        chain,
        owner,
    }
}

#[derive(Clone, Copy)]
enum Arrival {
    TargetFirst,
    ReactionsFirst,
}

/// The reactions Carol shows on Dave's message sealed with a lost key, after
/// Bob reacts with 👍 under the chain's key and 🎉 under the message's own
/// key, the reactions arriving before or after the message.
async fn reactions_on_a_lost_key_message(arrival: Arrival) -> Vec<String> {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let DecidedFork {
        channel,
        lost,
        chain,
        mut owner,
    } = a_decided_fork(&admin, &bob, &carol, &dave).await;

    let target = message(&dave, &channel, "under the lost key");
    let crate::ops::Op::Message { id, .. } = &target else {
        unreachable!("a message")
    };
    let react = |emoji: &str| {
        PrivateOp::Content(crate::ops::Op::Reaction {
            message: id.clone(),
            emoji: emoji.into(),
            active: true,
        })
    };
    let reactions = [
        owner.seal_private(&chain, react("👍")),
        owner.seal_private(&lost, react("🎉")),
    ];
    let target = Forger::new(&dave).seal_private(&lost, PrivateOp::Content(target.clone()));
    match arrival {
        Arrival::TargetFirst => {
            carol.receive(target).unwrap();
            for envelope in reactions {
                carol.receive(envelope).unwrap();
            }
        }
        Arrival::ReactionsFirst => {
            for envelope in reactions {
                carol.receive(envelope).unwrap();
            }
            carol.receive(target).unwrap();
        }
    }
    carol
        .messages(&channel, None, 10)
        .unwrap()
        .into_iter()
        .filter(|message| message.text == "under the lost key")
        .flat_map(|message| message.reactions)
        .map(|reaction| reaction.emoji)
        .collect()
}

/// A reaction to a message sealed with a lost key counts only under that
/// key, whether it arrives before or after the message.
#[tokio::test(flavor = "multi_thread")]
async fn a_reaction_to_a_lost_key_message_needs_its_key_in_any_order() {
    for arrival in [Arrival::TargetFirst, Arrival::ReactionsFirst] {
        assert_eq!(reactions_on_a_lost_key_message(arrival).await, ["🎉"]);
    }
}

/// A file shared under a lost key is renamed only under that key.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_key_file_is_renamed_only_under_its_key() {
    let (_root, bucket, admin, bob, carol, dave) = four_members().await;
    let DecidedFork {
        channel, lost, chain, ..
    } = a_decided_fork(&admin, &bob, &carol, &dave).await;

    let file_id = crate::private::ids::new_private_message_id(&channel, &dave.me());
    let file = super::file_attacks::forged_file(&dave, &bucket, file_id.clone(), &channel).await;
    let rename = |name: &str| {
        PrivateOp::Content(crate::ops::Op::FileRename {
            id: file_id.clone(),
            name: name.into(),
        })
    };
    let mut member = Forger::new(&dave);
    carol
        .receive(member.seal_private(&lost, PrivateOp::Content(file)))
        .unwrap();
    carol
        .receive(member.seal_private(&lost, rename("under its key.txt")))
        .unwrap();
    carol
        .receive(member.seal_private(&chain, rename("under the chain key.txt")))
        .unwrap();

    let names: Vec<String> = carol
        .files()
        .unwrap()
        .into_iter()
        .filter(|file| file.id == file_id)
        .map(|file| file.name)
        .collect();
    assert_eq!(names, ["under its key.txt"]);
}

/// Membership for a message sealed with a lost key goes by position: someone
/// the chain added after its branch left doesn't count under that key.
#[tokio::test(flavor = "multi_thread")]
async fn someone_added_after_the_fork_cannot_write_under_a_lost_key() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let DecidedFork { channel, lost, .. } = a_decided_fork(&admin, &bob, &carol, &dave).await;
    assert!(members_of(&carol, &channel).contains(&admin.my_id()));

    let says = |member: &Workspace, text: &str| {
        Forger::new(member).seal_private(&lost, PrivateOp::Content(message(member, &channel, text)))
    };
    carol.receive(says(&dave, "Dave, there from the start")).unwrap();
    carol.receive(says(&admin, "the admin, added after")).unwrap();

    let texts = texts_in(&carol, &channel);
    assert!(texts.contains(&"Dave, there from the start".to_owned()));
    assert!(!texts.contains(&"the admin, added after".to_owned()));
}

/// A lost key announced as the same generation as the chain's key still
/// opens its messages, before and after a rebuild: keys go by commitment.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_key_with_the_chain_keys_generation_still_opens_its_messages() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let DecidedFork {
        channel, lost, chain, ..
    } = a_decided_fork(&admin, &bob, &carol, &dave).await;
    assert_eq!(lost.generation, chain.generation);

    let mut member = Forger::new(&dave);
    for (key, text) in [(&lost, "under the lost key"), (&chain, "under the chain key")] {
        carol
            .receive(member.seal_private(key, PrivateOp::Content(message(&dave, &channel, text))))
            .unwrap();
    }

    let expected = ["an op of Carol's", "under the lost key", "under the chain key"];
    assert_eq!(texts_in(&carol, &channel), expected);
    carol.state().store.owe_view_rebuild().unwrap();
    carol.finish_view_work().unwrap();
    assert_eq!(texts_in(&carol, &channel), expected, "and after a rebuild");
}

/// A lost key granted after the chain was chosen, and announced only then
/// by the branch that lost, is kept and opens its messages, before and
/// after a rebuild.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_keys_grant_arriving_after_the_chain_was_chosen_is_kept() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.send_message(&channel, "an op of Carol's", None).unwrap();
    let first = newest_key(&carol, &channel);
    let creation = chosen_op(&carol, &channel, 1);
    let [lost, chain] = [next_key(&channel, 2), next_key(&channel, 2)];
    let rotate = |key: &StoredKey| OwnerChange::Rotate {
        generation: key.generation,
        commitment: commitment(&key.key),
    };
    let mut owner = Forger::new(&bob);
    carol
        .receive(owner.seal(forged_grant(&bob, &carol, &channel, 2, chain.key)))
        .unwrap();
    let carols_op = OpRef {
        device: carol.me(),
        seq: carol.state().store.last_seq(&carol.me()).unwrap(),
    };
    keep_by_hand(&carol, &channel, carols_op, creation, rotate(&chain));
    carol
        .receive(owner.seal_private(
            &chain,
            PrivateOp::Owner {
                after: carols_op,
                change: OwnerChange::Add {
                    invitee: invitee(&admin, &bob),
                    from_generation: 2,
                    siblings: Vec::new(),
                },
            },
        ))
        .unwrap();
    carol.finish_view_work().unwrap();
    assert_eq!(chosen_op(&carol, &channel, 2), carols_op, "the chain is chosen");

    // Then the losing branch's key, and the branch itself.
    carol
        .receive(owner.seal(forged_grant(&bob, &carol, &channel, 2, lost.key)))
        .unwrap();
    carol
        .receive(owner.seal_private(
            &first,
            PrivateOp::Owner {
                after: creation,
                change: rotate(&lost),
            },
        ))
        .unwrap();
    carol
        .receive(Forger::new(&dave).seal_private(
            &lost,
            PrivateOp::Content(message(&dave, &channel, "under the lost key")),
        ))
        .unwrap();

    let expected = ["an op of Carol's", "under the lost key"];
    assert_eq!(texts_in(&carol, &channel), expected);
    carol.state().store.owe_view_rebuild().unwrap();
    carol.finish_view_work().unwrap();
    assert_eq!(texts_in(&carol, &channel), expected, "and after a rebuild");
    assert_eq!(
        chosen_op(&carol, &channel, 2),
        carols_op,
        "the chain stays chosen"
    );
}

/// What Carol shows after Dave reacts under a newer chain key to Bob's
/// message, then writes under a lost key from earlier in the tree, Bob's
/// message arriving before or after both; then again after a rebuild.
async fn a_lost_key_message_after_a_waiting_reaction(arrival: Arrival) -> [(Vec<String>, u32); 2] {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let DecidedFork {
        channel,
        lost,
        chain,
        mut owner,
    } = a_decided_fork(&admin, &bob, &carol, &dave).await;
    let newer = next_key(&channel, 3);
    carol
        .receive(owner.seal(forged_grant(&bob, &carol, &channel, 3, newer.key)))
        .unwrap();
    let end = chosen_op(&carol, &channel, 3);
    carol
        .receive(owner.seal_private(
            &chain,
            PrivateOp::Owner {
                after: end,
                change: OwnerChange::Rotate {
                    generation: 3,
                    commitment: commitment(&newer.key),
                },
            },
        ))
        .unwrap();
    carol.finish_view_work().unwrap();

    let target = message(&bob, &channel, "Bob's message");
    let crate::ops::Op::Message { id, .. } = &target else {
        unreachable!("a message")
    };
    let reaction = PrivateOp::Content(crate::ops::Op::Reaction {
        message: id.clone(),
        emoji: "👍".into(),
        active: true,
    });
    let target = owner.seal_private(&newer, PrivateOp::Content(target.clone()));
    let mut member = Forger::new(&dave);
    let daves = [
        member.seal_private(&newer, reaction),
        member.seal_private(
            &lost,
            PrivateOp::Content(message(&dave, &channel, "lost key, after")),
        ),
    ];
    match arrival {
        Arrival::TargetFirst => {
            carol.receive(target).unwrap();
            for envelope in daves {
                carol.receive(envelope).unwrap();
            }
        }
        Arrival::ReactionsFirst => {
            for envelope in daves {
                carol.receive(envelope).unwrap();
            }
            carol.receive(target).unwrap();
        }
    }
    let shown = |carol: &Workspace| {
        let messages = carol.messages(&channel, None, 10).unwrap();
        let reactions = messages
            .iter()
            .filter(|message| message.text == "Bob's message")
            .flat_map(|message| &message.reactions)
            .map(|reaction| reaction.count)
            .sum();
        let texts = messages.into_iter().map(|message| message.text).collect();
        (texts, reactions)
    };
    let before = shown(&carol);
    carol.state().store.owe_view_rebuild().unwrap();
    carol.finish_view_work().unwrap();
    [before, shown(&carol)]
}

/// The lost-key limit sees an earlier op of the author that had to wait for
/// something else, in any arrival order and in a rebuild's replay.
#[tokio::test(flavor = "multi_thread")]
async fn the_lost_key_limit_waits_for_the_authors_earlier_ops() {
    for arrival in [Arrival::TargetFirst, Arrival::ReactionsFirst] {
        for (texts, reactions) in a_lost_key_message_after_a_waiting_reaction(arrival).await {
            assert_eq!(texts, ["an op of Carol's", "Bob's message"]);
            assert_eq!(reactions, 1);
        }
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
