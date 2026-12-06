//! A person's new key after one of their devices is removed (see
//! `private/person_keys.rs`).

use iroh::PublicKey;

use super::{private_attacks::four_members, support::*};
use crate::{
    Workspace,
    ops::{Envelope, Op},
    private::{
        crypto::{Handing, SealingKeyPair, new_sealing_key_pair},
        person_secrets::{SecretsWrap, seal_secrets},
    },
    storage::{CountedKey, SecretKind},
    transport::bucket::Bucket,
    views::PresenceState,
};

/// Bob with a tablet and a phone, everyone settled.
pub(super) async fn bob_with_two_more_devices() -> (tempfile::TempDir, Bucket, [Workspace; 6]) {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let tablet = link_device(&admin, &bob, &root.path().join("bobs-tablet"), &bucket).await;
    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &tablet, &phone]).await;
    (root, bucket, [admin, bob, carol, dave, tablet, phone])
}

fn counted(viewer: &Workspace, person: &PublicKey) -> CountedKey {
    viewer
        .state()
        .store
        .counted_person_key(person)
        .unwrap()
        .expect("a counted key")
}

fn holds(device: &Workspace, public: &[u8]) -> bool {
    device.state().store.has_sealing_secret(public).unwrap()
}

fn holds_channel_key(device: &Workspace, channel: &str) -> bool {
    !device
        .state()
        .store
        .channel_keys(Some(channel))
        .unwrap()
        .is_empty()
}

/// A person key `writer` writes by hand, wrapped to `receivers`, kept on
/// `writer` as its own app would keep it.
fn person_key_from(writer: &Workspace, receivers: &[&Workspace]) -> (SealingKeyPair, Envelope) {
    let pair = new_sealing_key_pair().unwrap();
    let wraps = wraps_of(writer, &pair, receivers);
    writer
        .state()
        .store
        .put_sealing_secret(&pair, SecretKind::Person)
        .unwrap();
    let envelope = Forger::new(writer).seal(Op::PersonKey {
        public: pair.public.clone(),
        wraps,
    });
    (pair, envelope)
}

/// `pair` sealed by `writer` to each of `receivers`.
fn wraps_of(writer: &Workspace, pair: &SealingKeyPair, receivers: &[&Workspace]) -> Vec<SecretsWrap> {
    let person = writer.my_person();
    let handing = Handing {
        workspace_id: &writer.inner.config.workspace_id,
        writer: &writer.me(),
        person: &person,
    };
    receivers
        .iter()
        .map(|receiver| {
            let receiver_key = writer
                .state()
                .store
                .device_key_of(&receiver.me())
                .unwrap()
                .expect("the receiver announced its device key");
            seal_secrets(handing, receiver.me(), &receiver_key, &[pair]).unwrap()
        })
        .collect()
}

fn deliver(envelope: &Envelope, members: &[&Workspace]) {
    for member in members {
        member.receive(envelope.clone()).unwrap();
    }
}

/// Once one of Bob's devices is removed, a remaining one makes a new person
/// key that every member counts, every remaining device holds and the
/// removed one never gets; what's granted to Bob after is sealed to it.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_device_removal_the_remaining_devices_share_a_new_person_key() {
    let (_root, _bucket, [admin, bob, carol, dave, tablet, phone]) = bob_with_two_more_devices().await;
    let before = counted(&carol, &bob.me());

    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &tablet]).await;

    let new = counted(&carol, &bob.me());
    assert!(new.is_person_key && new != before);
    for viewer in [&admin, &bob, &dave, &tablet] {
        assert_eq!(counted(viewer, &bob.me()), new, "everyone counts the same key");
    }
    assert!(holds(&bob, &new.public) && holds(&tablet, &new.public));
    phone.sync().await;
    assert!(!holds(&phone, &new.public), "the removed phone never gets it");
    let channel = carol.create_private_channel("plans", &[bob.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &tablet]).await;
    assert!(holds_channel_key(&bob, &channel) && holds_channel_key(&tablet, &channel));
    // As on Bob's next start, when the newest secret he holds is the new key.
    bob.announce_sealing_key().unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let announced = carol.state().store.sealing_key_of(&bob.me()).unwrap();
    assert!(
        announced.is_some_and(|public| public != new.public),
        "a person key is never announced as a sealing key"
    );
}

