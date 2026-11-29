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
fn chosen_op(member: &Workspace, channel: &str, position: u64) -> OpRef {
    let (device, seq) = member
        .state()
        .store
        .position_origin(channel, position)
        .unwrap()
        .unwrap();
    OpRef { device, seq }
}

fn op_of(envelope: &Envelope, author: &Workspace) -> OpRef {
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

fn invitee(member: &Workspace, viewer: &Workspace) -> Invitee {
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
            },
        },
    );
    let hand_over = forger.seal_private(
        &second,
        PrivateOp::Owner {
            after: op_of(&add, &bob),
            change: OwnerChange::HandOver { to: carol.me() },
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
    };
    let hand_to_carol = || OwnerChange::HandOver { to: carol.me() };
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
            change: OwnerChange::HandOver { to: carol.me() },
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

/// Until owner deletes can name their parent, an owner with a linked device
/// is told plainly that deleting others' messages isn't available yet; an
/// owner with one device deletes as before.
#[tokio::test(flavor = "multi_thread")]
async fn deleting_others_messages_is_refused_only_for_an_owner_with_a_linked_device() {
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

    let refused = bob.delete_message(&first_message(&bob, &bobs)).unwrap_err();
    carol.delete_message(&first_message(&carol, &carols)).unwrap();

    assert!(
        format!("{refused:#}").contains("isn't available yet while you have a linked device"),
        "{refused:#}"
    );
    sync_all(&[&carol, &dave]).await;
    assert!(dave.messages(&carols, None, 10).unwrap().is_empty());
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
                change: OwnerChange::HandOver { to: carol.me() },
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
                change: OwnerChange::HandOver { to: carol.me() },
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
            },
        },
    );
    let add_op = op_of(&add, &bob);
    let hand_back = owner.seal_private(
        &key,
        PrivateOp::Owner {
            after: add_op,
            change: OwnerChange::HandOver { to: carol.me() },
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
            change: OwnerChange::HandOver { to: dave.me() },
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
            change: OwnerChange::HandOver { to: carol.me() },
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
        state.store.execute_for_test(&format!(
            "PRAGMA user_version = {}",
            crate::storage::migration_count() - 1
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
