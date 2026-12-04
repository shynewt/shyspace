//! Private channels, DMs and Notes across a person's devices: any of them
//! acts as the person.

use super::{
    private_attacks::{
        forged_grant, forged_rotation, four_members, members_of, newest_key, own_last_seq, owner,
    },
    support::*,
};
use crate::{
    Workspace,
    ops::Envelope,
    private::{
        crypto::{commitment, new_channel_key},
        ids::private_channel_id_listing_devices,
        ops::{DeviceCut, FirstMember, Invitee, OwnerChange, PrivateOp},
    },
    storage::StoredKey,
    views::Management,
};

fn texts(member: &Workspace, channel: &str) -> Vec<String> {
    member
        .messages(channel, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect()
}

fn invited(member: &Workspace, channel: &str) -> Vec<String> {
    member.private_members(channel).unwrap().invited
}

fn rebuild(member: &Workspace) {
    member.state().store.owe_view_rebuild().unwrap();
    member.finish_view_work().unwrap();
}

async fn settle(members: &[&Workspace]) {
    for _ in 0..2 {
        sync_all(members).await;
    }
    for member in members {
        member.finish_view_work().unwrap();
    }
}

/// An owner's linked device is the owner too: it can't leave without a
/// hand-over, and it deletes others' messages. Only the device managing the
/// channel changes who's in it, its keys or its owner; the others are told
/// so plainly.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_managing_device_of_an_owner_changes_their_channel() {
    let (root, bucket, admin, bob, carol, _dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[admin.my_id()]).unwrap();
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let everyone = [&admin, &bob, &carol, &phone];
    settle(&everyone).await;
    assert!(phone.private_members(&channel).unwrap().is_owner);
    let refused = phone.leave_private_channel(&channel).unwrap_err();
    assert_eq!(refused.to_string(), "hand the channel over before leaving it");
    let not_managing = "This channel is managed from another of your devices.";
    for refused in [
        phone.add_to_private_channel(&channel, &carol.my_id()),
        phone.remove_from_private_channel(&channel, &admin.my_id()),
        phone.rotate_private_channel_key(&channel),
        phone.hand_over_private_channel(&channel, &carol.my_id()),
    ] {
        assert_eq!(refused.unwrap_err().to_string(), not_managing);
    }

    admin.send_message(&channel, "from admin", None).unwrap();
    bob.add_to_private_channel(&channel, &carol.my_id()).unwrap();
    settle(&everyone).await;
    assert!(members_of(&carol, &channel).contains(&carol.my_id()));
    let from_admin = admin.messages(&channel, None, 50).unwrap().remove(0).id;
    phone.delete_message(&from_admin).unwrap();
    bob.remove_from_private_channel(&channel, &admin.my_id()).unwrap();
    settle(&everyone).await;
    for member in [&bob, &carol] {
        assert!(!texts(member, &channel).contains(&"from admin".to_string()));
        assert!(!members_of(member, &channel).contains(&admin.my_id()));
    }

    bob.hand_over_private_channel(&channel, &carol.my_id()).unwrap();
    settle(&everyone).await;
    for member in [&bob, &carol, &phone] {
        assert_eq!(owner(member, &channel), Some(carol.my_id()));
    }
    assert!(!bob.private_members(&channel).unwrap().is_owner);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_persons_devices_edit_and_delete_each_others_messages() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let channel = admin.create_private_channel("plans", &[bob.my_id()]).unwrap();
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let everyone = [&admin, &bob, &phone];
    settle(&everyone).await;

    let from_bob = bob.send_message(&channel, "from the laptop", None).unwrap();
    let from_phone = phone.send_message(&channel, "from the phone", None).unwrap();
    settle(&everyone).await;
    phone.edit_message(&from_bob, "edited on the phone").unwrap();
    bob.delete_message(&from_phone).unwrap();
    settle(&everyone).await;

    for member in everyone {
        assert_eq!(texts(member, &channel), ["edited on the phone"]);
    }
}

