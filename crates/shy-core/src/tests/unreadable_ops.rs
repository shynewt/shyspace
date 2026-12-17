//! Ops this version keeps but never applies (a kind a newer version added,
//! or one signed the other way than its kind needs) must not hold up
//! anyone's later DMs, whoever wrote them: the DM's writer, another of the
//! writer's devices, or the reader.

use super::{private_attacks::newest_key, support::*};
use crate::{
    Workspace, crypto,
    ops::{Envelope, Op, SignatureKind},
};

/// An op of a kind this version doesn't know, next in `author`'s log, as
/// a newer version on that device writes it.
fn newer_kind(author: &Workspace, signature: SignatureKind) -> Envelope {
    let (epoch, key) = current_key(author);
    let state = author.state();
    let seq = state.store.next_seq(&author.me()).unwrap();
    let number = match signature {
        SignatureKind::Ed25519 => None,
        SignatureKind::Hybrid => Some(state.store.next_hybrid_number(&author.me()).unwrap()),
    };
    let unknown = postcard::to_stdvec(&(1u64, 0i64, 200u32, "a kind a newer version added")).unwrap();
    crypto::seal_bytes(&author.inner.signing_keys, &key, epoch, seq, number, unknown).unwrap()
}

/// A message signed hybrid, which its kind doesn't take.
fn wrong_kind(author: &Workspace, _: SignatureKind) -> Envelope {
    let general = channel_id(author, "general");
    let message = Op::Message {
        id: crate::ops::new_owned_id(&author.me()),
        channel: general,
        text: "signed the wrong way".into(),
        reply_to: None,
    };
    Forger::new(author)
        .signing_as(SignatureKind::Hybrid)
        .seal(message)
}

/// Its writer's device takes it in as one it wrote, every other receives it.
fn spread(envelope: &Envelope, devices: &[&Workspace]) {
    for device in devices {
        take_in(device, envelope);
    }
}

fn has_texts(member: &Workspace, channel: &str, expected: &[&str]) -> bool {
    let mut texts = texts_in(member, channel);
    texts.sort();
    let mut expected: Vec<String> = expected.iter().map(|text| text.to_string()).collect();
    expected.sort();
    texts == expected
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dm_after_an_op_this_version_never_applies_reaches_everyone() {
    type Make = fn(&Workspace, SignatureKind) -> Envelope;
    let kinds: [(&str, Make, SignatureKind); 3] = [
        (
            "a newer kind signed with Ed25519",
            newer_kind,
            SignatureKind::Ed25519,
        ),
        ("a newer kind signed hybrid", newer_kind, SignatureKind::Hybrid),
        (
            "a message signed the wrong way",
            wrong_kind,
            SignatureKind::Hybrid,
        ),
    ];
    for (kind, make, signature) in kinds {
        for writer in ["the DM's writer", "the writer's other device", "the reader"] {
            let case = format!("{kind}, by {writer}");
            let (root, bucket, ada, bob) = admin_and_bob().await;
            let phone = link_device(&ada, &ada, &root.path().join("ada-phone"), &bucket).await;
            sync_all(&[&ada, &phone, &bob]).await;
            let author = match writer {
                "the DM's writer" => &ada,
                "the writer's other device" => &phone,
                _ => &bob,
            };

            let unreadable = make(author, signature);
            spread(&unreadable, &[&ada, &phone, &bob]);
            for device in [&ada, &phone, &bob] {
                let store = &device.state().store;
                assert!(
                    store.is_applied(&author.me(), unreadable.seq).unwrap(),
                    "{case}: handled in its turn"
                );
            }
            let dm = ada.open_dm(&[bob.my_id()]).unwrap();
            ada.send_message(&dm, "after it", None)
                .unwrap_or_else(|error| panic!("{case}: {error:#}"));
            sync_all(&[&ada, &phone, &bob]).await;
            bob.send_message(&dm, "a reply", None)
                .unwrap_or_else(|error| panic!("{case}: {error:#}"));
            phone
                .send_message(&dm, "from the phone", None)
                .unwrap_or_else(|error| panic!("{case}: {error:#}"));
            sync_all(&[&ada, &phone, &bob]).await;

            let all = ["after it", "a reply", "from the phone"];
            for (name, member) in [("ada", &ada), ("phone", &phone), ("bob", &bob)] {
                assert!(
                    has_texts(member, &dm, &all),
                    "{case}: {name} sees {:?}",
                    texts_in(member, &dm)
                );
            }
        }
    }
}

/// A newer version may add a kind of private op too. It waits, unread,
/// and the DM's later messages still count.
#[tokio::test(flavor = "multi_thread")]
async fn a_dm_message_after_a_newer_kind_of_private_op_reaches_everyone() {
    for signature in [SignatureKind::Ed25519, SignatureKind::Hybrid] {
        let (root, bucket, ada, bob) = admin_and_bob().await;
        let phone = link_device(&ada, &ada, &root.path().join("ada-phone"), &bucket).await;
        let dm = ada.open_dm(&[bob.my_id()]).unwrap();
        sync_all(&[&ada, &phone, &bob]).await;
        let key = newest_key(&ada, &dm);
        let unknown =
            postcard::to_stdvec(&(dm.clone(), key.generation, 200u32, "a newer private kind")).unwrap();

        let newer = Forger::new(&ada).seal_private_bytes(&key, &unknown, signature);
        spread(&newer, &[&ada, &phone, &bob]);
        for device in [&ada, &phone, &bob] {
            let store = &device.state().store;
            assert!(
                !store.is_private_applied(&ada.me(), newer.seq).unwrap(),
                "{signature:?}: waits unread"
            );
        }
        ada.send_message(&dm, "after it", None)
            .unwrap_or_else(|error| panic!("{signature:?}: {error:#}"));
        bob.send_message(&dm, "a reply", None).unwrap();
        sync_all(&[&ada, &phone, &bob]).await;

        for (name, member) in [("ada", &ada), ("phone", &phone), ("bob", &bob)] {
            assert!(
                has_texts(member, &dm, &["after it", "a reply"]),
                "{signature:?}: {name} sees {:?}",
                texts_in(member, &dm)
            );
        }
    }
}