/// Until a remaining device writes the new person key, grants are sealed to
/// the person's key from before the removal, so they still reach them.
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_while_a_person_key_is_pending_still_reaches_that_person() {
    let (_root, _bucket, [admin, bob, carol, dave, tablet, phone]) = bob_with_two_more_devices().await;
    let before = counted(&carol, &bob.me());
    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &carol]).await;

    let channel = carol.create_private_channel("plans", &[bob.my_id()]).unwrap();
    assert_eq!(counted(&carol, &bob.me()), before, "no new key yet");
    sync_all(&[&admin, &bob, &carol, &dave, &tablet]).await;

    assert!(holds_channel_key(&bob, &channel) && holds_channel_key(&tablet, &channel));
}

/// Two of Bob's devices both writing a new person key agree on the one
/// that counts (the earliest, then the lower device key), and a grant
/// sealed to the other one still opens on every device of Bob's.
#[tokio::test(flavor = "multi_thread")]
async fn two_racing_person_keys_agree_and_a_grant_to_the_loser_still_opens() {
    let (_root, _bucket, [admin, bob, carol, dave, tablet, phone]) = bob_with_two_more_devices().await;
    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    // The device with the higher key writes first; the lower one's, written
    // without seeing it, wins.
    let (first, second) = match bob.me().as_bytes() < tablet.me().as_bytes() {
        true => (&tablet, &bob),
        false => (&bob, &tablet),
    };
    sync_all(&[&admin, first]).await;
    let loser = counted(first, &bob.me());
    assert!(loser.is_person_key);
    sync_all(&[&admin, &carol]).await;
    assert_eq!(counted(&carol, &bob.me()), loser);
    let channel = carol.create_private_channel("plans", &[bob.my_id()]).unwrap();
    sync_all(&[&admin, &carol, second]).await;
    let (winner, envelope) = person_key_from(second, &[first]);

    deliver(&envelope, &[&admin, &carol, &dave, first, second]);
    // Applied twice, it changes nothing.
    deliver(&envelope, &[&admin]);
    sync_all(&[&admin, &bob, &carol, &dave, &tablet]).await;

    for viewer in [&admin, &bob, &carol, &dave, &tablet] {
        assert_eq!(counted(viewer, &bob.me()).public, winner.public);
    }
    for device in [&bob, &tablet] {
        assert!(holds(device, &winner.public) && holds(device, &loser.public));
        assert!(holds_channel_key(device, &channel), "the loser's grant opens");
    }
}

/// A person key written before any of the person's devices was removed is
/// refused: it would let one device swap the person's key at will.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_key_before_any_device_removal_never_counts() {
    let (_root, _bucket, [admin, bob, carol, _dave, tablet, _phone]) = bob_with_two_more_devices().await;
    let before = counted(&carol, &bob.me());

    let (pair, envelope) = person_key_from(&tablet, &[&bob]);
    deliver(&envelope, &[&admin, &carol, &bob]);

    for viewer in [&admin, &carol, &bob] {
        assert_eq!(counted(viewer, &bob.me()), before);
    }
    assert!(!holds(&bob, &pair.public), "its secret isn't taken either");
}

/// A key the removed device wrote before its removal never counts once a
/// remaining device wrote one after it, whatever its clock.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_devices_person_key_never_counts_after_its_removal() {
    let (root, bucket, [admin, bob, carol, dave, tablet, phone]) = bob_with_two_more_devices().await;
    let spare = link_device(&admin, &bob, &root.path().join("bobs-spare"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &tablet, &phone, &spare]).await;
    admin.remove_devices(&[spare.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &tablet, &phone]).await;
    let mut phones = Forger::new(&phone);
    let phones_pair = new_sealing_key_pair().unwrap();
    let envelope = phones.seal_at(
        u64::MAX / 2,
        Op::PersonKey {
            public: phones_pair.public.clone(),
            wraps: Vec::new(),
        },
    );
    deliver(&envelope, &[&admin, &bob, &carol, &dave, &tablet]);

    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &tablet]).await;

    let after = counted(&carol, &bob.me());
    assert!(after.is_person_key && after.public != phones_pair.public);
    assert!(!holds(&phone, &after.public), "not one the removed phone holds");
    assert!(holds(&bob, &after.public) && holds(&tablet, &after.public));
}