/// A DM is between people: a phone opens the same DM as its laptop and
/// writes with the key the laptop made rather than grant another.
#[tokio::test(flavor = "multi_thread")]
async fn a_persons_devices_share_one_dm_and_its_key() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let everyone = [&admin, &bob, &phone];
    settle(&everyone).await;
    let dm = bob.open_dm(&[admin.my_id()]).unwrap();
    settle(&everyone).await;

    assert_eq!(phone.open_dm(&[admin.my_id()]).unwrap(), dm);
    phone.send_message(&dm, "from the phone", None).unwrap();
    settle(&everyone).await;
    assert_eq!(texts(&admin, &dm), ["from the phone"]);
    assert_eq!(phone.state().store.channel_keys(Some(&dm)).unwrap().len(), 1);
}

/// A channel a phone creates counts every current device of its person.
#[tokio::test(flavor = "multi_thread")]
async fn a_channel_a_phone_creates_counts_all_its_persons_devices() {
    let (root, bucket, admin, bob, carol, _dave) = four_members().await;
    let tablet = link_device(&admin, &bob, &root.path().join("tablet"), &bucket).await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let everyone = [&admin, &bob, &carol, &tablet, &phone];
    settle(&everyone).await;
    let channel = phone.create_private_channel("plans", &[carol.my_id()]).unwrap();
    settle(&everyone).await;

    for (device, text) in [(&bob, "laptop"), (&tablet, "tablet"), (&phone, "phone")] {
        device.send_message(&channel, text, None).unwrap();
    }
    settle(&everyone).await;
    let mut shown = texts(&carol, &channel);
    shown.sort();
    assert_eq!(shown, ["laptop", "phone", "tablet"]);
}

/// Which of the person's devices shows they read the channel first, and in
/// what order those ops arrive.
#[derive(Clone, Copy, Debug)]
enum JoinOrder {
    PhoneSeesTheLaptopsBeforeReading,
    PhonesBeforeTheLaptops,
    LaptopsBeforeThePhones,
}

/// A person joins once: their first device's Joined and their phone's
/// count the same, whichever arrives first, and a rebuild agrees.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_joins_once_whichever_device_shows_it() {
    for order in [
        JoinOrder::PhoneSeesTheLaptopsBeforeReading,
        JoinOrder::PhonesBeforeTheLaptops,
        JoinOrder::LaptopsBeforeThePhones,
    ] {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
        settle(&[&admin, &bob, &phone]).await;
        let channel = admin.create_private_channel("plans", &[bob.my_id()]).unwrap();
        let hello = admin.send_message(&channel, "hello", None).unwrap();
        settle(&[&admin, &bob, &phone]).await;
        assert_eq!(invited(&admin, &channel), [bob.my_id()], "{order:?}");

        bob.mark_read(&channel, &hello).unwrap();
        bob.tend_private_channels().unwrap();
        match order {
            JoinOrder::PhoneSeesTheLaptopsBeforeReading => {
                bob.sync().await;
                phone.sync().await;
                phone.finish_view_work().unwrap();
                phone.mark_read(&channel, &hello).unwrap();
                let next_seq = phone.state().store.next_seq(&phone.me()).unwrap();
                phone.tend_private_channels().unwrap();
                assert_eq!(
                    phone.state().store.next_seq(&phone.me()).unwrap(),
                    next_seq,
                    "the phone writes no Joined of its own"
                );
                admin.sync().await;
            }
            JoinOrder::PhonesBeforeTheLaptops | JoinOrder::LaptopsBeforeThePhones => {
                phone.mark_read(&channel, &hello).unwrap();
                phone.tend_private_channels().unwrap();
                let (first, second) = match order {
                    JoinOrder::PhonesBeforeTheLaptops => (&phone, &bob),
                    _ => (&bob, &phone),
                };
                first.sync().await;
                admin.sync().await;
                admin.finish_view_work().unwrap();
                assert!(invited(&admin, &channel).is_empty(), "{order:?}");
                second.sync().await;
                admin.sync().await;
            }
        }
        admin.finish_view_work().unwrap();
        assert!(invited(&admin, &channel).is_empty(), "{order:?}");
        assert!(members_of(&admin, &channel).contains(&bob.my_id()), "{order:?}");
        rebuild(&admin);
        assert!(invited(&admin, &channel).is_empty(), "{order:?} after a rebuild");
    }
}

