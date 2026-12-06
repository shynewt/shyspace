//! A person's secrets reaching their new devices (see
//! `private/person_secrets.rs`).

use super::{private_attacks::four_members, support::*};
use crate::{
    Workspace,
    ops::Op,
    private::{
        crypto::{Handing, new_sealing_key_pair, seal_person_secrets, sealing_key_name},
        person_secrets::{MAX_SECRETS_PER_WRAP, MAX_SECRETS_WRAPS, PrivateAccess, SecretsWrap},
    },
};

fn publics(pairs: Vec<crate::private::crypto::SealingKeyPair>) -> Vec<Vec<u8>> {
    pairs.into_iter().map(|pair| pair.public).collect()
}

fn holds_channel_key(device: &Workspace, channel: &str) -> bool {
    !device
        .state()
        .store
        .channel_keys(Some(channel))
        .unwrap()
        .is_empty()
}

/// A device linked to Bob gets his person's secrets from his first device,
/// never that device's own key, and then opens what was granted to Bob
/// before it was linked.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_sibling_gets_person_secrets_never_device_ones() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    phone.sync().await;
    assert_eq!(
        phone.private_access().unwrap(),
        PrivateAccess::AwaitingSecrets,
        "added, and waiting for its secrets"
    );
    for _ in 0..3 {
        sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    }
    phone.finish_view_work().unwrap();

    assert_eq!(phone.private_access().unwrap(), PrivateAccess::Ready);
    let phones = publics(phone.state().store.sealing_secrets().unwrap());
    let bobs_person = publics(bob.state().store.sealing_secrets().unwrap());
    let bobs_own = publics(bob.state().store.device_secrets().unwrap());
    assert!(!bobs_own.is_empty(), "Bob's first device has a device-only key");
    assert_eq!(phones, bobs_person, "the phone holds Bob's person secrets");
    assert!(
        phones.iter().all(|public| !bobs_own.contains(public)),
        "and none of the first device's own"
    );
    assert!(
        holds_channel_key(&phone, &channel),
        "it opens what was granted to Bob before"
    );
}

/// Bob with a phone that has announced its device key, before Bob's first
/// device has handed it anything.
async fn bob_and_a_waiting_phone() -> (tempfile::TempDir, [Workspace; 5]) {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    phone.sync().await;
    assert_eq!(phone.private_access().unwrap(), PrivateAccess::AwaitingSecrets);
    (root, [admin, bob, carol, dave, phone])
}

/// `secrets` sealed by `writer` for `person`'s device `receiver`.
fn sealed_for(
    writer: &Workspace,
    person: &iroh::PublicKey,
    receiver: &Workspace,
    secrets: &[(&[u8], &[u8])],
) -> SecretsWrap {
    let receiver_key = receiver.state().store.device_secrets().unwrap()[0].public.clone();
    let plaintext = postcard::to_stdvec(
        &secrets
            .iter()
            .map(|(public, secret)| (sealing_key_name(public), secret.to_vec()))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let handing = Handing {
        workspace_id: &writer.inner.config.workspace_id,
        writer: &writer.me(),
        person,
    };
    SecretsWrap {
        receiver: receiver.me(),
        keys: secrets
            .iter()
            .map(|(public, _)| sealing_key_name(public))
            .collect(),
        sealed: seal_person_secrets(handing, &receiver_key, &plaintext).unwrap(),
    }
}

/// A secret that isn't the half of a key that once counted as the person's
/// is ignored, even from the person's own device.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrap_whose_secret_matches_no_person_key_of_theirs_is_ignored() {
    let (_root, [_admin, bob, _carol, _dave, phone]) = bob_and_a_waiting_phone().await;
    let planted = new_sealing_key_pair().unwrap();
    let bobs = bob.state().store.sealing_secrets().unwrap().remove(0);
    let wraps = vec![sealed_for(
        &bob,
        &bob.me(),
        &phone,
        &[
            (&planted.public, &planted.secret),
            // Bob's real key, with the planted key's secret.
            (&bobs.public, &planted.secret),
        ],
    )];
    phone
        .receive(Forger::new(&bob).seal(Op::PersonSecrets { wraps }))
        .unwrap();

    assert!(phone.state().store.sealing_secrets().unwrap().is_empty());
    assert_eq!(phone.private_access().unwrap(), PrivateAccess::AwaitingSecrets);
}

/// Only a device of the same person hands out that person's secrets: one
/// from someone else, even holding the right secret, is ignored.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_persons_own_devices_can_give_out_their_secrets() {
    let (_root, [admin, bob, carol, _dave, phone]) = bob_and_a_waiting_phone().await;
    let bobs = bob.state().store.sealing_secrets().unwrap().remove(0);
    let mut forger = Forger::new(&carol);
    for person in [bob.me(), carol.me()] {
        let wraps = vec![sealed_for(
            &carol,
            &person,
            &phone,
            &[(&bobs.public, &bobs.secret)],
        )];
        let envelope = forger.seal(Op::PersonSecrets { wraps });
        phone.receive(envelope.clone()).unwrap();
        bob.receive(envelope).unwrap();
    }
    assert!(phone.state().store.sealing_secrets().unwrap().is_empty());

    // Nor does it count as handing them over: Bob's own device still does.
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &phone]).await;
    }
    assert_eq!(phone.private_access().unwrap(), PrivateAccess::Ready);
}