/// A person key sealed in an epoch before the removal, after the fact,
/// neither counts nor is kept: it would be a key the removed device may
/// hold.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_key_backdated_to_before_the_removal_never_counts() {
    let (_root, _bucket, [admin, bob, carol, _dave, tablet, phone]) = bob_with_two_more_devices().await;
    let (epoch_before, _) = current_key(&tablet);
    let (pair, _) = person_key_from(&tablet, &[]);
    let wraps = wraps_of(&tablet, &pair, &[&bob]);
    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let before = counted(&carol, &bob.me());

    let envelope = Forger::new(&tablet).in_epoch(epoch_before).seal(Op::PersonKey {
        public: pair.public.clone(),
        wraps,
    });
    deliver(&envelope, &[&admin, &carol, &bob]);

    assert_eq!(counted(&carol, &bob.me()), before);
    assert!(!holds(&bob, &pair.public));
}

/// With a sibling first in line online, a device leaves the new person key
/// to it, and it arrives once that sibling syncs.
#[tokio::test(flavor = "multi_thread")]
async fn the_sibling_first_in_line_writes_the_person_key() {
    let (_root, _bucket, [admin, bob, carol, dave, tablet, phone]) = bob_with_two_more_devices().await;
    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    let (first, second) = if bob.me().as_bytes() < tablet.me().as_bytes() {
        (&bob, &tablet)
    } else {
        (&tablet, &bob)
    };
    second
        .receive_heartbeat(&first.heartbeat(PresenceState::Online).unwrap())
        .unwrap();

    sync_all(&[&admin, second]).await;
    assert!(
        !second
            .state()
            .store
            .has_person_key_since_latest_removal(&bob.me())
            .unwrap(),
        "left to the sibling first in line"
    );
    sync_all(&[&admin, &carol, &dave, first, second]).await;

    let new = counted(&carol, &bob.me());
    assert!(new.is_person_key && holds(first, &new.public) && holds(second, &new.public));
}

/// A sibling the new person key wasn't wrapped to still gets its secret: a
/// device hands it whatever person secret it lacks, compared key by key.
#[tokio::test(flavor = "multi_thread")]
async fn a_sibling_left_out_of_a_person_key_gets_its_secret_after() {
    let (_root, _bucket, [admin, bob, carol, dave, tablet, phone]) = bob_with_two_more_devices().await;
    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob]).await;
    let written = counted(&bob, &bob.me());
    assert!(written.is_person_key);
    // Bob's laptop writes another key without wrapping it to the tablet,
    // as it would had it not known the tablet's device key yet.
    let (pair, envelope) = person_key_from(&bob, &[]);
    deliver(&envelope, &[&bob, &admin, &tablet]);
    assert!(!holds(&tablet, &pair.public));

    sync_all(&[&admin, &bob, &carol, &dave, &tablet]).await;

    assert!(holds(&tablet, &pair.public), "handed over after");
    assert!(holds(&tablet, &written.public));
}

/// Broken person keys are refused or ignored, never a panic.
#[tokio::test(flavor = "multi_thread")]
async fn broken_person_keys_never_panic() {
    let (_root, _bucket, [admin, bob, carol, _dave, tablet, phone]) = bob_with_two_more_devices().await;
    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob, &carol, &tablet]).await;
    let before = counted(&carol, &bob.me());
    let pair = new_sealing_key_pair().unwrap();
    let other = new_sealing_key_pair().unwrap();
    let wraps = wraps_of(&tablet, &pair, &[&bob]);
    let refused = [
        Op::PersonKey {
            public: vec![1, 2, 3],
            wraps: Vec::new(),
        },
        Op::PersonKey {
            public: pair.public.clone(),
            wraps: vec![wraps[0].clone(); 9],
        },
        Op::PersonKey {
            public: other.public.clone(),
            wraps: wraps.clone(),
        },
    ];
    let mut junk_sealed = wraps[0].clone();
    junk_sealed.sealed.ciphertext = vec![7; 40];
    let mut for_another_person = wraps[0].clone();
    for_another_person.receiver = carol.me();
    let ignored = [
        Op::PersonKey {
            public: pair.public.clone(),
            wraps: vec![junk_sealed],
        },
        Op::PersonKey {
            public: other.public.clone(),
            wraps: vec![for_another_person],
        },
    ];
    let mut tablets = Forger::new(&tablet);

    for op in refused {
        let envelope = tablets.seal(op);
        for viewer in [&admin, &bob, &carol] {
            let _ = viewer.receive(envelope.clone());
        }
    }
    assert_eq!(counted(&carol, &bob.me()), before, "nothing malformed counts");
    for op in ignored {
        let envelope = tablets.seal(op);
        for viewer in [&admin, &bob, &carol] {
            let _ = viewer.receive(envelope.clone());
        }
    }

    assert!(!holds(&bob, &pair.public) && !holds(&carol, &other.public));
}