/// When a channel's owner is removed and the next in line has a linked
/// device, their first device claims for them and manages the channel; the
/// linked one waits for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_successors_first_device_claims_for_its_person() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("phone"), &bucket).await;
    settle(&[&admin, &bob, &carol, &dave, &phone]).await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    settle(&[&admin, &bob, &carol, &dave, &phone]).await;

    admin.remove_member(&bob.my_id()).await.unwrap();
    // While Carol's first device is away, her phone doesn't claim.
    settle(&[&admin, &dave, &phone]).await;
    for member in [&dave, &phone] {
        assert_eq!(owner(member, &channel), Some(bob.my_id()));
    }
    settle(&[&admin, &carol, &dave, &phone]).await;
    for member in [&carol, &dave, &phone] {
        assert_eq!(owner(member, &channel), Some(carol.my_id()));
        assert_eq!(
            member.state().store.managing_device(&channel).unwrap(),
            Some(carol.me())
        );
    }
    assert!(carol.private_members(&channel).unwrap().is_owner);
    carol.add_to_private_channel(&channel, &admin.my_id()).unwrap();
    settle(&[&admin, &carol, &dave, &phone]).await;
    assert!(members_of(&dave, &channel).contains(&admin.my_id()));
}

/// A person who leaves from their phone leaves on every device: what their
/// devices wrote before stays, and what the laptop writes after the phone's
/// cut of it doesn't count, whichever arrives first, and after a rebuild.
#[tokio::test(flavor = "multi_thread")]
async fn leaving_from_a_phone_ends_the_persons_time() {
    for is_leave_first in [true, false] {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let channel = admin.create_private_channel("plans", &[bob.my_id()]).unwrap();
        let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
        let everyone = [&admin, &bob, &phone];
        settle(&everyone).await;
        phone
            .send_message(&channel, "before, from the phone", None)
            .unwrap();
        bob.send_message(&channel, "before, from the laptop", None)
            .unwrap();
        settle(&everyone).await;

        phone.leave_private_channel(&channel).unwrap();
        bob.send_message(&channel, "after the phone's cut", None).unwrap();
        let (first, second) = match is_leave_first {
            true => (&phone, &bob),
            false => (&bob, &phone),
        };
        first.sync().await;
        admin.sync().await;
        second.sync().await;
        admin.sync().await;
        admin.finish_view_work().unwrap();

        let expected = ["before, from the laptop", "before, from the phone"];
        let shown = |member: &Workspace| {
            let mut shown = texts(member, &channel);
            shown.sort();
            shown
        };
        assert_eq!(shown(&admin), expected, "leave first: {is_leave_first}");
        assert!(!members_of(&admin, &channel).contains(&bob.my_id()));
        rebuild(&admin);
        assert_eq!(shown(&admin), expected, "after a rebuild");
        assert!(!members_of(&admin, &channel).contains(&bob.my_id()));
        settle(&everyone).await;
        for device in [&bob, &phone] {
            assert!(!members_of(device, &channel).contains(&bob.my_id()));
        }
    }
}

/// Who took `position` of `channel`'s owner log, as `member` sees it.
fn taken_by(member: &Workspace, channel: &str, position: u64) -> Option<iroh::PublicKey> {
    let store = &member.state().store;
    store
        .position_origin(channel, position)
        .unwrap()
        .map(|(author, _)| author)
}

/// Gives two members `claims` in opposite orders, and checks that both, also
/// after a rebuild, count the claim from `winner`.
fn assert_claims_settle_alike(
    members: [&Workspace; 2],
    claims: [&Envelope; 2],
    channel: &str,
    position: u64,
    winner: &iroh::PublicKey,
) {
    let [first, second] = members;
    for envelope in claims {
        first.receive(envelope.clone()).unwrap();
        first.finish_view_work().unwrap();
    }
    for envelope in claims.into_iter().rev() {
        second.receive(envelope.clone()).unwrap();
        second.finish_view_work().unwrap();
    }
    for moment in ["settled", "after a rebuild"] {
        for member in members {
            assert_eq!(taken_by(member, channel, position), Some(*winner), "{moment}");
        }
        for member in members {
            rebuild(member);
        }
    }
}

/// A claim of `position` listing the claiming device's `siblings`.
fn claim(position: u64, siblings: &[&Workspace]) -> PrivateOp {
    let siblings = siblings
        .iter()
        .map(|sibling| DeviceCut {
            device: sibling.me(),
            seq: sibling.state().store.last_seq(&sibling.me()).unwrap(),
        })
        .collect();
    PrivateOp::Owner {
        position,
        change: OwnerChange::Claim { siblings },
    }
}

