//! A removed device's key asking back in through an ordinary invite. The
//! admin's app refuses it, and if an admin's app skipped that check, no
//! member counts the key as its old person's device again.

use std::path::Path;

use iroh::SecretKey;

use super::{person_keys::bob_with_two_more_devices, support::*};
use crate::{
    Workspace,
    huddle::rules::huddle_members,
    membership::{
        invite::{JoinMailbox, JoinRequest},
        mls::{Mls, binding_message},
        request_seal::seal_request,
    },
    storage::{CountedKey, TEST_DB_KEY},
    transport::bucket::Bucket,
    views::InviteState,
};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Removal {
    ByTheAdmin,
    ByASibling,
    ByItself,
    WithItsPerson,
    /// By an admin's app that skips its checks and leaves the log unfrozen.
    WithoutAFreeze,
}

const REMOVALS: [Removal; 5] = [
    Removal::ByTheAdmin,
    Removal::ByASibling,
    Removal::ByItself,
    Removal::WithItsPerson,
    Removal::WithoutAFreeze,
];

struct Scene {
    root: tempfile::TempDir,
    bucket: Bucket,
    /// `[admin, bob, carol, dave, tablet, phone]`.
    devices: [Workspace; 6],
    /// Carol's DM with Bob.
    dm: String,
    /// A private channel Bob made with Carol and then added Dave to.
    plans: String,
}

/// Bob's phone removed the way `removal` says. Dave last synced before it.
async fn bob_with_a_removed_phone(removal: Removal) -> Scene {
    let (root, bucket, devices) = bob_with_two_more_devices().await;
    let [admin, bob, carol, dave, tablet, phone] = &devices;
    let dm = carol.open_dm(&[bob.my_id()]).unwrap();
    carol.send_message(&dm, "before", None).unwrap();
    let plans = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.add_to_private_channel(&plans, &dave.my_id()).unwrap();
    for _ in 0..2 {
        sync_all(&[admin, bob, carol, dave, tablet, phone]).await;
    }
    match removal {
        Removal::ByTheAdmin => admin.remove_devices(&[phone.my_device_id()]).await.unwrap(),
        Removal::ByASibling => bob.remove_my_device(&phone.my_device_id()).await.unwrap(),
        Removal::ByItself => phone.remove_my_device(&phone.my_device_id()).await.unwrap(),
        Removal::WithItsPerson => admin.remove_member(&bob.my_device_id()).await.unwrap(),
        Removal::WithoutAFreeze => {
            let (from_epoch, signed) = stage_devices_change_unchecked_unfrozen(admin, &phone.me());
            bucket.put_commit(from_epoch, signed).await.unwrap();
        }
    }
    for _ in 0..3 {
        sync_all(&[admin, bob, carol, tablet, phone]).await;
    }
    for _ in 0..3 {
        sync_all(&[admin, bob, carol, tablet]).await;
    }
    assert!(
        !admin.current_members().unwrap().contains(&phone.me()),
        "{removal:?}: the phone is out"
    );
    Scene {
        root,
        bucket,
        devices,
        dm,
        plans,
    }
}

/// The join request `identity` would make from a fresh folder in `dir`.
fn join_request_from(identity: &SecretKey, dir: &Path) -> JoinRequest {
    std::fs::create_dir_all(dir).unwrap();
    let mls = Mls::open(&dir.join("device-mls.db"), TEST_DB_KEY, identity, None, None).unwrap();
    JoinRequest {
        key_package: mls.key_package().unwrap(),
        binding: identity
            .sign(&binding_message(mls.signer_public()))
            .to_bytes()
            .to_vec(),
        name: "Mallory".into(),
        is_bot: false,
        reads_signed_answers: true,
    }
}

/// Posts `identity`'s request through a new invite; returns its token.
async fn ask_to_join(admin: &Workspace, bucket: &Bucket, identity: &SecretKey, dir: &Path) -> String {
    let invite = admin
        .create_test_invite("Mallory", std::time::Duration::from_secs(600))
        .unwrap();
    let request = join_request_from(identity, dir);
    let mailbox = BucketMailbox {
        bucket: bucket.clone(),
        token: invite.token.clone(),
    };
    mailbox
        .post_request(seal_request(&invite, &request).unwrap())
        .await
        .unwrap();
    invite.token
}