fn generation(viewer: &Workspace, channel: &str) -> u64 {
    viewer.state().store.latest_generation(channel).unwrap()
}

/// A channel's owner rotates once a member's new person key exists, not
/// before, granting it the new key and every earlier one, and only once.
#[tokio::test(flavor = "multi_thread")]
async fn owners_rotate_once_the_new_person_key_exists() {
    let (_root, _bucket, [admin, bob, carol, dave, tablet, phone]) = bob_with_two_more_devices().await;
    let channel = carol.create_private_channel("plans", &[bob.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &tablet, &phone]).await;
    assert_eq!(generation(&carol, &channel), 1);

    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &carol]).await;
    assert_eq!(generation(&carol, &channel), 1, "no new person key yet");
    sync_all(&[&admin, &bob, &carol, &dave, &tablet]).await;

    assert_eq!(generation(&carol, &channel), 2);
    for device in [&bob, &tablet] {
        assert!(device.state().store.holds_newest_key(&channel).unwrap());
    }
    sync_all(&[&admin, &bob, &carol, &dave, &tablet]).await;
    assert_eq!(generation(&carol, &channel), 2, "once");
}

/// After someone loses a device, every member of each DM with them writes
/// with a new DM key of their own, granted to that person's new key.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_device_removal_every_dm_member_writes_with_a_new_key() {
    let (_root, _bucket, [admin, bob, carol, dave, tablet, phone]) = bob_with_two_more_devices().await;
    let dm = carol.open_dm(&[bob.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &tablet, &phone]).await;
    carol.send_message(&dm, "before, from Carol", None).unwrap();
    bob.send_message(&dm, "before, from Bob", None).unwrap();
    let own_key = |member: &Workspace| {
        let key = member.state().store.dm_key_granted_by(&dm, &member.me()).unwrap();
        key.map(|key| crate::private::crypto::commitment(&key.key))
    };
    let (carols_before, bobs_before) = (own_key(&carol), own_key(&bob));

    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &tablet]).await;
    carol.send_message(&dm, "after, from Carol", None).unwrap();
    bob.send_message(&dm, "after, from Bob", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &tablet]).await;

    assert!(own_key(&carol) != carols_before && own_key(&bob) != bobs_before);
    let on_tablet = texts_in(&tablet, &dm);
    assert!(on_tablet.contains(&"after, from Carol".to_owned()));
    assert!(on_tablet.contains(&"after, from Bob".to_owned()));
}