/// An op handing out more than its limits allows counts for nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrap_op_past_its_limits_is_refused() {
    let (_root, [_admin, bob, _carol, _dave, phone]) = bob_and_a_waiting_phone().await;
    let bobs = bob.state().store.sealing_secrets().unwrap().remove(0);
    let one = sealed_for(&bob, &bob.me(), &phone, &[(&bobs.public, &bobs.secret)]);
    let mut too_many_keys = one.clone();
    too_many_keys.keys = (0..=MAX_SECRETS_PER_WRAP as u8).map(|byte| [byte; 32]).collect();
    let mut forger = Forger::new(&bob);
    for wraps in [
        vec![one.clone(); MAX_SECRETS_WRAPS + 1],
        vec![one.clone(), one.clone()],
        vec![too_many_keys],
        Vec::new(),
    ] {
        phone.receive(forger.seal(Op::PersonSecrets { wraps })).unwrap();
    }

    assert!(phone.state().store.sealing_secrets().unwrap().is_empty());
    assert!(
        phone
            .state()
            .store
            .secrets_given_to(&phone.me())
            .unwrap()
            .is_empty()
    );
}

/// Broken wraps, wrong receivers and garbage never make a device fail or
/// keep anything.
#[tokio::test(flavor = "multi_thread")]
async fn broken_person_secrets_never_panic() {
    let (_root, [_admin, bob, _carol, dave, phone]) = bob_and_a_waiting_phone().await;
    let bobs = bob.state().store.sealing_secrets().unwrap().remove(0);
    let good = sealed_for(&bob, &bob.me(), &phone, &[(&bobs.public, &bobs.secret)]);
    let mut forger = Forger::new(&bob);
    for round in 0..64_u8 {
        let mut wrap = good.clone();
        match round % 6 {
            0 => wrap.sealed.ciphertext = vec![round; usize::from(round) * 7],
            1 => wrap.sealed.kem_output = vec![round; usize::from(round)],
            2 => wrap.receiver = dave.me(),
            3 => wrap.keys = vec![[round; 32]],
            4 => wrap.sealed.ciphertext.truncate(usize::from(round) % 16),
            _ => wrap.sealed.ciphertext = vec![0; 4096],
        }
        phone
            .receive(forger.seal(Op::PersonSecrets { wraps: vec![wrap] }))
            .unwrap();
    }

    assert!(phone.state().store.sealing_secrets().unwrap().is_empty());
}

/// Someone with more secrets than one wrap carries gets them all, over
/// several ops.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_with_many_secrets_gets_them_over_several_wrap_ops() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    for _ in 0..20 {
        let pair = new_sealing_key_pair().unwrap();
        bob.state()
            .store
            .put_sealing_secret(&pair, crate::storage::SecretKind::Person)
            .unwrap();
        bob.announce_sealing_key().unwrap();
    }
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    }

    let mut phones = publics(phone.state().store.sealing_secrets().unwrap());
    let mut bobs = publics(bob.state().store.sealing_secrets().unwrap());
    phones.sort();
    bobs.sort();
    assert_eq!(bobs.len(), 21);
    assert_eq!(phones, bobs);
}

/// Someone whose first device is gone still reaches what's granted to them
/// afterwards, on their phone: new channels and DMs.
#[tokio::test(flavor = "multi_thread")]
async fn a_person_whose_first_device_is_gone_reaches_new_channels_and_dms() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    }
    admin.remove_devices(&[bob.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &carol, &dave, &phone]).await;

    let channel = carol.create_private_channel("plans", &[bob.my_id()]).unwrap();
    let dm = carol.open_dm(&[bob.my_id()]).unwrap();
    sync_all(&[&admin, &carol, &dave, &phone]).await;

    assert!(holds_channel_key(&phone, &channel));
    assert!(holds_channel_key(&phone, &dm));
}

/// A device that reads, before the admin's app adds it, gets nothing of
/// its person's: it announces no key, and no sibling hands it secrets.
#[tokio::test(flavor = "multi_thread")]
async fn a_reading_device_before_its_add_gets_no_person_secret() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let device = super::linking::app_on_new_device(root.path(), &bucket);
    let code = bob.create_test_link_code().await.unwrap();
    let crate::workspace::CheckOnNewDevice::Code(shown) =
        super::linking::begin_in_app(&device, &bob, &code).await
    else {
        panic!("the number to show");
    };
    bob.confirm_link(&shown).await.unwrap();
    let reading = device.wait_for_link_handover().await.unwrap();
    let last_seq = bob.state().store.last_seq(&bob.me()).unwrap();

    bob.sync().await;
    reading.sync().await;
    bob.sync().await;

    assert_eq!(reading.private_access().unwrap(), PrivateAccess::NotAdded);
    assert!(reading.state().store.sealing_secrets().unwrap().is_empty());
    let handed_any = (last_seq + 1..=bob.state().store.last_seq(&bob.me()).unwrap()).any(|seq| {
        matches!(
            bob.state().store.stored_op(&bob.me(), seq).unwrap().body.op,
            Op::PersonSecrets { .. }
        )
    });
    assert!(!handed_any, "Bob handed nothing before the add");
}