fn invite_state(admin: &Workspace, token: &str) -> InviteState {
    admin
        .invites()
        .unwrap()
        .into_iter()
        .find(|invite| invite.token == token)
        .expect("the invite")
        .state
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_ignores_a_removed_devices_key_asking_to_join() {
    for removal in REMOVALS {
        let Scene {
            root,
            bucket,
            devices: [admin, .., phone],
            ..
        } = bob_with_a_removed_phone(removal).await;
        let token = ask_to_join(&admin, &bucket, &phone.inner.identity, &root.path().join("again")).await;
        let fresh = ask_to_join(
            &admin,
            &bucket,
            &SecretKey::generate(),
            &root.path().join("fresh"),
        )
        .await;
        wait_for_request(&admin, &fresh).await;

        assert_eq!(invite_state(&admin, &token), InviteState::Open, "{removal:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_refuses_to_approve_a_removed_devices_key() {
    for removal in REMOVALS {
        let Scene {
            root,
            devices: [admin, .., phone],
            ..
        } = bob_with_a_removed_phone(removal).await;
        let invite = admin
            .create_test_invite("Mallory", std::time::Duration::from_secs(600))
            .unwrap();
        let request = join_request_from(&phone.inner.identity, &root.path().join("again"));
        admin
            .state()
            .store
            .record_join_request(
                &invite.token,
                &phone.me(),
                "Mallory",
                false,
                &postcard::to_stdvec(&request).unwrap(),
            )
            .unwrap();

        let approved = admin.approve_invite(&invite.token).await;

        let error = format!("{:#}", approved.expect_err("refused"));
        assert!(
            error.contains("was in this workspace before"),
            "{removal:?}: {error}"
        );
        assert!(
            !admin.current_members().unwrap().contains(&phone.me()),
            "{removal:?}"
        );
    }
}

fn may_be_in_the_call(viewer: &Workspace, channel: &str, device: &Workspace) -> bool {
    let members = viewer.current_members().unwrap();
    huddle_members(&viewer.state().store, channel, &members)
        .unwrap()
        .expect("the channel")
        .0
        .contains(&device.me())
}

/// The secrets `viewer` saw handed to `device`, sorted.
fn secrets_given_to(viewer: &Workspace, device: &Workspace) -> Vec<Vec<u8>> {
    let mut given = viewer.state().store.secrets_given_to(&device.me()).unwrap();
    given.sort();
    given
}

fn counted_key(viewer: &Workspace, person: &Workspace) -> CountedKey {
    viewer
        .state()
        .store
        .counted_person_key(&person.my_person())
        .unwrap()
        .expect("a counted key")
}

/// An admin's app that skips its checks adds the removed phone's key back.
/// Dave hears of the removal only after that, so he applies it all late.
#[tokio::test(flavor = "multi_thread")]
async fn members_never_count_a_removed_device_let_back_in_as_its_persons() {
    for removal in REMOVALS {
        let Scene {
            root,
            bucket,
            devices: [admin, bob, carol, dave, tablet, phone],
            dm,
            plans,
        } = bob_with_a_removed_phone(removal).await;
        let given_before = secrets_given_to(&bob, &phone);
        let (from_epoch, signed) = stage_devices_change_unchecked(
            &admin,
            &[(&phone.inner.identity, &root.path().join("again"))],
            &[],
            &[],
        );
        bucket.put_commit(from_epoch, signed).await.unwrap();
        for _ in 0..3 {
            sync_all(&[&admin, &bob, &carol, &tablet]).await;
        }
        for _ in 0..3 {
            sync_all(&[&admin, &bob, &carol, &dave, &tablet]).await;
        }
        assert!(
            carol.current_members().unwrap().contains(&phone.me()),
            "{removal:?}"
        );

        assert!(!may_be_in_the_call(&carol, &dm, &phone), "{removal:?}");
        assert_eq!(
            dave.state().store.current_owner(&plans).unwrap(),
            carol.state().store.current_owner(&plans).unwrap(),
            "{removal:?}: Dave and Carol disagree on who owns the channel"
        );
        assert_eq!(
            counted_key(&dave, &bob),
            counted_key(&carol, &bob),
            "{removal:?}: Dave and Carol disagree on Bob's key"
        );
        if removal == Removal::WithItsPerson {
            assert_eq!(
                carol.state().store.current_owner(&plans).unwrap(),
                Some(carol.me()),
                "{removal:?}: the channel passes on"
            );
            assert!(
                carol.create_private_channel("after", &[bob.my_id()]).is_err(),
                "{removal:?}: Bob can be added to a private channel"
            );
            continue;
        }
        let counted = counted_key(&carol, &bob);
        assert!(
            counted.is_person_key,
            "{removal:?}: Bob's key from before any removal counts"
        );
        assert!(
            !phone.state().store.has_sealing_secret(&counted.public).unwrap(),
            "{removal:?}: the phone holds the key new channels are sealed to"
        );
        assert!(!may_be_in_the_call(&bob, &dm, &phone), "{removal:?}");
        for viewer in [&bob, &tablet, &carol] {
            assert_eq!(
                secrets_given_to(viewer, &phone),
                given_before,
                "{removal:?}: Bob's secrets handed to the phone again"
            );
        }
    }
}
