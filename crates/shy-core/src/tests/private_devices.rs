//! Private channels, DMs and Notes across a person's devices: any of them
//! acts as the person.

use super::{
    private_attacks::{four_members, members_of, owner},
    support::*,
};
use crate::Workspace;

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