/// A channel of `owner`'s with `first` first in line, then `others`.
fn carols_turn_first(owner: &Workspace, first: &Workspace, others: [&Workspace; 2]) -> String {
    let channel = owner.create_private_channel("plans", &[first.my_id()]).unwrap();
    for other in others {
        owner.add_to_private_channel(&channel, &other.my_id()).unwrap();
    }
    channel
}

/// A successor's device that claimed and was removed since keeps the
/// claim: its sibling, the successor's device once it is gone, can't claim
/// the same position as well, whichever claim a member sees first.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_from_a_successors_device_removed_since_still_wins() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    let phone = link_device(&admin, &carol, &root.path().join("phone"), &bucket).await;
    let everyone = [&admin, &bob, &carol, &dave, &erin, &phone];
    settle(&everyone).await;
    let channel = carols_turn_first(&bob, &carol, [&dave, &erin]);
    settle(&everyone).await;
    let key = newest_key(&dave, &channel);
    let position = dave.state().store.next_position(&channel).unwrap();

    admin.remove_member(&bob.my_id()).await.unwrap();
    let (epoch, epoch_key) = current_key(&admin);
    let by_laptop = Forger::new(&carol)
        .in_epoch_with(epoch, epoch_key)
        .seal_private(&key, claim(position, &[&phone]));
    admin.receive(by_laptop.clone()).unwrap();
    admin.remove_devices(&[carol.my_device_id()]).await.unwrap();
    let (epoch, epoch_key) = current_key(&admin);
    let by_phone = Forger::new(&phone)
        .in_epoch_with(epoch, epoch_key)
        .seal_private(&key, claim(position, &[]));
    settle(&[&admin, &dave, &erin]).await;

    assert_claims_settle_alike(
        [&dave, &erin],
        [&by_phone, &by_laptop],
        &channel,
        position,
        &carol.me(),
    );
}

/// A device linked to the successor after the owner left can't claim, even
/// with a lower key than the device that was theirs then.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_from_a_device_linked_after_the_owner_left_never_counts() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    let mut links = [
        begin_link(&carol, &root.path().join("phone-a")).await,
        begin_link(&carol, &root.path().join("phone-b")).await,
    ];
    links.sort_by_key(|(enrollment, _)| std::cmp::Reverse(*enrollment.identity().public().as_bytes()));
    let [(earlier_link, earlier_request), (later_link, later_request)] = links;
    let earlier = finish_link(&admin, &carol, earlier_link, &earlier_request, &bucket).await;
    let everyone = [&admin, &bob, &carol, &dave, &erin, &earlier];
    settle(&everyone).await;
    let channel = carols_turn_first(&bob, &carol, [&dave, &erin]);
    settle(&everyone).await;
    let key = newest_key(&dave, &channel);
    let position = dave.state().store.next_position(&channel).unwrap();

    // The earlier phone is Carol's only device when Bob leaves.
    admin.remove_devices(&[carol.my_device_id()]).await.unwrap();
    admin.remove_member(&bob.my_id()).await.unwrap();
    let (epoch, epoch_key) = current_key(&admin);
    let by_earlier = Forger::new(&earlier)
        .in_epoch_with(epoch, epoch_key)
        .seal_private(&key, claim(position, &[]));
    let later = finish_link(&admin, &earlier, later_link, &later_request, &bucket).await;
    assert!(later.me().as_bytes() < earlier.me().as_bytes());
    let (epoch, epoch_key) = current_key(&admin);
    let by_later = Forger::new(&later)
        .in_epoch_with(epoch, epoch_key)
        .seal_private(&key, claim(position, &[&earlier]));
    settle(&[&admin, &dave, &erin]).await;

    assert_claims_settle_alike(
        [&dave, &erin],
        [&by_later, &by_earlier],
        &channel,
        position,
        &earlier.me(),
    );
}

