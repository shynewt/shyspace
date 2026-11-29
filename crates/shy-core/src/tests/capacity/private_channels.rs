//! A long-lived private channel: how a member's rebuild and the key
//! lookups grow with its owner ops, key generations and messages, and with
//! junk keys a member left.

use super::{median_time, ms, scaled, timed};
use crate::tests::{
    private_attacks::{forged_grant, four_members, newest_key},
    support::*,
};

const OWED_IN_ONE_PASS: usize = 10;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "capacity probe; run with --ignored"]
async fn a_member_rebuilds_a_long_private_channel() {
    let messages = scaled(2_000);
    let rotations = scaled(100);
    let junk_keys = scaled(2_000);
    let started = std::time::Instant::now();
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    println!("members ready after {}", ms(started.elapsed()));
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    let every = (messages / rotations).max(1);
    for index in 0..messages {
        if index % every == 0 {
            bob.rotate_private_channel_key(&channel).unwrap();
        }
        bob.send_message(&channel, &format!("message {index}"), None)
            .unwrap();
    }
    println!("written after {}", ms(started.elapsed()));
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    println!("synced after {}", ms(started.elapsed()));
    let ((), rebuild_without_junk) = timed(|| {
        let state = carol.state();
        state
            .store
            .atomically(|store| store.rebuild_views(carol.apply_context()))
            .unwrap()
    });
    let mut forger = Forger::new(&dave);
    for _ in 0..junk_keys {
        let junk = crate::private::crypto::new_channel_key();
        carol
            .receive(forger.seal(forged_grant(&dave, &carol, &channel, 1, junk)))
            .unwrap();
    }
    println!("junk keys granted after {}", ms(started.elapsed()));
    let sending_generation = newest_key(&carol, &channel).generation;
    let state = carol.state();
    let store = &state.store;
    let generations = store.latest_generation(&channel).unwrap();
    let held = store.channel_keys(Some(&channel)).unwrap().len();
    assert_eq!(sending_generation, generations);

    let ((), rebuild) = timed(|| {
        store
            .atomically(|store| store.rebuild_views(carol.apply_context()))
            .unwrap()
    });
    let newest = median_time(|| store.holds_newest_key(&channel).unwrap());
    let end = store.next_position(&channel).unwrap();
    let before_end = median_time(|| store.holds_keys_announced_before(&channel, end).unwrap());
    let vouched = median_time(|| store.vouched_keys(&channel).unwrap());
    // However many better branches arrive in one pass, the views rebuild once.
    for _ in 0..OWED_IN_ONE_PASS {
        store.owe_view_rebuild().unwrap();
    }
    let (changed, owed) = timed(|| store.finish_view_work(carol.apply_context()).unwrap());
    assert!(changed);
    assert!(!store.has_view_rebuild_pending().unwrap());

    assert!(store.holds_newest_key(&channel).unwrap());
    assert_eq!(store.latest_generation(&channel).unwrap(), generations);
    println!(
        "private channel: {messages} messages, {generations} key generations, {held} keys held \
         ({junk_keys} junk): rebuild {} ({} before the junk keys), {OWED_IN_ONE_PASS} rebuilds owed in one pass done in {}, \
         holds newest key {}, holds keys before the end {}, vouched keys {}",
        ms(rebuild),
        ms(rebuild_without_junk),
        ms(owed),
        ms(newest),
        ms(before_end),
        ms(vouched)
    );
}

