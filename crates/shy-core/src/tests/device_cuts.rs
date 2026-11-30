//! Cuts per device: each of a person's devices starts and ends its time in
//! a private channel, and its ownership, at its own point in its log.
//! Linked devices' own private ops don't count yet, so these check what the
//! rules say about a linked device's ops at given seqs.

use super::{
    owner_tree::{chosen_op, invitee, keep_by_hand},
    private_attacks::{four_members, newest_key},
    support::*,
};
use crate::{
    Workspace,
    private::ops::{OpRef, OwnerChange, PrivateOp},
};

/// Writes a public message from `device`, so its log moves on; returns its
/// seq.
fn writes(device: &Workspace) -> u64 {
    device.send_message("general", "moving on", None).unwrap();
    device.state().store.last_seq(&device.me()).unwrap()
}

fn is_covered(viewer: &Workspace, channel: &str, device: &Workspace, seq: u64, generation: u64) -> bool {
    viewer
        .state()
        .store
        .is_covered(channel, &device.me(), seq, generation)
        .unwrap()
}

/// A linked device's ops count in a channel only after the seq its add
/// listed for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_siblings_ops_count_only_after_its_cut_in_the_add() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("carols-phone"), &bucket).await;
    writes(&phone);
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    // What Bob holds of the phone's log is what his creation lists.
    let listed = bob.state().store.last_seq(&phone.me()).unwrap();

    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();

    assert!(!is_covered(&bob, &channel, &phone, listed, 1));
    assert!(is_covered(&bob, &channel, &phone, listed + 1, 1));
}

/// A channel made before anyone linked a device (its creation and adds in
/// the old numbered form, as an earlier version wrote them) takes in a
/// device its members link later, from its first op, with nobody adding
/// them again; a rebuild, as an upgrade brings, agrees.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_linked_after_the_add_counts_from_its_first_op() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    for position in [1, 2] {
        let op = chosen_op(&bob, &channel, position);
        let kept = bob.state().store.owner_try(&channel, &op).unwrap().unwrap();
        assert!(
            matches!(kept.body.op, PrivateOp::Create { .. } | PrivateOp::Add { .. }),
            "written in the old form"
        );
    }

    let carols_phone = link_device(&admin, &carol, &root.path().join("carols-phone"), &bucket).await;
    let daves_phone = link_device(&admin, &dave, &root.path().join("daves-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &carols_phone, &daves_phone]).await;

    for phone in [&carols_phone, &daves_phone] {
        assert!(is_covered(&bob, &channel, phone, 1, 1));
    }
    bob.state().store.owe_view_rebuild().unwrap();
    bob.finish_view_work().unwrap();
    for phone in [&carols_phone, &daves_phone] {
        assert!(is_covered(&bob, &channel, phone, 1, 1), "and after a rebuild");
    }
}

/// A device that existed when its person was added, but that the add
/// didn't list, doesn't count in that time.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_left_out_of_the_add_doesnt_count() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("carols-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    let channel = bob.create_private_channel("plans", &[dave.my_id()]).unwrap();
    sync_all(&[&bob, &dave]).await;

    let first = newest_key(&dave, &channel);
    dave.receive(Forger::new(&bob).seal_private(
        &first,
        PrivateOp::Owner {
            after: chosen_op(&dave, &channel, 1),
            change: OwnerChange::Add {
                invitee: invitee(&carol, &dave),
                from_generation: 1,
                siblings: Vec::new(),
            },
        },
    ))
    .unwrap();

    let carols_next = dave.state().store.last_seq(&carol.me()).unwrap() + 1;
    assert!(is_covered(&dave, &channel, &carol, carols_next, 1));
    for seq in [1, 100] {
        assert!(!is_covered(&dave, &channel, &phone, seq, 1));
    }
}

/// A removal ends every device's time at its listed seq; a device linked
/// after it counts for none of that time.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_removal_no_device_counts_a_later_linked_one_included() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("carols-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    let inside = writes(&phone);
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;

    bob.remove_from_private_channel(&channel, &carol.my_id()).unwrap();
    let after = writes(&phone);
    let tablet = link_device(&admin, &carol, &root.path().join("carols-tablet"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone, &tablet]).await;

    assert!(is_covered(&bob, &channel, &phone, inside, 1));
    assert!(!is_covered(&bob, &channel, &phone, after, 1));
    for seq in [1, 100] {
        assert!(!is_covered(&bob, &channel, &tablet, seq, 1));
    }
}