/// With a person's first device gone, their device with the lowest key
/// manages for them: it claims a channel they succeed to.
#[tokio::test(flavor = "multi_thread")]
async fn without_the_first_device_the_lowest_key_claims_for_its_person() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("phone"), &bucket).await;
    let tablet = link_device(&admin, &carol, &root.path().join("tablet"), &bucket).await;
    settle(&[&admin, &bob, &carol, &dave, &phone, &tablet]).await;
    let channel = carols_turn_first(&bob, &carol, [&dave, &admin]);
    settle(&[&admin, &bob, &carol, &dave, &phone, &tablet]).await;

    admin.remove_devices(&[carol.my_device_id()]).await.unwrap();
    settle(&[&admin, &bob, &dave, &phone, &tablet]).await;
    admin.remove_member(&bob.my_id()).await.unwrap();
    settle(&[&admin, &dave, &phone, &tablet]).await;

    let lowest = [phone.me(), tablet.me()]
        .into_iter()
        .min_by_key(|device| *device.as_bytes());
    for member in [&dave, &phone, &tablet] {
        assert_eq!(owner(member, &channel), Some(carol.my_id()));
        assert_eq!(member.state().store.managing_device(&channel).unwrap(), lowest);
    }
}

/// Owner ops the owner's phone forges while the laptop manages the channel
/// count on no member, whatever order they arrive in and after a rebuild:
/// the laptop's next op takes the position.
#[tokio::test(flavor = "multi_thread")]
async fn owner_ops_forged_by_a_device_not_managing_never_count() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let everyone = [&admin, &bob, &carol, &dave, &phone];
    settle(&everyone).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    settle(&everyone).await;
    let key = newest_key(&carol, &channel);
    let position = carol.state().store.next_position(&channel).unwrap();
    let cut = |device: &Workspace| DeviceCut {
        device: device.me(),
        seq: carol.state().store.last_seq(&device.me()).unwrap(),
    };
    let invitee = Invitee {
        member: admin.me(),
        after_seq: cut(&admin).seq,
    };
    let mut forger = Forger::new(&phone);
    let forged = [
        PrivateOp::Add {
            invitee,
            from_generation: 1,
            position,
        },
        PrivateOp::Owner {
            position,
            change: OwnerChange::Add {
                invitee,
                from_generation: 1,
                siblings: Vec::new(),
            },
        },
        PrivateOp::Owner {
            position,
            change: OwnerChange::HandOver {
                to: carol.me(),
                old_siblings: vec![cut(&bob)],
                new_devices: vec![cut(&carol)],
            },
        },
    ]
    .map(|op| forger.seal_private(&key, op));
    for envelope in &forged {
        carol.receive(envelope.clone()).unwrap();
    }
    for envelope in forged.iter().rev() {
        dave.receive(envelope.clone()).unwrap();
    }
    for member in [&carol, &dave] {
        member.finish_view_work().unwrap();
        assert_eq!(member.state().store.next_position(&channel).unwrap(), position);
    }

    bob.rotate_private_channel_key(&channel).unwrap();
    settle(&[&bob, &carol, &dave]).await;
    for moment in ["settled", "after a rebuild"] {
        for member in [&carol, &dave] {
            assert_eq!(taken_by(member, &channel, position), Some(bob.me()), "{moment}");
            assert_eq!(owner(member, &channel), Some(bob.my_id()), "{moment}");
            assert!(!members_of(member, &channel).contains(&admin.my_id()), "{moment}");
            rebuild(member);
        }
    }
}

/// A claim the successor's phone forges while their first device is still
/// theirs counts for nothing; the first device's claim takes the position.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_from_a_successors_device_not_designated_never_counts() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("phone"), &bucket).await;
    let everyone = [&admin, &bob, &carol, &dave, &phone];
    settle(&everyone).await;
    let channel = carols_turn_first(&bob, &carol, [&dave, &admin]);
    settle(&everyone).await;
    let key = newest_key(&dave, &channel);
    let position = dave.state().store.next_position(&channel).unwrap();

    admin.remove_member(&bob.my_id()).await.unwrap();
    settle(&[&admin, &dave]).await;
    let (epoch, epoch_key) = current_key(&admin);
    let by_phone = Forger::new(&phone)
        .in_epoch_with(epoch, epoch_key)
        .seal_private(&key, claim(position, &[&carol]));
    dave.receive(by_phone).unwrap();
    dave.finish_view_work().unwrap();
    assert_eq!(dave.state().store.next_position(&channel).unwrap(), position);
    assert!(
        dave.state().store.waiting_in(&channel).unwrap().is_empty(),
        "settled as void"
    );

    settle(&[&admin, &carol, &dave]).await;
    for moment in ["settled", "after a rebuild"] {
        assert_eq!(taken_by(&dave, &channel, position), Some(carol.me()), "{moment}");
        rebuild(&dave);
    }
}