/// A device whose person secret the newest key is sealed to hasn't
/// arrived yet waits rather than send under an older key; once the secret
/// arrives, it sends.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_missing_its_persons_new_secret_waits_to_send() {
    let (_root, _bucket, [admin, bob, carol, dave, _tablet, _phone]) = bob_with_two_more_devices().await;
    let channel = carol.create_private_channel("plans", &[bob.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    // Bob's secret the new key is sealed to hasn't reached this device yet.
    let secrets = bob.state().store.sealing_secrets().unwrap();
    bob.state()
        .store
        .execute_for_test("DELETE FROM sealing_secrets WHERE kind = 'person'");
    carol.rotate_private_channel_key(&channel).unwrap();
    sync_all(&[&carol, &bob]).await;

    let refused = bob.send_message(&channel, "under the old key", None).unwrap_err();
    assert_eq!(refused.to_string(), "Private channels and DMs arrive shortly.");
    for pair in &secrets {
        bob.state()
            .store
            .put_sealing_secret(pair, SecretKind::Person)
            .unwrap();
    }
    bob.state().store.owe_view_rebuild().unwrap();
    bob.finish_view_work().unwrap();
    bob.send_message(&channel, "under the new key", None).unwrap();
}

/// A member who holds their person's secrets but not a channel's newest key
/// yet doesn't send there under an older one; once the key arrives, it does.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_missing_the_newest_key_cannot_send_there() {
    let (_root, _bucket, [admin, bob, carol, dave, _tablet, _phone]) = bob_with_two_more_devices().await;
    let channel = carol.create_private_channel("plans", &[bob.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.rotate_private_channel_key(&channel).unwrap();
    sync_all(&[&carol, &bob]).await;
    // The new key's grant hasn't reached this device yet.
    bob.state()
        .store
        .execute_for_test("DELETE FROM private_keys WHERE generation = 2");

    let refused = bob.send_message(&channel, "under the old key", None).unwrap_err();
    assert_eq!(refused.to_string(), "Waiting for this channel's newest key.");
    bob.state().store.owe_view_rebuild().unwrap();
    bob.finish_view_work().unwrap();
    bob.send_message(&channel, "under the new key", None).unwrap();
}

/// Bob's first device is lost before it handed his phone anything: once
/// it's removed, the phone makes Bob's new person key, owners grant it
/// every key of their channels, so the history comes back, and DM members
/// write with keys it opens.
#[tokio::test(flavor = "multi_thread")]
async fn with_no_sibling_online_removing_the_lost_device_brings_channel_history_back() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let channel = carol.create_private_channel("plans", &[bob.my_id()]).unwrap();
    let dm = carol.open_dm(&[bob.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.send_message(&channel, "history", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    // Bob's first device is never seen again.
    sync_all(&[&admin, &carol, &dave, &phone]).await;
    assert_eq!(
        phone.private_access().unwrap(),
        crate::private::person_secrets::PrivateAccess::AwaitingSecrets
    );

    admin.remove_devices(&[bob.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &carol, &dave, &phone]).await;
    carol.send_message(&dm, "after, in the DM", None).unwrap();
    sync_all(&[&admin, &carol, &dave, &phone]).await;
    phone.finish_view_work().unwrap();

    assert_eq!(
        phone.private_access().unwrap(),
        crate::private::person_secrets::PrivateAccess::Ready
    );
    assert!(texts_in(&phone, &channel).contains(&"history".to_owned()));
    assert!(texts_in(&phone, &dm).contains(&"after, in the DM".to_owned()));
}

/// A person key wrapped to another person's device isn't kept there: a
/// device takes only its own person's secrets.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_key_wrapped_to_someone_elses_device_is_not_kept() {
    let (root, bucket, [admin, bob, carol, dave, tablet, phone]) = bob_with_two_more_devices().await;
    let carols_laptop = link_device(&admin, &carol, &root.path().join("carols-laptop"), &bucket).await;
    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &tablet, &carols_laptop]).await;

    let (pair, envelope) = person_key_from(&tablet, &[&carol]);
    deliver(&envelope, &[&admin, &bob, &carol, &carols_laptop]);

    assert!(!holds(&carol, &pair.public));
}

fn wrote_a_person_key(device: &Workspace) -> bool {
    let store = &device.state().store;
    (1..=store.last_seq(&device.me()).unwrap()).any(|seq| {
        matches!(
            store.stored_op(&device.me(), seq).unwrap().body.op,
            Op::PersonKey { .. }
        )
    })
}

/// The device that wrote the person key can't move the pick afterwards
/// with keys sealed in older epochs: only its first key after a removal
/// counts, so owners don't rotate again and again.
#[tokio::test(flavor = "multi_thread")]
async fn backdated_person_keys_after_the_first_change_nothing() {
    let (_root, _bucket, [admin, bob, carol, dave, tablet, phone]) = bob_with_two_more_devices().await;
    let channel = carol.create_private_channel("plans", &[bob.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave, &tablet, &phone]).await;
    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    let (removal_epoch, _) = current_key(&admin);
    // Another epoch, so the person key is written after the removal's.
    admin.remove_member(&dave.my_id()).await.unwrap();
    sync_all(&[&admin, &bob, &carol, &tablet]).await;
    let honest = counted(&carol, &bob.me());
    assert!(honest.is_person_key);
    assert_eq!(generation(&carol, &channel), 2);
    let writer = if wrote_a_person_key(&bob) { &bob } else { &tablet };
    let sibling = if wrote_a_person_key(&bob) { &tablet } else { &bob };

    let mut forger = Forger::new(writer).in_epoch(removal_epoch);
    for _ in 0..2 {
        let pair = new_sealing_key_pair().unwrap();
        let wraps = wraps_of(writer, &pair, &[sibling]);
        let envelope = forger.seal(Op::PersonKey {
            public: pair.public.clone(),
            wraps,
        });
        deliver(&envelope, &[&admin, &carol, sibling]);
    }
    sync_all(&[&admin, &bob, &carol, &tablet]).await;

    for viewer in [&admin, &carol, sibling] {
        assert_eq!(counted(viewer, &bob.me()), honest);
    }
    assert_eq!(generation(&carol, &channel), 2, "no rotation again");
}

/// A device the person asked to remove, while the admin's app hasn't acted
/// yet, gets no new person key: it isn't wrapped to it, nor handed after.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_its_person_asked_to_remove_gets_no_new_person_key() {
    let (root, bucket, [admin, bob, carol, dave, tablet, phone]) = bob_with_two_more_devices().await;
    let spare = link_device(&admin, &bob, &root.path().join("bobs-spare"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &tablet, &phone, &spare]).await;
    admin.remove_devices(&[spare.my_device_id()]).await.unwrap();
    let (first, second) = if bob.me().as_bytes() < tablet.me().as_bytes() {
        (&bob, &tablet)
    } else {
        (&tablet, &bob)
    };
    second
        .receive_heartbeat(&first.heartbeat(PresenceState::Online).unwrap())
        .unwrap();
    second.sync().await;
    second.remove_my_device(&phone.my_device_id()).await.unwrap();
    second.sync().await;

    first.sync().await;
    second.sync().await;
    first.sync().await;
    phone.sync().await;

    let new = counted(first, &bob.me());
    assert!(new.is_person_key && holds(first, &new.public) && holds(second, &new.public));
    assert!(!holds(&phone, &new.public));
    for device in [first, second] {
        let given = device.state().store.secrets_given_to(&phone.me()).unwrap();
        assert!(!given.contains(&crate::private::crypto::sealing_key_name(&new.public)));
    }
}