/// A leave from one device ends its person's time on every device, at the
/// seqs it listed for its siblings.
#[tokio::test(flavor = "multi_thread")]
async fn leaving_on_one_device_ends_it_on_all() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("carols-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    let inside = writes(&phone);
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;

    carol.leave_private_channel(&channel).unwrap();
    let after = writes(&phone);
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;

    assert!(is_covered(&dave, &channel, &phone, inside, 1));
    assert!(!is_covered(&dave, &channel, &phone, after, 1));
}

/// Adding someone again starts a new time for each of their devices, after
/// the seqs the new add lists.
#[tokio::test(flavor = "multi_thread")]
async fn adding_someone_again_starts_a_new_time_for_every_device() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("carols-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    bob.remove_from_private_channel(&channel, &carol.my_id()).unwrap();
    let between = writes(&phone);
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;

    bob.add_to_private_channel(&channel, &carol.my_id()).unwrap();
    let again = writes(&phone);
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;

    assert!(!is_covered(&bob, &channel, &phone, between, 2));
    assert!(is_covered(&bob, &channel, &phone, again, 2));
}

/// After a hand-over, none of the old owner's devices deletes others'
/// messages: each one's ownership ended at the seq the hand-over listed.
#[tokio::test(flavor = "multi_thread")]
async fn an_old_owner_cannot_delete_after_handing_over() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    let owning = writes(&phone);
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    dave.send_message(&channel, "Dave's message", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;

    bob.hand_over_private_channel(&channel, &carol.my_id()).unwrap();
    let handed = writes(&phone);
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    let owned = |device: &Workspace, seq: u64| {
        carol
            .state()
            .store
            .owned_when(&channel, &device.me(), seq)
            .unwrap()
    };
    assert!(owned(&phone, owning));
    assert!(!owned(&phone, handed));

    let id = carol.messages(&channel, None, 10).unwrap()[0].id.clone();
    let key = newest_key(&carol, &channel);
    carol
        .receive(Forger::new(&bob).seal_private(&key, PrivateOp::OwnerDeleteMessage { id }))
        .unwrap();
    assert_eq!(
        carol.messages(&channel, None, 10).unwrap().len(),
        1,
        "Bob's late delete doesn't count"
    );
}

/// An owner's delete takes no place in the owner log, so a branch that
/// wins later doesn't bring the message back.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_message_stays_deleted_when_another_branch_wins() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    let _phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.send_message(&channel, "Carol's message", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    bob.add_to_private_channel(&channel, &admin.my_id()).unwrap();
    let id = bob.messages(&channel, None, 10).unwrap()[0].id.clone();
    bob.delete_message(&id).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    assert!(dave.messages(&channel, None, 10).unwrap().is_empty());

    // A longer branch from the creation without that add: its start kept
    // by hand on Carol's op, then an add of Bob's under it.
    let creation = chosen_op(&dave, &channel, 1);
    let carols_op = OpRef {
        device: carol.me(),
        seq: dave.state().store.last_seq(&carol.me()).unwrap(),
    };
    keep_by_hand(
        &dave,
        &channel,
        carols_op,
        creation,
        OwnerChange::Add {
            invitee: invitee(&admin, &dave),
            from_generation: 1,
            siblings: Vec::new(),
        },
    );
    let first = newest_key(&dave, &channel);
    dave.receive(Forger::new(&bob).seal_private(
        &first,
        PrivateOp::Owner {
            after: carols_op,
            change: OwnerChange::Add {
                invitee: invitee(&erin, &dave),
                from_generation: 1,
                siblings: Vec::new(),
            },
        },
    ))
    .unwrap();
    dave.finish_view_work().unwrap();
    assert_eq!(chosen_op(&dave, &channel, 2), carols_op, "the other branch won");

    assert!(dave.messages(&channel, None, 10).unwrap().is_empty());
}