/// A managing device its person asked to remove adds, removes, rotates keys
/// and hands over nothing, so no key it announces can fall past the end the
/// removal will set. It still deletes others' messages, as content.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_asked_to_remove_stops_changing_its_channels() {
    let (root, bucket, admin, bob, carol, _dave) = four_members().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    settle(&[&admin, &bob, &carol, &phone]).await;
    let channel = phone.create_private_channel("plans", &[admin.my_id()]).unwrap();
    settle(&[&admin, &bob, &carol, &phone]).await;
    admin.send_message(&channel, "from admin", None).unwrap();
    settle(&[&admin, &bob, &carol, &phone]).await;

    bob.remove_my_device(&phone.my_device_id()).await.unwrap();
    settle(&[&bob, &phone]).await;

    let being_removed = "This device is being removed, so it can't change who's in this channel.";
    for refused in [
        phone.add_to_private_channel(&channel, &carol.my_id()),
        phone.remove_from_private_channel(&channel, &admin.my_id()),
        phone.rotate_private_channel_key(&channel),
        phone.hand_over_private_channel(&channel, &carol.my_id()),
    ] {
        assert_eq!(refused.unwrap_err().to_string(), being_removed);
    }
    let next_position = phone.state().store.next_position(&channel).unwrap();
    let from_admin = phone.messages(&channel, None, 50).unwrap().remove(0).id;
    phone.delete_message(&from_admin).unwrap();
    settle(&[&bob, &phone]).await;
    assert_eq!(
        phone.state().store.next_position(&channel).unwrap(),
        next_position
    );
    for device in [&bob, &phone] {
        assert!(texts(device, &channel).is_empty());
    }
}

/// Naming any of a person's devices removes that person from a channel, as
/// naming the person does.
#[tokio::test(flavor = "multi_thread")]
async fn removing_someone_by_one_of_their_devices_removes_the_person() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("phone"), &bucket).await;
    let everyone = [&admin, &bob, &carol, &dave, &phone];
    settle(&everyone).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    settle(&everyone).await;

    bob.remove_from_private_channel(&channel, &phone.my_device_id())
        .unwrap();
    settle(&everyone).await;

    for member in [&bob, &dave] {
        assert!(!members_of(member, &channel).contains(&carol.my_id()));
    }
}

/// Handing a channel over to one of a person's devices hands it to that
/// person.
#[tokio::test(flavor = "multi_thread")]
async fn handing_over_to_one_of_someones_devices_hands_over_to_the_person() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("phone"), &bucket).await;
    let everyone = [&admin, &bob, &carol, &dave, &phone];
    settle(&everyone).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    settle(&everyone).await;

    bob.hand_over_private_channel(&channel, &phone.my_device_id())
        .unwrap();
    settle(&everyone).await;

    for member in [&bob, &carol, &dave, &phone] {
        assert_eq!(owner(member, &channel), Some(carol.my_id()));
    }
}

/// A person who leaves from their first device ends the phone's time at
/// the cut the leave lists: a message the phone wrote after it shows until
/// the leave arrives, then is undone.
#[tokio::test(flavor = "multi_thread")]
async fn a_leave_from_the_first_device_undoes_what_the_phone_wrote_after_its_cut() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let channel = admin.create_private_channel("plans", &[bob.my_id()]).unwrap();
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let everyone = [&admin, &bob, &phone];
    settle(&everyone).await;
    phone
        .send_message(&channel, "before, from the phone", None)
        .unwrap();
    settle(&everyone).await;

    bob.leave_private_channel(&channel).unwrap();
    phone
        .send_message(&channel, "after the laptop's cut", None)
        .unwrap();
    phone.sync().await;
    admin.sync().await;
    admin.finish_view_work().unwrap();
    assert!(texts(&admin, &channel).contains(&"after the laptop's cut".to_owned()));

    bob.sync().await;
    admin.sync().await;
    admin.finish_view_work().unwrap();
    assert_eq!(texts(&admin, &channel), ["before, from the phone"]);
    assert!(!members_of(&admin, &channel).contains(&bob.my_id()));
}

