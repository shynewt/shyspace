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
    let listed = writes(&phone);
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;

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