/// Someone who has had ten devices over time (nine since removed) is
/// listed by their current devices only, so an honest add never meets the
/// cap; and a device removed from the workspace during the time keeps what
/// it wrote in it when its person is removed later.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_who_had_ten_devices_is_listed_by_their_current_ones() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    // Nine devices Carol links and loses, one after another. The admin's
    // app allows five links a day: each link's time is moved back.
    for index in 0..9 {
        let lost = link_device(
            &admin,
            &carol,
            &root.path().join(format!("lost-{index}")),
            &bucket,
        )
        .await;
        admin
            .state()
            .store
            .execute_for_test("UPDATE devices SET added_ms = added_ms - 2 * 86400000");
        admin.remove_devices(&[lost.my_device_id()]).await.unwrap();
        sync_all(&[&admin, &carol]).await;
    }
    let phone = link_device(&admin, &carol, &root.path().join("carols-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    assert_eq!(bob.state().store.devices_of(&carol.me()).unwrap().len(), 11);

    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    let inside = writes(&phone);
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    assert!(super::private_attacks::members_of(&bob, &channel).contains(&carol.my_id()));
    assert!(is_covered(&dave, &channel, &phone, inside, 1));

    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    bob.remove_from_private_channel(&channel, &carol.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    assert!(
        is_covered(&dave, &channel, &phone, inside, 1),
        "kept after both removals"
    );
}

#[derive(Clone, Copy)]
enum Logs {
    OldOwnerFirst,
    NewOwnerFirst,
}

/// What Carol shows after Bob hands the channel to Dave, Dave deletes
/// Carol's message and hands it back, and Bob deletes Dave's, Carol getting
/// their logs in `order`; then again after a rebuild.
async fn deletes_across_hand_overs(order: Logs) -> [(Vec<String>, bool); 2] {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let _phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.send_message(&channel, "Carol's message", None).unwrap();
    dave.send_message(&channel, "Dave's message", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let message_id = |member: &Workspace, text: &str| {
        member
            .messages(&channel, None, 10)
            .unwrap()
            .into_iter()
            .find(|message| message.text == text)
            .unwrap()
            .id
    };
    let seen_from = |author: &Workspace| carol.state().store.last_seq(&author.me()).unwrap() + 1;
    let (bob_from, dave_from) = (seen_from(&bob), seen_from(&dave));

    bob.hand_over_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&bob, &dave]).await;
    dave.delete_message(&message_id(&dave, "Carol's message"))
        .unwrap();
    dave.hand_over_private_channel(&channel, &bob.my_id()).unwrap();
    sync_all(&[&bob, &dave]).await;
    bob.delete_message(&message_id(&bob, "Dave's message")).unwrap();

    let log_of = |author: &Workspace, from: u64| {
        let state = author.state();
        let last = state.store.last_seq(&author.me()).unwrap();
        state.store.envelopes_between(&author.me(), from, last).unwrap()
    };
    let (bobs, daves) = (log_of(&bob, bob_from), log_of(&dave, dave_from));
    let logs = match order {
        Logs::OldOwnerFirst => [bobs, daves],
        Logs::NewOwnerFirst => [daves, bobs],
    };
    for envelope in logs.into_iter().flatten() {
        carol.receive(envelope).unwrap();
    }
    carol.finish_view_work().unwrap();
    let shown = |carol: &Workspace| {
        let texts = carol
            .messages(&channel, None, 10)
            .unwrap()
            .into_iter()
            .map(|message| message.text)
            .collect();
        let is_bobs = super::private_attacks::owner(carol, &channel) == Some(bob.my_id());
        (texts, is_bobs)
    };
    let before = shown(&carol);
    carol.state().store.owe_view_rebuild().unwrap();
    carol.finish_view_work().unwrap();
    [before, shown(&carol)]
}

/// Deletes by successive owners count by ownership whichever log arrives
/// first, and a rebuild agrees.
#[tokio::test(flavor = "multi_thread")]
async fn deletes_across_hand_overs_count_in_any_order() {
    for order in [Logs::OldOwnerFirst, Logs::NewOwnerFirst] {
        for (texts, is_bobs) in deletes_across_hand_overs(order).await {
            assert!(texts.is_empty(), "{texts:?}");
            assert!(is_bobs, "handed back to Bob");
        }
    }
}

fn owned(viewer: &Workspace, channel: &str, device: &Workspace, seq: u64) -> bool {
    viewer
        .state()
        .store
        .owned_when(channel, &device.me(), seq)
        .unwrap()
}

/// Ownership starts just after the creation for its creator, takes in an
/// owner device linked later from its first op, and a hand-over ends it
/// for an owner device it left out from that device's start.
#[tokio::test(flavor = "multi_thread")]
async fn ownership_cuts_follow_each_owner_device() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let created = chosen_op(&carol, &channel, 1).seq;
    assert!(
        !owned(&carol, &channel, &bob, created - 1),
        "not at the start seq itself"
    );
    assert!(owned(&carol, &channel, &bob, created));

    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    let phones = writes(&phone);
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    assert!(owned(&carol, &channel, &phone, phones), "linked after the start");

    let key = newest_key(&carol, &channel);
    let carols_last = carol.state().store.last_seq(&carol.me()).unwrap();
    carol
        .receive(Forger::new(&bob).seal_private(
            &key,
            PrivateOp::Owner {
                after: chosen_op(&carol, &channel, 1),
                change: OwnerChange::HandOver {
                    to: carol.me(),
                    old_siblings: Vec::new(),
                    new_devices: vec![crate::private::ops::DeviceCut {
                        device: carol.me(),
                        seq: carols_last,
                    }],
                },
            },
        ))
        .unwrap();
    assert!(
        !owned(&carol, &channel, &phone, phones),
        "left out of the hand-over's end list"
    );
}