/// A device removed from the workspace is handed no secret its person gets
/// later, though it once announced its key.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_is_handed_no_new_secret() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    }
    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    let newer = new_sealing_key_pair().unwrap();
    bob.state()
        .store
        .put_sealing_secret(&newer, crate::storage::SecretKind::Person)
        .unwrap();
    bob.announce_sealing_key().unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    let given = bob.state().store.secrets_given_to(&phone.me()).unwrap();
    assert!(!given.contains(&sealing_key_name(&newer.public)));
}

/// A sibling's wrap for a key that arrives before that key's announcement
/// is taken once the announcement does: the order they come in doesn't
/// matter.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrap_arriving_before_its_keys_announcement_is_taken_after() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let tablet = link_device(&admin, &bob, &root.path().join("bobs-tablet"), &bucket).await;
    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &carol, &dave, &tablet, &phone]).await;
    }
    phone.finish_view_work().unwrap();

    // Bob's laptop announces a new key, and stays offline.
    let newer = new_sealing_key_pair().unwrap();
    bob.state()
        .store
        .put_sealing_secret(&newer, crate::storage::SecretKind::Person)
        .unwrap();
    bob.announce_sealing_key().unwrap();
    let announced = bob.state().store.last_seq(&bob.me()).unwrap();

    // The tablet's wrap for it reaches the phone first.
    let wraps = vec![sealed_for(
        &tablet,
        &bob.me(),
        &phone,
        &[(&newer.public, &newer.secret)],
    )];
    phone
        .receive(Forger::new(&tablet).seal(Op::PersonSecrets { wraps }))
        .unwrap();
    let holds_newer = || phone.state().store.has_sealing_secret(&newer.public).unwrap();
    assert!(
        !holds_newer(),
        "not yet a key of Bob's, as far as the phone knows"
    );

    let announcement = bob
        .state()
        .store
        .envelopes_between(&bob.me(), announced, announced)
        .unwrap();
    for envelope in announcement {
        phone.receive(envelope).unwrap();
    }

    assert!(holds_newer());
}

/// A sibling's device key arriving wakes the sync loop, so the duty hands
/// it its person's secrets without waiting for the next pass.
#[tokio::test(flavor = "multi_thread")]
async fn a_siblings_device_key_wakes_the_duty() {
    let (root, bucket, admin, bob, _carol, _dave) = four_members().await;
    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    // Bob learns the phone was added; the phone then announces its key.
    sync_all(&[&admin, &bob]).await;
    phone.sync().await;
    while is_woken(&bob).await {}

    let phones_log = {
        let state = phone.state();
        let last = state.store.last_seq(&phone.me()).unwrap();
        state.store.envelopes_between(&phone.me(), 1, last).unwrap()
    };
    for envelope in phones_log {
        bob.receive(envelope).unwrap();
    }

    assert!(is_woken(&bob).await);
}

async fn is_woken(member: &Workspace) -> bool {
    tokio::time::timeout(
        std::time::Duration::from_millis(200),
        member.inner.wake.notified(),
    )
    .await
    .is_ok()
}

/// A device the person asked to remove gets none of their secrets while
/// the admin's app hasn't acted yet, even once it announces its key.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_its_person_asked_to_remove_is_handed_nothing() {
    let (root, bucket, admin, bob, _carol, _dave) = four_members().await;
    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    bob.sync().await;
    assert!(
        bob.state()
            .store
            .secrets_given_to(&phone.me())
            .unwrap()
            .is_empty()
    );
    bob.remove_my_device(&phone.my_device_id()).await.unwrap();

    phone.sync().await;
    bob.sync().await;
    phone.sync().await;

    assert!(
        bob.state()
            .store
            .secrets_given_to(&phone.me())
            .unwrap()
            .is_empty()
    );
    assert!(phone.state().store.sealing_secrets().unwrap().is_empty());
}

/// A removal request still counts after an unrelated commit moves the
/// epoch: the admin's app acts on it later all the same, so until then the
/// device gets nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_asked_to_remove_is_handed_nothing_after_another_commit() {
    let (root, bucket, admin, bob, _carol, dave) = four_members().await;
    let phone = link_device(&admin, &bob, &root.path().join("bobs-phone"), &bucket).await;
    bob.sync().await;
    bob.remove_my_device(&phone.my_device_id()).await.unwrap();
    admin.remove_member(&dave.my_id()).await.unwrap();

    phone.sync().await;
    bob.sync().await;
    phone.sync().await;

    assert!(
        admin.state().mls.is_member(&phone.me()).unwrap(),
        "not removed yet"
    );
    assert!(
        bob.state()
            .store
            .secrets_given_to(&phone.me())
            .unwrap()
            .is_empty()
    );
    assert!(phone.state().store.sealing_secrets().unwrap().is_empty());
}