/// The same after an unrelated commit between the removal request and the
/// new person key: the admin's app still acts on the request later.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_asked_to_remove_gets_no_new_person_key_after_another_commit() {
    let (root, bucket, [admin, bob, carol, dave, tablet, phone]) = bob_with_two_more_devices().await;
    let spare = link_device(&admin, &bob, &root.path().join("bobs-spare"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &tablet, &phone, &spare]).await;
    admin.remove_devices(&[spare.my_device_id()]).await.unwrap();
    let (first, second) = if bob.me().as_bytes() < tablet.me().as_bytes() {
        (&bob, &tablet)
    } else {
        (&tablet, &bob)
    };
    second
        .receive_heartbeat(&first.heartbeat(PresenceState::Online).unwrap())
        .unwrap();
    second.sync().await;
    second.remove_my_device(&phone.my_device_id()).await.unwrap();
    second.sync().await;
    admin.remove_member(&dave.my_id()).await.unwrap();

    first.sync().await;
    second.sync().await;
    first.sync().await;
    phone.sync().await;

    assert!(
        admin.state().mls.is_member(&phone.me()).unwrap(),
        "not removed yet"
    );
    let new = counted(first, &bob.me());
    assert!(new.is_person_key && holds(first, &new.public) && holds(second, &new.public));
    assert!(!holds(&phone, &new.public));
    for device in [first, second] {
        let given = device.state().store.secrets_given_to(&phone.me()).unwrap();
        assert!(!given.contains(&crate::private::crypto::sealing_key_name(&new.public)));
    }
}