/// Once the admin removed Bob's first device, his phone's leave ends his
/// time in the channel without listing it: what both devices wrote before
/// stays, on every device and after a rebuild.
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_leaves_for_its_person_after_the_first_device_was_removed() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let channel = admin.create_private_channel("plans", &[bob.my_id()]).unwrap();
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    settle(&[&admin, &bob, &phone]).await;
    bob.send_message(&channel, "from the laptop", None).unwrap();
    phone.send_message(&channel, "from the phone", None).unwrap();
    settle(&[&admin, &bob, &phone]).await;
    admin.remove_devices(&[bob.my_device_id()]).await.unwrap();
    settle(&[&admin, &phone]).await;

    phone.leave_private_channel(&channel).unwrap();
    settle(&[&admin, &phone]).await;

    let expected = ["from the laptop", "from the phone"];
    let shown = |member: &Workspace| {
        let mut shown = texts(member, &channel);
        shown.sort();
        shown
    };
    for _ in 0..2 {
        assert_eq!(shown(&admin), expected);
        for member in [&admin, &phone] {
            assert!(!members_of(member, &channel).contains(&bob.my_id()));
        }
        rebuild(&admin);
    }
}

/// A creation that doesn't list the creator's first device counts that
/// device from its first op: nothing can be sealed with the channel's first
/// key before the creation.
#[tokio::test(flavor = "multi_thread")]
async fn a_creation_that_leaves_out_the_first_device_counts_it_from_its_first_op() {
    let (root, bucket, admin, bob, carol, _dave) = four_members().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    settle(&[&admin, &bob, &carol, &phone]).await;

    let key = new_channel_key();
    let members = vec![FirstMember {
        invitee: Invitee {
            member: carol.me(),
            after_seq: own_last_seq(&carol),
        },
        siblings: Vec::new(),
    }];
    let channel =
        private_channel_id_listing_devices(&phone.me(), &commitment(&key), "plans", &[], &members).unwrap();
    let first = StoredKey {
        channel: channel.clone(),
        generation: 1,
        key,
    };
    let mut forger = Forger::new(&phone);
    let creation = [
        forger.seal(forged_grant(&phone, &carol, &channel, 1, key)),
        forger.seal(forged_grant(&phone, &bob, &channel, 1, key)),
        forger.seal_private(
            &first,
            PrivateOp::CreateWithDevices {
                name: "plans".into(),
                commitment: commitment(&key),
                creator_siblings: Vec::new(),
                members,
            },
        ),
    ];
    for member in [&bob, &carol] {
        for envelope in &creation {
            member.receive(envelope.clone()).unwrap();
        }
        member.finish_view_work().unwrap();
    }
    bob.send_message(&channel, "from the laptop", None).unwrap();
    settle(&[&bob, &carol]).await;

    assert_eq!(texts(&carol, &channel), ["from the laptop"]);
}

/// Another person's devices, linked or not, write no owner op: theirs for
/// the next position counts on no member, in either order and after a
/// rebuild, and the owner's takes it.
#[tokio::test(flavor = "multi_thread")]
async fn another_persons_devices_write_no_owner_op() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    let daves_phone = link_device(&admin, &dave, &root.path().join("phone"), &bucket).await;
    let everyone = [&admin, &bob, &carol, &dave, &erin, &daves_phone];
    settle(&everyone).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id(), erin.my_id()])
        .unwrap();
    settle(&everyone).await;
    let key = newest_key(&carol, &channel);
    let position = carol.state().store.next_position(&channel).unwrap();

    let by_owner = forged_rotation(&mut Forger::new(&bob), &key, position);
    for other in [&dave, &daves_phone] {
        let forged = forged_rotation(&mut Forger::new(other), &key, position);
        assert_claims_settle_alike(
            [&carol, &erin],
            [&forged, &by_owner],
            &channel,
            position,
            &bob.me(),
        );
    }
}

/// After a hand-over, only the new owner's designated device writes the
/// next owner op: another of theirs, linked before the hand-over, doesn't.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_hand_over_only_the_new_owners_designated_device_writes() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    let phone = link_device(&admin, &carol, &root.path().join("phone"), &bucket).await;
    let everyone = [&admin, &bob, &carol, &dave, &erin, &phone];
    settle(&everyone).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id(), erin.my_id()])
        .unwrap();
    settle(&everyone).await;
    bob.hand_over_private_channel(&channel, &carol.my_id()).unwrap();
    settle(&everyone).await;
    let key = newest_key(&dave, &channel);
    let position = dave.state().store.next_position(&channel).unwrap();

    let by_phone = forged_rotation(&mut Forger::new(&phone), &key, position);
    let by_carol = forged_rotation(&mut Forger::new(&carol), &key, position);
    assert_claims_settle_alike(
        [&dave, &erin],
        [&by_phone, &by_carol],
        &channel,
        position,
        &carol.me(),
    );
}