/// Owner ops alone: how a member's receiving and rebuilding grow with a
/// channel's chain of owner ops, which any owner can make long. The owner
/// deletes the same message over and over, so no key is announced and the
/// keys held don't grow.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "capacity probe; run with --ignored"]
async fn a_member_follows_a_long_chain_of_owner_ops() {
    let deletes = scaled(2_000);
    let (_root, _bucket, admin, bob, carol, _dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.send_message(&channel, "deleted again and again", None)
        .unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let first = newest_key(&carol, &channel);
    let message = carol.messages(&channel, None, 1).unwrap()[0].id.clone();
    let mut forger = Forger::new(&bob);
    let ops: Vec<_> = (0..deletes as u64)
        .map(|index| {
            forger.seal_private(
                &first,
                crate::private::ops::PrivateOp::OwnerDelete {
                    id: message.clone(),
                    position: index + 2,
                },
            )
        })
        .collect();

    let ((), receive) = timed(|| {
        for envelope in ops {
            carol.receive(envelope).unwrap();
        }
    });
    let state = carol.state();
    let store = &state.store;
    assert_eq!(store.next_position(&channel).unwrap(), deletes as u64 + 2);

    let ((), rebuild) = timed(|| {
        store
            .atomically(|store| store.rebuild_views(carol.apply_context()))
            .unwrap()
    });
    assert_eq!(store.next_position(&channel).unwrap(), deletes as u64 + 2);
    println!(
        "owner chain: {deletes} owner ops under one key: received in {}, rebuild {}",
        ms(receive),
        ms(rebuild)
    );
}

/// Owner ops kept behind a key the member lacks: the chain stops at the new
/// key, and each op kept below it mustn't make the member choose again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "capacity probe; run with --ignored"]
async fn a_member_keeps_owner_ops_behind_a_key_it_lacks() {
    let rotations = scaled(2_000);
    let (_root, _bucket, admin, bob, carol, _dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let first = newest_key(&carol, &channel);
    let mut after = {
        let (device, seq) = carol.state().store.position_origin(&channel, 1).unwrap().unwrap();
        crate::private::ops::OpRef { device, seq }
    };
    let mut forger = Forger::new(&bob);
    let ops: Vec<_> = (0..rotations as u64)
        .map(|index| {
            let envelope = forger.seal_private(
                &first,
                crate::private::ops::PrivateOp::Owner {
                    after,
                    change: crate::private::ops::OwnerChange::Rotate {
                        generation: index + 2,
                        commitment: crate::private::crypto::commitment(
                            &crate::private::crypto::new_channel_key(),
                        ),
                    },
                },
            );
            after = crate::private::ops::OpRef {
                device: bob.me(),
                seq: envelope.seq,
            };
            envelope
        })
        .collect();

    let ((), receive) = timed(|| {
        for envelope in ops {
            carol.receive(envelope).unwrap();
        }
    });
    let state = carol.state();
    assert_eq!(state.store.owner_try_count(&channel).unwrap(), rotations + 1);
    assert_eq!(
        state.store.next_position(&channel).unwrap(),
        3,
        "stopped at the first new key"
    );
    println!(
        "behind a lacked key: {rotations} owner ops kept in {}",
        ms(receive)
    );
}

/// Honest rotations: each grants a new key, so the keys a member holds
/// grow with them, and matching each sealed op mustn't try them all.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "capacity probe; run with --ignored"]
async fn a_member_follows_honest_rotations() {
    let rotations = scaled(2_000);
    let (_root, _bucket, admin, bob, carol, _dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    for _ in 0..rotations {
        bob.rotate_private_channel_key(&channel).unwrap();
    }
    sync_all(&[&admin, &bob]).await;

    let started = std::time::Instant::now();
    sync_all(&[&carol]).await;
    let receive = started.elapsed();
    let state = carol.state();
    let store = &state.store;
    assert_eq!(store.latest_generation(&channel).unwrap(), rotations as u64 + 1);
    let ((), rebuild) = timed(|| {
        store
            .atomically(|store| store.rebuild_views(carol.apply_context()))
            .unwrap()
    });
    assert_eq!(store.latest_generation(&channel).unwrap(), rotations as u64 + 1);
    println!(
        "honest rotations: {rotations}: received in {}, rebuild {}",
        ms(receive),
        ms(rebuild)
    );
}