/// A numbered hand-over (written before anyone linked a device) starts the
/// new owner's device from its first op; a device linked after an
/// ownership ended holds none of it.
#[tokio::test(flavor = "multi_thread")]
async fn an_ended_ownership_holds_no_device_linked_after_it() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    bob.hand_over_private_channel(&channel, &carol.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let handed = chosen_op(&dave, &channel, 2);
    let kept = dave.state().store.owner_try(&channel, &handed).unwrap().unwrap();
    assert!(
        matches!(kept.body.op, PrivateOp::HandOver { .. }),
        "a numbered hand-over"
    );
    assert!(owned(&dave, &channel, &carol, 1));

    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    assert!(!owned(&dave, &channel, &phone, 1));
}

/// A removal ends the time of a device it leaves out from that device's
/// start, and of one it lists below its start at that start.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_ends_the_time_of_every_current_device() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("carols-phone"), &bucket).await;
    writes(&phone);
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    let started = bob.state().store.last_seq(&phone.me()).unwrap();
    let [left_out, listed_low] = ["plans", "trips"].map(|name| {
        bob.create_private_channel(name, &[carol.my_id(), dave.my_id()])
            .unwrap()
    });
    let inside = writes(&phone);
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    assert!(is_covered(&dave, &left_out, &phone, inside, 1));

    let mut owner = Forger::new(&bob);
    for (channel, siblings) in [
        (&left_out, Vec::new()),
        (
            &listed_low,
            vec![crate::private::ops::DeviceCut {
                device: phone.me(),
                seq: started - 1,
            }],
        ),
    ] {
        let key = newest_key(&dave, channel);
        let next = crate::private::crypto::new_channel_key();
        let carols_last = dave.state().store.last_seq(&carol.me()).unwrap();
        dave.receive(owner.seal_private(
            &key,
            PrivateOp::Owner {
                after: chosen_op(&dave, channel, 1),
                change: OwnerChange::Remove {
                    member: carol.me(),
                    last_seq: carols_last,
                    generation: 2,
                    commitment: crate::private::crypto::commitment(&next),
                    siblings,
                },
            },
        ))
        .unwrap();
    }

    assert!(
        !is_covered(&dave, &left_out, &phone, inside, 1),
        "left out of the removal"
    );
    assert!(
        !is_covered(&dave, &listed_low, &phone, inside, 1),
        "listed below its start"
    );
}

/// Devices listed in an op are those current in the epoch it's sealed in:
/// one read before a link landed is read again, so the new device isn't
/// left out.
#[tokio::test(flavor = "multi_thread")]
async fn devices_read_before_a_link_are_read_again() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("carols-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;

    bob.inner
        .stale_present_once
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    let inside = writes(&phone);
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;

    assert!(is_covered(&bob, &channel, &phone, inside, 1));
}