/// The owner's devices see which of them manages a channel; other members
/// see nothing about it.
#[tokio::test(flavor = "multi_thread")]
async fn the_owners_devices_see_which_device_manages_a_channel() {
    let (root, bucket, admin, bob, carol, _dave) = four_members().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    settle(&[&admin, &bob, &carol, &phone]).await;
    let channel = phone.create_private_channel("plans", &[carol.my_id()]).unwrap();
    settle(&[&admin, &bob, &carol, &phone]).await;

    assert_eq!(management(&phone, &channel), Some(Management::Here));
    assert_eq!(
        management(&bob, &channel),
        Some(Management::Elsewhere {
            device: phone.my_device_id()
        })
    );
    assert_eq!(management(&carol, &channel), None);
}

/// Whatever keeps an owner's device from changing a channel, its view says
/// the same as the refusal it gets: waiting for its person's secrets, being
/// removed, or the managing device gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_channel_says_why_it_cant_be_changed_here_as_the_refusal_does() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    settle(&[&admin, &bob, &carol, &dave, &phone]).await;
    let channel = phone.create_private_channel("plans", &[carol.my_id()]).unwrap();
    settle(&[&admin, &bob, &carol, &dave, &phone]).await;

    let secrets = phone.state().store.sealing_secrets().unwrap();
    phone
        .state()
        .store
        .execute_for_test("DELETE FROM sealing_secrets WHERE kind = 'person'");
    assert_refused_as_shown(&phone, &channel, &dave, Management::AwaitingSecrets);
    for pair in &secrets {
        phone
            .state()
            .store
            .put_sealing_secret(pair, crate::storage::SecretKind::Person)
            .unwrap();
    }
    assert_eq!(management(&phone, &channel), Some(Management::Here));

    bob.remove_my_device(&phone.my_device_id()).await.unwrap();
    settle(&[&bob, &phone]).await;
    assert_refused_as_shown(&phone, &channel, &dave, Management::BeingRemoved);

    settle(&[&admin, &bob, &carol, &dave]).await;
    assert_refused_as_shown(&bob, &channel, &dave, Management::DeviceRemoved);
    bob.tend_private_channels()
        .expect("nobody can tend it, and that's no failure to report every pass");
}

/// A device removed from the workspace says so for its person's channels,
/// as the refusal does, not that it waits to be added. (One that only
/// reads before its add can't see who owns a channel at all, as private
/// ops are sealed for devices that were added.)
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_says_it_was_removed_not_that_it_waits_to_be_added() {
    let (root, bucket, admin, bob, carol, _dave) = four_members().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    settle(&[&admin, &bob, &carol, &phone]).await;
    let channel = phone.create_private_channel("plans", &[carol.my_id()]).unwrap();
    settle(&[&admin, &bob, &carol, &phone]).await;

    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    settle(&[&admin, &phone]).await;

    assert_refused_as_shown(&phone, &channel, &carol, Management::Removed);
    let refused = phone
        .create_private_channel("more", &[carol.my_id()])
        .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "This device was removed from the workspace, so it can't change anything here."
    );
}

fn management(member: &Workspace, channel: &str) -> Option<Management> {
    member.private_members(channel).unwrap().management
}

/// `device` shows `shown` for `channel` and is refused adding `member`
/// with the line that goes with it.
fn assert_refused_as_shown(device: &Workspace, channel: &str, member: &Workspace, shown: Management) {
    let refused = device
        .add_to_private_channel(channel, &member.my_id())
        .unwrap_err()
        .to_string();
    let expected = match shown {
        Management::Removed => {
            "This device was removed from the workspace, so it can't change anything here."
        }
        Management::AwaitingSecrets => "Private channels and DMs arrive shortly.",
        Management::BeingRemoved => "This device is being removed, so it can't change who's in this channel.",
        Management::DeviceRemoved => {
            "This channel is managed from a device that was removed, so nobody can change who's in it."
        }
        other => panic!("{other:?} isn't a refusal"),
    };
    assert_eq!(refused, expected);
    assert_eq!(management(device, channel), Some(shown));
}
