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
/// starts each new key under the first one, so the keys held don't grow.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "capacity probe; run with --ignored"]
async fn a_member_follows_a_long_chain_of_owner_ops() {
    let rotations = scaled(2_000);
    let (_root, _bucket, admin, bob, carol, _dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let first = newest_key(&carol, &channel);
    let mut forger = Forger::new(&bob);
    let ops: Vec<_> = (0..rotations as u64)
        .map(|index| {
            forger.seal_private(
                    &first,
                    crate::private::ops::PrivateOp::Rotate {
                        generation: index + 2,
                        commitment: crate::private::crypto::commitment(
                            &crate::private::crypto::new_channel_key(),
                        ),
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
    assert_eq!(store.latest_generation(&channel).unwrap(), rotations as u64 + 1);

    let ((), rebuild) = timed(|| {
        store
            .atomically(|store| store.rebuild_views(carol.apply_context()))
            .unwrap()
    });
    assert_eq!(store.latest_generation(&channel).unwrap(), rotations as u64 + 1);
    println!(
        "owner chain: {rotations} rotations under one key: received in {}, rebuild {}",
        ms(receive),
        ms(rebuild)
    );
}