/// A hand-over must start every device the new owner has: one leaving a
/// device out counts for nothing, so no owner is left without rights on a
/// device of theirs.
#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_leaving_out_a_device_of_the_new_owner_is_void() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let _phone = link_device(&admin, &carol, &root.path().join("carols-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    let key = newest_key(&dave, &channel);
    let carols_last = dave.state().store.last_seq(&carol.me()).unwrap();
    dave.receive(Forger::new(&bob).seal_private(
        &key,
        PrivateOp::Owner {
            after: chosen_op(&dave, &channel, 1),
            change: OwnerChange::HandOver {
                to: carol.me(),
                old_siblings: Vec::new(),
                new_devices: vec![crate::private::ops::DeviceCut {
                    device: carol.me(),
                    seq: carols_last,
                }],
            },
        },
    ))
    .unwrap();

    assert_eq!(super::private_attacks::owner(&dave, &channel), Some(bob.my_id()));
}

/// Someone whose first device is removed is still in the workspace through
/// another: their channels keep them, their DMs grant to them, and their
/// huddles let them in.
#[tokio::test(flavor = "multi_thread")]
async fn removing_a_persons_first_device_keeps_them_in_private_channels_dms_and_huddles() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("carols-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    let dm = bob.open_dm(&[carol.my_id(), dave.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;

    admin.remove_devices(&[carol.my_device_id()]).await.unwrap();
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &dave, &phone]).await;
    }

    assert!(
        super::private_attacks::members_of(&bob, &channel).contains(&carol.my_id()),
        "the owner's upkeep keeps her"
    );
    let workspace_members = bob.current_members().unwrap();
    let (allowed, _) = crate::huddle::rules::huddle_members(&bob.state().store, &dm, &workspace_members)
        .unwrap()
        .unwrap();
    assert!(allowed.contains(&phone.me()), "her DM's huddle lets her phone in");
    assert!(!allowed.contains(&carol.me()), "and not her removed first device");
    // Her removed laptop, which hasn't heard yet, joins the DM's huddle:
    // nobody takes its beacon.
    use crate::huddle::beacon::{Beacon, BeaconBody, BeaconState, MEDIA_WIRE, Reach};
    let beacon = Beacon::sign(
        &carol.inner.identity,
        &carol.inner.config.workspace_id,
        BeaconBody {
            member: carol.me(),
            endpoint: carol.me(),
            channel: dm.clone(),
            session: [9; 16],
            seq: 0,
            sent_ms: crate::ops::now_ms().unwrap(),
            state: BeaconState::Joined {
                camera: false,
                screen: false,
                reach: Reach::Direct,
            },
            media_wire: MEDIA_WIRE,
        },
    )
    .unwrap();
    let refused = bob
        .receive_beacon(&beacon, crate::workspace::Via::Direct(carol.me()))
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains("may not be in this huddle"),
        "{refused:#}"
    );
    // Dave's first message in the DM makes his key for it, granted to her too.
    dave.send_message(&dm, "hello", None).unwrap();
    let wraps = {
        let state = dave.state();
        let last = state.store.last_seq(&dave.me()).unwrap();
        (1..=last)
            .rev()
            .find_map(
                |seq| match state.store.stored_op(&dave.me(), seq).unwrap().body.op {
                    crate::ops::Op::KeyGrant { wraps } => Some(wraps.len()),
                    _ => None,
                },
            )
            .unwrap()
    };
    assert_eq!(wraps, 3, "Bob, Carol and Dave");
    // And anyone can still open a DM with her.
    dave.open_dm(&[carol.my_id()]).unwrap();
}

/// An owner hands a channel to someone whose first device is gone: the
/// hand-over names the person, who is still in the workspace by their phone.
#[tokio::test(flavor = "multi_thread")]
async fn a_channel_can_be_handed_to_someone_whose_first_device_is_gone() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &dave, &root.path().join("daves-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    admin.remove_devices(&[dave.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob, &carol, &phone]).await;

    bob.hand_over_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &phone]).await;

    assert_eq!(
        super::private_attacks::owner(&carol, &channel),
        Some(dave.my_id())
    );
}
