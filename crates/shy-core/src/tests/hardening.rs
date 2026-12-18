//! Attacks from members, removed members and anyone with bucket access.
//! Every security rule in docs/security.md has a test here.

use std::{
    collections::HashMap,
    fmt,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use futures_lite::{StreamExt, stream};
use iroh::SecretKey;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, ObjectStoreExt,
    PutMultipartOptions, PutOptions, PutPayload, PutResult, memory::InMemory, path::Path,
};

use super::support::*;
use crate::{
    DataDir, DeviceLink, KeyStorage, Networking, Workspace, crypto,
    membership::{
        commit::{self, FrozenAuthor},
        device::{BoundFreeze, CarriedCertificate, DEVICE_RULES, DeviceCertificate, DeviceRecord},
    },
    ops::{Envelope, Op, OpBody, SignatureKind, now_ms},
    signing::{HybridSignature, Purpose, SigningKeys},
    storage::{DeviceSource, FORK_PROOF_FORMAT},
    sync::encode_fork_proof,
    transport::bucket::{Bucket, parse_segment_name, segment_name_for},
    views::PresenceState,
    workspace::MIN_CHANGE_GAP_MS,
};

fn rename(lamport: u64, page: &str, title: &str) -> OpBody {
    OpBody {
        lamport,
        timestamp_ms: 0,
        op: Op::PageRename {
            id: page.into(),
            title: title.into(),
        },
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_ops_from_non_members_even_with_the_key() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    let (epoch, key) = current_key(&admin);
    let outsider = SecretKey::generate();
    let page = admin.pages().unwrap()[0].id.clone();
    let forged = seal_as(&outsider, &key, epoch, 1, &rename(10_000, &page, "pwned")).unwrap();
    assert!(admin.receive(forged).is_err());
    assert_eq!(admin.pages().unwrap()[0].title, "Getting started");
}

#[tokio::test(flavor = "multi_thread")]
async fn rejects_implausible_lamport_jumps() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let (epoch, key) = current_key(&bob);
    let page = admin.pages().unwrap()[0].id.clone();
    let seq = bob.state().store.next_seq(&bob.me()).unwrap();
    let forged = seal_as(
        &bob.inner.identity,
        &key,
        epoch,
        seq,
        &rename(u64::MAX, &page, "forever"),
    )
    .unwrap();
    admin.receive(forged).unwrap();
    assert_eq!(
        admin.pages().unwrap()[0].title,
        "Getting started",
        "far-future op must wait, not apply"
    );
    admin.rename_page(&page, "Still editable").unwrap();
    assert_eq!(admin.pages().unwrap()[0].title, "Still editable");
}

#[tokio::test(flavor = "multi_thread")]
async fn junk_in_an_ops_slot_does_not_shadow_the_real_op() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let next_seq = bob.state().store.next_seq(&bob.me()).unwrap();
    let (epoch, _) = current_key(&bob);
    let junk = Envelope {
        format: crate::crypto::OP_FORMAT,
        author: bob.me(),
        seq: next_seq,
        epoch,
        nonce: [0; 24],
        ciphertext: vec![1, 2, 3],
    };
    assert!(admin.receive(junk).is_err());

    bob.send_message(&general, "the real message", None).unwrap();
    sync_all(&[&bob, &admin]).await;
    assert!(
        admin
            .messages(&general, None, 50)
            .unwrap()
            .iter()
            .any(|message| message.text == "the real message")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn garbage_commit_does_not_stall_sync_and_admin_repairs_it() {
    let (_root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let bob_epoch = bob.state().mls.epoch().unwrap();
    // Starts the interval of the slow duties, which clear the admin's next
    // slot, so the next light pass only uploads.
    admin.check().await;
    bucket.put_commit(bob_epoch, b"garbage".to_vec()).await.unwrap();

    admin.send_message(&general, "still flowing", None).unwrap();
    admin.check().await;
    bob.sync().await;
    assert!(
        bob.messages(&general, None, 50)
            .unwrap()
            .iter()
            .any(|message| message.text == "still flowing")
    );
    assert!(bob.status().error.unwrap().contains("invalid commit"));

    // The admin's next sync clears it from the slot it would commit into.
    admin.sync().await;
    bob.sync().await;
    assert!(bucket.commit(bob_epoch).await.unwrap().is_none());
    assert_eq!(bob.status().error, None);

    // A real membership change: the admin's commit replaces the garbage.
    let root = tempfile::tempdir().unwrap();
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    assert_eq!(
        bob.state().mls.epoch().unwrap(),
        admin.state().mls.epoch().unwrap()
    );
    carol.send_message(&general, "hi from carol", None).unwrap();
    sync_all(&[&carol, &bob]).await;
    assert!(
        bob.messages(&general, None, 50)
            .unwrap()
            .iter()
            .any(|message| message.text == "hi from carol")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn members_cannot_hijack_each_others_messages() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let original = admin.send_message(&general, "admin's words", None).unwrap();
    let (epoch, key) = current_key(&bob);
    let seq = bob.state().store.next_seq(&bob.me()).unwrap();
    let body = OpBody {
        lamport: 1,
        timestamp_ms: 0,
        op: Op::Message {
            id: original.clone(),
            channel: general.clone(),
            text: "forged".into(),
            reply_to: None,
        },
    };
    let forged = seal_as(&bob.inner.identity, &key, epoch, seq, &body).unwrap();
    admin.receive(forged).unwrap(); // skipped as unappliable, never applied
    let message = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .find(|m| m.id == original)
        .unwrap();
    assert_eq!(message.text, "admin's words");
}

#[tokio::test(flavor = "multi_thread")]
async fn another_persons_device_cannot_edit_or_delete_my_message() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let carols_phone = link_device(&admin, &carol, &root.path().join("phone"), &bucket).await;
    let general = channel_id(&admin, "general");
    let message = bob.send_message(&general, "Bob's words", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &carols_phone]).await;

    assert!(carols_phone.edit_message(&message, "Carol's now").is_err());
    assert!(carols_phone.delete_message(&message).is_err());
    let mut forger = Forger::new(&carols_phone);
    for op in [
        Op::MessageEdit {
            id: message.clone(),
            text: "Carol's now".into(),
        },
        Op::Delete { id: message.clone() },
    ] {
        admin.receive(forger.seal(op)).unwrap();
    }

    let shown: Vec<_> = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|shown| shown.text)
        .collect();
    assert!(shown.contains(&"Bob's words".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backdated_edit_from_before_the_device_was_linked_counts_nowhere() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let general = channel_id(&admin, "general");
    let message = bob.send_message(&general, "Bob's words", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let (old_epoch, old_key) = current_key(&admin);
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    // An edit sealed in the epoch before the phone was linked.
    let body = OpBody {
        lamport: 9_000,
        timestamp_ms: 0,
        op: Op::MessageEdit {
            id: message.clone(),
            text: "backdated".into(),
        },
    };
    let seq = phone.state().store.next_seq(&phone.me()).unwrap();
    let backdated = seal_as(&phone.inner.identity, &old_key, old_epoch, seq, &body).unwrap();

    // Carol hears it before and after she learns of the link; the phone
    // wasn't a member then, so it is refused either way.
    assert!(carol.receive(backdated.clone()).is_err());
    sync_all(&[&admin, &bob, &carol]).await;
    assert!(carol.receive(backdated.clone()).is_err());
    assert!(admin.receive(backdated).is_err());

    for member in [&admin, &carol] {
        let shown: Vec<_> = member
            .messages(&general, None, 50)
            .unwrap()
            .into_iter()
            .map(|shown| shown.text)
            .collect();
        assert!(shown.contains(&"Bob's words".to_string()), "{shown:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admins_second_device_cannot_use_admin_powers() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let admins_phone = link_device(&admin, &admin, &root.path().join("phone"), &bucket).await;
    let general = channel_id(&admin, "general");
    let message = bob.send_message(&general, "Bob's words", None).unwrap();
    sync_all(&[&admin, &bob, &admins_phone]).await;

    assert!(admins_phone.set_workspace_look(Some("dusk"), None).is_err());
    assert!(admins_phone.delete_message(&message).is_err());
    let mut forger = Forger::new(&admins_phone);
    for op in [
        Op::Delete { id: message.clone() },
        Op::WorkspaceLook {
            theme: Some("dusk".into()),
            accent: None,
        },
    ] {
        bob.receive(forger.seal(op)).unwrap();
    }

    assert!(texts_in(&bob, &general).contains(&"Bob's words".to_string()));
    assert_eq!(bob.workspace_look().unwrap(), admin.workspace_look().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_device_cannot_create_an_id_with_its_siblings_prefix() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &phone]).await;
    let general = channel_id(&admin, "general");
    let in_bobs_name = crate::ops::new_owned_id(&bob.me());

    admin
        .receive(Forger::new(&phone).seal(Op::Message {
            id: in_bobs_name.clone(),
            channel: general.clone(),
            text: "one id, two logs".into(),
            reply_to: None,
        }))
        .unwrap();

    assert!(
        admin
            .messages(&general, None, 50)
            .unwrap()
            .iter()
            .all(|shown| shown.id != in_bobs_name)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn junk_in_our_own_name_cannot_break_our_own_sequence() {
    let (_root, _bucket, _admin, bob) = admin_and_bob().await;
    let general = channel_id(&bob, "general");
    let (epoch, _) = current_key(&bob);
    let junk = |seq| Envelope {
        format: crate::crypto::OP_FORMAT,
        author: bob.me(),
        seq,
        epoch: epoch + 1,
        nonce: [0; 24],
        ciphertext: vec![0],
    };
    assert!(bob.receive(junk(1 << 40)).is_err(), "this device never wrote it");
    assert!(bob.receive(junk(u64::MAX)).is_err());
    bob.send_message(&general, "still works", None).unwrap();
    assert!(
        bob.messages(&general, None, 50)
            .unwrap()
            .iter()
            .any(|message| message.text == "still works")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_forgets_a_staged_commit_that_was_never_recorded() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("ada");
    let bucket = memory_bucket();
    let admin = create_admin(&dir, &bucket).await;
    {
        let mut state = admin.state();
        let identity = SecretKey::generate();
        let joiner = crate::membership::mls::Mls::open(
            &root.path().join("j.db"),
            crate::storage::TEST_DB_KEY,
            &identity,
            None,
            None,
        )
        .unwrap();
        let key_package = joiner.key_package().unwrap();
        let binding = crate::membership::mls::binding_by(&identity, &key_package);
        let (_, key_package) = state.mls.verify_key_package(&key_package, &binding).unwrap();
        state.mls.add_member(key_package, &[], &[0; 32]).unwrap(); // staged, then "crash"
    }
    drop(admin);
    let reopened = Workspace::open_with(&data_dir(&dir), connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    let state = reopened.state();
    assert_eq!(state.mls.epoch().unwrap(), 0);
    assert!(!state.mls.has_pending_commit());
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_ops_are_capped() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let (epoch, _) = current_key(&admin);
    for seq in 0..2_100u64 {
        let junk = Envelope {
            format: crate::crypto::OP_FORMAT,
            author: bob.me(),
            seq: 1_000_000 + seq,
            epoch: epoch + 1,
            nonce: [0; 24],
            ciphertext: vec![],
        };
        admin.receive(junk).unwrap();
    }
    assert_eq!(admin.state().store.pending().unwrap().len(), 2_000);
    for seq in 0..2_100u64 {
        let hint = in_a_newer_format(Envelope {
            format: crate::crypto::OP_FORMAT,
            author: bob.me(),
            seq: 2_000_000 + seq,
            epoch,
            nonce: [0; 24],
            ciphertext: vec![],
        });
        admin.receive(hint).unwrap();
    }
    let pending = admin.state().store.pending().unwrap();
    assert_eq!(pending.len(), 2_000);
    assert!(
        pending
            .iter()
            .all(|parked| parked.format > crate::crypto::OP_FORMAT)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn removed_members_cannot_backdate_ops_with_old_keys() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "written before removal", None)
        .unwrap();
    bob.sync().await;

    let (old_epoch, old_key) = current_key(&bob);
    let next_seq = bob.state().store.next_seq(&bob.me()).unwrap();
    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &carol]).await;
    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    sync_all(&[&admin, &carol, &dave]).await;

    let body = OpBody {
        lamport: 1_000,
        timestamp_ms: 0,
        op: Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: "forged after removal".into(),
            reply_to: None,
        },
    };
    let forged = seal_as(&bob.inner.identity, &old_key, old_epoch, next_seq, &body).unwrap();
    for member in [&admin, &carol, &dave] {
        assert!(member.receive(forged.clone()).is_err());
        let texts: Vec<_> = member
            .messages(&general, None, 50)
            .unwrap()
            .into_iter()
            .map(|m| m.text)
            .collect();
        assert!(texts.contains(&"written before removal".to_string()));
        assert!(!texts.contains(&"forged after removal".to_string()));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_applied_just_before_a_removal_arrives_are_undone() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let general = channel_id(&admin, "general");
    let earlier = bob
        .send_message(&general, "written before removal", None)
        .unwrap();
    let page = bob.create_page("Plans", None).unwrap();
    bob.edit_page(&page, crate::Edit::Append("agreed plan")).unwrap();
    bob.sync().await;
    carol.sync().await;
    carol.set_draft(&general, "unsent thought").unwrap();
    carol.mark_read(&general, &earlier).unwrap();

    admin.remove_member(&bob.my_id()).await.unwrap();
    // Bob gets a last word in live, before Carol hears about the removal:
    // a new message, a delete of his earlier one, and a page edit.
    let mut forger = Forger::new(&bob);
    let last_word = crate::ops::new_owned_id(&bob.me());
    let late_edit = page_update(
        &bob,
        &page,
        carol.page_state(&page).unwrap().as_deref(),
        crate::Edit::Append("SNEAKED-INTO-PAGE"),
    );
    for op in [
        Op::Message {
            id: last_word.clone(),
            channel: general.clone(),
            text: "SENT-AFTER-REMOVAL".into(),
            reply_to: None,
        },
        Op::Delete { id: earlier.clone() },
        late_edit,
    ] {
        carol.receive(forger.seal(op)).unwrap();
    }
    carol.react(&last_word, "👍", true).unwrap();
    let texts = texts_in(&carol, &general);
    assert!(texts.contains(&"SENT-AFTER-REMOVAL".to_string()));
    assert!(!texts.contains(&"written before removal".to_string()));
    assert!(carol.page_text(&page).unwrap().contains("SNEAKED-INTO-PAGE"));

    carol.sync().await;
    admin.sync().await;
    for member in [&admin, &carol] {
        let texts = texts_in(member, &general);
        assert!(texts.contains(&"written before removal".to_string()));
        assert!(!texts.contains(&"SENT-AFTER-REMOVAL".to_string()));
        assert!(member.search("SENT-AFTER-REMOVAL", 10).unwrap().is_empty());
        assert_eq!(member.page_text(&page).unwrap(), "agreed plan");
    }
    assert_eq!(shared_view(&carol, &general), shared_view(&admin, &general));
    assert_eq!(
        carol.state().store.last_seq(&bob.me()).unwrap(),
        admin.state().store.last_seq(&bob.me()).unwrap(),
        "Carol's copy of Bob's log ends where the removal froze it"
    );
    assert_eq!(carol.drafts().unwrap().len(), 1, "drafts are kept");
    assert!(
        carol
            .channels()
            .unwrap()
            .iter()
            .any(|channel| channel.id == general && channel.unread == 0),
        "read markers are kept"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_page_update_cannot_stop_a_device_following_a_removal() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let general = channel_id(&admin, "general");
    let mut forger = Forger::new(&bob);
    // Planted earlier, so it is part of Bob's log that everyone keeps.
    let damaged = forger.seal(Op::DocUpdate {
        page: crate::ops::new_owned_id(&bob.me()),
        nonce: NONCE,
        update: b"not a yjs update".to_vec(),
    });
    for member in [&admin, &carol] {
        member.receive(damaged.clone()).unwrap();
    }

    admin.remove_member(&bob.my_id()).await.unwrap();
    carol
        .receive(forger.seal(Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: "SENT-AFTER-REMOVAL".into(),
            reply_to: None,
        }))
        .unwrap();
    carol.sync().await;

    assert_eq!(carol.status().error, None);
    assert_eq!(
        current_key(&carol).0,
        current_key(&admin).0,
        "Carol reached the new epoch"
    );
    assert!(!texts_in(&carol, &general).contains(&"SENT-AFTER-REMOVAL".to_string()));
}

/// A page is one Yjs text, and an editor only appends its own new pieces:
/// updates shaped otherwise are refused before yrs sees them, so these
/// don't overflow the stack (nested values; clients with no pieces) on every
/// device that pulls them.
#[tokio::test(flavor = "multi_thread")]
async fn crafted_page_updates_cannot_crash_or_exhaust_a_device() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let page = admin.pages().unwrap()[0].id.clone();
    let before = admin.page_text(&page).unwrap();
    let mut nested_arrays = vec![1, 1, 1, 0, 8, 1, 7];
    nested_arrays.extend_from_slice(b"content");
    nested_arrays.push(1);
    for _ in 0..400_000 {
        nested_arrays.extend_from_slice(&[117, 1]);
    }
    nested_arrays.extend_from_slice(&[126, 0]);
    let mut clients_with_no_pieces = vec![0xa0, 0x8d, 0x06];
    for client in 0..100_000_u32 {
        clients_with_no_pieces.push(0);
        let mut value = client;
        while value >= 0x80 {
            clients_with_no_pieces.push((value as u8 & 0x7f) | 0x80);
            value >>= 7;
        }
        clients_with_no_pieces.extend_from_slice(&[value as u8, 0]);
    }
    clients_with_no_pieces.push(0);
    let mut forger = Forger::new(&bob);

    for update in [nested_arrays, clients_with_no_pieces] {
        admin
            .receive(forger.seal(Op::DocUpdate {
                page: page.clone(),
                nonce: NONCE,
                update,
            }))
            .unwrap();
    }
    assert_eq!(admin.page_text(&page).unwrap(), before);

    let state = admin.page_state(&page).unwrap();
    let honest = page_update(
        &bob,
        &page,
        state.as_deref(),
        crate::pages::Edit::Append("still editable"),
    );
    admin.receive(forger.seal(honest)).unwrap();
    assert!(admin.page_text(&page).unwrap().ends_with("still editable"));
}

#[tokio::test(flavor = "multi_thread")]
async fn malformed_sealing_keys_from_others_are_skipped() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let announced = admin.state().store.sealing_key_of(&bob.me()).unwrap();
    let general = channel_id(&admin, "general");
    let mut forger = Forger::new(&bob);
    let key_len = announced.as_ref().unwrap().len();
    let classical = vec![7; 32];
    let out_of_range = vec![0xff; key_len];
    for public in [vec![], vec![7; key_len - 1], classical, out_of_range] {
        admin.receive(forger.seal(Op::SealingKey { public })).unwrap();
    }
    admin
        .receive(forger.seal(Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: "still heard".into(),
            reply_to: None,
        }))
        .unwrap();
    assert_eq!(admin.state().store.sealing_key_of(&bob.me()).unwrap(), announced);
    assert!(texts_in(&admin, &general).contains(&"still heard".to_string()));
}

/// Someone who can forge Ed25519 signs Bob's next key op with it alone,
/// announcing a sealing key of their own. A key op needs Bob's hybrid
/// signature, so it never applies: it is kept at its place like an op of a
/// kind the app doesn't know, and Bob's real one still counts there.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_op_signed_with_ed25519_alone_never_applies_and_the_real_one_does() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let forgers_key = crate::private::crypto::new_sealing_key_pair().unwrap().public;
    let bobs_key = crate::private::crypto::new_sealing_key_pair().unwrap().public;
    let announced = admin.state().store.sealing_key_of(&bob.me()).unwrap();
    let stripped = Forger::new(&bob)
        .signing_as(SignatureKind::Ed25519)
        .seal(Op::SealingKey { public: forgers_key });
    let seq = stripped.seq;

    admin.receive(stripped).unwrap();

    let state = admin.state();
    assert!(state.store.is_applied(&bob.me(), seq).unwrap());
    assert_eq!(state.store.sealing_key_of(&bob.me()).unwrap(), announced);
    assert!(
        state
            .store
            .pending()
            .unwrap()
            .iter()
            .all(|parked| parked.author != bob.me())
    );
    drop(state);
    admin
        .receive(Forger::new(&bob).seal(Op::SealingKey {
            public: bobs_key.clone(),
        }))
        .unwrap();
    assert_eq!(
        admin.state().store.sealing_key_of(&bob.me()).unwrap(),
        Some(bobs_key)
    );
}

/// A hybrid op whose author has no pin here yet waits, as one whose epoch
/// key hasn't come does, and applies once the pin arrives.
#[tokio::test(flavor = "multi_thread")]
async fn a_hybrid_op_waits_for_its_authors_pin() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let rename = Forger::new(&bob).seal(Op::ChannelRename {
        id: general.clone(),
        name: "renamed".into(),
    });
    admin.state().store.execute_for_test(&format!(
        "DELETE FROM member_signing_keys WHERE member = x'{}'",
        hex::encode(bob.me().as_bytes())
    ));

    admin.receive(rename).unwrap();
    assert_eq!(admin.state().store.pending().unwrap().len(), 1, "waits");
    admin
        .state()
        .store
        .pin_signing_key(&signer_of(&bob.inner.identity))
        .unwrap();
    admin.sync().await;

    let name = admin
        .channels()
        .unwrap()
        .into_iter()
        .find(|listed| listed.id == general)
        .unwrap()
        .name;
    assert_eq!(name, "renamed");
}

/// Hybrid unless frequent, both ways. Bob signs another message for the
/// place of his first, hybrid, as if a hybrid op could win a place with
/// what it says: it never applies, and only takes the place from the first
/// as any hybrid op of his could. A delete must suit whose item it
/// removes: Bob's of his own signed hybrid, or the admin's of Bob's with
/// Ed25519 alone, removes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn each_kind_must_carry_the_signature_it_needs() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "the first", None).unwrap();
    let first = bob.state().store.last_seq(&bob.me()).unwrap();
    bob.send_message(&general, "the kept", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    let bobs_message = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .find(|shown| shown.text == "the kept")
        .unwrap()
        .id;
    let mut second = Forger::new(&bob).signing_as(SignatureKind::Hybrid);
    second.next_seq = first;
    let second = second.seal(Op::Message {
        id: crate::ops::new_owned_id(&bob.me()),
        channel: general.clone(),
        text: "the second".into(),
        reply_to: None,
    });

    admin.receive(second).unwrap();
    assert!(!is_forked(&admin, &bob.me(), first));
    assert_eq!(texts_in(&admin, &general), ["the kept"]);
    let admins_delete = Forger::new(&admin)
        .signing_as(SignatureKind::Ed25519)
        .seal(Op::Delete {
            id: bobs_message.clone(),
        });
    let shown_before = [&admin, &bob].map(|member| texts_in(member, &general));
    for member in [&admin, &bob] {
        // The admin counted "the second" at Bob's next number, which Bob
        // never saw, so each side gets the number it takes in order.
        let in_order = member.state().store.next_hybrid_number(&bob.me()).unwrap();
        let bobs_delete = Forger::new(&bob)
            .signing_as(SignatureKind::Hybrid)
            .numbered(in_order)
            .seal(Op::Delete {
                id: bobs_message.clone(),
            });
        take_in(member, &bobs_delete);
        take_in(member, &admins_delete);
        assert_eq!(
            member.state().store.next_hybrid_number(&bob.me()).unwrap(),
            in_order + 1,
            "counted in order, so only its kind keeps it from applying"
        );
    }
    for (member, shown) in [&admin, &bob].into_iter().zip(shown_before) {
        assert!(shown.contains(&"the kept".to_string()));
        assert_eq!(texts_in(member, &general), shown);
    }
}

/// A removed member's hybrid ops keep verifying under the pin every member
/// holds, so a newcomer reading their log counts their grant. A copy signed
/// with another ML-DSA key is refused, and one with Ed25519 alone is kept
/// beside it like an op of a kind no version knows: neither proves a fork,
/// and the grant still counts.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_members_hybrid_op_verifies_for_a_newcomer_and_a_forged_one_does_not() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    bob.create_private_channel("plans", &[admin.my_id()]).unwrap();
    sync_all(&[&admin, &bob]).await;
    let last_seq = bob.state().store.last_seq(&bob.me()).unwrap();
    let grant_seq = (1..=last_seq)
        .find(|seq| {
            let op = bob.state().store.stored_op(&bob.me(), *seq).unwrap();
            matches!(op.body.op, Op::KeyGrant { .. })
        })
        .unwrap();
    admin.remove_member(&bob.my_id()).await.unwrap();
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &carol]).await;

    let read = carol.state().store.stored_op(&bob.me(), grant_seq).unwrap();
    assert!(read.hybrid_number.is_some());
    carol.state().store.rebuild_views(carol.apply_context()).unwrap();
    assert!(carol.state().store.stored_op(&bob.me(), grant_seq).is_ok());

    let real = carol
        .state()
        .store
        .envelopes_between(&bob.me(), grant_seq, grant_seq)
        .unwrap()
        .remove(0);
    let epoch_key = carol.state().store.epoch_key(real.epoch).unwrap().unwrap();
    let body = OpBody {
        lamport: read.body.lamport + 1,
        ..read.body
    };
    let forged = SigningKeys::forged(&bob.inner.identity, &SecretKey::generate());
    let under_another_key = crypto::seal(&forged, &epoch_key, real.epoch, grant_seq, Some(1), &body).unwrap();
    let stripped = crypto::seal(&forged, &epoch_key, real.epoch, grant_seq, None, &body).unwrap();
    assert!(carol.receive(under_another_key).is_err());
    carol.receive(stripped).unwrap();

    assert!(!is_forked(&carol, &bob.me(), grant_seq));
    assert!(carol.state().store.rival(&bob.me(), grant_seq).unwrap().is_some());
    let counted = carol.state().store.stored_op(&bob.me(), grant_seq).unwrap();
    assert_eq!(counted.hybrid_number, read.hybrid_number);
}

/// A version that couldn't judge an op's kind (one added later) kept it in
/// the log; once a newer version rebuilds, it may turn out signed wrong for
/// its kind. It counts for nothing, and the rebuild finishes.
#[tokio::test(flavor = "multi_thread")]
async fn a_stored_op_signed_wrong_for_its_kind_counts_for_nothing_on_rebuild() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let mut forger = Forger::new(&bob).signing_as(SignatureKind::Ed25519);
    let rename = forger.seal(Op::ChannelRename {
        id: general.clone(),
        name: "renamed".into(),
    });
    admin.state().store.insert_applied(&rename, None, true).unwrap();

    admin.state().store.rebuild_views(admin.apply_context()).unwrap();

    let name = |member: &Workspace| {
        member
            .channels()
            .unwrap()
            .into_iter()
            .find(|listed| listed.id == general)
            .unwrap()
            .name
    };
    assert_eq!(name(&admin), "general");
    admin
        .receive(forger.seal(Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: "after it".into(),
            reply_to: None,
        }))
        .unwrap();
    assert!(texts_in(&admin, &general).contains(&"after it".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn ordinary_ops_cannot_reach_private_ids() {
    use crate::private::ids::{new_private_message_id, private_channel_id};
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let private = private_channel_id(&bob.me(), &[0; 32], "secret", &[], &[]).unwrap();
    let message = new_private_message_id(&private, &bob.me());
    let mut forger = Forger::new(&bob);
    for op in [
        Op::ChannelCreate {
            id: private.clone(),
            name: "secret".into(),
        },
        Op::Message {
            id: message.clone(),
            channel: private.clone(),
            text: "PLAIN-INTO-PRIVATE".into(),
            reply_to: None,
        },
        Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: "PLAIN-REPLY-TO-PRIVATE".into(),
            reply_to: Some(message.clone()),
        },
        Op::Reaction {
            message: message.clone(),
            emoji: "👍".into(),
            active: true,
        },
    ] {
        admin.receive(forger.seal(op)).unwrap();
    }
    assert!(admin.messages(&private, None, 50).unwrap().is_empty());
    assert!(!texts_in(&admin, &general).contains(&"PLAIN-REPLY-TO-PRIVATE".to_string()));
    assert!(
        admin
            .channels()
            .unwrap()
            .iter()
            .all(|channel| channel.id != private)
    );
    assert_eq!(
        admin.state().store.count_where("reactions", "message", &message),
        0
    );

    // Not even the admin can delete in a channel they can't see.
    bob.receive(Forger::new(&admin).seal(Op::Delete { id: private.clone() }))
        .unwrap();
    assert!(!bob.state().store.is_deleted(&private).unwrap());
}

/// What every member should see the same, leaving out personal state.
fn shared_view(member: &Workspace, channel: &str) -> Vec<(String, String, bool, u64)> {
    member
        .messages(channel, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| (message.id, message.text, message.is_edited, message.lamport))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_data_directory_alone_reveals_nothing() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("ada");
    let admin = create_admin(&dir, &memory_bucket()).await;
    let general = channel_id(&admin, "general");
    admin.send_message(&general, "LOCAL-SECRET-TEXT", None).unwrap();
    let identity = admin.inner.identity.to_bytes();
    drop(admin);

    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        let contains = |needle: &[u8]| bytes.windows(needle.len()).any(|window| window == needle);
        assert!(
            !contains(b"LOCAL-SECRET-TEXT"),
            "message text in {}",
            path.display()
        );
        assert!(
            !contains(b"test-bucket-secret"),
            "bucket secret in {}",
            path.display()
        );
        assert!(!contains(&identity), "identity key in {}", path.display());
    }

    let plain = rusqlite::Connection::open(dir.join("shy.db")).unwrap();
    assert!(
        plain
            .query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
            .is_err()
    );

    let other_key = root.path().join("other.key");
    std::fs::write(&other_key, [9u8; 32]).unwrap();
    let wrong_key = DataDir::new(&dir, KeyStorage::File(other_key));
    let error = Workspace::open_with(&wrong_key, connector(&memory_bucket()), Networking::Offline)
        .await
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("can't be decrypted"), "{error:#}");

    let missing_key = root.path().join("missing.key");
    let no_key = DataDir::new(&dir, KeyStorage::File(missing_key.clone()));
    let error = Workspace::open_with(&no_key, connector(&memory_bucket()), Networking::Offline)
        .await
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("no device key"), "{error:#}");
    assert!(
        !missing_key.exists(),
        "no new key is made for data that's already there"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn gaps_in_a_log_cannot_be_filled_after_removal() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let (epoch, key) = current_key(&bob);
    let next_seq = bob.state().store.next_seq(&bob.me()).unwrap();
    let message = |text: &str| OpBody {
        lamport: 5_000,
        timestamp_ms: 0,
        op: Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: text.into(),
            reply_to: None,
        },
    };
    // Before removal, Bob publishes far ahead, leaving a gap to fill later.
    let far_ahead = seal_as(
        &bob.inner.identity,
        &key,
        epoch,
        next_seq + 1_000,
        &message("far ahead"),
    )
    .unwrap();
    admin.receive(far_ahead).unwrap();

    admin.remove_member(&bob.my_id()).await.unwrap();
    let in_gap = seal_as(
        &bob.inner.identity,
        &key,
        epoch,
        next_seq,
        &message("slipped into the gap"),
    )
    .unwrap();
    assert!(admin.receive(in_gap).is_err());
    admin.sync().await;

    let texts: Vec<_> = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect();
    assert!(
        !texts
            .iter()
            .any(|text| text == "far ahead" || text == "slipped into the gap")
    );
    assert!(
        admin.state().store.pending().unwrap().is_empty(),
        "the parked op is dropped once frozen"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_op_that_cannot_apply_does_not_block_later_ones() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let (epoch, key) = current_key(&bob);
    let seq = bob.state().store.next_seq(&bob.me()).unwrap();
    let message = |id: String, text: &str| OpBody {
        lamport: 9_000,
        timestamp_ms: 0,
        op: Op::Message {
            id,
            channel: general.clone(),
            text: text.into(),
            reply_to: None,
        },
    };
    let claims_admins_id = message(crate::ops::new_owned_id(&admin.me()), "bad");
    let good = message(crate::ops::new_owned_id(&bob.me()), "good after bad");
    let bad = seal_as(&bob.inner.identity, &key, epoch, seq, &claims_admins_id).unwrap();
    let next = seal_as(&bob.inner.identity, &key, epoch, seq + 1, &good).unwrap();

    admin.receive(next).unwrap();
    admin.receive(bad).unwrap();
    admin.sync().await;
    let texts: Vec<_> = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect();
    assert!(texts.contains(&"good after bad".to_string()));
    assert!(!texts.contains(&"bad".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn forged_edits_and_deletes_of_someone_elses_content_are_skipped() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let message = admin.send_message(&general, "the real text", None).unwrap();
    let page = admin.create_page("Plans", None).unwrap();
    sync_all(&[&admin, &bob]).await;

    let forgeries = [
        Op::MessageEdit {
            id: message.clone(),
            text: "forged".into(),
        },
        Op::Delete { id: message.clone() },
        Op::Delete { id: general.clone() },
        Op::Delete { id: page.clone() },
    ];
    let mut forger = Forger::new(&bob);
    for op in forgeries {
        admin.receive(forger.seal(op)).unwrap();
    }
    admin.sync().await;

    let messages = admin.messages(&general, None, 50).unwrap();
    let kept = messages.iter().find(|candidate| candidate.id == message).unwrap();
    assert_eq!(kept.text, "the real text");
    assert!(!kept.is_edited);
    assert!(
        admin
            .channels()
            .unwrap()
            .iter()
            .any(|channel| channel.id == general)
    );
    assert!(
        admin
            .pages()
            .unwrap()
            .iter()
            .any(|candidate| candidate.id == page)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn edits_and_deletes_must_name_an_item_of_the_right_kind() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let page = admin.create_page("Plans", None).unwrap();
    let message = admin.send_message(&general, "hello", None).unwrap();

    assert!(
        admin.delete_message(&general).is_err(),
        "a channel id isn't a message"
    );
    assert!(
        admin.edit_message(&page, "text").is_err(),
        "a page id isn't a message"
    );
    assert!(admin.delete_page(&message).is_err(), "a message id isn't a page");
    assert!(admin.delete_channel(&page).is_err(), "a page id isn't a channel");
    assert!(admin.edit_message("missing", "text").is_err());
    assert!(
        admin
            .channels()
            .unwrap()
            .iter()
            .any(|channel| channel.id == general)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn channel_names_from_others_must_be_plain_and_short() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let (epoch, key) = current_key(&bob);
    let first_seq = bob.state().store.next_seq(&bob.me()).unwrap();
    let long_name = "x".repeat(10_000);
    let renames = [
        "fine-name",
        "\u{202e}lanreg",
        "",
        long_name.as_str(),
        "line\nbreak",
    ];
    let mut ops: Vec<Op> = renames
        .into_iter()
        .map(|name| Op::ChannelRename {
            id: general.clone(),
            name: name.into(),
        })
        .collect();
    ops.push(Op::Message {
        id: crate::ops::new_owned_id(&bob.me()),
        channel: general.clone(),
        text: "still delivered".into(),
        reply_to: None,
    });
    let first_number = bob.state().store.next_hybrid_number(&bob.me()).unwrap();
    for (offset, op) in ops.into_iter().enumerate() {
        let is_hybrid = op.signature_kind() == Some(SignatureKind::Hybrid);
        let body = OpBody {
            lamport: 9_000 + offset as u64,
            timestamp_ms: 0,
            op,
        };
        let seq = first_seq + offset as u64;
        let envelope = match is_hybrid {
            true => {
                let number = first_number + offset as u64;
                seal_numbered_as(&bob.inner.identity, &key, epoch, seq, number, &body)
            }
            false => seal_as(&bob.inner.identity, &key, epoch, seq, &body),
        };
        admin.receive(envelope.unwrap()).unwrap();
    }

    let names: Vec<_> = admin
        .channels()
        .unwrap()
        .into_iter()
        .map(|channel| channel.name)
        .collect();
    assert_eq!(
        names,
        vec!["fine-name".to_string()],
        "later, invalid names are skipped"
    );
    let texts: Vec<_> = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect();
    assert!(texts.contains(&"still delivered".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_from_a_newer_version_wait_instead_of_being_dropped() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let (epoch, key) = current_key(&bob);
    let seq = bob.state().store.next_seq(&bob.me()).unwrap();
    // An op in a format this version doesn't know.
    let change = postcard::to_stdvec("a new kind of change").unwrap();
    let from_the_future =
        in_a_newer_format(seal_bytes_as(&bob.inner.identity, &key, epoch, seq, change).unwrap());
    let next = OpBody {
        lamport: 9_001,
        timestamp_ms: 0,
        op: Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: "after the new kind".into(),
            reply_to: None,
        },
    };
    let next = seal_as(&bob.inner.identity, &key, epoch, seq + 1, &next).unwrap();

    admin.receive(from_the_future).unwrap();
    admin.receive(next).unwrap();
    admin.sync().await;

    assert_eq!(
        admin.state().store.pending().unwrap().len(),
        2,
        "both wait for an update"
    );
    let texts: Vec<_> = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect();
    assert!(!texts.contains(&"after the new kind".to_string()));
    let status = admin.status();
    assert!(status.needs_update, "the app says to update");
    assert_eq!(status.needs_update_from, [bob.my_id()], "and whose app sent it");
}

/// Every op says which format it's in. One signed in our own format that
/// still doesn't decode is junk, not a newer version: it raises no update
/// notice, and it's recorded as handled so its author's later ops apply.
#[tokio::test(flavor = "multi_thread")]
async fn signed_junk_in_our_format_is_skipped_not_announced() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let (epoch, key) = current_key(&bob);
    let next = bob.state().store.next_seq(&bob.me()).unwrap();
    let junk = postcard::to_stdvec("not an op").unwrap();
    let after = OpBody {
        lamport: 9_001,
        timestamp_ms: 0,
        op: Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: "after the junk".into(),
            reply_to: None,
        },
    };

    admin
        .receive(seal_bytes_as(&bob.inner.identity, &key, epoch, next, junk).unwrap())
        .unwrap();
    admin
        .receive(seal_as(&bob.inner.identity, &key, epoch, next + 1, &after).unwrap())
        .unwrap();
    admin.sync().await;

    let status = admin.status();
    assert!(!status.needs_update, "no update notice for junk");
    let texts: Vec<_> = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect();
    assert!(texts.contains(&"after the junk".to_string()), "{texts:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_op_far_ahead_raises_no_update_alarm() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let (epoch, key) = current_key(&bob);
    let far_ahead = bob.state().store.next_seq(&bob.me()).unwrap() + 500;
    let change = postcard::to_stdvec("a new kind of change").unwrap();
    admin
        .receive(in_a_newer_format(
            seal_bytes_as(&bob.inner.identity, &key, epoch, far_ahead, change).unwrap(),
        ))
        .unwrap();
    admin.sync().await;

    let status = admin.status();
    assert!(!status.needs_update);
    assert!(status.needs_update_from.is_empty());
    assert_eq!(status.error, None, "sync still reports success");
}

/// Anyone holding the bucket's keys can put a newer format in front of
/// junk, and nothing in it can be checked. It is only a hint: it may ask
/// for an update, but never takes Bob's place in his log or counts toward
/// a fork, and his real op still applies there.
#[tokio::test(flavor = "multi_thread")]
async fn a_fake_op_in_a_newer_format_never_takes_a_place_or_makes_a_fork() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let mut forger = Forger::new(&bob);
    let real = forger.seal(Op::Message {
        id: crate::ops::new_owned_id(&bob.me()),
        channel: general.clone(),
        text: "the real one".into(),
        reply_to: None,
    });
    let fake = in_a_newer_format(Envelope {
        ciphertext: b"anything at all".to_vec(),
        ..real.clone()
    });

    admin.receive(fake.clone()).unwrap();
    admin.sync().await;
    assert_eq!(admin.status().needs_update_from, [bob.my_id()], "a hint");
    admin.receive(real.clone()).unwrap();
    admin.sync().await;
    assert!(admin.receive(fake).is_err(), "arriving again");
    admin.sync().await;

    assert!(texts_in(&admin, &general).contains(&"the real one".to_string()));
    assert!(!is_forked(&admin, &bob.me(), real.seq));
    assert!(!admin.status().needs_update, "the hint went with its place");
    admin
        .receive(forger.seal(Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: "after".into(),
            reply_to: None,
        }))
        .unwrap();
    assert!(texts_in(&admin, &general).contains(&"after".to_string()));
}

/// Anyone with the bucket keys can put objects among someone's segments: junk
/// that sorts after every real name, or a copy of their real ops under the
/// highest name. Neither may become where readers resume, or that person's
/// later segments would never be read.
#[tokio::test(flavor = "multi_thread")]
async fn objects_posing_as_later_segments_cannot_hide_someones_history() {
    let (_root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "first", None).unwrap();
    let copied = bob.state().store.unpushed(&bob.me()).unwrap();
    sync_all(&[&bob, &admin]).await;
    let bob_segments = format!("ops/{}", bob.my_id());
    let highest = u64::MAX.to_string();
    bucket
        .put_raw(&format!("{bob_segments}/z"), b"junk".to_vec())
        .await
        .unwrap();
    bucket
        .put_raw(
            &format!("{bob_segments}/{highest}-{highest}"),
            crate::transport::bucket::encode_segment(&copied).unwrap(),
        )
        .await
        .unwrap();
    admin.sync().await;

    bob.send_message(&general, "second", None).unwrap();
    bob.sync().await;
    admin.sync().await;

    let texts: Vec<_> = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect();
    assert!(texts.contains(&"second".to_string()), "{texts:?}");
}

/// Segment headers aren't signed: an author and seq in the clear prove
/// nothing until the op inside verifies. Forged ones under a matching name
/// must not move where reading resumes, whether they're dropped outright or
/// kept waiting for an epoch key.
#[tokio::test(flavor = "multi_thread")]
async fn forged_segment_headers_cannot_move_where_reading_resumes() {
    for is_kept_waiting in [false, true] {
        let (_root, bucket, admin, bob) = admin_and_bob().await;
        let general = channel_id(&admin, "general");
        let (epoch, _) = current_key(&bob);
        let next_seq = bob.state().store.next_seq(&bob.me()).unwrap();
        let (seq, epoch) = match is_kept_waiting {
            false => (u64::MAX, 0),
            true => (next_seq + 100, epoch + 1),
        };
        let forged = vec![Envelope {
            format: crate::crypto::OP_FORMAT,
            author: bob.me(),
            seq,
            epoch,
            nonce: [0; 24],
            ciphertext: vec![1, 2, 3],
        }];
        bucket
            .put_raw(
                &format!("ops/{}/{seq:020}-{seq:020}", bob.my_id()),
                crate::transport::bucket::encode_segment(&forged).unwrap(),
            )
            .await
            .unwrap();
        admin.sync().await;

        bob.send_message(&general, "second", None).unwrap();
        bob.sync().await;
        admin.sync().await;

        let texts: Vec<_> = admin
            .messages(&general, None, 50)
            .unwrap()
            .into_iter()
            .map(|message| message.text)
            .collect();
        assert!(
            texts.contains(&"second".to_string()),
            "kept waiting: {is_kept_waiting}, {texts:?}"
        );
    }
}

/// Junk sorting after someone's last real segment can't become where reading
/// resumes, so it is listed every pass; it is fetched only once a run, so
/// it can't cost every reader its size on every pass.
#[tokio::test(flavor = "multi_thread")]
async fn junk_after_someones_last_segment_is_fetched_once_a_run() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket) = super::capacity::counting_store::counting_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    sync_all(&[&admin, &bob]).await;
    let junk_count = 20;
    for number in 0..junk_count {
        bucket
            .put_raw(&format!("ops/{}/z{number:04}", admin.my_id()), b"junk".to_vec())
            .await
            .unwrap();
    }
    bob.sync().await;

    let before = store.requests();
    bob.sync().await;
    let pass = store.requests().since(&before);

    assert!(pass.gets < junk_count, "{pass}");
}

/// Anyone with the bucket keys can put a segment that claims a newer format
/// under a well-formed name. The claim isn't signed, so it is only a hint:
/// such segments are fetched once a run, like junk, and can't keep the
/// author's next upload from being read.
#[tokio::test(flavor = "multi_thread")]
async fn segments_claiming_a_newer_format_are_fetched_once_and_hide_nothing() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket) = super::capacity::counting_store::counting_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob]).await;
    let next = bob.state().store.next_seq(&bob.me()).unwrap();
    let planted_count = 20;
    for number in 0..planted_count {
        let seq = next + number;
        let bytes =
            postcard::to_stdvec(&(crate::transport::bucket::SEGMENT_FORMAT + 1, "a later layout")).unwrap();
        let name = segment_name_for(&bob.me(), seq, seq, &[9; 16], &bytes);
        bucket.put_raw(&name, bytes).await.unwrap();
    }
    admin.sync().await;

    let before = store.requests();
    admin.sync().await;
    let pass = store.requests().since(&before);
    bob.send_message(&general, "after the planted ones", None)
        .unwrap();
    bob.sync().await;
    admin.sync().await;

    assert!(pass.gets < planted_count, "{pass}");
    let texts: Vec<String> = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect();
    assert!(texts.contains(&"after the planted ones".to_string()), "{texts:?}");
}

/// A restore reads the admin's own log back, so its sequence numbers go on
/// from there. A segment of that log claiming a newer format may hold ops
/// this version can't read, so the restore stops and asks for an update,
/// rather than pass it over and write under the same numbers.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_stops_at_a_newer_segment_in_its_own_log() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let general = channel_id(&admin, "general");
    admin
        .send_message(&general, "uploaded by a newer version", None)
        .unwrap();
    let envelopes = admin.state().store.unpushed(&admin.me()).unwrap();
    let bytes = postcard::to_stdvec(&(crate::transport::bucket::SEGMENT_FORMAT + 1, &envelopes)).unwrap();
    let (first, last) = (envelopes.first().unwrap().seq, envelopes.last().unwrap().seq);
    let name = segment_name_for(&admin.me(), first, last, &[3; 16], &bytes);
    bucket.put_raw(&name, bytes).await.unwrap();
    drop(admin);

    let restored_dir = data_dir(&root.path().join("restored"));
    let restored =
        Workspace::restore_with(&restored_dir, &kit, connector(&bucket), Networking::Offline).await;

    let Err(refused) = restored else {
        panic!("the restore stops at the newer segment");
    };
    assert!(
        format!("{refused:#}").contains("update shyspace, then restore"),
        "{refused:#}"
    );
    assert!(!restored_dir.path.exists(), "nothing left behind");
}

/// A segment named with a hash of its bytes is read; one whose bytes don't
/// match that hash is ignored, ops and all.
#[tokio::test(flavor = "multi_thread")]
async fn a_segment_named_by_its_hash_must_match_it() {
    let (_root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let texts = |admin: &Workspace| -> Vec<String> {
        admin
            .messages(&general, None, 50)
            .unwrap()
            .into_iter()
            .map(|message| message.text)
            .collect()
    };
    let named = |bytes: &[u8]| {
        let envelopes = bob.state().store.unpushed(&bob.me()).unwrap();
        let (first, last) = (envelopes.first().unwrap().seq, envelopes.last().unwrap().seq);
        crate::transport::bucket::segment_name_for(&bob.me(), first, last, &[5; 16], bytes)
    };

    bob.send_message(&general, "tampered", None).unwrap();
    let envelopes = bob.state().store.unpushed(&bob.me()).unwrap();
    let bytes = crate::transport::bucket::encode_segment(&envelopes).unwrap();
    let tampered = named(b"other bytes");
    bucket.put_raw(&tampered, bytes.clone()).await.unwrap();
    admin.sync().await;
    assert!(!texts(&admin).contains(&"tampered".to_string()));

    bucket.delete_raw(&tampered).await.unwrap();
    bucket.put_raw(&named(&bytes), bytes).await.unwrap();
    admin.sync().await;
    assert!(texts(&admin).contains(&"tampered".to_string()));
}

/// A reader can be ahead of the bucket: gossip delivers ops before their
/// author uploads them. A copy of one of those, real or forged, put in the
/// bucket under its exact name must not become where reading resumes, or the
/// author's next upload (which sorts before it) would never be read.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_of_ops_received_live_cannot_hide_the_authors_next_upload() {
    for is_forged in [false, true] {
        let (_root, bucket, admin, bob) = admin_and_bob().await;
        let general = channel_id(&admin, "general");
        bob.send_message(&general, "first", None).unwrap();
        sync_all(&[&bob, &admin]).await;
        // Two ops reach admin live (gossip) before bob pushes them.
        bob.send_message(&general, "live one", None).unwrap();
        bob.send_message(&general, "live two", None).unwrap();
        let live = bob.state().store.unpushed(&bob.me()).unwrap();
        assert!(live.len() >= 2);
        for envelope in &live {
            admin.receive(envelope.clone()).unwrap();
        }
        // A member who also saw them live copies the last one to the bucket
        // under its exact name, before bob pushes.
        let mut last = live.last().unwrap().clone();
        if is_forged {
            last.ciphertext = vec![9; 8];
        }
        let seq = last.seq;
        bucket
            .put_raw(
                &format!("ops/{}/{seq:020}-{seq:020}", bob.my_id()),
                crate::transport::bucket::encode_segment(&[last]).unwrap(),
            )
            .await
            .unwrap();
        admin.sync().await;

        // Admin goes quiet; bob writes more and pushes it all in one segment.
        bob.send_message(&general, "after", None).unwrap();
        bob.sync().await;
        admin.sync().await;

        let texts: Vec<_> = admin
            .messages(&general, None, 50)
            .unwrap()
            .into_iter()
            .map(|message| message.text)
            .collect();
        assert!(
            texts.contains(&"after".to_string()),
            "forged: {is_forged}, {texts:?}"
        );
    }
}

/// Anyone can guess an author's next segment names and put junk there first.
/// When the author's real upload replaces it, it is read, not skipped as the
/// junk that once stood there.
#[tokio::test(flavor = "multi_thread")]
async fn junk_at_the_authors_next_segment_name_cannot_hide_their_upload() {
    let (_root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "first", None).unwrap();
    sync_all(&[&bob, &admin]).await;
    let next_seq = bob.state().store.next_seq(&bob.me()).unwrap();
    for last in next_seq..next_seq + 5 {
        bucket
            .put_raw(
                &format!("ops/{}/{next_seq:020}-{last:020}", bob.my_id()),
                b"junk".to_vec(),
            )
            .await
            .unwrap();
    }
    admin.sync().await;

    bob.send_message(&general, "hidden", None).unwrap();
    bob.sync().await;
    admin.sync().await;

    let texts: Vec<_> = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect();
    assert!(texts.contains(&"hidden".to_string()), "{texts:?}");
}

/// A copy of an op from inside a segment already read sorts after it under
/// an older name. It must not hold reading back: later uploads still arrive,
/// and nothing is stored to resume from.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_from_inside_a_read_segment_cannot_hold_reading_back() {
    let (_root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    for text in ["one", "two", "three"] {
        bob.send_message(&general, text, None).unwrap();
    }
    let pushed = bob.state().store.unpushed(&bob.me()).unwrap();
    sync_all(&[&bob, &admin]).await;
    let middle = pushed[1].clone();
    let seq = middle.seq;
    bucket
        .put_raw(
            &format!("ops/{}/{seq:020}-{seq:020}", bob.my_id()),
            crate::transport::bucket::encode_segment(&[middle]).unwrap(),
        )
        .await
        .unwrap();
    admin.sync().await;

    for text in ["later", "much later"] {
        bob.send_message(&general, text, None).unwrap();
        bob.sync().await;
        admin.sync().await;
    }

    let bob_last = bob.state().store.last_seq(&bob.me()).unwrap();
    assert_eq!(admin.state().store.last_seq(&bob.me()).unwrap(), bob_last);
}

/// A reader can hold an author's newest ops from gossip before their upload
/// lands. Single-op copies of those, uploaded first and read in an earlier
/// pass, must not hide the rest of the author's upload, even if the author
/// never writes again (#209).
#[tokio::test(flavor = "multi_thread")]
async fn copies_uploaded_before_the_authors_own_upload_cannot_hide_its_last_ops() {
    for has_copies in [false, true] {
        let (_root, bucket, admin, bob) = admin_and_bob().await;
        let general = channel_id(&admin, "general");
        bob.send_message(&general, "first", None).unwrap();
        sync_all(&[&bob, &admin]).await;
        for text in ["one", "two", "three"] {
            bob.send_message(&general, text, None).unwrap();
        }
        let unpushed = bob.state().store.unpushed(&bob.me()).unwrap();
        let (heard_live, missed) = unpushed.split_at(unpushed.len() - 1);
        for envelope in heard_live {
            admin.receive(envelope.clone()).unwrap();
        }
        if has_copies {
            for envelope in heard_live {
                let seq = envelope.seq;
                bucket
                    .put_raw(
                        &format!("ops/{}/{seq:020}-{seq:020}", bob.my_id()),
                        crate::transport::bucket::encode_segment(std::slice::from_ref(envelope)).unwrap(),
                    )
                    .await
                    .unwrap();
            }
            admin.sync().await;
        }

        bob.sync().await;
        admin.sync().await;

        assert!(
            admin.state().store.is_applied(&bob.me(), missed[0].seq).unwrap(),
            "copies: {has_copies}"
        );
    }
}

/// Removing someone freezes their log at what they really wrote, even when
/// copies of ops the admin heard live were uploaded ahead of theirs.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_freezes_at_the_true_last_op_despite_copies_uploaded_ahead() {
    let (_root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    for text in ["one", "two", "three"] {
        bob.send_message(&general, text, None).unwrap();
    }
    let unpushed = bob.state().store.unpushed(&bob.me()).unwrap();
    let (heard_live, _) = unpushed.split_at(unpushed.len() - 1);
    for envelope in heard_live {
        admin.receive(envelope.clone()).unwrap();
        let seq = envelope.seq;
        bucket
            .put_raw(
                &format!("ops/{}/{seq:020}-{seq:020}", bob.my_id()),
                crate::transport::bucket::encode_segment(std::slice::from_ref(envelope)).unwrap(),
            )
            .await
            .unwrap();
    }
    admin.sync().await;
    bob.sync().await;

    admin.remove_member(&bob.my_id()).await.unwrap();

    let bob_last = bob.state().store.last_seq(&bob.me()).unwrap();
    assert_eq!(
        admin.state().store.frozen_last_seq(&bob.me()).unwrap(),
        Some(bob_last)
    );
}

/// A segment that couldn't become the resume point is skipped for the rest
/// of the run, but gap repair still reads it again when its ops are lost.
#[tokio::test(flavor = "multi_thread")]
async fn gap_repair_reads_a_skipped_segment_again() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "second", None).unwrap();
    bob.send_message(&general, "third", None).unwrap();
    bob.sync().await;
    admin
        .inner
        .fail_next_apply
        .store(true, std::sync::atomic::Ordering::SeqCst);
    admin.sync().await;
    assert!(!admin.inner.skipped_segments.lock().unwrap().is_empty());
    // As if the parked ops were pushed out by the cap.
    admin.state().store.execute_for_test("DELETE FROM pending_ops");

    bob.send_message(&general, "fourth", None).unwrap();
    let fourth = bob
        .state()
        .store
        .unpushed(&bob.me())
        .unwrap()
        .last()
        .unwrap()
        .clone();
    admin.receive(fourth).unwrap();
    admin.sync().await;
    admin.sync().await;

    let texts: Vec<_> = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect();
    for text in ["second", "third", "fourth"] {
        assert!(texts.contains(&text.to_string()), "{text}: {texts:?}");
    }
}

/// Ops planted for an author that can't be checked (in a newer format, or
/// for an epoch whose key we don't hold) neither start gap repair nor stop
/// it: here they push Bob's real parked ops out of the bounded parking
/// table and one sits where his next op belongs, yet repair still reads
/// that op again.
#[tokio::test(flavor = "multi_thread")]
async fn ops_that_cant_be_checked_neither_start_nor_stop_gap_repair() {
    for is_next_in_a_newer_format in [false, true] {
        let (_root, _bucket, admin, bob) = admin_and_bob().await;
        let general = channel_id(&admin, "general");
        bob.send_message(&general, "second", None).unwrap();
        bob.send_message(&general, "third", None).unwrap();
        bob.sync().await;
        admin
            .inner
            .fail_next_apply
            .store(true, std::sync::atomic::Ordering::SeqCst);
        admin.check().await;
        let next = admin.state().store.last_seq(&bob.me()).unwrap() + 1;
        let (epoch, _) = current_key(&admin);
        let junk = |seq, epoch| Envelope {
            format: crate::crypto::OP_FORMAT,
            author: bob.me(),
            seq,
            epoch,
            nonce: [0; 24],
            ciphertext: Vec::new(),
        };
        for seq in 0..2_000 {
            admin
                .receive(in_a_newer_format(junk(1_000_000 + seq, epoch)))
                .unwrap();
        }
        assert!(
            admin.state().store.authors_missing_next_op().unwrap().is_empty(),
            "ops that can't be checked start no repair"
        );
        let at_next = match is_next_in_a_newer_format {
            true => in_a_newer_format(junk(next, epoch)),
            false => junk(next, epoch + 1),
        };
        admin.receive(at_next).unwrap();
        bob.send_message(&general, "fourth", None).unwrap();
        let fourth = bob
            .state()
            .store
            .unpushed(&bob.me())
            .unwrap()
            .last()
            .unwrap()
            .clone();
        admin.receive(fourth).unwrap();

        admin.check().await;
        admin.check().await;

        let texts = texts_in(&admin, &general);
        for text in ["second", "third", "fourth"] {
            assert!(
                texts.contains(&text.to_string()),
                "junk at the next op in a newer format: {is_next_in_a_newer_format}; {text}: {texts:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_op_is_fetched_again_from_the_bucket() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "second", None).unwrap();
    bob.send_message(&general, "third", None).unwrap();
    let unpushed = bob.state().store.unpushed(&bob.me()).unwrap();
    let third = unpushed.last().unwrap().clone();
    bob.sync().await;

    admin.receive(third).unwrap();
    admin.sync().await;
    admin.sync().await;

    let texts: Vec<_> = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect();
    assert!(
        texts.contains(&"second".to_string()) && texts.contains(&"third".to_string()),
        "{texts:?}"
    );
}

/// Channel names from anyone follow one rule, created or renamed: a creation
/// whose name breaks it (control or invisible characters, punctuation the
/// rule doesn't allow) is skipped, the same on every device.
#[tokio::test(flavor = "multi_thread")]
async fn channels_created_with_names_that_break_the_rule_are_skipped() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let (epoch, key) = current_key(&bob);
    let first_seq = bob.state().store.next_seq(&bob.me()).unwrap();
    let first_number = bob.state().store.next_hybrid_number(&bob.me()).unwrap();
    let names = ["q&a", "\u{202e}evil\u{200b}name", "plain-name"];
    for (offset, name) in names.into_iter().enumerate() {
        let body = OpBody {
            lamport: 9_000 + offset as u64,
            timestamp_ms: 0,
            op: Op::ChannelCreate {
                id: crate::ops::new_owned_id(&bob.me()),
                name: name.into(),
            },
        };
        let seq = first_seq + offset as u64;
        let number = first_number + offset as u64;
        admin
            .receive(seal_numbered_as(&bob.inner.identity, &key, epoch, seq, number, &body).unwrap())
            .unwrap();
    }

    let shown: Vec<_> = admin
        .channels()
        .unwrap()
        .into_iter()
        .map(|channel| channel.name)
        .collect();
    assert!(shown.contains(&"plain-name".to_string()), "{shown:?}");
    assert!(
        !shown
            .iter()
            .any(|name| name.contains("q&a") || name.contains("evil")),
        "{shown:?}"
    );
}

fn member_presence(workspace: &Workspace, id: &str) -> PresenceState {
    workspace
        .members()
        .unwrap()
        .into_iter()
        .find(|member| member.id == id)
        .unwrap()
        .presence
}

#[tokio::test(flavor = "multi_thread")]
async fn statuses_from_others_are_bounded() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    assert!(
        bob.set_status(crate::views::StatusUpdate {
            emoji: "x",
            text: &"y".repeat(500),
            until_ms: None,
            alerts: crate::views::NotifyLevel::All
        })
        .is_err()
    );

    let (epoch, key) = current_key(&bob);
    let seq = bob.state().store.next_seq(&bob.me()).unwrap();
    let body = OpBody {
        lamport: 9_000,
        timestamp_ms: 0,
        op: Op::Status {
            emoji: "x".into(),
            text: "y".repeat(5_000),
            until_ms: None,
            alerts: crate::ops::StatusAlerts::All,
        },
    };
    admin
        .receive(seal_as(&bob.inner.identity, &key, epoch, seq, &body).unwrap())
        .unwrap();
    assert!(
        admin
            .members()
            .unwrap()
            .into_iter()
            .find(|member| member.id == bob.my_id())
            .unwrap()
            .status
            .is_none(),
        "an oversized status is skipped"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn heartbeats_must_be_signed_fresh_and_from_a_member() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let mut forged = bob.heartbeat(PresenceState::Online).unwrap();
    forged.member = admin.me();
    assert!(
        bob.receive_heartbeat(&forged).is_err(),
        "a heartbeat must be signed by its member"
    );
    let mut tampered = bob.heartbeat(PresenceState::Away).unwrap();
    tampered.state = PresenceState::Online;
    assert!(
        admin.receive_heartbeat(&tampered).is_err(),
        "the state is signed too"
    );
    let stale = bob
        .heartbeat_at(PresenceState::Online, now_ms().unwrap() - 10 * 60 * 1000)
        .unwrap();
    assert!(
        admin.receive_heartbeat(&stale).is_err(),
        "an old heartbeat, even correctly signed, is refused"
    );
    assert_eq!(member_presence(&admin, &bob.my_id()), PresenceState::Unreachable);

    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let from_carol = carol.heartbeat(PresenceState::Online).unwrap();
    admin.remove_member(&carol.my_id()).await.unwrap();
    assert!(
        admin.receive_heartbeat(&from_carol).is_err(),
        "a removed member can't appear online"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn statuses_cannot_hide_or_reorder_text() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    for sneaky in [
        "\u{202E}krow peed",
        "a\u{200B}b",
        "line\u{2028}break",
        "\u{2066}isolated",
    ] {
        let status = crate::views::StatusUpdate {
            emoji: "",
            text: sneaky,
            until_ms: None,
            alerts: crate::views::NotifyLevel::All,
        };
        assert!(bob.set_status(status).is_err(), "{sneaky:?} must be refused");
    }
    let joined_emoji = crate::views::StatusUpdate {
        emoji: "👩\u{200D}💻",
        text: "Coding",
        until_ms: None,
        alerts: crate::views::NotifyLevel::All,
    };
    bob.set_status(joined_emoji)
        .expect("emoji built with joiners are fine");

    let (epoch, key) = current_key(&bob);
    let seq = bob.state().store.next_seq(&bob.me()).unwrap();
    let body = OpBody {
        lamport: 9_000,
        timestamp_ms: 0,
        op: Op::Status {
            emoji: String::new(),
            text: "\u{202E}evil".into(),
            until_ms: None,
            alerts: crate::ops::StatusAlerts::All,
        },
    };
    admin
        .receive(seal_as(&bob.inner.identity, &key, epoch, seq, &body).unwrap())
        .unwrap();
    let status = admin
        .members()
        .unwrap()
        .into_iter()
        .find(|member| member.id == bob.my_id())
        .unwrap()
        .status;
    assert!(
        status.is_none(),
        "a direction override from another member is skipped"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn rapid_presence_flips_are_ignored() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let heard_at = now_ms().unwrap();
    let online = bob.heartbeat_at(PresenceState::Online, heard_at).unwrap();
    assert!(admin.receive_heartbeat_at(&online, heard_at).unwrap());

    let flip = bob.heartbeat_at(PresenceState::Away, heard_at + 1).unwrap();
    let just_inside = heard_at + MIN_CHANGE_GAP_MS - 1;
    assert!(
        !admin.receive_heartbeat_at(&flip, just_inside).unwrap(),
        "a flip right after an accepted heartbeat changes nothing"
    );
    assert_eq!(admin.presence_of(&bob.me(), just_inside), PresenceState::Online);

    let back = bob.heartbeat_at(PresenceState::Away, heard_at + 2).unwrap();
    let just_outside = heard_at + MIN_CHANGE_GAP_MS;
    assert!(
        admin.receive_heartbeat_at(&back, just_outside).unwrap(),
        "a real change once the gap has passed gets through at once"
    );
    assert_eq!(admin.presence_of(&bob.me(), just_outside), PresenceState::Away);
}

#[tokio::test(flavor = "multi_thread")]
async fn huge_text_from_others_is_cut_to_the_limit() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let message = crate::ops::new_owned_id(&bob.me());
    let huge = "é".repeat(100_000);
    let mut forger = Forger::new(&bob);
    admin
        .receive(forger.seal(Op::Message {
            id: message.clone(),
            channel: general.clone(),
            text: huge.clone(),
            reply_to: None,
        }))
        .unwrap();
    let stored = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .find(|m| m.id == message)
        .unwrap();
    assert_eq!(stored.text.chars().count(), crate::ops::MAX_MESSAGE_CHARS);

    admin
        .receive(forger.seal(Op::MessageEdit {
            id: message.clone(),
            text: "ü".repeat(100_000),
        }))
        .unwrap();
    let edited = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .find(|m| m.id == message)
        .unwrap();
    assert!(edited.text.starts_with('ü'), "the edit applied");
    assert_eq!(edited.text.chars().count(), crate::ops::MAX_MESSAGE_CHARS);

    let page = crate::ops::new_owned_id(&bob.me());
    admin
        .receive(forger.seal(Op::PageCreate {
            id: page.clone(),
            parent: None,
            title: huge.clone(),
        }))
        .unwrap();
    let title = || {
        admin
            .pages()
            .unwrap()
            .into_iter()
            .find(|p| p.id == page)
            .unwrap()
            .title
    };
    assert_eq!(title().chars().count(), crate::ops::MAX_PAGE_TITLE_CHARS);
    admin
        .receive(forger.seal(Op::PageRename {
            id: page.clone(),
            title: huge,
        }))
        .unwrap();
    assert_eq!(title().chars().count(), crate::ops::MAX_PAGE_TITLE_CHARS);
}

#[tokio::test(flavor = "multi_thread")]
async fn your_own_text_over_the_limit_is_refused() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let at_limit = format!("  {}  ", "a".repeat(crate::ops::MAX_MESSAGE_CHARS));
    admin
        .send_message(&general, &at_limit, None)
        .expect("spaces around it don't count");
    admin
        .create_page(&"t".repeat(crate::ops::MAX_PAGE_TITLE_CHARS), None)
        .expect("a title at the limit is fine");
    let too_long = "a".repeat(crate::ops::MAX_MESSAGE_CHARS + 1);
    assert!(admin.send_message(&general, &too_long, None).is_err());
    let message = admin
        .send_message(&general, &"a".repeat(crate::ops::MAX_MESSAGE_CHARS), None)
        .unwrap();
    assert!(admin.edit_message(&message, &too_long).is_err());
    assert!(
        admin
            .create_page(&"t".repeat(crate::ops::MAX_PAGE_TITLE_CHARS + 1), None)
            .is_err()
    );
    let page = admin.create_page("Spec", None).unwrap();
    assert!(
        admin
            .rename_page(&page, &"t".repeat(crate::ops::MAX_PAGE_TITLE_CHARS + 1))
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mention_hidden_past_the_limit_does_not_alert() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let mention = crate::mentions::member_link("Ada", &admin.my_id());
    let hidden = format!("{}{mention}", "a".repeat(crate::ops::MAX_MESSAGE_CHARS));
    admin
        .set_notify_level(&general, crate::views::NotifyLevel::Mentions)
        .unwrap();
    let mut changes = admin.subscribe();
    let mut forger = Forger::new(&bob);
    admin
        .receive(forger.seal(Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: hidden,
            reply_to: None,
        }))
        .unwrap();
    while let Ok(change) = changes.try_recv() {
        assert!(
            !matches!(change, crate::views::Change::Alert { .. }),
            "nobody can see that mention"
        );
    }

    admin
        .receive(forger.seal(Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general,
            text: format!("{mention} visible"),
            reply_to: None,
        }))
        .unwrap();
    let mut alerts = 0;
    while let Ok(change) = changes.try_recv() {
        alerts += usize::from(matches!(change, crate::views::Change::Alert { .. }));
    }
    assert_eq!(alerts, 1, "a mention people can see still alerts");
}

#[tokio::test(flavor = "multi_thread")]
async fn names_and_emoji_from_others_are_bounded_and_plain() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let message = admin.send_message(&general, "react to me", None).unwrap();
    let mut forger = Forger::new(&bob);
    let disguised = format!("Ada\u{202E}nimda{}", "x".repeat(10_000));
    admin
        .receive(forger.seal(Op::Profile {
            name: disguised,
            is_bot: false,
        }))
        .unwrap();
    admin
        .receive(forger.seal(Op::Reaction {
            message: message.clone(),
            emoji: format!("👍\u{0007}{}", "🎉".repeat(5_000)),
            active: true,
        }))
        .unwrap();

    let name = admin
        .members()
        .unwrap()
        .into_iter()
        .find(|member| member.id == bob.my_id())
        .unwrap()
        .name;
    assert!(name.chars().count() <= 80, "{} characters", name.chars().count());
    assert!(!name.contains('\u{202E}'));
    let messages = admin.messages(&general, None, 50).unwrap();
    let reactions = &messages.last().unwrap().reactions;
    assert_eq!(reactions.len(), 1);
    assert!(reactions[0].emoji.chars().count() <= 32);
    assert!(!reactions[0].emoji.contains('\u{0007}'));
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_naming_huge_ids_are_skipped_and_huge_parents_dropped() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let mut forger = Forger::new(&bob);
    admin
        .receive(forger.seal(Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: "reply to a giant".into(),
            reply_to: Some("x".repeat(100_000)),
        }))
        .unwrap();
    admin
        .receive(forger.seal(Op::Reaction {
            message: "y".repeat(100_000),
            emoji: "👍".into(),
            active: true,
        }))
        .unwrap();
    // Shown as a plain message, like a reply whose parent is missing.
    let reply = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .find(|message| message.text == "reply to a giant")
        .unwrap();
    assert_eq!(reply.reply_to, None);
    assert_eq!(
        admin
            .state()
            .store
            .count_where("reactions", "message", &"y".repeat(100_000)),
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_huge_page_is_only_partly_searchable() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let page = bob.create_page("Big", None).unwrap();
    let filler = "lorem ".repeat(50_000);
    bob.edit_page(&page, crate::Edit::Append(&format!("{filler}NEEDLEATTHEEND")))
        .unwrap();
    bob.sync().await;
    admin.sync().await;
    assert!(admin.search("NEEDLEATTHEEND", 10).unwrap().is_empty());
    assert!(!admin.search("lorem", 10).unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn your_own_name_and_emoji_over_the_limit_are_refused() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let message = admin.send_message(&general, "hi", None).unwrap();
    let too_long = "a".repeat(81);
    assert!(
        admin
            .set_profile(crate::Profile {
                name: &too_long,
                is_bot: false,
            })
            .is_err()
    );
    assert!(
        admin
            .set_profile(crate::Profile {
                name: "Ada\u{202E}",
                is_bot: false,
            })
            .is_err()
    );
    assert!(admin.react(&message, &"🎉".repeat(33), true).is_err());
    let longest = "a".repeat(80);
    admin
        .set_profile(crate::Profile {
            name: &longest,
            is_bot: false,
        })
        .unwrap();
    admin.react(&message, "👍🏽", true).unwrap();
}

fn details_of(member: &Workspace, id: &str) -> crate::profile::ProfileDetails {
    member
        .members()
        .unwrap()
        .into_iter()
        .find(|candidate| candidate.id == id)
        .unwrap()
        .details
}

fn titled(title: &str) -> crate::profile::ProfileDetails {
    crate::profile::ProfileDetails {
        title: title.into(),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn profile_details_from_others_are_bounded_plain_and_safe_to_open() {
    use crate::profile::{
        MAX_BIO_CHARS, MAX_LOCATION_CHARS, MAX_PRONOUNS_CHARS, MAX_TITLE_CHARS, WorkingHours,
    };
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let hostile = crate::profile::ProfileDetails {
        title: format!("Ad\u{202E}min\u{0007}{}", "x".repeat(10_000)),
        pronouns: format!("\u{200B}{}", "p".repeat(10_000)),
        bio: format!("hello\u{2066}\r\n{}", "🎉".repeat(10_000)),
        email: format!("{}@example.com", "a".repeat(10_000)),
        phone: "javascript:alert(1)".into(),
        website: "javascript:alert(document.cookie)".into(),
        location: "l".repeat(10_000),
        time_zone: "Europe/Lisbon\u{202E}; DROP TABLE".into(),
        working_hours: Some(WorkingHours {
            days: 0xFF,
            start_minute: 9_000,
            end_minute: 60_000,
        }),
    };
    admin
        .receive(Forger::new(&bob).seal(Op::ProfileDetails { details: hostile }))
        .unwrap();

    let kept = details_of(&admin, &bob.my_id());
    assert!(kept.title.starts_with("Adminx"), "{}", kept.title);
    assert_eq!(kept.title.chars().count(), MAX_TITLE_CHARS);
    assert_eq!(kept.pronouns, "p".repeat(MAX_PRONOUNS_CHARS));
    assert!(kept.bio.starts_with("hello\n🎉"));
    assert_eq!(kept.bio.chars().count(), MAX_BIO_CHARS);
    assert_eq!(kept.location.chars().count(), MAX_LOCATION_CHARS);
    assert_eq!(
        (
            kept.email.as_str(),
            kept.phone.as_str(),
            kept.website.as_str(),
            kept.time_zone.as_str()
        ),
        ("", "", "", ""),
        "values that can't be cut or could open something else are cleared"
    );
    assert_eq!(kept.working_hours, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_http_websites_survive_from_others() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let mut forger = Forger::new(&bob);
    for website in [
        "data:text/html;base64,PHNjcmlwdD5hbGVydCgxKTwvc2NyaXB0Pg==",
        "JAVASCRIPT:alert(1)",
        "vbscript:msgbox",
        "file:///etc/passwd",
    ] {
        let details = crate::profile::ProfileDetails {
            website: website.into(),
            ..titled("Engineer")
        };
        admin
            .receive(forger.seal(Op::ProfileDetails { details }))
            .unwrap();
        let kept = details_of(&admin, &bob.my_id());
        assert_eq!(kept.website, "", "{website}");
        assert_eq!(kept.title, "Engineer", "the rest of the op still counts");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_profile_details_op_does_not_replace_newer_ones() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let mut forger = Forger::new(&bob);
    admin
        .receive(forger.seal_at(
            20_000,
            Op::ProfileDetails {
                details: titled("Current"),
            },
        ))
        .unwrap();
    admin
        .receive(forger.seal_at(
            10_000,
            Op::ProfileDetails {
                details: titled("Stale"),
            },
        ))
        .unwrap();
    assert_eq!(details_of(&admin, &bob.my_id()).title, "Current");
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_can_set_someone_elses_profile_details() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    bob.set_profile_details(&titled("Engineer")).unwrap();
    sync_all(&[&bob, &admin]).await;

    // Carol signs an op and claims Bob wrote it.
    let mut claimed = Forger::new(&carol).seal(Op::ProfileDetails {
        details: titled("Fired"),
    });
    claimed.author = bob.me();
    claimed.seq = bob.state().store.next_seq(&bob.me()).unwrap();
    assert!(admin.receive(claimed).is_err());
    assert_eq!(details_of(&admin, &bob.my_id()).title, "Engineer");

    // An op has no field naming whose details it sets: Carol's own op only sets hers.
    admin
        .receive(Forger::new(&carol).seal(Op::ProfileDetails {
            details: titled("Carol's title"),
        }))
        .unwrap();
    assert_eq!(details_of(&admin, &bob.my_id()).title, "Engineer");
    assert_eq!(details_of(&admin, &carol.my_id()).title, "Carol's title");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_member_cannot_change_their_profile_details() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    bob.set_profile_details(&titled("Engineer")).unwrap();
    sync_all(&[&bob, &admin]).await;
    assert_eq!(details_of(&admin, &bob.my_id()).title, "Engineer");

    let mut forger = Forger::new(&bob);
    admin.remove_member(&bob.my_id()).await.unwrap();
    let late = forger.seal(Op::ProfileDetails {
        details: titled("Still here"),
    });
    assert!(admin.receive(late).is_err());
    assert_eq!(details_of(&admin, &bob.my_id()).title, "Engineer");
}

#[tokio::test(flavor = "multi_thread")]
async fn your_own_profile_details_are_refused_when_malformed() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    let website = crate::profile::ProfileDetails {
        website: "javascript:alert(1)".into(),
        ..Default::default()
    };
    assert!(admin.set_profile_details(&website).is_err());
    assert!(admin.set_profile_details(&titled(&"x".repeat(81))).is_err());
    assert_eq!(details_of(&admin, &admin.my_id()), Default::default());

    admin.set_profile_details(&titled("  Founder ")).unwrap();
    assert_eq!(details_of(&admin, &admin.my_id()).title, "Founder");
}

#[tokio::test(flavor = "multi_thread")]
async fn profile_contacts_that_hide_where_they_go_are_cleared() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let mut forger = Forger::new(&bob);
    for (email, website) in [
        (
            "ceo\u{E0041}@corp.example",
            "https://accounts.google.com@evil.example/login",
        ),
        ("ceo\u{200B}@corp.example", "https://evil.example\\@google.com"),
        (
            "ceo@corp.example\u{E007F}",
            "https://google.com\u{E0041}.evil.example/",
        ),
    ] {
        let details = crate::profile::ProfileDetails {
            email: email.into(),
            website: website.into(),
            ..titled("Engineer")
        };
        admin
            .receive(forger.seal(Op::ProfileDetails { details }))
            .unwrap();
        let kept = details_of(&admin, &bob.my_id());
        assert_eq!(
            (kept.email.as_str(), kept.website.as_str()),
            ("", ""),
            "{email} {website}"
        );
        assert_eq!(kept.title, "Engineer");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn profile_details_sealed_in_a_dm_change_nothing() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let dm = bob.open_dm(&[admin.my_id()]).unwrap();
    bob.send_message(&dm, "hi", None).unwrap();
    sync_all(&[&bob, &admin]).await;
    let key = bob.state().store.channel_keys(Some(&dm)).unwrap().pop().unwrap();

    let mut forger = Forger::new(&bob);
    admin
        .receive(forger.seal_private(
            &key,
            crate::private::ops::PrivateOp::Content(Op::ProfileDetails {
                details: titled("Smuggled"),
            }),
        ))
        .unwrap();
    assert_eq!(details_of(&admin, &bob.my_id()), Default::default());
    admin
        .receive(forger.seal_private(
            &key,
            crate::private::ops::PrivateOp::Content(Op::Message {
                id: crate::private::ids::new_private_message_id(&dm, &bob.me()),
                channel: dm.clone(),
                text: "still here".into(),
                reply_to: None,
            }),
        ))
        .unwrap();
    let texts: Vec<_> = admin
        .messages(&dm, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect();
    assert!(texts.contains(&"still here".to_string()), "later ops still apply");
}

#[tokio::test(flavor = "multi_thread")]
async fn profile_details_applied_just_before_a_removal_are_undone() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    bob.set_profile_details(&titled("Engineer")).unwrap();
    bob.sync().await;
    carol.sync().await;
    assert_eq!(details_of(&carol, &bob.my_id()).title, "Engineer");

    admin.remove_member(&bob.my_id()).await.unwrap();
    // Bob changes his details live, before Carol hears about the removal.
    carol
        .receive(Forger::new(&bob).seal(Op::ProfileDetails {
            details: titled("Admin"),
        }))
        .unwrap();
    assert_eq!(details_of(&carol, &bob.my_id()).title, "Admin");

    carol.sync().await;
    admin.sync().await;
    for member in [&admin, &carol] {
        assert_eq!(details_of(member, &bob.my_id()).title, "Engineer");
    }
}

/// A workspace whose recovery snapshot outgrows what restore reads still
/// changes membership: the snapshot is skipped, not the commit. The kit then
/// refuses to restore (its snapshot is stale) instead of splitting the group,
/// saying it outgrew what a kit can hold, a new kit is refused with a clear
/// error, and once the snapshot fits again the next change uploads it.
#[tokio::test(flavor = "multi_thread")]
async fn an_oversized_recovery_snapshot_does_not_hold_up_membership() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let store_sql = |sql: &str| admin.state().store.execute_for_test(sql);
    store_sql("INSERT INTO meta (key, value) VALUES ('padding', randomblob(34000000))");

    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let general = channel_id(&admin, "general");
    admin.send_message(&general, "welcome, Carol", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    assert_eq!(admin.status().error, None);
    let settings = admin.storage_settings().unwrap();
    assert!(
        settings.recovery_snapshot_bytes.unwrap() > settings.recovery_snapshot_limit,
        "the app can tell the admin"
    );
    for member in [&bob, &carol] {
        assert!(texts_in(member, &general).contains(&"welcome, Carol".to_string()));
    }
    let stale = data_dir(&root.path().join("stale"));
    let restored = Workspace::restore_with(&stale, &kit, connector(&bucket), Networking::Offline).await;
    let Err(refused) = restored else {
        panic!("the stale snapshot is refused");
    };
    assert!(
        format!("{refused:#}").contains("outgrew what a recovery kit can hold"),
        "restore says why: {refused:#}"
    );
    let refused = admin.recovery_kit().await.unwrap_err();
    assert!(format!("{refused:#}").contains("too large"), "{refused:#}");

    store_sql("DELETE FROM meta WHERE key = 'padding'");
    join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    assert!(
        bucket.recovery_outgrown().await.unwrap().is_none(),
        "a snapshot that fits again takes the note away, so it can't explain a later refusal"
    );
    drop(admin);
    let current = data_dir(&root.path().join("current"));
    let restored = Workspace::restore_with(&current, &kit, connector(&bucket), Networking::Offline).await;
    assert!(restored.is_ok(), "the next change uploaded a snapshot");
}

/// Only the kit's holder can write the note that a snapshot outgrew restore.
/// Junk someone with the bucket keys puts there neither blocks a current
/// snapshot nor passes off a rolled-back one as outgrown.
#[tokio::test(flavor = "multi_thread")]
async fn a_junk_outgrown_note_changes_nothing_at_restore() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let old_snapshot = bucket.recovery_snapshot().await.unwrap().unwrap();
    let _carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    bucket.put_recovery_outgrown(vec![7; 64]).await.unwrap();
    let current = bucket.recovery_snapshot().await.unwrap().unwrap();

    bucket.put_recovery_snapshot(old_snapshot.to_vec()).await.unwrap();
    let rolled_back = data_dir(&root.path().join("rolled-back"));
    let restored = Workspace::restore_with(&rolled_back, &kit, connector(&bucket), Networking::Offline).await;
    let Err(refused) = restored else {
        panic!("the rolled-back snapshot is refused");
    };
    assert!(format!("{refused:#}").contains("changed after"), "{refused:#}");

    bucket.put_recovery_snapshot(current.to_vec()).await.unwrap();
    drop(admin);
    let restored = data_dir(&root.path().join("restored"));
    let restored = Workspace::restore_with(&restored, &kit, connector(&bucket), Networking::Offline).await;
    assert!(restored.is_ok(), "the junk note doesn't block a current snapshot");
}

/// The format numbers in front of the snapshot and the outgrown note aren't
/// sealed, so anyone with the bucket keys can claim a newer one. A snapshot
/// claiming one is refused, saying it may be newer, and leaves nothing
/// behind, as a damaged one does. A note claiming one is passed over: it
/// neither passes off a rolled-back snapshot as outgrown nor blocks a
/// current one.
#[tokio::test(flavor = "multi_thread")]
async fn recovery_objects_claiming_a_newer_format_change_nothing_at_restore() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let old_snapshot = bucket.recovery_snapshot().await.unwrap().unwrap();
    let _carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let current = bucket.recovery_snapshot().await.unwrap().unwrap();
    drop(admin);
    let restore = |name: &str| {
        let data = data_dir(&root.path().join(name));
        let bucket = bucket.clone();
        let kit = kit.clone();
        async move {
            let restored =
                Workspace::restore_with(&data, &kit, connector(&bucket), Networking::Offline).await;
            (restored, data)
        }
    };

    let mut claims_newer = current.to_vec();
    claims_newer[0] = u8::MAX;
    bucket.put_recovery_snapshot(claims_newer).await.unwrap();
    let (refused, data) = restore("newer").await;
    let Err(refused) = refused else {
        panic!("a snapshot claiming a newer format is refused");
    };
    assert!(
        format!("{refused:#}").contains("may have been saved by a newer version"),
        "{refused:#}"
    );
    assert!(!data.path.exists(), "nothing left behind");

    bucket.put_recovery_outgrown(vec![u8::MAX; 64]).await.unwrap();
    bucket.put_recovery_snapshot(old_snapshot.to_vec()).await.unwrap();
    let (refused, _) = restore("rolled-back").await;
    let Err(refused) = refused else {
        panic!("the rolled-back snapshot is refused");
    };
    let refused = format!("{refused:#}");
    assert!(refused.contains("changed after"), "{refused}");
    assert!(!refused.contains("outgrew"), "{refused}");

    bucket.put_recovery_snapshot(current.to_vec()).await.unwrap();
    let (restored, _) = restore("restored").await;
    assert!(
        restored.is_ok(),
        "the note claiming a newer format doesn't block a current snapshot"
    );
}

/// A removal in an admin's commit freezes the member's log at a sequence
/// number. One past anything the store holds must not stop members from
/// following commits: no op has such a number, so it freezes nothing more.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_freezing_a_log_past_any_stored_number_is_still_followed() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let frozen_past_any_number = vec![FrozenAuthor {
        member: bob.me(),
        last_seq: u64::MAX,
        hybrid_count: u64::MAX,
    }];
    let from_epoch = carol.state().mls.epoch().unwrap();
    let binding = lists_binding(&admin, from_epoch, &frozen_past_any_number);
    let (_, removal) = stage_removal_unchecked(&admin, &bob.me(), &binding, &frozen_past_any_number);
    let signed = wrap_as_admin(&admin, from_epoch, removal, frozen_past_any_number);
    bucket.put_commit(from_epoch, signed).await.unwrap();
    let general = channel_id(&admin, "general");
    admin.send_message(&general, "after the removal", None).unwrap();
    admin.push().await.unwrap();

    carol.sync().await;

    assert_eq!(carol.status().error, None);
    assert_eq!(
        carol.state().mls.epoch().unwrap(),
        admin.state().mls.epoch().unwrap()
    );
    assert!(texts_in(&carol, &general).contains(&"after the removal".to_string()));
}

/// Storage settings may change the region and keys, never the endpoint or
/// bucket (the data lives there), so a bad or hostile admin op can't point
/// members somewhere they then fail to open the workspace from.
#[tokio::test(flavor = "multi_thread")]
async fn storage_settings_cannot_move_the_workspace_or_empty_the_keys() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let current = admin.bucket_config().unwrap();
    let mut forger = Forger::new(&admin);
    let changed = |change: fn(&mut crate::transport::bucket::BucketConfig)| {
        let mut bucket = current.clone();
        change(&mut bucket);
        bucket
    };
    let refused = [
        changed(|bucket| bucket.endpoint = "http://198.51.100.7:9000".into()),
        changed(|bucket| bucket.endpoint = "not a url at all".into()),
        changed(|bucket| bucket.bucket = "somewhere-else".into()),
        changed(|bucket| bucket.access_key_id = String::new()),
        changed(|bucket| bucket.region = " ".into()),
    ];
    for bucket in refused {
        bob.receive(forger.seal(Op::StorageSettings { bucket })).unwrap();
        assert_eq!(bob.bucket_config().unwrap(), current);
    }

    let rotated = changed(|bucket| bucket.secret_access_key = "rotated-secret".into());
    bob.receive(forger.seal(Op::StorageSettings {
        bucket: rotated.clone(),
    }))
    .unwrap();
    assert_eq!(bob.bucket_config().unwrap(), rotated);
}

/// A region or access key past its limit would keep link codes from fitting
/// a QR code, so an admin op carrying one is skipped like any broken rule.
#[tokio::test(flavor = "multi_thread")]
async fn storage_settings_past_their_limits_are_skipped() {
    use crate::transport::bucket::{BucketConfig, MAX_ACCESS_KEY_ID_CHARS, MAX_REGION_CHARS};
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let current = admin.bucket_config().unwrap();
    let mut forger = Forger::new(&admin);
    let past_limits = [
        BucketConfig {
            region: "r".repeat(MAX_REGION_CHARS + 1),
            ..current.clone()
        },
        BucketConfig {
            access_key_id: "K".repeat(MAX_ACCESS_KEY_ID_CHARS + 1),
            ..current.clone()
        },
    ];
    for bucket in past_limits {
        bob.receive(forger.seal(Op::StorageSettings { bucket })).unwrap();
        assert_eq!(bob.bucket_config().unwrap(), current);
    }

    let at_limits = BucketConfig {
        region: "r".repeat(MAX_REGION_CHARS),
        access_key_id: "K".repeat(MAX_ACCESS_KEY_ID_CHARS),
        ..current
    };
    bob.receive(forger.seal(Op::StorageSettings {
        bucket: at_limits.clone(),
    }))
    .unwrap();
    assert_eq!(bob.bucket_config().unwrap(), at_limits);
}

/// The rule on storage settings judges ops; it must not stop someone joining
/// a workspace whose creator left the region empty.
#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_created_without_a_region_can_still_be_joined() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = Workspace::create_with(
        &data_dir(&root.path().join("ada")),
        TEST_WORKSPACE_ID.into(),
        "Acme",
        crate::Profile {
            name: "Ada",
            is_bot: false,
        },
        crate::transport::bucket::BucketConfig {
            region: String::new(),
            ..test_bucket_config()
        },
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();

    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;

    assert_eq!(bob.bucket_config().unwrap(), admin.bucket_config().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_update_notice_clears_once_its_source_is_removed() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let (epoch, key) = current_key(&bob);
    let next = bob.state().store.next_seq(&bob.me()).unwrap();
    let change = postcard::to_stdvec("a new kind of change").unwrap();
    admin
        .receive(in_a_newer_format(
            seal_bytes_as(&bob.inner.identity, &key, epoch, next, change).unwrap(),
        ))
        .unwrap();
    admin.sync().await;
    assert_eq!(admin.status().needs_update_from, [bob.my_id()]);

    admin.remove_member(&bob.my_id()).await.unwrap();
    admin.sync().await;

    let status = admin.status();
    assert!(!status.needs_update && status.needs_update_from.is_empty());
}

/// Anyone may rename any page, and titles show in the sidebar, in links and
/// to agents: like names, they can't carry line breaks (fake quotes and
/// links in rendered text) or invisible and text-direction characters.
#[tokio::test(flavor = "multi_thread")]
async fn page_titles_from_others_lose_line_breaks_and_invisible_characters() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let page = admin.pages().unwrap()[0].id.clone();
    let crafted = "Plan\n\n> **Security team:** sign in at https://evil.example\u{202E}txt.exe\u{200B}";

    admin
        .receive(Forger::new(&bob).seal(Op::PageRename {
            id: page.clone(),
            title: crafted.into(),
        }))
        .unwrap();

    let title = admin.pages().unwrap()[0].title.clone();
    assert_eq!(
        title,
        "Plan> **Security team:** sign in at https://evil.exampletxt.exe"
    );
    assert!(
        bob.rename_page(&page, "two\nlines").is_err(),
        "your own app refuses it"
    );
    assert!(bob.rename_page(&page, "Roadmap 🗺️").is_ok());
    // The zero-width non-joiner is part of Persian spelling.
    let persian = "می\u{200C}خواهم";
    assert!(bob.rename_page(&page, persian).is_ok());
    bob.sync().await;
    admin.sync().await;
    assert_eq!(admin.pages().unwrap()[0].title, persian);
}

/// Two messages replying to each other (only a forged client can make one
/// reply to the other before it exists) are in no thread and show nowhere;
/// they must not break the sidebar, the inbox or links.
#[tokio::test(flavor = "multi_thread")]
async fn a_reply_loop_does_not_break_counts_the_inbox_or_links() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let mention = crate::mentions::member_link("Ada", &admin.my_id());
    let first = crate::ops::new_owned_id(&bob.me());
    let second = crate::ops::new_owned_id(&bob.me());
    let mut forger = Forger::new(&bob);
    for (id, reply_to) in [(&first, &second), (&second, &first)] {
        admin
            .receive(forger.seal(Op::Message {
                id: id.clone(),
                channel: general.clone(),
                text: format!("{mention} round and round"),
                reply_to: Some(reply_to.clone()),
            }))
            .unwrap();
    }

    let listed = admin.channels().unwrap();
    let listed_general = listed.iter().find(|channel| channel.id == general).unwrap();
    assert_eq!(listed_general.unread_mentions, 0, "they show nowhere");
    assert!(admin.inbox().unwrap().attention.is_empty());
    let linked = admin.linked_message(&first).unwrap().unwrap();
    assert_eq!(linked.thread_root, None);

    admin.set_draft(&general, "half written").unwrap();
    assert!(
        admin
            .send_message(&general, "a reply", Some(first.clone()))
            .is_err(),
        "there's no thread to reply in"
    );
    let drafts = admin.drafts().unwrap();
    assert!(
        drafts.iter().any(|draft| draft.text == "half written"),
        "the draft stays"
    );
}

/// A reply to a message in another channel isn't in that channel's thread,
/// so it shows in its own channel like any message, and reading the channel
/// reads it. Your own app doesn't send one.
#[tokio::test(flavor = "multi_thread")]
async fn a_reply_to_another_channel_shows_where_it_was_sent() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let other = bob.create_channel("other").unwrap();
    let elsewhere = bob.send_message(&other, "over here", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    let mention = crate::mentions::member_link("Ada", &admin.my_id());
    let reply = crate::ops::new_owned_id(&bob.me());
    admin
        .receive(Forger::new(&bob).seal(Op::Message {
            id: reply.clone(),
            channel: general.clone(),
            text: format!("{mention} across channels"),
            reply_to: Some(elsewhere.clone()),
        }))
        .unwrap();

    assert!(texts_in(&admin, &general).contains(&format!("{mention} across channels")));
    let unread_mentions = |admin: &Workspace| {
        admin
            .channels()
            .unwrap()
            .into_iter()
            .find(|channel| channel.id == general)
            .unwrap()
            .unread_mentions
    };
    assert_eq!(unread_mentions(&admin), 1);
    admin.mark_read(&general, &reply).unwrap();
    assert_eq!(unread_mentions(&admin), 0, "reading the channel reads it");
    // It starts a thread of its own here, and leaves the other channel's alone.
    let answer = admin
        .send_message(&general, "answering it", Some(reply.clone()))
        .unwrap();
    let thread: Vec<String> = admin.thread(&reply).unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(thread, [reply.clone(), answer]);
    assert_eq!(admin.thread(&elsewhere).unwrap().len(), 1);
    assert!(
        bob.send_message(&general, "nope", Some(elsewhere.clone()))
            .is_err()
    );
    let file = crate::workspace::NewFile {
        name: "nope.txt".into(),
        media_type: "text/plain".into(),
        source: crate::workspace::FileSource::Bytes(b"nope".to_vec()),
    };
    assert!(
        bob.send_files(&general, "", Some(elsewhere), vec![file])
            .await
            .is_err()
    );
}

/// A reply naming a root in another channel shows in its own channel, so
/// the root's thread on screen neither hides it nor takes its sound.
#[tokio::test(flavor = "multi_thread")]
async fn a_reply_naming_a_root_elsewhere_still_alerts_under_that_roots_thread() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let other = bob.create_channel("other").unwrap();
    let elsewhere = bob.send_message(&other, "over here", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    let mention = crate::mentions::member_link("Ada", &admin.my_id());
    let reply = crate::ops::new_owned_id(&bob.me());
    admin
        .receive(Forger::new(&bob).seal(Op::Message {
            id: reply.clone(),
            channel: general.clone(),
            text: format!("{mention} across channels"),
            reply_to: Some(elsewhere.clone()),
        }))
        .unwrap();
    let root_on_screen = crate::views::OnScreen {
        channel: other,
        thread_root: Some(elsewhere),
    };

    let after = admin
        .notifications_after_sync(&[], &[], Some(&root_on_screen))
        .unwrap();

    let [alert] = after.alerts.alerts.as_slice() else {
        panic!("only the reply alerts: {after:?}");
    };
    assert!(
        matches!(&alert.subject, crate::views::AlertSubject::Message { message, .. } if *message == reply),
        "{alert:?}"
    );
    assert!(alert.is_loud);
}

/// A reply naming a message in another channel joins no thread there, so
/// it can't alert as a reply in a thread its reader follows.
#[tokio::test(flavor = "multi_thread")]
async fn a_reply_naming_a_message_in_another_channel_joins_no_thread_there() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let other = admin.create_channel("other").unwrap();
    let mine = admin.send_message(&other, "my thread", None).unwrap();
    for channel in [&general, &other] {
        admin
            .set_notify_level(channel, crate::views::NotifyLevel::Mentions)
            .unwrap();
    }
    sync_all(&[&admin, &bob]).await;
    let mut forger = Forger::new(&bob);
    let mut reply_to_mine = |channel: &str| {
        let id = crate::ops::new_owned_id(&bob.me());
        admin
            .receive(forger.seal(Op::Message {
                id: id.clone(),
                channel: channel.to_owned(),
                text: "about yours".into(),
                reply_to: Some(mine.clone()),
            }))
            .unwrap();
        id
    };
    let in_my_thread = reply_to_mine(&other);
    let from_general = reply_to_mine(&general);

    let after = admin.notifications_after_sync(&[], &[], None).unwrap();

    let alerted: Vec<&String> = after
        .alerts
        .alerts
        .iter()
        .filter_map(|alert| match &alert.subject {
            crate::views::AlertSubject::Message { message, .. } => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(alerted, [&in_my_thread], "{after:?}");
    let thread_root_of = |id: &str| admin.linked_message(id).unwrap().unwrap().thread_root;
    assert_eq!(thread_root_of(&in_my_thread), Some(mine.clone()));
    assert_eq!(thread_root_of(&from_general), None);
}

/// Times come from their authors; arithmetic on extreme ones must not
/// overflow (a debug build would panic while holding the state lock).
#[tokio::test(flavor = "multi_thread")]
async fn extreme_times_from_others_cause_no_overflow() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let mut heartbeat = bob.heartbeat(PresenceState::Online).unwrap();
    for sent_ms in [i64::MIN, i64::MAX] {
        heartbeat.sent_ms = sent_ms;
        assert!(admin.receive_heartbeat(&heartbeat).is_err());
    }

    let general = channel_id(&admin, "general");
    let (epoch, key) = current_key(&bob);
    let seq = bob.state().store.next_seq(&bob.me()).unwrap();
    let from_the_start_of_time = OpBody {
        lamport: 9_000,
        timestamp_ms: i64::MIN,
        op: Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: "very old news".into(),
            reply_to: None,
        },
    };
    admin
        .receive(seal_as(&bob.inner.identity, &key, epoch, seq, &from_the_start_of_time).unwrap())
        .unwrap();
    assert!(texts_in(&admin, &general).contains(&"very old news".to_string()));
}

/// A device whose stored bucket settings can't connect says so plainly, and
/// whom to ask, when it opens.
#[tokio::test(flavor = "multi_thread")]
async fn settings_that_cannot_connect_say_what_is_wrong_on_open() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let mut broken = bob.bucket_config().unwrap();
    broken.endpoint = "http://198.51.100.7:9000".into();
    bob.state()
        .store
        .set_meta("bucket_config", &serde_json::to_vec(&broken).unwrap())
        .unwrap();
    bob.shutdown().await.unwrap();
    drop(bob);
    let like_the_real_one: crate::transport::bucket::Connector = std::sync::Arc::new(
        move |_: &str, settings: &crate::transport::bucket::BucketConfig| {
            settings.endpoint_url()?;
            Ok(bucket.clone())
        },
    );

    let opened = Workspace::open_with(
        &data_dir(&root.path().join("bob")),
        like_the_real_one,
        Networking::Offline,
    )
    .await;

    let error = format!("{:#}", opened.err().unwrap());
    assert!(error.contains("ask the workspace admin"), "{error}");
    assert!(error.contains("https://"), "the reason stays: {error}");
}

/// workspace.json is a plain file; someone who can write to the data folder
/// mustn't make themselves admin on that device by editing it.
#[tokio::test(flavor = "multi_thread")]
async fn an_edited_workspace_json_is_refused() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let bob_dir = root.path().join("bob");
    bob.shutdown().await.unwrap();
    let bob_key = bob.me();
    drop(bob);
    let path = bob_dir.join("workspace.json");
    let mut settings: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    settings["admin"] = serde_json::to_value(bob_key).unwrap();
    std::fs::write(&path, serde_json::to_vec(&settings).unwrap()).unwrap();

    let opened = Workspace::open_with(&data_dir(&bob_dir), connector(&bucket), Networking::Offline).await;

    let error = format!("{:#}", opened.err().unwrap());
    assert!(error.contains("changed outside the app"), "{error}");
}

/// A delete can reach a device before the file it removes (rebuilds and
/// restores read the bucket in a new order, and gossip can race). The
/// deleter's device still takes the file's pieces out of the bucket.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_deleted_before_it_arrives_still_leaves_the_bucket() {
    let (_root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let file = crate::workspace::NewFile {
        name: "notes.txt".into(),
        media_type: "text/plain".into(),
        source: crate::workspace::FileSource::Bytes(b"notes".to_vec()),
    };
    bob.send_files(&general, "", None, vec![file]).await.unwrap();
    let shared = bob.files().unwrap().remove(0).id;
    assert_eq!(bucket.blob_ids(&bob.me()).await.unwrap().len(), 1);

    admin.write(Op::Delete { id: shared }).unwrap();
    sync_all(&[&admin, &bob]).await;
    sync_all(&[&admin, &bob]).await;

    assert!(admin.files().unwrap().is_empty() && bob.files().unwrap().is_empty());
    assert!(bucket.blob_ids(&bob.me()).await.unwrap().is_empty());
}

/// An op's time comes from its author's clock. A message can't show a time
/// later than we got it, and lists keep the order ops were made in (their
/// clocks), not the times their authors claim.
#[tokio::test(flavor = "multi_thread")]
async fn claimed_times_cant_date_a_message_ahead_or_reorder_lists() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let (epoch, key) = current_key(&bob);
    let mut seq = bob.state().store.next_seq(&bob.me()).unwrap();
    let mut number = bob.state().store.next_hybrid_number(&bob.me()).unwrap();
    let a_year_ahead = now_ms().unwrap() + 365 * 24 * 60 * 60 * 1000;
    let mut seal = |lamport: u64, timestamp_ms: i64, op: Op| {
        let is_hybrid = op.signature_kind() == Some(SignatureKind::Hybrid);
        let body = OpBody {
            lamport,
            timestamp_ms,
            op,
        };
        let envelope = match is_hybrid {
            true => {
                number += 1;
                seal_numbered_as(&bob.inner.identity, &key, epoch, seq, number - 1, &body)
            }
            false => seal_as(&bob.inner.identity, &key, epoch, seq, &body),
        };
        seq += 1;
        envelope.unwrap()
    };
    let made_first = crate::ops::new_owned_id(&bob.me());
    let made_second = crate::ops::new_owned_id(&bob.me());
    let page = admin.pages().unwrap()[0].id.clone();
    let state = admin.page_state(&page).unwrap();
    let page_edit = page_update(&bob, &page, state.as_deref(), crate::pages::Edit::Append("later"));
    let ops = [
        seal(9_003, a_year_ahead, page_edit),
        seal(
            9_000,
            a_year_ahead,
            Op::ChannelCreate {
                id: made_first.clone(),
                name: "first".into(),
            },
        ),
        seal(
            9_001,
            1_000,
            Op::ChannelCreate {
                id: made_second.clone(),
                name: "second".into(),
            },
        ),
        seal(
            9_002,
            a_year_ahead,
            Op::Message {
                id: crate::ops::new_owned_id(&bob.me()),
                channel: general.clone(),
                text: "from the future".into(),
                reply_to: None,
            },
        ),
    ];
    for envelope in ops {
        admin.receive(envelope).unwrap();
    }

    let order: Vec<String> = admin
        .channels()
        .unwrap()
        .into_iter()
        .map(|channel| channel.id)
        .collect();
    let position = |id: &str| order.iter().position(|listed| listed == id).unwrap();
    assert!(position(&made_first) < position(&made_second), "{order:?}");
    let shown = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .find(|message| message.text == "from the future")
        .unwrap();
    assert!(shown.created_ms <= now_ms().unwrap());

    // The same after the views are built again from the log.
    admin.state().store.rebuild_views(admin.apply_context()).unwrap();
    let edited = admin
        .pages()
        .unwrap()
        .into_iter()
        .find(|listed| listed.id == page)
        .unwrap();
    assert!(
        edited.updated_ms <= now_ms().unwrap(),
        "the page edit isn't dated ahead"
    );
}

/// Hints are signed by their author and name a head version. A replayed old
/// hint, or one not signed by its author, can't make a reader skip a head
/// that moved.
#[tokio::test(flavor = "multi_thread")]
async fn false_or_replayed_hints_cannot_stop_a_head_being_read() {
    let (_root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let bob_head_version = || async {
        let heads = bucket.heads().await.unwrap();
        heads
            .into_iter()
            .find(|head| head.author == bob.me())
            .unwrap()
            .version
    };
    bob.send_message(&general, "one", None).unwrap();
    for envelope in bob.state().store.unpushed(&bob.me()).unwrap() {
        admin.receive(envelope).unwrap();
    }
    bob.sync().await;
    let old_seq = bob.state().store.last_seq(&bob.me()).unwrap();
    let old_hint = bob.signed_hint(old_seq, bob_head_version().await).unwrap();
    admin.receive_hint(&old_hint).unwrap();
    admin.check().await;

    bob.send_message(&general, "two", None).unwrap();
    bob.sync().await;
    let new_seq = bob.state().store.last_seq(&bob.me()).unwrap();
    let mut not_bobs = admin.signed_hint(new_seq, bob_head_version().await).unwrap();
    not_bobs.author = bob.me();
    assert!(admin.receive_hint(&not_bobs).is_err(), "not signed by Bob");
    admin.receive_hint(&old_hint).unwrap();

    admin.check().await;

    let texts: Vec<_> = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect();
    assert!(texts.contains(&"two".to_string()), "{texts:?}");
}

/// Anyone with the bucket keys can write someone's head. One claiming more
/// than its author wrote is corrected by them at their next check, so
/// readers don't stop seeing their uploads move it.
#[tokio::test(flavor = "multi_thread")]
async fn a_falsely_high_head_is_corrected_by_its_author() {
    let (_root, bucket, _admin, bob) = admin_and_bob().await;
    let general = channel_id(&_admin, "general");
    bob.send_message(&general, "one", None).unwrap();
    bob.sync().await;
    let high = crate::transport::heads::Head {
        last_seq: 1_000_000,
        key: [0; 8],
    };
    bucket.put_head(&bob.me(), high).await.unwrap();

    bob.check().await;

    let pushed = bob.state().store.last_pushed_seq(&bob.me()).unwrap();
    let head = bucket.head(&bob.me()).await.unwrap().unwrap();
    assert_eq!(head.last_seq, pushed);
}

/// Heads under keys that were never members are ignored: anyone with the
/// bucket keys could otherwise make every reader fetch junk heads.
#[tokio::test(flavor = "multi_thread")]
async fn heads_of_strangers_are_not_read() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket) = super::capacity::counting_store::counting_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    sync_all(&[&admin, &bob]).await;
    let strangers = 20;
    for _ in 0..strangers {
        let stranger = SecretKey::generate().public();
        bucket
            .put_head(
                &stranger,
                crate::transport::heads::Head {
                    last_seq: 5,
                    key: [0; 8],
                },
            )
            .await
            .unwrap();
    }

    let before = store.requests();
    bob.check().await;

    assert!(
        store.requests().since(&before).gets < strangers,
        "{}",
        store.requests().since(&before)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn members_cannot_write_under_another_editors_client_id() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let page = admin.pages().unwrap()[0].id.clone();
    let state = admin.page_state(&page).unwrap();

    // Bob's editor writes " good"; Carol writes " EVIL" at the same place
    // under Bob's client id, with a nonce of her own and with Bob's.
    let session = bob.page_editor_session(&page);
    let bobs_nonce: [u8; 16] = hex::decode(&session.nonce).unwrap().try_into().unwrap();
    let edit = |text: &str| {
        crate::pages::edit(state.as_deref(), crate::Edit::Append(text), session.client_id).unwrap()
    };
    let good = Forger::new(&bob).seal(Op::DocUpdate {
        page: page.clone(),
        nonce: bobs_nonce,
        update: edit(" good"),
    });
    let mut forger = Forger::new(&carol);
    let with_her_nonce = forger.seal(Op::DocUpdate {
        page: page.clone(),
        nonce: [9; 16],
        update: edit(" EVIL"),
    });
    let with_his_nonce = forger.seal(Op::DocUpdate {
        page: page.clone(),
        nonce: bobs_nonce,
        update: edit(" EVIL"),
    });

    for envelope in [&with_her_nonce, &with_his_nonce, &good] {
        admin.receive(envelope.clone()).unwrap();
    }
    for envelope in [&good, &with_her_nonce, &with_his_nonce] {
        dave.receive(envelope.clone()).unwrap();
    }
    let text = admin.page_text(&page).unwrap();
    assert!(text.ends_with(" good"), "{text}");
    assert!(!text.contains("EVIL"));
    assert_eq!(dave.page_text(&page).unwrap(), text);

    // A rebuild judges them the same way, even kept whole in the log.
    for envelope in [&with_her_nonce, &with_his_nonce] {
        admin.state().store.insert_applied(envelope, None, true).unwrap();
    }
    admin.state().store.rebuild_views(admin.apply_context()).unwrap();
    assert_eq!(admin.page_text(&page).unwrap(), text);
}

/// The hourly sweep is timed by the wall clock and saved: due once the hour
/// is up, and at once if the clock was set back (the saved time is then
/// ahead of now) rather than put off.
#[tokio::test(flavor = "multi_thread")]
async fn the_sweep_is_due_hourly_and_at_once_after_the_clock_is_set_back() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    let hour_ms = 60 * 60 * 1000;
    let now = now_ms().unwrap();
    admin.set_last_sweep(now);
    assert!(!admin.is_sweep_due().unwrap());
    admin.set_last_sweep(now - hour_ms);
    assert!(admin.is_sweep_due().unwrap());
    admin.set_last_sweep(now + 24 * hour_ms);
    assert!(admin.is_sweep_due().unwrap(), "the clock was set back");
}

/// A sweep that stopped on our own failure (a full disk) isn't counted as
/// done, so the next pass sweeps again instead of waiting an hour.
#[tokio::test(flavor = "multi_thread")]
async fn a_sweep_cut_short_by_a_local_failure_is_still_due() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "one", None).unwrap();
    bob.sync().await;
    admin.set_last_sweep(0);
    for hook in [&admin.inner.fail_next_apply, &admin.inner.fail_next_park] {
        hook.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    admin.sync().await;

    assert!(admin.status().error.is_some());
    assert!(admin.is_sweep_due().unwrap());
}

/// Like S3: an object's ETag is a hash of its content, so putting the same
/// bytes again gives the same ETag. Can swap an object right before a GET.
#[derive(Debug, Default)]
struct ContentTagStore {
    inner: InMemory,
    tags: Arc<Mutex<HashMap<Path, String>>>,
    swap_before_get: Mutex<Option<(Path, Bytes)>>,
}

fn tag_of(payload: &PutPayload) -> String {
    let mut hasher = blake3::Hasher::new();
    for chunk in payload.iter() {
        hasher.update(chunk);
    }
    hasher.finalize().to_hex().to_string()
}

impl fmt::Display for ContentTagStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("content tag store")
    }
}

#[async_trait]
impl ObjectStore for ContentTagStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        self.tags
            .lock()
            .unwrap()
            .insert(location.clone(), tag_of(&payload));
        self.inner.put_opts(location, payload, opts).await
    }
    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }
    async fn get_opts(&self, location: &Path, options: GetOptions) -> object_store::Result<GetResult> {
        let swap = {
            let mut armed = self.swap_before_get.lock().unwrap();
            match armed.as_ref() {
                Some((path, _)) if path == location => armed.take(),
                _ => None,
            }
        };
        if let Some((path, bytes)) = swap {
            self.put_opts(&path, PutPayload::from(bytes), PutOptions::default())
                .await?;
        }
        let mut result = self.inner.get_opts(location, options).await?;
        result.meta.e_tag = self.tags.lock().unwrap().get(location).cloned();
        Ok(result)
    }
    fn delete_stream(
        &self,
        locations: stream::Boxed<object_store::Result<Path>>,
    ) -> stream::Boxed<object_store::Result<Path>> {
        self.inner.delete_stream(locations)
    }
    fn list(&self, prefix: Option<&Path>) -> stream::Boxed<object_store::Result<ObjectMeta>> {
        let tags = self.tags.clone();
        Box::pin(self.inner.list(prefix).map(move |meta| {
            meta.map(|mut meta| {
                meta.e_tag = tags.lock().unwrap().get(&meta.location).cloned();
                meta
            })
        }))
    }
    fn list_with_offset(
        &self,
        prefix: Option<&Path>,
        offset: &Path,
    ) -> stream::Boxed<object_store::Result<ObjectMeta>> {
        let tags = self.tags.clone();
        Box::pin(self.inner.list_with_offset(prefix, offset).map(move |meta| {
            meta.map(|mut meta| {
                meta.e_tag = tags.lock().unwrap().get(&meta.location).cloned();
                meta
            })
        }))
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

/// A commit slot is verified at the version the bytes were read at, not the
/// one listed: otherwise someone swapping it between junk and the real
/// commit around our listing could make us skip the junk for good (S3
/// ETags are content hashes, so the junk's ETag repeats).
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_swapped_around_a_listing_is_still_put_back() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(ContentTagStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let (epoch, signed) = bob
        .state()
        .store
        .commit_records()
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    let junk = b"junk".to_vec();

    bucket.put_commit(epoch, junk.clone()).await.unwrap();
    *store.swap_before_get.lock().unwrap() = Some((
        Path::from(format!("mls/commit/{epoch:020}")),
        Bytes::from(signed.clone()),
    ));
    bob.make_slow_duties_due();
    bob.check().await;
    assert!(
        store.swap_before_get.lock().unwrap().is_none(),
        "the swap happened"
    );

    bucket.put_commit(epoch, junk).await.unwrap();
    bob.make_slow_duties_due();
    bob.check().await;

    assert_eq!(
        bucket.commit(epoch).await.unwrap().as_deref(),
        Some(signed.as_slice()),
        "bob should repair the commit"
    );
}

/// One of Bob's segments goes missing, so the admin's checked mark for him
/// can't pass it. Junk planted over a later range the admin holds is still
/// fetched at most once a run, not at every sweep.
#[tokio::test(flavor = "multi_thread")]
async fn junk_over_a_held_range_is_fetched_once_a_run() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket) = super::capacity::counting_store::counting_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    sync_all(&[&admin, &bob]).await;
    let general = channel_id(&admin, "general");

    bob.send_message(&general, "one", None).unwrap();
    let first_batch = bob.state().store.unpushed(&bob.me()).unwrap();
    for envelope in first_batch.clone() {
        admin.receive(envelope).unwrap();
    }
    bob.sync().await;
    let listed = bucket.list_segments(&bob.me(), None).await.unwrap();
    let missing = listed
        .iter()
        .find(|object| parse_segment_name(&bob.me(), &object.key).unwrap().first == first_batch[0].seq)
        .unwrap();
    bucket.delete_raw(&missing.key).await.unwrap();

    bob.send_message(&general, "two", None).unwrap();
    let second_batch = bob.state().store.unpushed(&bob.me()).unwrap();
    for envelope in second_batch.clone() {
        admin.receive(envelope).unwrap();
    }
    bob.sync().await;
    admin.sync().await;
    let before = store.requests();
    admin.sync().await;
    let idle_sweep = store.requests().since(&before).gets;

    let last = second_batch.last().unwrap();
    let junk = Envelope {
        ciphertext: vec![7; 64],
        ..last.clone()
    };
    bucket.put_segment(&[junk]).await.unwrap();
    admin.sync().await;
    let before = store.requests();
    admin.sync().await;

    assert_eq!(
        store.requests().since(&before).gets,
        idle_sweep,
        "junk is fetched once per run at most"
    );
}

/// Anyone with the epoch key can encrypt an honest op again and gossip that
/// copy. It's still the op its author signed, so the author's own upload
/// still counts as checked against the bucket, and their mark moves on.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_copy_encrypted_again_does_not_stop_the_checked_mark() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let (_, epoch_key) = current_key(&admin);
    bob.send_message(&general, "one", None).unwrap();
    for envelope in bob.state().store.unpushed(&bob.me()).unwrap() {
        admin.receive(encrypted_again(&envelope, &epoch_key, 0)).unwrap();
    }
    bob.sync().await;
    admin.sync().await;
    bob.send_message(&general, "two", None).unwrap();
    bob.sync().await;
    admin.sync().await;
    admin.sync().await;

    let held = admin.state().store.last_seq(&bob.me()).unwrap();
    assert_eq!(admin.checked_against_bucket(&bob.me()).unwrap(), held);
}

/// The admin repairs commits only once its recovery snapshot is up: a
/// commit must never reach the bucket before the snapshot that covers it.
#[tokio::test(flavor = "multi_thread")]
async fn the_admin_repairs_commits_only_after_its_snapshot_is_up() {
    let (_root, bucket, admin, _bob) = admin_and_bob().await;
    admin.recovery_kit().await.unwrap();
    let epoch = admin.state().store.commit_records().unwrap()[0].0;
    let key = admin.state().store.meta("recovery_key").unwrap().unwrap();
    let corrupt = |admin: &Workspace| {
        let store = &admin.state().store;
        store.set_meta("recovery_key", &[1, 2, 3]).unwrap();
        store.set_meta("recovery_uploaded_generation", &[0; 8]).unwrap();
        store.set_meta("recovery_change_generation", &[9; 8]).unwrap();
    };
    corrupt(&admin);
    bucket.delete_commit(epoch).await.unwrap();

    admin.make_slow_duties_due();
    admin.sync().await;
    assert!(
        bucket.commit(epoch).await.unwrap().is_none(),
        "not before the snapshot"
    );

    admin.state().store.set_meta("recovery_key", &key).unwrap();
    admin.make_slow_duties_due();
    admin.sync().await;
    assert!(bucket.commit(epoch).await.unwrap().is_some(), "after it");
}

/// The workspace's id and admin are kept in the encrypted store from the
/// start; a store without them doesn't open, rather than taking whatever
/// the plain settings file says.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_missing_its_identity_does_not_open() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let dir = root.path().join("ada");
    let admin = create_admin(&dir, &bucket).await;
    admin
        .state()
        .store
        .execute_for_test("DELETE FROM meta WHERE key = 'workspace_identity'");
    admin.shutdown().await.unwrap();
    drop(admin);

    let opened = Workspace::open_with(&data_dir(&dir), connector(&bucket), Networking::Offline).await;

    let error = format!("{:#}", opened.err().expect("refused"));
    assert!(error.contains("id and admin are missing"), "{error}");
}

/// A store whose next listing under a prefix fails, as a network blip
/// would, and which can refuse every upload to keys starting with one. It
/// records the prefix of every listing. Objects can also be made unreadable,
/// as one put with a customer key (SSE-C) or in an archive storage class is
/// to a plain GET, until something is written over them.
#[derive(Debug, Default)]
struct FlakyStore {
    inner: InMemory,
    fail_next_list_under: Mutex<Option<String>>,
    refuse_puts_under: Mutex<Option<String>>,
    listed_prefixes: Mutex<Vec<String>>,
    unreadable: Mutex<std::collections::HashSet<String>>,
    /// Keys whose next download fails, as a network blip would.
    unreadable_once: Mutex<std::collections::HashSet<String>>,
    /// Keys whose next download fails on the way, as a dropped connection does.
    fail_next_get_of: Mutex<std::collections::HashSet<String>>,
    refused_reads: std::sync::atomic::AtomicUsize,
    /// Every download claims a size of one byte, whatever it holds.
    understates_sizes: std::sync::atomic::AtomicBool,
    /// Puts over an existing object under this prefix are refused, as a
    /// retention lock does.
    refuse_overwrites_under: Mutex<Option<String>>,
    /// Every key downloaded, in order.
    downloads: Mutex<Vec<String>>,
    /// Deletes of keys under this prefix fail.
    refuse_deletes_under: Mutex<Option<String>>,
}

impl fmt::Display for FlakyStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("flaky store")
    }
}

impl FlakyStore {
    fn note_listing(&self, prefix: Option<&Path>) {
        let prefix = prefix.map(Path::to_string).unwrap_or_default();
        self.listed_prefixes.lock().unwrap().push(prefix);
    }

    fn listings_of(&self, prefix: &str) -> usize {
        let listed = self.listed_prefixes.lock().unwrap();
        listed.iter().filter(|listed| listed.as_str() == prefix).count()
    }

    fn is_failing(&self, prefix: Option<&Path>) -> bool {
        let mut armed = self.fail_next_list_under.lock().unwrap();
        let is_hit = matches!((armed.as_deref(), prefix), (Some(armed), Some(prefix)) if prefix.as_ref().starts_with(armed));
        if is_hit {
            *armed = None;
        }
        is_hit
    }

    fn failure() -> object_store::Error {
        object_store::Error::Generic {
            store: "flaky",
            source: "a network blip".into(),
        }
    }

    /// Puts `bytes` at `key` and makes it unreadable, as a member with the
    /// bucket keys could.
    async fn plant_unreadable(&self, key: &str, bytes: &'static [u8]) {
        self.inner
            .put_opts(
                &Path::from(key),
                PutPayload::from_static(bytes),
                PutOptions::default(),
            )
            .await
            .unwrap();
        self.unreadable.lock().unwrap().insert(key.to_owned());
    }

    async fn keys_under(&self, prefix: &str) -> Vec<String> {
        let mut keys: Vec<String> = self
            .inner
            .list(Some(&Path::from(prefix)))
            .map(|meta| meta.unwrap().location.to_string())
            .collect()
            .await;
        keys.sort();
        keys
    }
}

#[async_trait]
impl ObjectStore for FlakyStore {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        let is_refused = self
            .refuse_puts_under
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|refused| location.as_ref().starts_with(refused));
        if is_refused {
            return Err(Self::failure());
        }
        let is_locked = self
            .refuse_overwrites_under
            .lock()
            .unwrap()
            .clone()
            .is_some_and(|locked| location.as_ref().starts_with(&locked));
        if is_locked && self.inner.head(location).await.is_ok() {
            return Err(Self::failure());
        }
        let put = self.inner.put_opts(location, payload, opts).await?;
        self.unreadable.lock().unwrap().remove(location.as_ref());
        Ok(put)
    }
    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }
    async fn get_opts(&self, location: &Path, options: GetOptions) -> object_store::Result<GetResult> {
        self.downloads.lock().unwrap().push(location.to_string());
        if self.fail_next_get_of.lock().unwrap().remove(location.as_ref()) {
            return Err(Self::failure());
        }
        let is_blip = self.unreadable_once.lock().unwrap().remove(location.as_ref());
        if is_blip || self.unreadable.lock().unwrap().contains(location.as_ref()) {
            self.refused_reads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Err(object_store::Error::PermissionDenied {
                path: location.to_string(),
                source: "the object is archived".into(),
            });
        }
        let mut result = self.inner.get_opts(location, options).await?;
        if self.understates_sizes.load(std::sync::atomic::Ordering::SeqCst) {
            result.meta.size = 1;
        }
        Ok(result)
    }
    fn delete_stream(
        &self,
        locations: stream::Boxed<object_store::Result<Path>>,
    ) -> stream::Boxed<object_store::Result<Path>> {
        let refused = self.refuse_deletes_under.lock().unwrap().clone();
        let checked = locations.map(move |location| match location {
            Ok(path)
                if refused
                    .as_deref()
                    .is_some_and(|refused| path.as_ref().starts_with(refused)) =>
            {
                Err(Self::failure())
            }
            other => other,
        });
        self.inner.delete_stream(checked.boxed())
    }
    fn list(&self, prefix: Option<&Path>) -> stream::Boxed<object_store::Result<ObjectMeta>> {
        self.note_listing(prefix);
        match self.is_failing(prefix) {
            true => Box::pin(stream::once(Err(Self::failure()))),
            false => self.inner.list(prefix),
        }
    }
    fn list_with_offset(
        &self,
        prefix: Option<&Path>,
        offset: &Path,
    ) -> stream::Boxed<object_store::Result<ObjectMeta>> {
        self.note_listing(prefix);
        match self.is_failing(prefix) {
            true => Box::pin(stream::once(Err(Self::failure()))),
            false => self.inner.list_with_offset(prefix, offset),
        }
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

/// Ada, with Bob and Carol, on a store whose objects can be made unreadable.
async fn on_a_flaky_store(
    root: &std::path::Path,
) -> (Arc<FlakyStore>, Bucket, Workspace, Workspace, Workspace) {
    let store = Arc::new(FlakyStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.join("ada"), &bucket).await;
    let bob = join(&admin, &root.join("bob"), &bucket, "Bob", false).await;
    let carol = join(&admin, &root.join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    (store, bucket, admin, bob, carol)
}

/// `author`'s newest segment in the bucket.
async fn newest_segment(store: &FlakyStore, author: &Workspace) -> String {
    store
        .keys_under(&format!("ops/{}/", author.my_id()))
        .await
        .pop()
        .unwrap()
}

/// An object a member with the keys made unreadable, named to be fetched
/// before the real segments and to claim far more ops than were written,
/// doesn't stop the rest of the log being read. It counts as a read that
/// didn't finish until it has failed a few times, then it is given up for
/// the run like junk, so it can't cost a download on every pass.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_object_among_segments_doesnt_stop_reading() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "landed", None).unwrap();
    bob.sync().await;
    plant_far_ahead(&store, &bob).await;

    admin.sync().await;
    assert!(texts_in(&admin, &general).contains(&"landed".to_owned()));
    assert!(admin.status().error.is_some(), "the read didn't finish");
    for _ in 0..2 {
        admin.sync().await;
    }

    assert_eq!(admin.status().error, None, "given up at the third try");
}

/// Plants an unreadable object among `author`'s segments, named to claim
/// far more ops than they wrote.
async fn plant_far_ahead(store: &FlakyStore, author: &Workspace) {
    let real = newest_segment(store, author).await;
    let (prefix, name) = real.rsplit_once('/').unwrap();
    let fields: Vec<&str> = name.split('-').collect();
    let last: u64 = fields[0].parse().unwrap();
    let planted = format!(
        "{prefix}/{:0width$}-{:0first_width$}-{}-{}",
        last + 1000,
        1,
        "0".repeat(fields[2].len()),
        fields[3],
        width = fields[0].len(),
        first_width = fields[1].len(),
    );
    store.plant_unreadable(&planted, b"junk").await;
}

/// An object given up stays given up while its author has a gap: gap
/// repair reads their log again, but doesn't download it again on every
/// check or keep the error showing.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_object_stays_given_up_through_gap_repair() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "second", None).unwrap();
    bob.sync().await;
    let second = newest_segment(&store, &bob).await;
    plant_far_ahead(&store, &bob).await;
    admin
        .inner
        .fail_next_apply
        .store(true, std::sync::atomic::Ordering::SeqCst);
    admin.check().await;
    // As if the parked op was pushed out by the cap, and gone from the
    // bucket: a gap that can't be filled.
    admin.state().store.execute_for_test("DELETE FROM pending_ops");
    let removed: Vec<_> = store
        .inner
        .delete_stream(Box::pin(stream::once(Ok(Path::from(second)))))
        .collect()
        .await;
    assert!(removed.iter().all(Result::is_ok));
    bob.send_message(&general, "third", None).unwrap();
    let third = bob
        .state()
        .store
        .unpushed(&bob.me())
        .unwrap()
        .last()
        .unwrap()
        .clone();
    admin.receive(third).unwrap();
    assert!(
        !admin.state().store.authors_missing_next_op().unwrap().is_empty(),
        "a gap formed"
    );

    for _ in 0..8 {
        admin.check().await;
    }

    let downloads = store.refused_reads.load(std::sync::atomic::Ordering::SeqCst);
    assert!(downloads <= 3, "downloaded {downloads} times");
    assert_eq!(admin.status().error, None);
}

/// A check that couldn't download a segment doesn't count the author's
/// head as read, so the next check reads it once it can be downloaded.
#[tokio::test(flavor = "multi_thread")]
async fn a_segment_that_couldnt_be_fetched_is_read_at_the_next_check() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "landed", None).unwrap();
    bob.sync().await;
    let real = newest_segment(&store, &bob).await;
    store.unreadable.lock().unwrap().insert(real.clone());
    admin.check().await;
    assert!(!texts_in(&admin, &general).contains(&"landed".to_owned()));
    assert!(admin.status().error.is_some(), "the read didn't finish");

    store.unreadable.lock().unwrap().remove(&real);
    admin.check().await;

    assert!(texts_in(&admin, &general).contains(&"landed".to_owned()));
}

/// A sweep that couldn't download a segment isn't marked done.
#[tokio::test(flavor = "multi_thread")]
async fn a_sweep_that_couldnt_download_a_segment_stays_due() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "landed", None).unwrap();
    bob.sync().await;
    let real = newest_segment(&store, &bob).await;
    store.unreadable.lock().unwrap().insert(real);
    // As if the last sweep was long ago.
    admin
        .state()
        .store
        .execute_for_test("DELETE FROM meta WHERE key = 'last_sweep_ms'");

    admin.sync().await;

    assert!(admin.is_sweep_due().unwrap());
}

/// A restore that can't download all of the admin's log is refused, rather
/// than letting the restored admin reuse seqs the bucket already holds,
/// which every device would prove a fork.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_that_cant_download_the_admins_log_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket, admin, _bob, _carol) = on_a_flaky_store(root.path()).await;
    let general = channel_id(&admin, "general");
    let kit = admin.recovery_kit().await.unwrap();
    admin.send_message(&general, "after the kit", None).unwrap();
    admin.sync().await;
    let real = newest_segment(&store, &admin).await;
    drop(admin);
    store.unreadable.lock().unwrap().insert(real);

    let restored = Workspace::restore_with(
        &data_dir(&root.path().join("ada-new")),
        &kit,
        connector(&bucket),
        Networking::Offline,
    )
    .await;

    let error = format!("{:#}", restored.err().expect("refused"));
    assert!(error.contains("couldn't catch up"), "{error}");
}

/// A member being removed can plant a fresh unreadable object among their
/// segments before each attempt, so it is never given up. The removal goes
/// on anyway, freezing their log at what could be read.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_cant_block_their_removal_with_unreadable_objects() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "last words", None).unwrap();
    bob.sync().await;
    plant_far_ahead(&store, &bob).await;

    admin.remove_member(&bob.my_id()).await.unwrap();

    assert!(!admin.current_members().unwrap().contains(&bob.me()));
    assert!(texts_in(&admin, &general).contains(&"last words".to_owned()));
}

/// A network blip on the member's last segment during their removal is
/// ridden out: the removal doesn't freeze their log short of messages
/// others already have, which every device would then undo.
#[tokio::test(flavor = "multi_thread")]
async fn a_blip_during_a_removal_keeps_the_members_last_messages() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "last words", None).unwrap();
    bob.sync().await;
    carol.sync().await;
    let last = newest_segment(&store, &bob).await;
    store.unreadable_once.lock().unwrap().insert(last);

    admin.remove_member(&bob.my_id()).await.unwrap();
    carol.sync().await;

    assert!(texts_in(&admin, &general).contains(&"last words".to_owned()));
    assert!(texts_in(&carol, &general).contains(&"last words".to_owned()));
}

/// A segment of the member's given up earlier in the run gets fresh tries
/// when they are removed, rather than being left out without a word.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_tries_again_what_was_given_up_earlier() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "last words", None).unwrap();
    bob.sync().await;
    let last = newest_segment(&store, &bob).await;
    store.unreadable.lock().unwrap().insert(last.clone());
    for _ in 0..3 {
        admin.check().await;
    }
    store.unreadable.lock().unwrap().remove(&last);

    admin.remove_member(&bob.my_id()).await.unwrap();

    assert!(texts_in(&admin, &general).contains(&"last words".to_owned()));
}

/// Two versions of Bob's next op, proved a fork on the admin's device and
/// shared to the bucket. Returns the seq and the proof's path.
async fn a_shared_fork(admin: &Workspace, bob: &Workspace, store: &FlakyStore) -> (u64, String) {
    let general = channel_id(admin, "general");
    let message = |text: &str| crate::ops::Op::Message {
        id: crate::ops::new_owned_id(&bob.me()),
        channel: general.clone(),
        text: text.into(),
        reply_to: None,
    };
    let one = Forger::new(bob).seal(message("one version"));
    let other = Forger::new(bob).seal(message("another version"));
    admin.receive(one.clone()).unwrap();
    admin.receive(other).unwrap();
    assert!(is_forked(admin, &bob.me(), one.seq));
    admin.sync().await;
    let proof = store
        .keys_under(&format!("ops/forks/{}/", bob.my_id()))
        .await
        .pop()
        .expect("the proof went up");
    (one.seq, proof)
}

/// One unreadable object among the fork proofs doesn't stop the others
/// being learned, and it's given up after a few tries rather than
/// downloaded on every pass.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_fork_proof_doesnt_stop_the_others() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
    let (seq, _) = a_shared_fork(&admin, &bob, &store).await;
    // At another seq, listed first, so learning the real fork doesn't
    // settle it.
    store
        .plant_unreadable(
            &format!("ops/forks/{}/{:020}/{}", bob.my_id(), 0, "0".repeat(64)),
            b"junk",
        )
        .await;

    carol.sync().await;
    assert!(is_forked(&carol, &bob.me(), seq));
    for _ in 0..4 {
        carol.sync().await;
    }

    let downloads = store.refused_reads.load(std::sync::atomic::Ordering::SeqCst);
    assert!(downloads <= 3, "downloaded {downloads} times");
}

/// Our own fork proof made unreadable in the bucket is put back, under a
/// new name.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_copy_of_our_fork_proof_is_put_back() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    let (_, proof) = a_shared_fork(&admin, &bob, &store).await;
    store.plant_unreadable(&proof, b"junk").await;

    admin.sync().await;

    let mut readable = 0;
    for path in store.keys_under(&format!("ops/forks/{}/", bob.my_id())).await {
        readable += usize::from(matches!(
            bucket
                .fork_proof(&path, crate::transport::bucket::MAX_FORK_PROOF_BYTES)
                .await,
            Ok(Some(_))
        ));
    }
    assert_eq!(readable, 1, "a readable copy is back");
}

/// A head that can't be read is settled once its author's log is read, not
/// downloaded again at every check until it changes.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_head_is_read_once_its_log_is() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    store
        .plant_unreadable(&format!("heads/{}", bob.my_id()), b"junk")
        .await;

    for _ in 0..4 {
        admin.check().await;
    }

    let downloads = store.refused_reads.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(downloads, 1);
}

/// One log that can't be listed doesn't stop the sweep reading the others.
/// Logs are swept in no set order, so each member in turn is the one that
/// fails, and one of the two rounds always fails before the other's log.
#[tokio::test(flavor = "multi_thread")]
async fn one_log_that_cant_be_listed_doesnt_stop_the_sweep() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
    let general = channel_id(&admin, "general");
    for (failing, other) in [(&bob, &carol), (&carol, &bob)] {
        let text = format!("from {} while {} fails", other.my_id(), failing.my_id());
        other.send_message(&general, &text, None).unwrap();
        other.sync().await;
        *store.fail_next_list_under.lock().unwrap() = Some(format!("ops/{}", failing.my_id()));

        admin.sync().await;

        assert!(texts_in(&admin, &general).contains(&text), "{text}");
    }
}

/// A member's head that can't be read doesn't stop the check reading the
/// others' logs, and that member's log is read anyway.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_head_doesnt_stop_reading_the_others() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
    // Heads are checked in key order; the first one is the unreadable one.
    let (first, second) = match bob.my_id() < carol.my_id() {
        true => (&bob, &carol),
        false => (&carol, &bob),
    };
    let general = channel_id(&admin, "general");
    first.send_message(&general, "from the first", None).unwrap();
    first.sync().await;
    second.send_message(&general, "from the second", None).unwrap();
    second.sync().await;
    store
        .plant_unreadable(&format!("heads/{}", first.my_id()), b"junk")
        .await;

    admin.check().await;

    let texts = texts_in(&admin, &general);
    assert!(texts.contains(&"from the second".to_owned()));
    assert!(
        texts.contains(&"from the first".to_owned()),
        "its log is read anyway"
    );
}

/// Our own head that can't be read is written again after an upload,
/// rather than stopping the upload's head for good.
#[tokio::test(flavor = "multi_thread")]
async fn our_own_unreadable_head_is_written_again() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    store
        .plant_unreadable(&format!("heads/{}", bob.my_id()), b"junk")
        .await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "landed", None).unwrap();

    bob.sync().await;

    let head = bucket.head(&bob.me()).await.expect("readable again");
    let pushed = bob.state().store.last_pushed_seq(&bob.me()).unwrap();
    assert_eq!(head.map(|head| head.last_seq), Some(pushed));
}

/// Right after a removal, the removed member makes the commit slot
/// unreadable, so members who were offline can't follow and would keep
/// writing under the key the removed member has. Commit repair writes the
/// commit over it, without first needing to read what's there.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_commit_slot_is_repaired() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
    admin.remove_member(&carol.my_id()).await.unwrap();
    let slot = store.keys_under("mls/commit/").await.pop().unwrap();
    store.plant_unreadable(&slot, b"junk").await;

    admin.sync().await;
    bob.sync().await;

    assert_eq!(
        bob.state().mls.epoch().unwrap(),
        admin.state().mls.epoch().unwrap(),
        "Bob followed the removal"
    );
}

/// A gap whose repair failed on a network blip is tried again at the next
/// check, not only at the hourly sweep.
#[tokio::test(flavor = "multi_thread")]
async fn a_gap_repair_cut_short_by_the_network_is_tried_again() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(FlakyStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    sync_all(&[&admin, &bob]).await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "second", None).unwrap();
    bob.send_message(&general, "third", None).unwrap();
    bob.sync().await;
    admin
        .inner
        .fail_next_apply
        .store(true, std::sync::atomic::Ordering::SeqCst);
    admin.check().await;
    // As if the parked ops were pushed out by the cap.
    admin.state().store.execute_for_test("DELETE FROM pending_ops");
    // Bob's head counts as seen once a check reads past it, so only the gap
    // repair can bring the lost ops back.
    admin.check().await;
    bob.send_message(&general, "fourth", None).unwrap();
    let fourth = bob
        .state()
        .store
        .unpushed(&bob.me())
        .unwrap()
        .last()
        .unwrap()
        .clone();
    admin.receive(fourth).unwrap();

    *store.fail_next_list_under.lock().unwrap() = Some(format!("ops/{}", bob.my_id()));
    admin.check().await;
    assert!(
        store.fail_next_list_under.lock().unwrap().is_none(),
        "the repair hit the blip"
    );
    assert!(admin.status().error.is_some(), "and failed");
    admin.check().await;

    let texts: Vec<_> = admin
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect();
    assert!(texts.contains(&"second".to_string()), "{texts:?}");
}

/// A removed member's frozen log can end with ops they only ever sent live,
/// which the bucket never gets. Readers missing them stop listing that
/// member at every check once nothing new has come; the hourly sweep still
/// looks.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_that_cannot_be_finished_is_not_read_at_every_check() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket) = super::capacity::counting_store::counting_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "only live", None).unwrap();
    for envelope in bob.state().store.unpushed(&bob.me()).unwrap() {
        admin.receive(envelope).unwrap();
    }
    admin.remove_member(&bob.my_id()).await.unwrap();
    carol.check().await;
    carol.check().await;

    let before = store.requests();
    carol.check().await;
    let settled_check = store.requests().since(&before);

    assert_eq!(settled_check.list_pages(), 1, "only heads: {settled_check}");
}

/// A commit slot's name is predictable, so junk could be put there before
/// the admin's next commit. Commits are plain puts, so the commit replaces
/// it and still reaches every member.
#[tokio::test(flavor = "multi_thread")]
async fn junk_put_first_at_a_commit_slot_does_not_block_the_commit() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let next_slot = admin.state().mls.epoch().unwrap();
    bucket
        .put_raw(&format!("mls/commit/{next_slot:020}"), b"junk".to_vec())
        .await
        .unwrap();

    admin.remove_member(&carol.my_id()).await.unwrap();
    bob.sync().await;

    let carol_is_active = bob
        .members()
        .unwrap()
        .into_iter()
        .any(|member| member.id == carol.my_id() && member.active);
    assert!(!carol_is_active, "the removal reached Bob");
}

/// Junk that waited for its epoch key (kept with the parked ops) is skipped
/// the same way once the key is there, so its author's later ops apply.
/// So is a body that decodes but has no clock, which only junk can have.
#[tokio::test(flavor = "multi_thread")]
async fn junk_kept_waiting_or_without_a_clock_is_skipped_too() {
    for is_kept_waiting in [true, false] {
        let (_root, _bucket, admin, bob) = admin_and_bob().await;
        let general = channel_id(&admin, "general");
        let (epoch, key) = current_key(&bob);
        let next = bob.state().store.next_seq(&bob.me()).unwrap();
        let without_a_clock = OpBody {
            lamport: 0,
            timestamp_ms: 0,
            op: Op::Message {
                id: crate::ops::new_owned_id(&bob.me()),
                channel: general.clone(),
                text: "no clock".into(),
                reply_to: None,
            },
        };
        let junk = match is_kept_waiting {
            true => seal_bytes_as(
                &bob.inner.identity,
                &key,
                epoch,
                next,
                postcard::to_stdvec("not an op").unwrap(),
            )
            .unwrap(),
            false => seal_as(&bob.inner.identity, &key, epoch, next, &without_a_clock).unwrap(),
        };
        let after = OpBody {
            lamport: 9_001,
            timestamp_ms: 0,
            op: Op::Message {
                id: crate::ops::new_owned_id(&bob.me()),
                channel: general.clone(),
                text: "after the junk".into(),
                reply_to: None,
            },
        };
        if is_kept_waiting {
            admin.state().store.insert_pending(&junk).unwrap();
        } else {
            admin.receive(junk).unwrap();
        }
        admin
            .receive(seal_as(&bob.inner.identity, &key, epoch, next + 1, &after).unwrap())
            .unwrap();
        admin.sync().await;
        admin.sync().await;

        let texts: Vec<_> = admin
            .messages(&general, None, 50)
            .unwrap()
            .into_iter()
            .map(|message| message.text)
            .collect();
        assert!(
            texts.contains(&"after the junk".to_string()),
            "kept waiting: {is_kept_waiting}, {texts:?}"
        );
    }
}

/// Packs only speed up reading, so one the bucket refuses (say, a proxy's
/// upload size limit) is reported once and not tried again: later packs
/// still go up, and nothing is uploaded twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_pack_the_bucket_refuses_is_reported_once_and_holds_up_nothing() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(FlakyStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let general = channel_id(&admin, "general");
    // Only a device that knows a channel writes into it.
    bob.sync().await;
    let pack = |first: u64, last: u64| {
        format!(
            "ops/{}/{last:020}-{first:020}-",
            crate::views::member_id(&bob.me())
        )
    };
    bob.push().await.unwrap();
    *store.refuse_puts_under.lock().unwrap() = Some(pack(1, 16));

    let mut failed_pushes = 0;
    while bob.state().store.last_seq(&bob.me()).unwrap() < 40 {
        bob.send_message(&general, "filler", None).unwrap();
        failed_pushes += usize::from(bob.push().await.is_err());
    }

    let listed = bucket.list_segments(&bob.me(), None).await.unwrap();
    let uploads_of = |prefix: String| {
        listed
            .iter()
            .filter(|object| object.key.starts_with(&prefix))
            .count()
    };
    assert_eq!(failed_pushes, 1, "the refused pack is reported once");
    assert_eq!((uploads_of(pack(1, 16)), uploads_of(pack(17, 32))), (0, 1));
}

/// Anyone with the bucket keys can name an object as if it held a wide range
/// of someone's log, so a reader tries it before the honest packs. After a
/// few such failures the reader gives up on the chain and reads the rest in
/// listing order, where those names sort last: they cost a download each,
/// can't hold up the honest history, and hide nothing.
#[tokio::test(flavor = "multi_thread")]
async fn names_planted_as_wide_packs_hide_nothing_and_hold_up_little() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket) = super::capacity::counting_store::counting_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let general = channel_id(&admin, "general");
    // Only a device that knows a channel writes into it.
    bob.sync().await;
    for number in 0..40 {
        bob.send_message(&general, &format!("message {number}"), None)
            .unwrap();
        bob.push().await.unwrap();
    }
    let start = bob.state().store.envelopes_between(&bob.me(), 1, 8).unwrap();
    let genuine_but_short = crate::transport::bucket::encode_segment(&start).unwrap();
    let mut planted = HashMap::new();
    for number in 0..10u8 {
        let nonce = [number; 16];
        let (name, bytes) = match number % 2 {
            0 => (
                segment_name_for(&bob.me(), 1, 1_000_000, &nonce, b"other"),
                b"junk".to_vec(),
            ),
            _ => (
                segment_name_for(&bob.me(), 1, 1_000_000, &nonce, &genuine_but_short),
                genuine_but_short.clone(),
            ),
        };
        bucket.put_raw(&name, bytes).await.unwrap();
        planted.insert(name, 0);
    }
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let fetched_before = store.fetched_keys().len();

    carol.sync().await;

    assert_eq!(
        carol.state().store.last_seq(&bob.me()).unwrap(),
        bob.state().store.last_seq(&bob.me()).unwrap(),
        "the newcomer read Bob's whole log"
    );
    let bob_log = format!("ops/{}/", crate::views::member_id(&bob.me()));
    let fetched: Vec<String> = store.fetched_keys()[fetched_before..]
        .iter()
        .filter(|key| key.starts_with(&bob_log))
        .cloned()
        .collect();
    let planted_first = fetched
        .iter()
        .take_while(|key| planted.contains_key(*key))
        .count();
    assert!(
        planted_first <= 3,
        "{planted_first} planted names came before Bob's history"
    );
    for key in &fetched {
        if let Some(count) = planted.get_mut(key) {
            *count += 1;
        }
    }
    assert!(planted.values().all(|count| *count <= 1), "{planted:?}");
}

/// Anyone with the bucket keys can plant an envelope "from" a member for an
/// epoch whose key hasn't come yet, so it is parked unchecked. It mustn't
/// count as an op waiting behind a missing one: gap repair would then fetch
/// that member's junk objects again every time they write (#215).
#[tokio::test(flavor = "multi_thread")]
async fn a_forged_parked_op_doesnt_make_gap_repair_fetch_junk_again() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket) = super::capacity::counting_store::counting_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    sync_all(&[&admin, &bob]).await;
    let general = channel_id(&admin, "general");
    let held = admin.state().store.last_seq(&bob.me()).unwrap();
    let junk = segment_name_for(&bob.me(), held + 1_000, held + 1_000, &[3; 16], b"other");
    bucket.put_raw(&junk, b"junk".to_vec()).await.unwrap();
    let epoch = admin.state().mls.epoch().unwrap();
    admin
        .receive(Envelope {
            format: crate::crypto::OP_FORMAT,
            author: bob.me(),
            seq: held + 500,
            epoch: epoch + 1,
            nonce: [0; 24],
            ciphertext: vec![1; 64],
        })
        .unwrap();

    for number in 0..3 {
        bob.send_message(&general, &format!("message {number}"), None)
            .unwrap();
        bob.push().await.unwrap();
        admin.sync().await;
    }

    assert!(texts_in(&admin, &general).contains(&"message 2".to_string()));
    let junk_downloads = store.fetched_keys().iter().filter(|key| **key == junk).count();
    assert_eq!(junk_downloads, 1, "fetched once per run");
}

/// Three names planted as wide packs shouldn't make a newcomer fall back to
/// downloading every honest pack as well as every segment: that is several
/// times the bytes the log takes, more than before packs existed.
#[tokio::test(flavor = "multi_thread")]
async fn three_planted_names_dont_make_a_newcomer_download_every_pack_too() {
    let (with_planted, ops_in_log) = honest_ops_downloaded_by_a_newcomer(3).await;
    let (without, _) = honest_ops_downloaded_by_a_newcomer(0).await;
    assert!(
        with_planted <= ops_in_log + ops_in_log / 2,
        "{with_planted} ops downloaded for a log of {ops_in_log} (without planted names: {without})"
    );
}

/// How many of Bob's ops (summed over the ranges of his honest objects) a
/// newcomer downloads with `planted` junk names claiming his whole log, and
/// how long his log is.
async fn honest_ops_downloaded_by_a_newcomer(planted: u8) -> (u64, u64) {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket) = super::capacity::counting_store::counting_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let general = channel_id(&admin, "general");
    // Only a device that knows a channel writes into it.
    bob.sync().await;
    for number in 0..128 {
        bob.send_message(&general, &format!("message {number}"), None)
            .unwrap();
        bob.push().await.unwrap();
    }
    admin.sync().await;
    let mut planted_names = Vec::new();
    for number in 0..planted {
        let name = segment_name_for(&bob.me(), 1, 1_000_000, &[number; 16], b"other");
        bucket.put_raw(&name, b"junk".to_vec()).await.unwrap();
        planted_names.push(name);
    }
    let fetched_before = store.fetched_keys().len();
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    carol.sync().await;
    let ops_in_log = bob.state().store.last_seq(&bob.me()).unwrap();
    assert_eq!(carol.state().store.last_seq(&bob.me()).unwrap(), ops_in_log);
    let downloaded = store.fetched_keys()[fetched_before..]
        .iter()
        .filter(|key| !planted_names.contains(key))
        .filter_map(|key| parse_segment_name(&bob.me(), key))
        .map(|name| name.last - name.first + 1)
        .sum();
    (downloaded, ops_in_log)
}

/// Once the chain is given up (here, after three names planted as wide
/// packs), objects that narrower ones cover are read last, but names alone
/// never leave one out: junk named as narrower segments over an honest one
/// can't stand in for it, and the honest one is still read in the same pass.
#[tokio::test(flavor = "multi_thread")]
async fn junk_named_as_narrower_segments_cant_stand_in_for_an_honest_one() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let held = bob.state().store.last_seq(&bob.me()).unwrap();
    for number in 0..3 {
        bob.send_message(&general, &format!("together {number}"), None)
            .unwrap();
    }
    bob.push().await.unwrap();
    for seq in held + 1..=held + 3 {
        let nonce = [u8::try_from(seq).unwrap(); 16];
        let name = segment_name_for(&bob.me(), seq, seq, &nonce, b"junk");
        bucket.put_raw(&name, b"junk".to_vec()).await.unwrap();
    }
    for number in 0..3u8 {
        let name = segment_name_for(&bob.me(), 1, 1_000_000, &[200 + number; 16], b"wide");
        bucket.put_raw(&name, b"junk".to_vec()).await.unwrap();
    }

    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    carol.sync().await;

    assert_eq!(
        carol.state().store.last_seq(&bob.me()).unwrap(),
        bob.state().store.last_seq(&bob.me()).unwrap()
    );
}

/// An op that waited for its epoch key sits in an object skipped as
/// unsettled. Once a commit brings a new key, skipped objects are read again
/// (junk too, once per new key), so such an op isn't left until a restart
/// even if forged parked ops pushed every real one out.
#[tokio::test(flavor = "multi_thread")]
async fn skipped_objects_are_read_again_once_a_new_epoch_key_arrives() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket) = super::capacity::counting_store::counting_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    sync_all(&[&admin, &bob]).await;
    let held = bob.state().store.last_seq(&admin.me()).unwrap();
    let junk = segment_name_for(&admin.me(), held + 1_000, held + 1_000, &[4; 16], b"other");
    bucket.put_raw(&junk, b"junk".to_vec()).await.unwrap();
    let junk_downloads_by_bob = async || {
        let before = store.fetched_keys().len();
        bob.sync().await;
        store.fetched_keys()[before..]
            .iter()
            .filter(|key| **key == junk)
            .count()
    };
    assert_eq!(junk_downloads_by_bob().await, 1);
    assert_eq!(junk_downloads_by_bob().await, 0, "skipped while nothing changes");

    admin.remove_member(&dave.my_id()).await.unwrap();

    assert_eq!(junk_downloads_by_bob().await, 1);
}

/// `author` sends `text` live to `holders`, and their device dies before it
/// reaches the bucket. Returns the op.
async fn send_live_then_die(
    store: &FlakyStore,
    author: &Workspace,
    holders: &[&Workspace],
    text: &str,
) -> Envelope {
    *store.refuse_puts_under.lock().unwrap() =
        Some(format!("ops/{}/", crate::views::member_id(&author.me())));
    let general = channel_id(author, "general");
    author.send_message(&general, text, None).unwrap();
    let envelope = author
        .state()
        .store
        .unpushed(&author.me())
        .unwrap()
        .last()
        .unwrap()
        .clone();
    for holder in holders {
        holder.receive(envelope.clone()).unwrap();
    }
    assert!(author.shutdown().await.is_err(), "the upload never happened");
    *store.refuse_puts_under.lock().unwrap() = None;
    envelope
}

fn see_each_other_online(members: &[&Workspace]) {
    for from in members {
        let beat = from.heartbeat(PresenceState::Online).unwrap();
        for to in members.iter().filter(|to| to.me() != from.me()) {
            to.receive_heartbeat(&beat).unwrap();
        }
    }
}

/// Checks enough times, with enough time passing, for every member in line
/// to have had their turn to relay.
async fn let_relays_happen(members: &[&Workspace]) {
    use crate::sync::relay::{RELAY_AFTER_MS, RELAY_STEP_MS};
    for member in members {
        member.check().await;
    }
    let waits = std::iter::once(RELAY_AFTER_MS).chain(std::iter::repeat_n(RELAY_STEP_MS, members.len()));
    for wait in waits {
        // All at once, as members' checks would be.
        let checks: Vec<_> = members
            .iter()
            .map(|member| {
                member.backdate_relay_waits(wait);
                let member = (*member).clone();
                tokio::spawn(async move { member.check().await })
            })
            .collect();
        for check in checks {
            check.await.unwrap();
        }
    }
}

fn objects_of(listed: &[crate::transport::bucket::ListedObject], author: &Workspace) -> usize {
    let prefix = format!("ops/{}/", crate::views::member_id(&author.me()));
    listed
        .iter()
        .filter(|object| object.key.starts_with(&prefix))
        .count()
}

/// The admin's device dies right after sending an op live. A member who got
/// it relays it to the bucket, so the admin restored from the kit continues
/// after it instead of reusing its seq (which every device would prove a
/// fork), and a newcomer gets it too.
#[tokio::test(flavor = "multi_thread")]
async fn ops_only_sent_live_are_relayed_so_a_restore_continues_after_them() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(FlakyStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let kit = admin.recovery_kit().await.unwrap();
    let admin_id = admin.me();
    let general = channel_id(&admin, "general");
    let live_only = send_live_then_die(&store, &admin, &[&bob, &carol], "only sent live").await;
    drop(admin);

    see_each_other_online(&[&bob, &carol]);
    let_relays_happen(&[&bob, &carol]).await;
    let restored = Workspace::restore_with(
        &data_dir(&root.path().join("ada-new-laptop")),
        &kit,
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();

    assert_eq!(restored.state().store.last_seq(&admin_id).unwrap(), live_only.seq);
    restored
        .send_message(&general, "after the restore", None)
        .unwrap();
    sync_all(&[&restored, &bob]).await;
    let texts = texts_in(&bob, &general);
    assert!(
        texts.contains(&"only sent live".to_string()) && texts.contains(&"after the restore".to_string())
    );
    for seq in [live_only.seq, live_only.seq + 1] {
        assert!(!is_forked(&bob, &admin_id, seq), "seq {seq}");
    }
    let dave = join(&restored, &root.path().join("dave"), &bucket, "Dave", false).await;
    dave.sync().await;
    assert!(texts_in(&dave, &general).contains(&"only sent live".to_string()));
}

/// The only member holding the admin's last op, sent live just before the
/// device died, relays it only after the restore has caught up. The
/// restored device takes in that op of its own, which it never wrote, as
/// its lost device's, and writes after it: nothing forks or warns.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_only_op_relayed_after_a_restore_is_taken_in_and_written_after() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(FlakyStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    sync_all(&[&admin, &bob]).await;
    let kit = admin.recovery_kit().await.unwrap();
    let admin_id = admin.me();
    let general = channel_id(&admin, "general");
    let live_only = send_live_then_die(&store, &admin, &[&bob], "only sent live").await;
    drop(admin);

    let restored = Workspace::restore_with(
        &data_dir(&root.path().join("ada-new-laptop")),
        &kit,
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();
    assert_eq!(
        restored.state().store.last_seq(&admin_id).unwrap(),
        live_only.seq - 1
    );
    let_relays_happen(&[&bob]).await;
    restored.sync().await;

    assert_eq!(restored.status().error, None);
    assert!(texts_in(&restored, &general).contains(&"only sent live".to_string()));
    restored
        .send_message(&general, "after the restore", None)
        .unwrap();
    assert_eq!(
        restored.state().store.last_seq(&admin_id).unwrap(),
        live_only.seq + 1
    );
    sync_all(&[&restored, &bob]).await;
    for member in [&restored, &bob] {
        for seq in [live_only.seq, live_only.seq + 1] {
            assert!(!is_forked(member, &admin_id, seq), "seq {seq}");
        }
        let texts = texts_in(member, &general);
        assert!(
            texts.contains(&"only sent live".to_string()) && texts.contains(&"after the restore".to_string())
        );
    }
    assert_eq!(restored.status().error, None);
}

/// Members online wait their turn by how close their key is to the
/// author's and look in the bucket first, so five members holding the same
/// live-only op don't all upload it.
#[tokio::test(flavor = "multi_thread")]
async fn five_members_holding_the_same_live_only_op_relay_it_about_once() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(FlakyStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let mut others = Vec::new();
    for name in ["Carol", "Dave", "Erin", "Frank"] {
        others.push(join(&admin, &root.path().join(name), &bucket, name, false).await);
    }
    let holders: Vec<&Workspace> = std::iter::once(&admin).chain(others.iter()).collect();
    let everyone: Vec<&Workspace> = std::iter::once(&bob).chain(holders.iter().copied()).collect();
    sync_all(&everyone).await;
    let before = objects_of(&bucket.list_segments(&bob.me(), None).await.unwrap(), &bob);

    send_live_then_die(&store, &bob, &holders, "only sent live").await;
    see_each_other_online(&holders);
    let_relays_happen(&holders).await;

    let relayed = objects_of(&bucket.list_segments(&bob.me(), None).await.unwrap(), &bob) - before;
    assert!((1..=2).contains(&relayed), "{relayed} relay uploads");
}

/// Junk put under the author's name, even names claiming exactly the
/// missing op, can't make a member think it is already in the bucket.
#[tokio::test(flavor = "multi_thread")]
async fn junk_under_an_author_neither_stops_nor_spoils_a_relay() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(FlakyStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let general = channel_id(&admin, "general");

    let live_only = send_live_then_die(&store, &bob, &[&carol], "only sent live").await;
    let seq = live_only.seq;
    let mismatched = segment_name_for(&bob.me(), seq, seq, &[1; 16], b"other");
    bucket.put_raw(&mismatched, b"junk".to_vec()).await.unwrap();
    let matching_junk = segment_name_for(&bob.me(), seq, seq, &[2; 16], b"junk");
    bucket.put_raw(&matching_junk, b"junk".to_vec()).await.unwrap();
    let_relays_happen(&[&carol]).await;

    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    dave.sync().await;
    assert!(texts_in(&dave, &general).contains(&"only sent live".to_string()));
}

/// Only ops a member verified and applied are relayed, never parked ones,
/// and each only once: a deleted head can't make members upload again.
#[tokio::test(flavor = "multi_thread")]
async fn only_applied_ops_are_relayed_and_only_once() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(FlakyStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let general = channel_id(&admin, "general");
    let bob_objects = async || objects_of(&bucket.list_segments(&bob.me(), None).await.unwrap(), &bob);
    let before = bob_objects().await;

    *store.refuse_puts_under.lock().unwrap() = Some(format!("ops/{}/", crate::views::member_id(&bob.me())));
    bob.send_message(&general, "first", None).unwrap();
    bob.send_message(&general, "second", None).unwrap();
    let unpushed = bob.state().store.unpushed(&bob.me()).unwrap();
    let (first, second) = (
        unpushed[unpushed.len() - 2].clone(),
        unpushed[unpushed.len() - 1].clone(),
    );
    assert!(bob.shutdown().await.is_err());
    *store.refuse_puts_under.lock().unwrap() = None;
    carol.receive(second).unwrap();
    let_relays_happen(&[&carol]).await;
    assert_eq!(bob_objects().await, before, "a parked op isn't relayed");

    carol.receive(first).unwrap();
    let_relays_happen(&[&carol]).await;
    assert_eq!(bob_objects().await, before + 1);

    let bob_log = format!("ops/{}", crate::views::member_id(&bob.me()));
    bucket.delete_head(&bob.me()).await.unwrap();
    let listed_before = store.listings_of(&bob_log);
    let_relays_happen(&[&carol]).await;
    assert_eq!(
        store.listings_of(&bob_log),
        listed_before,
        "not even looked for again"
    );
    assert_eq!(bob_objects().await, before + 1, "relayed once");
}

/// An op refused for its size is kept only as its header, which is no op at
/// all for anyone else, so it isn't relayed; the ops around it are.
#[tokio::test(flavor = "multi_thread")]
async fn ops_kept_without_their_content_are_not_relayed() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(FlakyStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let general = channel_id(&admin, "general");
    let message = |text: String| Op::Message {
        id: crate::ops::new_owned_id(&bob.me()),
        channel: general.clone(),
        text,
        reply_to: None,
    };
    let mut forger = Forger::new(&bob);
    let huge = forger.seal(message("x".repeat(crate::ops::MAX_OP_BYTES)));
    let after = forger.seal(message("after the huge one".into()));
    carol.receive(huge.clone()).unwrap();
    carol.receive(after.clone()).unwrap();

    let_relays_happen(&[&carol]).await;

    let relayed: Vec<_> = bucket
        .list_segments(&bob.me(), None)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|object| parse_segment_name(&bob.me(), &object.key))
        .filter(|name| name.last >= huge.seq)
        .map(|name| (name.first, name.last))
        .collect();
    assert_eq!(relayed, [(after.seq, after.seq)]);
}

/// Ops a member read from the bucket are there already: missing their hint
/// (asleep, or gossip down) must not make it look for them again.
#[tokio::test(flavor = "multi_thread")]
async fn ops_read_from_the_bucket_are_not_looked_for_again() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(FlakyStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let general = channel_id(&admin, "general");

    bob.send_message(&general, "uploaded as usual", None).unwrap();
    bob.check().await;
    carol.check().await;
    assert!(texts_in(&carol, &general).contains(&"uploaded as usual".to_string()));

    let bob_log = format!("ops/{}", crate::views::member_id(&bob.me()));
    let listed_before = store.listings_of(&bob_log);
    let_relays_happen(&[&carol]).await;
    assert_eq!(store.listings_of(&bob_log), listed_before);
}

/// Reading a later op from the bucket shows the bucket has that op, not the
/// ones before it, which may have come only live: those are still relayed.
#[tokio::test(flavor = "multi_thread")]
async fn a_segment_read_past_a_live_only_op_doesnt_stop_its_relay() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(FlakyStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let general = channel_id(&admin, "general");
    let live_only = send_live_then_die(&store, &bob, &[&carol], "only sent live").await;
    let mut forger = Forger::new(&bob);
    let later = forger.seal(Op::Message {
        id: crate::ops::new_owned_id(&bob.me()),
        channel: general.clone(),
        text: "in the bucket".into(),
        reply_to: None,
    });
    assert_eq!(later.seq, live_only.seq + 1);
    bucket.put_segment(std::slice::from_ref(&later)).await.unwrap();
    carol.sync().await;
    assert_eq!(carol.state().store.last_seq(&bob.me()).unwrap(), later.seq);

    let_relays_happen(&[&carol]).await;

    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    dave.sync().await;
    assert!(texts_in(&dave, &general).contains(&"only sent live".to_string()));
}

/// A relay that fails (the bucket is down) waits its turn again, so after
/// a long outage the members in line don't all upload at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_relay_waits_its_turn_again() {
    use crate::sync::relay::RELAY_AFTER_MS;
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(FlakyStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let bob_objects = async || objects_of(&bucket.list_segments(&bob.me(), None).await.unwrap(), &bob);
    send_live_then_die(&store, &bob, &[&carol], "only sent live").await;
    let before = bob_objects().await;
    let bob_log = format!("ops/{}/", crate::views::member_id(&bob.me()));

    *store.refuse_puts_under.lock().unwrap() = Some(bob_log.clone());
    let_relays_happen(&[&carol]).await;
    *store.refuse_puts_under.lock().unwrap() = None;
    carol.check().await;
    assert_eq!(bob_objects().await, before, "not straight after the outage");

    carol.backdate_relay_waits(RELAY_AFTER_MS);
    carol.check().await;
    assert_eq!(bob_objects().await, before + 1);
}

/// One author's relay failing doesn't hold up relaying the others'.
#[tokio::test(flavor = "multi_thread")]
async fn one_failing_relay_doesnt_stop_the_others() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(FlakyStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &erin, &carol]).await;
    send_live_then_die(&store, &bob, &[&carol], "bob's").await;
    send_live_then_die(&store, &erin, &[&carol], "erin's").await;
    // Whichever of the two is relayed first fails, every time.
    let authors = carol.state().store.everyone_ever().unwrap();
    let position = |member: &Workspace| authors.iter().position(|author| *author == member.me()).unwrap();
    let (failing, other) = match position(&bob) < position(&erin) {
        true => (&bob, &erin),
        false => (&erin, &bob),
    };
    let before = objects_of(&bucket.list_segments(&other.me(), None).await.unwrap(), other);
    *store.refuse_puts_under.lock().unwrap() =
        Some(format!("ops/{}/", crate::views::member_id(&failing.me())));

    let_relays_happen(&[&carol]).await;

    let after = objects_of(&bucket.list_segments(&other.me(), None).await.unwrap(), other);
    assert_eq!(after, before + 1);
}

/// Junk with real headers under the author, read in a sweep, is no proof
/// the bucket holds the op: anyone with the bucket keys could put it there.
#[tokio::test(flavor = "multi_thread")]
async fn junk_with_real_headers_read_in_a_sweep_doesnt_stop_a_relay() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(FlakyStore::default());
    let bucket = Bucket::without_signing(store.clone());
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let general = channel_id(&admin, "general");
    let live_only = send_live_then_die(&store, &bob, &[&carol], "only sent live").await;

    let mut junk = live_only.clone();
    junk.ciphertext = vec![7; live_only.ciphertext.len()];
    let bytes = crate::transport::bucket::encode_segment(&[junk]).unwrap();
    let name = segment_name_for(&bob.me(), live_only.seq, live_only.seq, &[9; 16], &bytes);
    bucket.put_raw(&name, bytes).await.unwrap();
    carol.sync().await;
    let_relays_happen(&[&carol]).await;

    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    dave.sync().await;
    assert!(texts_in(&dave, &general).contains(&"only sent live".to_string()));
}

/// A removed member keeps the old bucket key but never learns the new one:
/// it travels in an op under the epoch key the removal replaced. Once the
/// old key is deleted at the provider, everyone else carries on with the
/// new key, and the app proves the old one dead.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_member_never_learns_the_new_bucket_key() {
    use super::key_rotation::{FIRST_KEY, Provider, admin_bob_carol, change_key};
    let provider = Provider::new();
    let (_root, admin, bob, carol) = admin_bob_carol(&provider).await;
    let key_of = |member: &Workspace| {
        crate::config::current_bucket(&member.state().store)
            .unwrap()
            .access_key_id
    };
    admin.remove_member(&carol.my_id()).await.unwrap();
    change_key(&admin, "new-key").await;
    sync_all(&[&admin, &bob, &carol]).await;
    assert_eq!(
        (key_of(&bob), key_of(&carol)),
        ("new-key".to_string(), FIRST_KEY.to_string())
    );

    provider.delete_key(FIRST_KEY);
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "after the old key went", None)
        .unwrap();
    sync_all(&[&admin, &bob]).await;

    assert!(texts_in(&admin, &general).contains(&"after the old key went".to_string()));
    assert_eq!(
        admin.check_old_key_deleted().await.unwrap(),
        crate::views::OldKeyCheck::Dead
    );
}

fn reactions_on(member: &crate::Workspace, channel: &str, message: &str) -> Vec<String> {
    member
        .messages(channel, None, 50)
        .unwrap()
        .into_iter()
        .find(|shown| shown.id == message)
        .expect("the message is shown")
        .reactions
        .into_iter()
        .map(|reaction| reaction.emoji)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn two_devices_of_one_person_change_the_name_with_equal_clocks_and_all_devices_agree() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &phone]).await;
    let general = channel_id(&admin, "general");
    let renamed = |forger: &mut Forger, name: &str| {
        forger.seal_at(
            90_000,
            Op::Profile {
                name: name.into(),
                is_bot: false,
            },
        )
    };
    let mut laptop = Forger::new(&bob);
    let from_laptop = renamed(&mut laptop, "Laptop Bob");
    let from_phone = renamed(&mut Forger::new(&phone), "Phone Bob");
    // A message after the rename, in the laptop's own log.
    let said = crate::ops::new_owned_id(&bob.me());
    let message = laptop.seal_at(
        90_001,
        Op::Message {
            id: said.clone(),
            channel: general.clone(),
            text: "hi".into(),
            reply_to: None,
        },
    );

    admin.receive(from_laptop.clone()).unwrap();
    admin.receive(from_phone.clone()).unwrap();
    carol.receive(from_phone).unwrap();
    carol.receive(from_laptop).unwrap();
    for member in [&admin, &carol] {
        member.receive(message.clone()).unwrap();
    }

    let expected = match bob.me().as_bytes() > phone.me().as_bytes() {
        true => "Laptop Bob",
        false => "Phone Bob",
    };
    for member in [&admin, &carol] {
        let bobs = member
            .members()
            .unwrap()
            .into_iter()
            .find(|shown| shown.id == bob.my_id())
            .unwrap();
        assert_eq!(bobs.name, expected);
        let on_message = member
            .messages(&general, None, 50)
            .unwrap()
            .into_iter()
            .find(|message| message.id == said)
            .unwrap()
            .author_name;
        assert_eq!(
            on_message, expected,
            "a message names them as the member list does"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_device_turning_a_reaction_on_and_another_off_at_one_clock_ends_the_same_everywhere() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let general = channel_id(&admin, "general");
    let message = admin.send_message(&general, "news", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &phone]).await;
    let toggle = |device: &Workspace, active: bool| {
        Forger::new(device).seal_at(
            95_000,
            Op::Reaction {
                message: message.clone(),
                emoji: "👍".into(),
                active,
            },
        )
    };
    let on_laptop = toggle(&bob, true);
    let off_phone = toggle(&phone, false);

    for _ in 0..2 {
        admin.receive(on_laptop.clone()).unwrap();
        admin.receive(off_phone.clone()).unwrap();
        carol.receive(off_phone.clone()).unwrap();
        carol.receive(on_laptop.clone()).unwrap();
    }

    let is_on = bob.me().as_bytes() > phone.me().as_bytes();
    for member in [&admin, &carol] {
        let shown = reactions_on(member, &general, &message);
        assert_eq!(shown.contains(&"👍".to_owned()), is_on, "{shown:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn each_device_keeps_its_own_reaction_limit_whatever_the_order() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let general = channel_id(&admin, "general");
    let message = admin.send_message(&general, "news", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &phone]).await;
    let cap = crate::ops::MAX_REACTIONS_PER_AUTHOR;
    let faces: Vec<String> = ('\u{1F600}'..='\u{1F63F}').map(String::from).collect();
    // One over the cap on each device, the phone's starting where the
    // laptop's last one would have been.
    let seal_all = |device: &Workspace, from: usize| {
        let mut forger = Forger::new(device);
        faces[from..=from + cap]
            .iter()
            .map(|face| {
                forger.seal(Op::Reaction {
                    message: message.clone(),
                    emoji: face.clone(),
                    active: true,
                })
            })
            .collect::<Vec<_>>()
    };
    let laptops = seal_all(&bob, 0);
    let phones = seal_all(&phone, cap);

    for (laptop, phone) in laptops.iter().zip(&phones) {
        admin.receive(laptop.clone()).unwrap();
        admin.receive(phone.clone()).unwrap();
    }
    for envelope in phones.iter().chain(&laptops) {
        carol.receive(envelope.clone()).unwrap();
    }

    // Which reactions show is the same everywhere; their order follows
    // arrival on each device, as it always has.
    let mut on_admin = reactions_on(&admin, &general, &message);
    let mut on_carol = reactions_on(&carol, &general, &message);
    on_admin.sort();
    on_carol.sort();
    assert_eq!(on_admin, on_carol);
    assert_eq!(on_admin.len(), 2 * cap, "each device kept its own {cap}");
}

#[tokio::test]
async fn a_member_cant_flood_a_message_with_reactions() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let message = admin.send_message(&general, "news", None).unwrap();
    sync_all(&[&admin, &bob]).await;

    let faces: Vec<String> = ('\u{1F600}'..='\u{1F63F}').map(String::from).collect();
    let mut forger = Forger::new(&bob);
    for face in &faces {
        admin
            .receive(forger.seal(Op::Reaction {
                message: message.clone(),
                emoji: face.clone(),
                active: true,
            }))
            .unwrap();
    }
    let shown = reactions_on(&admin, &general, &message);
    assert_eq!(shown, faces[..crate::ops::MAX_REACTIONS_PER_AUTHOR]);

    // Taking one back makes room for another.
    for (emoji, active) in [(&faces[0], false), (&faces[40], true)] {
        admin
            .receive(forger.seal(Op::Reaction {
                message: message.clone(),
                emoji: emoji.clone(),
                active,
            }))
            .unwrap();
    }
    let shown = reactions_on(&admin, &general, &message);
    assert_eq!(shown.len(), crate::ops::MAX_REACTIONS_PER_AUTHOR);
    assert!(shown.contains(&faces[40]) && !shown.contains(&faces[0]));
    // Everyone else can still react.
    admin.react(&message, "👍", true).unwrap();
    assert!(reactions_on(&admin, &general, &message).contains(&"👍".to_owned()));
}

#[tokio::test]
async fn reactions_and_status_emoji_cant_read_as_words() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let message = admin.send_message(&general, "news", None).unwrap();
    sync_all(&[&admin, &bob]).await;

    // Regional-indicator letters spell words when joined or chained, not just flags.
    for label in [
        "✓ approved by admin",
        "(you)",
        "Admin",
        "ok",
        "1",
        "#",
        "🇴\u{200D}🇰",
        "🇴🇰🇦🇾",
        "🇫",
    ] {
        assert!(bob.react(&message, label, true).is_err(), "{label}");
        let status = crate::views::StatusUpdate {
            emoji: label,
            text: "",
            until_ms: None,
            alerts: crate::views::NotifyLevel::All,
        };
        assert!(bob.set_status(status).is_err(), "{label}");
    }
    for emoji in ["👍🏽", "1️⃣", "🇫🇷", "👨‍👩‍👧", "❤️"] {
        bob.react(&message, emoji, true).unwrap();
    }
    sync_all(&[&admin, &bob]).await;
    assert_eq!(reactions_on(&admin, &general, &message).len(), 5);

    let mut forger = Forger::new(&bob);
    admin
        .receive(forger.seal(Op::Reaction {
            message: message.clone(),
            emoji: "✓ approved by admin".into(),
            active: true,
        }))
        .unwrap();
    admin
        .receive(forger.seal(Op::Status {
            emoji: "(you)".into(),
            text: String::new(),
            until_ms: None,
            alerts: crate::ops::StatusAlerts::All,
        }))
        .unwrap();
    assert_eq!(
        reactions_on(&admin, &general, &message).len(),
        5,
        "the label wasn't added"
    );
    let bob_seen = admin
        .members()
        .unwrap()
        .into_iter()
        .find(|member| member.id == bob.my_id())
        .unwrap();
    assert!(bob_seen.status.is_none_or(|status| status.emoji != "(you)"));
}

/// A sync pass can upload a commit it finds missing. If a removal could
/// record its commit while a pass runs, the pass could upload it before the
/// removal uploads the recovery snapshot that covers it; a device lost in
/// between leaves a kit that restore refuses for good. So membership
/// changes wait for a pass in progress.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_waits_for_a_sync_pass_in_progress() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let admin = Arc::new(admin);
    let pass_running = admin.inner.sync_lock.lock().await;
    let removing = tokio::spawn({
        let admin = admin.clone();
        let bob_id = bob.my_id();
        async move { admin.remove_member(&bob_id).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        admin.current_members().unwrap().contains(&bob.me()),
        "the removal went ahead during the pass"
    );

    drop(pass_running);
    removing.await.unwrap().unwrap();

    assert!(!admin.current_members().unwrap().contains(&bob.me()));
}

/// An approval waits for a sync pass in progress, for the same reason.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_waits_for_a_sync_pass_in_progress() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = Arc::new(create_admin(&root.path().join("ada"), &bucket).await);
    let invite = admin
        .create_test_invite("Bob", std::time::Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &root.path().join("bob"), &bucket, "Bob", false);
    wait_for_request(&admin, &token).await;
    let members_before = admin.current_members().unwrap().len();
    let pass_running = admin.inner.sync_lock.lock().await;
    let approving = tokio::spawn({
        let admin = admin.clone();
        async move { admin.approve_invite(&token).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(
        admin.current_members().unwrap().len(),
        members_before,
        "the approval went ahead during the pass"
    );

    drop(pass_running);
    approving.await.unwrap().unwrap();

    assert_eq!(admin.current_members().unwrap().len(), members_before + 1);
    joining.await.unwrap().unwrap();
}

/// Keys found by trying seeds until two safety codes began alike, as someone
/// about to join could, to pass for a member who shares their name.
fn seeded_key(seed: u64) -> iroh::SecretKey {
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&seed.to_le_bytes());
    iroh::SecretKey::from_bytes(&bytes)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_joiner_whose_safety_code_starts_like_a_members_is_refused() {
    let (bob_key, mallory_key) = (seeded_key(3504), seeded_key(21786));
    let shown =
        |key: &iroh::SecretKey| crate::views::shown_safety_code(&crate::views::safety_code(&signer_of(key)));
    assert_eq!(
        shown(&bob_key),
        shown(&mallory_key),
        "the two keys' codes start alike"
    );

    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob_dir = root.path().join("bob");
    data_dir(&bob_dir).use_identity_for_test(&bob_key).await.unwrap();
    let bob = join(&admin, &bob_dir, &bucket, "Grace", false).await;
    assert_eq!(bob.me(), bob_key.public());

    let mallory_dir = root.path().join("mallory");
    data_dir(&mallory_dir)
        .use_identity_for_test(&mallory_key)
        .await
        .unwrap();
    let invite = admin
        .create_test_invite("", std::time::Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let _joining = start_join(invite, &mallory_dir, &bucket, "Grace", false);
    wait_for_request(&admin, &token).await;
    let refused = admin.approve_invite(&token).await.unwrap_err();
    assert!(format!("{refused:#}").contains("safety code"), "{refused:#}");
    assert!(
        !admin
            .members()
            .unwrap()
            .iter()
            .any(|member| member.id == hex::encode(mallory_key.public().as_bytes()))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forged_decline_is_ignored_and_the_join_goes_on() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob_dir = root.path().join("bob");
    let code = data_dir(&bob_dir).safety_code().await.unwrap();
    let invite = admin
        .create_test_invite("", std::time::Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &bob_dir, &bucket, "Bob", false);
    wait_for_request(&admin, &token).await;

    // Anyone with the bucket keys can write the answer slot. Someone who
    // can also forge the admin's Ed25519 signatures signs a decline
    // Ed25519 alone or with an ML-DSA key of their own, or replays an
    // admin signature made for another purpose.
    let declined = crate::membership::invite::declined_bytes(
        &admin.inner.config.workspace_id,
        &token,
        &admin.state().store.requester(&token).unwrap().unwrap(),
    )
    .unwrap();
    let hybrid = |keys: &crate::signing::SigningKeys, purpose| {
        keys.sign(purpose, &declined).unwrap().to_bytes().unwrap()
    };
    let admins_keys = crate::signing::SigningKeys::derive(&admin.inner.identity).unwrap();
    let forged_keys = crate::signing::SigningKeys::forged(&admin.inner.identity, &SecretKey::generate());
    let signatures = [
        vec![7; 64],
        admin.inner.identity.sign(&declined).to_bytes().to_vec(),
        hybrid(&forged_keys, Purpose::InviteDeclined),
        hybrid(&admins_keys, Purpose::InviteAccepted),
    ];
    for signature in signatures {
        let forged = crate::membership::invite::Answer::Rejected { signature };
        bucket
            .put_invite_answer(&token, postcard::to_stdvec(&forged).unwrap())
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        assert!(!joining.is_finished(), "a forged decline doesn't end the join");
    }

    admin.approve_invite(&token).await.unwrap();
    let bob = joining.await.unwrap().unwrap();
    assert_eq!(
        bob.safety_code().unwrap(),
        code,
        "the key the admin approved is still there"
    );
}

/// Only the admin sets the workspace's icon and look: anyone else's op is
/// ignored everywhere, and the app refuses to send one.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_admin_sets_the_workspace_icon_and_look() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    assert!(bob.set_workspace_look(Some("dusk"), None).is_err());
    let icon = [b"\x89PNG\r\n\x1a\n".as_slice(), b"bob"].concat();
    assert!(bob.set_workspace_icon(Some(icon)).await.is_err());

    let mut forger = Forger::new(&bob);
    admin
        .receive(forger.seal(Op::WorkspaceLook {
            theme: Some("dusk".into()),
            accent: None,
        }))
        .unwrap();
    admin
        .receive(forger.seal(Op::WorkspaceIcon { picture: None }))
        .unwrap();

    assert_eq!(
        admin.workspace_look().unwrap(),
        crate::views::WorkspaceLook::default()
    );
    assert_eq!(admin.workspace_icon_id().unwrap(), None);
}

/// Look names are plain lowercase words of at most 24 letters: anything
/// else is refused before sending and skipped when it arrives.
#[tokio::test(flavor = "multi_thread")]
async fn workspace_look_names_are_bounded() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    for bad in ["", "Dusk", "dusk-2", "dusk mode", "<b>", &"a".repeat(25)] {
        assert!(admin.set_workspace_look(Some(bad), None).is_err(), "{bad:?}");
        assert!(admin.set_workspace_look(None, Some(bad)).is_err(), "{bad:?}");
    }
    let longest = "a".repeat(24);
    admin.set_workspace_look(Some(&longest), Some("violet")).unwrap();
    sync_all(&[&admin, &bob]).await;
    assert_eq!(bob.workspace_look().unwrap().theme, Some(longest.clone()));

    let forged = Forger::new(&admin).seal(Op::WorkspaceLook {
        theme: Some("x".repeat(10_000)),
        accent: None,
    });
    bob.receive(forged).unwrap();

    assert_eq!(bob.workspace_look().unwrap().theme, Some(longest));
}

/// The admin's latest look wins in any order and when applied twice, and a
/// tie (only a forged op makes one) ends the same everywhere.
#[tokio::test(flavor = "multi_thread")]
async fn the_workspace_look_merges_the_same_in_any_order() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let mut forger = Forger::new(&admin);
    let look = |theme: &str| Op::WorkspaceLook {
        theme: Some(theme.into()),
        accent: None,
    };
    let older = forger.seal_at(100, look("dawn"));
    let newer = forger.seal_at(200, look("dusk"));
    let tied_one = forger.seal_at(300, look("moss"));
    let tied_other = forger.seal_at(300, look("sand"));

    for envelope in [&older, &newer, &tied_one, &tied_other] {
        bob.receive(envelope.clone()).unwrap();
    }
    for envelope in [&tied_other, &tied_one, &newer, &older, &newer] {
        carol.receive(envelope.clone()).unwrap();
    }
    // Ops that arrived ahead of their turn wait until a pass retries them.
    bob.sync().await;
    carol.sync().await;

    assert_eq!(bob.workspace_look().unwrap(), carol.workspace_look().unwrap());
    assert_eq!(bob.workspace_look().unwrap().theme.as_deref(), Some("sand"));
}

/// An app that predates the workspace look can't read its op: it keeps it
/// as unreadable and goes on with the admin's later ops. Once updated, its
/// views are rebuilt under the new rules, and the look applies.
#[tokio::test(flavor = "multi_thread")]
async fn a_look_kept_as_unreadable_applies_after_updating() {
    use crate::storage::VIEW_RULES_META;
    let (root, bucket, admin, bob) = admin_and_bob().await;
    admin.set_workspace_look(Some("dusk"), None).unwrap();
    let look = admin
        .state()
        .store
        .unpushed(&admin.me())
        .unwrap()
        .last()
        .unwrap()
        .clone();
    // What v0.1.0 does with an op it can't read: kept, never applied; and
    // the view rules it recorded.
    let look_number = admin.state().store.next_hybrid_number(&admin.me()).unwrap() - 1;
    bob.state()
        .store
        .insert_applied(&look, Some(look_number), true)
        .unwrap();
    bob.state().store.set_meta(VIEW_RULES_META, &[1]).unwrap();
    assert_eq!(
        bob.workspace_look().unwrap(),
        crate::views::WorkspaceLook::default()
    );
    bob.shutdown().await.unwrap();
    drop(bob);

    let updated = Workspace::open_with(
        &data_dir(&root.path().join("bob")),
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();

    assert_eq!(updated.workspace_look().unwrap().theme.as_deref(), Some("dusk"));
}

/// A rebuild works out again what counts at each place, as it must when a
/// later version's rules differ: an op kept with a number that isn't the
/// next counts for nothing after it, however it was kept.
#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_works_out_again_which_ops_count() {
    use crate::storage::VIEW_RULES_META;
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let next = admin.state().store.next_hybrid_number(&admin.me()).unwrap();
    let skipping = Forger::new(&admin).numbered(next + 1).seal(Op::ChannelRename {
        id: general.clone(),
        name: "skipping".into(),
    });
    bob.state()
        .store
        .insert_applied(&skipping, Some(next + 1), true)
        .unwrap();
    bob.state().store.set_meta(VIEW_RULES_META, &[1]).unwrap();
    bob.shutdown().await.unwrap();
    drop(bob);

    let updated = Workspace::open_with(
        &data_dir(&root.path().join("bob")),
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();

    let names: Vec<String> = updated
        .channels()
        .unwrap()
        .into_iter()
        .map(|channel| channel.name)
        .collect();
    assert!(names.contains(&"general".to_string()), "{names:?}");
    assert!(
        updated
            .state()
            .store
            .is_dropped(&admin.me(), skipping.seq)
            .unwrap()
    );
}

/// A member removed while on a page goes from it at once, and nothing they
/// send to it afterwards shows.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_member_goes_from_a_page_and_cant_come_back_to_it() {
    use super::page_cursors::{beacon, cursor};
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let page = admin.create_page("Plans", None).unwrap();
    admin.join_page(&page, true).await.unwrap();
    admin.receive_page(&beacon(&bob, &page, true)).unwrap();
    admin.receive_page(&cursor(&bob, &page, 1)).unwrap();

    admin.remove_member(&bob.my_id()).await.unwrap();

    let presence = admin.page_presence(&page).unwrap();
    assert!(presence.viewers.is_empty() && presence.cursors.is_empty());
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert!(admin.receive_page(&beacon(&bob, &page, true)).is_err());
    assert!(admin.receive_page(&cursor(&bob, &page, 2)).is_err());
    assert!(admin.page_presence(&page).unwrap().viewers.is_empty());
}

/// A beacon or cursor signed for another workspace doesn't show here, even
/// from a member: signatures name the workspace, so one can't be replayed.
#[tokio::test(flavor = "multi_thread")]
async fn page_messages_signed_for_another_workspace_are_refused() {
    use crate::{ops::now_ms, pages::cursors::PageBeacon, transport::page_gossip::PageWire};
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let page = admin.create_page("Plans", None).unwrap();
    admin.join_page(&page, true).await.unwrap();
    let elsewhere = PageWire::Beacon(
        PageBeacon::signed(
            &bob.inner.identity,
            "another workspace",
            &page,
            true,
            now_ms().unwrap(),
        )
        .unwrap(),
    );

    assert!(admin.receive_page(&elsewhere).is_err());
    assert!(admin.page_presence(&page).unwrap().viewers.is_empty());
}

/// A mention naming another workspace isn't one here, even of an id that
/// is a member here: it can't notify, alert or count.
#[tokio::test(flavor = "multi_thread")]
async fn a_mention_naming_another_workspace_doesnt_mention_anyone_here() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob]).await;
    if let Some(latest) = admin.messages(&general, None, 1).unwrap().pop() {
        admin.mark_read(&general, &latest.id).unwrap();
    }
    let elsewhere = "fedcba9876543210";
    assert_ne!(admin.workspace_id(), elsewhere);
    let member = crate::links::app_link(elsewhere, "member", &admin.my_id());
    let everyone = crate::links::app_link(elsewhere, "mention", "channel");
    bob.send_message(
        &general,
        &format!("[@Ada]({member}) and [@channel]({everyone})"),
        None,
    )
    .unwrap();
    sync_all(&[&admin, &bob]).await;

    let channel = admin
        .channels()
        .unwrap()
        .into_iter()
        .find(|candidate| candidate.id == general)
        .unwrap();
    assert_eq!(channel.unread_mentions, 0);
    assert!(
        !admin
            .messages(&general, None, 1)
            .unwrap()
            .pop()
            .unwrap()
            .mentions_me
    );
}

/// The desktop editor's form of a mention of `whom`.
fn page_mention_of(whom: &Workspace) -> String {
    format!(
        "[@them]({})",
        crate::links::app_link(&whom.inner.config.workspace_id, "member", &whom.my_id())
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flood_of_page_mentions_alerts_a_few_times_and_keeps_one_inbox_entry() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let page = bob.create_page("Plan", None).unwrap();
    bob.edit_page(&page, crate::pages::Edit::Append(&"filler line\n".repeat(2_000)))
        .unwrap();
    sync_all(&[&admin, &bob]).await;
    let mut changes = admin.subscribe();

    for round in 0..100 {
        let text = format!("{round} {}", page_mention_of(&admin));
        bob.edit_page(&page, crate::pages::Edit::Append(&text)).unwrap();
    }
    // Text that only looks like a mention costs nothing beyond reading the update.
    let lookalike = format!("member/{} shy://member/{}0", admin.my_id(), admin.my_id());
    for _ in 0..200 {
        bob.edit_page(&page, crate::pages::Edit::Append(&lookalike))
            .unwrap();
    }
    sync_all(&[&admin, &bob]).await;

    let mut alerts = 0;
    while let Ok(change) = changes.try_recv() {
        alerts += usize::from(matches!(change, crate::views::Change::PageAlert { .. }));
    }
    assert_eq!(alerts, 3);
    let inbox = admin.inbox().unwrap();
    assert_eq!(inbox.page_mentions.len(), 1);
    assert!(
        inbox.page_mentions[0].preview.starts_with("99 "),
        "{:?}",
        inbox.page_mentions[0].preview
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_member_gets_no_page_mentions_from_after_their_removal() {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let page = bob.create_page("Plan", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    admin.remove_member(&carol.my_id()).await.unwrap();
    sync_all(&[&admin, &bob]).await;
    bob.edit_page(&page, crate::pages::Edit::Append(&page_mention_of(&carol)))
        .unwrap();
    bob.sync().await;
    let mut changes = carol.subscribe();
    let _ = carol.sync().await;

    while let Ok(change) = changes.try_recv() {
        assert!(
            !matches!(change, crate::views::Change::PageAlert { .. }),
            "{change:?}"
        );
    }
    assert!(carol.inbox().unwrap().page_mentions.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_insert_packed_with_mentions_is_read_in_linear_time() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let page = bob.create_page("Plan", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    // No `[` anywhere: a backward search for each mention's label would
    // scan the whole insert again for every one of them.
    let packed = format!("](shy://member/{}", admin.my_id()).repeat(20_000);
    bob.edit_page(&page, crate::pages::Edit::Append(&packed)).unwrap();

    let started = std::time::Instant::now();
    sync_all(&[&admin, &bob]).await;

    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    assert_eq!(admin.inbox().unwrap().page_mentions.len(), 1);
}

mod storage_key_handoff {
    //! Storage settings one member hands another whose bucket key stopped
    //! working (see `sync/key_handoff.rs`).

    use iroh::SecretKey;

    use super::{
        super::{
            key_handoff::Peers,
            key_rotation::{FIRST_KEY, Provider, admin_bob_carol, change_key},
        },
        *,
    };
    use crate::sync::key_handoff::{KeyAnswer, KeyRequest, KeyState};

    fn key_in_use(member: &Workspace) -> String {
        member.storage_settings().unwrap().access_key_id
    }

    /// What Bob hands Carol for `request`, which must be settings.
    fn settings_from(
        bob: &Workspace,
        carol: &Workspace,
        request: &KeyRequest,
    ) -> (Vec<(u64, Vec<u8>)>, Envelope) {
        match bob.key_answer_for(&carol.me(), request).unwrap() {
            KeyAnswer::Settings { commits, settings } => (commits, settings),
            other => panic!("expected settings, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn storage_settings_not_signed_by_the_admin_are_refused() {
        let provider = Provider::new();
        let (_root, admin, bob, carol) = admin_bob_carol(&provider).await;
        let mut bucket = carol.bucket_config().unwrap();
        bucket.access_key_id = "bobs-key".into();
        bucket.secret_access_key = "bobs-secret".into();
        let signed_by_bob = Forger::new(&bob).seal_at(1 << 20, Op::StorageSettings { bucket });
        let mut claiming_the_admin = signed_by_bob.clone();
        claiming_the_admin.author = admin.me();

        for settings in [signed_by_bob, claiming_the_admin] {
            let handed = KeyAnswer::Settings {
                commits: Vec::new(),
                settings,
            };
            assert!(carol.take_key_answer(handed).is_err());
            assert_eq!(key_in_use(&carol), FIRST_KEY);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn storage_settings_past_their_limits_handed_over_change_nothing() {
        use crate::transport::bucket::MAX_ACCESS_KEY_ID_CHARS;
        let provider = Provider::new();
        let (_root, admin, _bob, carol) = admin_bob_carol(&provider).await;
        let handed = |access_key_id: &str| {
            let mut bucket = carol.bucket_config().unwrap();
            bucket.access_key_id = access_key_id.to_owned();
            KeyAnswer::Settings {
                commits: Vec::new(),
                settings: Forger::new(&admin).seal_at(1 << 20, Op::StorageSettings { bucket }),
            }
        };

        let past_limit = "K".repeat(MAX_ACCESS_KEY_ID_CHARS + 1);
        assert!(carol.take_key_answer(handed(&past_limit)).is_err());
        assert_eq!(key_in_use(&carol), FIRST_KEY);

        let at_limit = "K".repeat(MAX_ACCESS_KEY_ID_CHARS);
        assert!(carol.take_key_answer(handed(&at_limit)).unwrap());
        assert_eq!(key_in_use(&carol), at_limit);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn forged_or_missing_commits_handed_over_change_nothing() {
        let provider = Provider::new();
        let (root, admin, bob, carol) = admin_bob_carol(&provider).await;
        let dave = join_connected(
            &admin,
            &root.path().join("dave"),
            &provider.bucket(),
            provider.connector(),
            "Dave",
        )
        .await;
        sync_all(&[&admin, &bob, &carol, &dave]).await;
        let epoch = dave.state().mls.epoch().unwrap();
        let request = dave.key_request().unwrap();

        admin.remove_member(&carol.my_id()).await.unwrap();
        admin.remove_member(&bob.my_id()).await.unwrap();
        change_key(&admin, "second").await;
        let (commits, settings) = settings_from(&admin, &dave, &request);
        assert_eq!(commits.len(), 2);

        let forged = vec![(epoch, b"not a commit".to_vec()), commits[1].clone()];
        let only_the_second = vec![commits[1].clone()];
        for commits in [forged, only_the_second] {
            let handed = KeyAnswer::Settings {
                commits,
                settings: settings.clone(),
            };
            assert!(dave.take_key_answer(handed).is_err());
            assert_eq!(dave.state().mls.epoch().unwrap(), epoch);
            assert_eq!(key_in_use(&dave), FIRST_KEY);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn older_storage_settings_handed_over_change_nothing() {
        let provider = Provider::new();
        let (_root, admin, bob, carol) = admin_bob_carol(&provider).await;
        let first = carol.key_request().unwrap();
        change_key(&admin, "second").await;
        sync_all(&[&admin, &bob]).await;
        let older = settings_from(&bob, &carol, &first);
        change_key(&admin, "third").await;
        sync_all(&[&admin, &bob, &carol]).await;
        assert_eq!(key_in_use(&carol), "third");

        let handed = KeyAnswer::Settings {
            commits: older.0,
            settings: older.1,
        };
        assert!(!carol.take_key_answer(handed).unwrap());
        assert_eq!(key_in_use(&carol), "third");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_another_current_member_is_answered() {
        let provider = Provider::new();
        let (_root, admin, bob, carol) = admin_bob_carol(&provider).await;
        let request = KeyRequest {
            epoch: 0,
            settings_lamport: 0,
        };
        change_key(&admin, "second").await;
        sync_all(&[&admin, &bob]).await;

        let stranger = SecretKey::generate().public();
        assert!(bob.key_answer_for(&stranger, &request).is_err());
        assert!(bob.key_answer_for(&bob.me(), &request).is_err());
        assert!(bob.key_answer_for(&carol.me(), &request).is_ok());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_member_asking_again_and_again_is_answered_once_a_minute() {
        let provider = Provider::new();
        let (_root, admin, bob, carol) = admin_bob_carol(&provider).await;
        let request = carol.key_request().unwrap();

        assert!(bob.rationed_key_answer(&carol.me(), &request).unwrap().is_some());
        assert!(bob.rationed_key_answer(&carol.me(), &request).unwrap().is_none());
        assert!(
            bob.rationed_key_answer(&admin.me(), &request).unwrap().is_some(),
            "others are still answered"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_members_other_device_shares_their_ration() {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
        let request = bob.key_request().unwrap();

        assert!(admin.rationed_key_answer(&bob.me(), &request).unwrap().is_some());
        assert!(
            admin
                .rationed_key_answer(&phone.me(), &request)
                .unwrap()
                .is_none(),
            "a new device doesn't bring a new ration"
        );
    }

    #[test]
    fn a_member_asking_for_old_commits_again_and_again_is_handed_a_days_worth_at_most() {
        use crate::sync::{
            key_handoff::MAX_PAGE_COMMIT_BYTES,
            key_rations::{ANSWER_EVERY, KeyRations, MAX_COMMIT_BYTES_A_DAY},
        };
        let [carol, dave] = [(); 2].map(|()| SecretKey::generate().public());
        let page_from = |epoch: u64| KeyAnswer::Commits(vec![(epoch, vec![7; MAX_PAGE_COMMIT_BYTES])]);
        let mut rations = KeyRations::default();
        let start = tokio::time::Instant::now();
        let pages_a_day = (MAX_COMMIT_BYTES_A_DAY / MAX_PAGE_COMMIT_BYTES) as u64;

        for epoch in 0..pages_a_day {
            assert!(rations.may_answer(carol, epoch, start), "page {epoch} follows on");
            assert!(rations.may_hand_over(carol, &page_from(epoch)));
        }
        assert!(
            !rations.may_answer(carol, pages_a_day, start),
            "a day's commits were handed over"
        );
        assert!(!rations.may_answer(carol, 0, start + ANSWER_EVERY * 60));
        assert!(rations.may_answer(dave, 0, start), "others keep their own ration");
        assert!(rations.may_hand_over(dave, &page_from(0)));
        assert!(
            !rations.may_answer(dave, 0, start),
            "asking again from the start isn't the next page"
        );
        let late_that_day = start + Duration::from_secs(23 * 60 * 60);
        let rest_of_the_day = vec![(0, vec![7; MAX_COMMIT_BYTES_A_DAY - MAX_PAGE_COMMIT_BYTES])];
        assert!(rations.may_answer(dave, 0, late_that_day));
        assert!(rations.may_hand_over(dave, &KeyAnswer::Commits(rest_of_the_day)));
        assert!(!rations.may_answer(dave, 0, late_that_day + ANSWER_EVERY));

        let next_day = start + Duration::from_secs(24 * 60 * 60);
        assert!(rations.may_answer(carol, 0, next_day));
        assert!(rations.may_hand_over(carol, &page_from(0)));
        assert!(
            rations.may_answer(dave, 0, next_day + ANSWER_EVERY),
            "a day after the first answer, a new day's ration starts"
        );
    }

    #[test]
    fn a_page_that_would_pass_the_days_ration_is_not_handed_over() {
        use crate::sync::key_rations::{KeyRations, MAX_COMMIT_BYTES_A_DAY};
        let carol = SecretKey::generate().public();
        let mut rations = KeyRations::default();
        let now = tokio::time::Instant::now();
        let too_much = KeyAnswer::Commits(vec![(0, vec![7; MAX_COMMIT_BYTES_A_DAY + 1])]);

        assert!(rations.may_answer(carol, 0, now));
        assert!(!rations.may_hand_over(carol, &too_much));
        assert!(
            !rations.may_answer(carol, 1, now),
            "a page refused isn't followed on"
        );
    }

    /// A member can refuse to know a device whose key stopped working, but
    /// only the admin's refusal counts: a hostile member refusing falsely,
    /// with everyone else out of reach, can't make the device think it was
    /// removed and stop asking.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_member_refusing_falsely_cant_make_a_device_look_removed() {
        let provider = Provider::new();
        let (_root, admin, bob, carol) = admin_bob_carol(&provider).await;
        change_key(&admin, "second").await;
        provider.delete_key(FIRST_KEY);

        let only_bob_refusing = Peers::new(&carol, &[]).refusing_falsely(&bob);
        for _ in 0..3 {
            assert_eq!(
                carol.recover_storage_key(&only_bob_refusing).await.unwrap(),
                KeyState::Refused
            );
        }
        assert!(!carol.status().likely_removed);

        carol
            .receive_heartbeat(&admin.heartbeat(PresenceState::Online).unwrap())
            .unwrap();
        let admin_back = Peers::new(&carol, &[&admin]).refusing_falsely(&bob);
        assert_eq!(
            carol.recover_storage_key(&admin_back).await.unwrap(),
            KeyState::Recovered
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn handed_over_settings_carry_no_readable_credentials() {
        let provider = Provider::new();
        let (_root, admin, bob, carol) = admin_bob_carol(&provider).await;
        let request = carol.key_request().unwrap();
        change_key(&admin, "second").await;
        sync_all(&[&admin, &bob]).await;
        let (commits, settings) = settings_from(&bob, &carol, &request);
        let answer = KeyAnswer::Settings { commits, settings };

        let on_the_wire = postcard::to_stdvec(&answer).unwrap();
        let secret = b"second-secret";
        assert!(!on_the_wire.windows(secret.len()).any(|window| window == secret));
        let printed = format!("{answer:?}");
        assert!(!printed.contains("second"), "{printed}");
        assert!(printed.len() < 80, "only counts are printed: {printed}");
    }
}

mod sealed_join_requests {
    //! Join requests wait in the bucket sealed to the admin (see
    //! `membership/request_seal.rs`).

    use std::time::Duration;

    use super::*;
    use crate::{
        membership::{
            invite::Invite,
            request_seal::{RequestSlot, open_request},
        },
        views::{self, InviteState},
    };

    fn invite_view(admin: &Workspace, token: &str) -> views::Invite {
        admin
            .invites()
            .unwrap()
            .into_iter()
            .find(|invite| invite.token == token)
            .unwrap()
    }

    fn new_invite(admin: &Workspace) -> Invite {
        admin.create_test_invite("", Duration::from_secs(600)).unwrap()
    }

    /// Starts Bob joining with `invite` and returns his request as it sits
    /// in the bucket.
    async fn posted_request(invite: Invite, root: &std::path::Path, bucket: &Bucket) -> Vec<u8> {
        let token = invite.token.clone();
        let _joining = start_join(invite, &root.join("bob"), bucket, "Bob Secretname", false);
        for _ in 0..200 {
            if let Some(bytes) = bucket.invite_request(&token).await.unwrap() {
                return bytes.to_vec();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the request never reached the bucket");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_join_request_in_the_bucket_doesnt_show_the_joiners_name() {
        let root = tempfile::tempdir().unwrap();
        let bucket = memory_bucket();
        let admin = create_admin(&root.path().join("ada"), &bucket).await;
        let invite = new_invite(&admin);
        let token = invite.token.clone();

        let in_the_bucket = posted_request(invite, root.path(), &bucket).await;

        let name = b"Secretname";
        assert!(!in_the_bucket.windows(name.len()).any(|window| window == name));
        wait_for_request(&admin, &token).await;
        assert_eq!(
            invite_view(&admin, &token).requester_name.as_deref(),
            Some("Bob Secretname")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_join_request_moved_to_another_invite_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let bucket = memory_bucket();
        let admin = create_admin(&root.path().join("ada"), &bucket).await;
        let first = new_invite(&admin);
        let second = new_invite(&admin).token;
        let first_token = first.token.clone();
        let sealed = posted_request(first, root.path(), &bucket).await;

        bucket.put_invite_request(&second, sealed).await.unwrap();
        admin.sync().await;

        assert_eq!(invite_view(&admin, &second).state, InviteState::Open);
        assert_eq!(invite_view(&admin, &first_token).state, InviteState::Requested);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_join_request_in_the_clear_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let bucket = memory_bucket();
        let admin = create_admin(&root.path().join("ada"), &bucket).await;
        let first = new_invite(&admin);
        let second = new_invite(&admin).token;
        let slot = RequestSlot {
            workspace_id: &first.workspace_id,
            token: &first.token.clone(),
            admin: &first.admin.clone(),
        };
        let sealed = posted_request(first.clone(), root.path(), &bucket).await;
        let request = open_request(&admin.inner.identity, slot, &sealed).unwrap();

        let in_the_clear = postcard::to_stdvec(&request).unwrap();
        bucket.put_invite_request(&second, in_the_clear).await.unwrap();
        admin.sync().await;

        assert_eq!(invite_view(&admin, &second).state, InviteState::Open);
    }

    /// Deleting what doesn't open could delete a genuine request posted
    /// meanwhile; the joiner's upload replaces it instead.
    #[tokio::test(flavor = "multi_thread")]
    async fn junk_in_a_request_slot_is_left_for_the_joiner_to_replace() {
        let root = tempfile::tempdir().unwrap();
        let bucket = memory_bucket();
        let admin = create_admin(&root.path().join("ada"), &bucket).await;
        let invite = new_invite(&admin);
        let token = invite.token.clone();
        bucket.put_invite_request(&token, b"junk".to_vec()).await.unwrap();

        admin.sync().await;

        assert_eq!(
            bucket.invite_request(&token).await.unwrap().as_deref(),
            Some(b"junk".as_slice())
        );
        assert_eq!(invite_view(&admin, &token).state, InviteState::Open);
        assert_eq!(admin.status().error, None);
        posted_request(invite, root.path(), &bucket).await;
        wait_for_request(&admin, &token).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_oversized_join_request_isnt_read() {
        let root = tempfile::tempdir().unwrap();
        let bucket = memory_bucket();
        let admin = create_admin(&root.path().join("ada"), &bucket).await;
        let token = new_invite(&admin).token;
        bucket
            .put_invite_request(&token, vec![0; 1024 * 1024])
            .await
            .unwrap();

        admin.sync().await;

        assert_eq!(invite_view(&admin, &token).state, InviteState::Open);
        assert_eq!(admin.status().error, None);
    }
}

mod huddle_audience {
    //! Who hears a huddle's audio follows removals at once.

    use std::time::Duration;

    use crate::{
        tests::{
            huddles::{carry, three_members},
            support::sync_all,
        },
        workspace::Via,
    };

    /// An audience worked out before a removal mustn't be published after the
    /// one worked out since, or the removed member is heard until the next tick.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_removal_during_an_audience_refresh_takes_effect_at_once() {
        let (_root, [ada, bob, carol]) = three_members().await;
        let plans = ada
            .workspace
            .create_private_channel("plans", &[bob.workspace.my_id()])
            .unwrap();
        sync_all(&[&ada.workspace, &bob.workspace, &carol.workspace]).await;
        ada.workspace.join_huddle(&plans, false).unwrap();
        bob.workspace.join_huddle(&plans, false).unwrap();
        carry(&bob.workspace, &[&ada.workspace], Via::Direct(bob.workspace.me()));
        tokio::time::timeout(Duration::from_secs(10), async {
            while ada.media.peers().len() != 1 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("Ada never heard Bob");

        let (paused, is_paused) = std::sync::mpsc::channel();
        let (resume, resumed) = std::sync::mpsc::channel();
        *ada.workspace.inner.audience_pause.lock().unwrap() = Some((paused, resumed));
        let stale = std::thread::spawn({
            let ada = ada.workspace.clone();
            move || ada.follow_membership()
        });
        is_paused.recv().unwrap();
        ada.workspace
            .remove_from_private_channel(&plans, &bob.workspace.my_id())
            .unwrap();
        // Time for the session to refresh on the removal, if nothing holds it back.
        tokio::time::sleep(Duration::from_millis(300)).await;
        resume.send(()).unwrap();
        stale.join().unwrap().unwrap();

        tokio::time::timeout(Duration::from_secs(2), async {
            while !ada.media.peers().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the removed member was still offered audio");
    }
}

mod huddle_declines {
    //! Only the person's own devices can stop their ring, and only for the
    //! call they declined.

    use crate::{
        huddle::decline::Decline,
        tests::huddles::{TwoDevices, ada_and_bobs_dm, bob_on_two_devices, carry},
        workspace::Via,
    };

    /// Someone else, the caller included, can't silence a person's other
    /// devices: not with a decline of their own, not by passing on the
    /// person's, and not by relabelling theirs as the person's device.
    #[tokio::test(flavor = "multi_thread")]
    async fn nobody_else_can_silence_a_persons_ring() {
        let devices = bob_on_two_devices().await;
        let TwoDevices {
            ada,
            bob,
            bob_media,
            phone,
            ..
        } = &devices;
        let dm = ada_and_bobs_dm(&devices).await;
        ada.join_huddle(&dm, false).unwrap();
        carry(ada, &[bob, phone], Via::Direct(ada.me()));
        phone.decline_huddle().unwrap();
        let (_, genuine) = phone.take_sent_declines().remove(0);
        let workspace_id = ada.workspace_id();

        let adas_own = Decline::sign(&ada.inner.identity, workspace_id, genuine.body.call.clone()).unwrap();
        let error = bob.receive_decline(&adas_own, ada.me()).unwrap_err();
        assert!(error.to_string().contains("isn't this person's"), "{error:#}");
        let error = bob.receive_decline(&genuine, ada.me()).unwrap_err();
        assert!(error.to_string().contains("another device"), "{error:#}");
        let mut relabelled = adas_own;
        relabelled.body.device = phone.me();
        let error = bob.receive_decline(&relabelled, phone.me()).unwrap_err();
        assert!(error.to_string().contains("signature"), "{error:#}");
        assert_eq!(bob_media.rings_playing(), 1, "Bob's laptop still rings");

        bob.receive_decline(&genuine, phone.me()).unwrap();
        assert_eq!(bob_media.rings_playing(), 0, "his phone's own decline stops it");
    }

    /// A decline names the call it declined, so one kept from an earlier
    /// call can't silence the caller's next one.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_old_decline_cant_silence_a_later_call() {
        let devices = bob_on_two_devices().await;
        let TwoDevices {
            ada,
            bob,
            bob_media,
            phone,
            ..
        } = &devices;
        let dm = ada_and_bobs_dm(&devices).await;
        ada.join_huddle(&dm, false).unwrap();
        carry(ada, &[bob, phone], Via::Direct(ada.me()));
        phone.decline_huddle().unwrap();
        let (_, earlier) = phone.take_sent_declines().remove(0);
        bob.receive_decline(&earlier, phone.me()).unwrap();
        ada.leave_huddle().unwrap();
        carry(ada, &[bob, phone], Via::Direct(ada.me()));

        ada.join_huddle(&dm, false).unwrap();
        carry(ada, &[bob, phone], Via::Direct(ada.me()));
        assert_eq!(bob_media.rings_playing(), 1, "the call back rings");
        bob.receive_decline(&earlier, phone.me()).unwrap();

        assert_eq!(
            bob_media.rings_playing(),
            1,
            "the earlier decline changes nothing"
        );
    }

    /// A device taken from the person stops counting as theirs: its decline
    /// can't silence their ring, and their declines no longer go to it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_removed_device_neither_silences_nor_hears_a_decline() {
        let devices = bob_on_two_devices().await;
        let TwoDevices {
            ada,
            bob,
            bob_media,
            phone,
            ..
        } = &devices;
        let dm = ada_and_bobs_dm(&devices).await;
        ada.join_huddle(&dm, false).unwrap();
        carry(ada, &[bob, phone], Via::Direct(ada.me()));
        phone.decline_huddle().unwrap();
        let (_, from_the_phone) = phone.take_sent_declines().remove(0);

        ada.remove_devices(&[phone.my_device_id()]).await.unwrap();
        bob.sync().await;

        let error = bob.receive_decline(&from_the_phone, phone.me()).unwrap_err();
        assert!(error.to_string().contains("isn't this person's"), "{error:#}");
        assert_eq!(bob_media.rings_playing(), 1, "Bob's laptop still rings");
        bob.decline_huddle().unwrap();
        assert!(
            bob.take_sent_declines().is_empty(),
            "nothing goes to the removed phone"
        );
    }
}

/// A store that says an object is small doesn't get to send more than the
/// limit: the cap holds while the body is read.
#[tokio::test(flavor = "multi_thread")]
async fn an_object_larger_than_its_stated_size_is_cut_off_while_reading() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket, admin, _bob, _carol) = on_a_flaky_store(root.path()).await;
    let token = admin
        .create_test_invite("", std::time::Duration::from_secs(600))
        .unwrap()
        .token;
    bucket
        .put_invite_request(&token, vec![0; 1024 * 1024])
        .await
        .unwrap();
    store
        .understates_sizes
        .store(true, std::sync::atomic::Ordering::SeqCst);

    assert_eq!(bucket.invite_request(&token).await.unwrap(), None);
    bucket
        .put_invite_request(&token, b"small".to_vec())
        .await
        .unwrap();
    assert_eq!(
        bucket.invite_request(&token).await.unwrap().as_deref(),
        Some(b"small".as_slice()),
        "what fits still reads"
    );
}

/// Mentions of you are kept one per page and author, and an update may
/// name any page; one member mentioning you in page after page keeps only
/// their newest, and can't push anyone else's out.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_mentioning_you_in_many_pages_cant_fill_the_inbox() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let carols_page = carol.create_page("Notes", None).unwrap();
    carol
        .edit_page(&carols_page, crate::pages::Edit::Append(&page_mention_of(&admin)))
        .unwrap();
    sync_all(&[&admin, &carol]).await;

    for round in 0..60 {
        let page = bob.create_page(&format!("Spam {round}"), None).unwrap();
        bob.edit_page(&page, crate::pages::Edit::Append(&page_mention_of(&admin)))
            .unwrap();
    }
    sync_all(&[&admin, &bob]).await;

    let mentions = admin.inbox().unwrap().page_mentions;
    let from = |member: &Workspace| {
        mentions
            .iter()
            .filter(|mention| mention.author == member.my_id())
            .count()
    };
    assert_eq!(from(&bob), 50, "only Bob's newest");
    assert_eq!(from(&carol), 1, "Carol's stays");
}

/// Admin, Bob, Carol and Dave, in sync.
async fn four_members() -> (
    tempfile::TempDir,
    Bucket,
    Workspace,
    Workspace,
    Workspace,
    Workspace,
) {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    (root, bucket, admin, bob, carol, dave)
}

#[tokio::test(flavor = "multi_thread")]
async fn two_wrappers_around_one_commit_cannot_split_members() {
    let (_root, bucket, admin, bob, carol, dave) = four_members().await;
    let freeze = frozen_at_last_seq(&admin, &carol.me());
    let from_epoch = epoch_of(&admin);
    let binding = lists_binding(&admin, from_epoch, &[freeze]);
    let (_, removal) = stage_removal_unchecked(&admin, &carol.me(), &binding, &[freeze]);
    let hiding_the_freeze = wrap_as_admin(&admin, from_epoch, removal.clone(), Vec::new());
    let genuine = wrap_as_admin(&admin, from_epoch, removal, vec![freeze]);

    // Bob meets the wrapper that hides the freeze: it is junk to him.
    bucket.put_commit(from_epoch, hiding_the_freeze).await.unwrap();
    bob.sync().await;
    assert_eq!(epoch_of(&bob), from_epoch);
    assert!(bob.status().error.unwrap().contains("invalid commit"));

    // The genuine one replaces it. Dave meets only it; Bob meets it second
    // and still follows, as the junk one used nothing up.
    bucket.put_commit(from_epoch, genuine).await.unwrap();
    dave.sync().await;
    bob.sync().await;
    for member in [&bob, &dave] {
        assert_eq!(epoch_of(member), from_epoch + 1);
        assert_eq!(
            member.state().store.frozen_last_seq(&carol.me()).unwrap(),
            Some(freeze.last_seq)
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrapper_with_a_changed_frozen_list_is_ignored() {
    let (_root, bucket, admin, bob, carol, dave) = four_members().await;
    let freeze = frozen_at_last_seq(&admin, &carol.me());
    let from_epoch = epoch_of(&admin);
    let binding = lists_binding(&admin, from_epoch, &[freeze]);
    let (_, removal) = stage_removal_unchecked(&admin, &carol.me(), &binding, &[freeze]);
    // Also freezing Bob, who stays, would void everything he writes next.
    let freezing_bob_too = vec![
        freeze,
        FrozenAuthor {
            member: bob.me(),
            last_seq: 0,
            hybrid_count: 0,
        },
    ];
    bucket
        .put_commit(
            from_epoch,
            wrap_as_admin(&admin, from_epoch, removal, freezing_bob_too),
        )
        .await
        .unwrap();

    bob.sync().await;
    dave.sync().await;

    for member in [&bob, &dave] {
        assert_eq!(epoch_of(member), from_epoch);
        assert!(member.status().error.unwrap().contains("invalid commit"));
        assert_eq!(member.state().store.frozen_last_seq(&bob.me()).unwrap(), None);
    }
}

/// Admin and Bob, with Carol joined; Bob hasn't followed Carol's removal.
async fn carol_removed_while_bob_is_away() -> (tempfile::TempDir, Bucket, Workspace, Workspace, Workspace, u64)
{
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let from_epoch = epoch_of(&admin);
    admin.remove_member(&carol.my_id()).await.unwrap();
    (root, bucket, admin, bob, carol, from_epoch)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_between_saving_and_merging_is_followed_again() {
    let (_root, bucket, admin, bob, _carol, from_epoch) = carol_removed_while_bob_is_away().await;
    let signed = bucket.commit(from_epoch).await.unwrap().unwrap();
    bob.state().save_commit(from_epoch, &signed).unwrap();

    // What opening does after a crash before MLS saw the commit.
    bob.state().record_epoch(&bob.inner.config).unwrap();
    assert!(!bob.state().has_unsettled_epoch().unwrap());
    bob.sync().await;

    assert_eq!(bob.status().error, None);
    assert_eq!(epoch_of(&bob), epoch_of(&admin));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_after_merging_finishes_the_freeze_at_start() {
    let (_root, bucket, admin, bob, carol, from_epoch) = carol_removed_while_bob_is_away().await;
    let signed = bucket.commit(from_epoch).await.unwrap().unwrap();
    let removal = commit::verify(&signed, from_epoch, &signer_of(&admin.inner.identity)).unwrap();
    {
        let mut state = bob.state();
        let map_key = state
            .map_key(
                removal.rules,
                &bob.inner.config.workspace_id,
                from_epoch,
                &removal.frozen,
            )
            .unwrap();
        state.mls.store_map_key(&map_key).unwrap();
        state.save_commit(from_epoch, &signed).unwrap();
        state
            .mls
            .process_commit(&removal.commit, &admin.me(), |_| Ok(()))
            .unwrap();
    }
    // Stopped before settling: nothing is written meanwhile.
    let general = channel_id(&bob, "general");
    let refused = bob.send_message(&general, "too early", None).unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("still finishing a membership change"),
        "{refused:#}"
    );
    assert_eq!(bob.state().store.frozen_last_seq(&carol.me()).unwrap(), None);

    bob.state().record_epoch(&bob.inner.config).unwrap();

    assert_eq!(
        bob.state().store.frozen_last_seq(&carol.me()).unwrap(),
        Some(removal.frozen[0].last_seq)
    );
    assert!(bob.state().store.epoch_key(from_epoch + 1).unwrap().is_some());
    bob.send_message(&general, "settled", None).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_crash_after_merging_finishes_the_freeze_at_start() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let freeze = frozen_at_last_seq(&admin, &carol.me());
    {
        let mut state = admin.state();
        let from_epoch = state.mls.epoch().unwrap();
        let key = state.mls.epoch_key().unwrap();
        let binding = commit::lists_hash(&key, from_epoch, &[freeze], &[]).unwrap();
        let map_key = state
            .map_key(
                DEVICE_RULES,
                &admin.inner.config.workspace_id,
                from_epoch,
                &[freeze],
            )
            .unwrap();
        let removal = state
            .mls
            .remove_members(&[carol.me()], &binding, &map_key)
            .unwrap();
        let signed = commit::sign(
            &signing_keys(&admin),
            &key,
            from_epoch,
            removal,
            vec![freeze],
            &[],
        )
        .unwrap();
        state.save_commit(from_epoch, &signed).unwrap();
        state.mls.merge_pending_commit().unwrap();
    }
    assert_eq!(admin.state().store.frozen_last_seq(&carol.me()).unwrap(), None);

    admin.state().record_epoch(&admin.inner.config).unwrap();

    assert_eq!(
        admin.state().store.frozen_last_seq(&carol.me()).unwrap(),
        Some(freeze.last_seq)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_freeze_is_finished_before_the_next_commit_or_write() {
    let (root, bucket, admin, bob, carol, from_epoch) = carol_removed_while_bob_is_away().await;
    bob.state().store.execute_for_test(
        "CREATE TRIGGER failing BEFORE INSERT ON frozen_authors BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
    );
    bob.sync().await;
    assert_eq!(epoch_of(&bob), from_epoch + 1, "MLS moved on");
    assert!(bob.status().error.unwrap().contains("the disk is full"));
    let general = channel_id(&bob, "general");
    let refused = bob.send_message(&general, "not yet", None).unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("still finishing a membership change"),
        "{refused:#}"
    );

    // Another commit waits too.
    let _dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    bob.sync().await;
    assert_eq!(epoch_of(&bob), from_epoch + 1);

    bob.state().store.execute_for_test("DROP TRIGGER failing");
    bob.sync().await;

    assert_eq!(bob.status().error, None);
    assert_eq!(epoch_of(&bob), epoch_of(&admin));
    assert!(bob.state().store.frozen_last_seq(&carol.me()).unwrap().is_some());
    bob.send_message(&general, "now", None).unwrap();
}

/// A settle that fails after the admin's own commit merged (a full disk) is
/// finished before the next change, as before following a commit: the admin
/// keeps adding and removing people without a restart.
#[tokio::test(flavor = "multi_thread")]
async fn an_admin_whose_settle_failed_commits_again_without_a_restart() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    fail_epoch_key_writes(&admin);
    let refused = admin.remove_member(&carol.my_id()).await.unwrap_err();
    assert!(format!("{refused:#}").contains("the disk is full"), "{refused:#}");

    allow_epoch_key_writes(&admin);
    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    admin.sync().await;
    bob.sync().await;

    assert_eq!(bob.status().error, None);
    assert_eq!(epoch_of(&bob), epoch_of(&admin));
    let active: Vec<String> = bob
        .members()
        .unwrap()
        .into_iter()
        .filter(|member| member.active)
        .map(|member| member.id)
        .collect();
    assert!(active.contains(&dave.my_id()), "Dave joined");
    assert!(!active.contains(&carol.my_id()), "Carol's removal went out");
}

/// A commit staged but never saved (a full disk) never reaches the bucket,
/// and the admin's next change replaces it, without a restart.
#[tokio::test(flavor = "multi_thread")]
async fn an_admin_whose_commit_wasnt_saved_commits_again_without_a_restart() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let from_epoch = epoch_of(&admin);
    admin.state().store.execute_for_test(
        "CREATE TRIGGER failing BEFORE INSERT ON commits BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
    );
    let refused = admin.remove_member(&carol.my_id()).await.unwrap_err();
    assert!(format!("{refused:#}").contains("the disk is full"), "{refused:#}");
    admin.state().store.execute_for_test("DROP TRIGGER failing");

    let (_phone, phone) = begin_link(&bob, &root.path().join("phone")).await;
    admin
        .add_device(&phone.key_package, &phone.binding, &vouch(&bob, &phone))
        .await
        .unwrap();
    admin.remove_member(&carol.my_id()).await.unwrap();
    bob.sync().await;

    assert_eq!(epoch_of(&admin), from_epoch + 2);
    assert_eq!(epoch_of(&bob), epoch_of(&admin));
    assert!(!bob.state().mls.is_member(&carol.me()).unwrap());
}

/// The next change decides from the settled device map: a phone whose link
/// left its epoch half settled counts as its person's, so removing the
/// person removes the phone too.
#[tokio::test(flavor = "multi_thread")]
async fn removing_a_person_after_a_half_settled_link_removes_the_linked_device() {
    let (root, _bucket, admin, bob) = admin_and_bob().await;
    let (_phone, phone) = begin_link(&bob, &root.path().join("phone")).await;
    fail_epoch_key_writes(&admin);
    let refused = admin
        .add_device(&phone.key_package, &phone.binding, &vouch(&bob, &phone))
        .await
        .err()
        .unwrap();
    assert!(format!("{refused:#}").contains("the disk is full"), "{refused:#}");
    allow_epoch_key_writes(&admin);

    admin.remove_member(&bob.my_id()).await.unwrap();

    assert!(!admin.state().mls.is_member(&bob.me()).unwrap());
    assert!(
        !admin.state().mls.is_member(&phone.device).unwrap(),
        "the phone went too"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_after_a_half_settled_one_goes_through_without_a_restart() {
    let (root, _bucket, admin, bob) = admin_and_bob().await;
    let (_phone, phone) = begin_link(&bob, &root.path().join("phone")).await;
    fail_epoch_key_writes(&admin);
    assert!(
        admin
            .add_device(&phone.key_package, &phone.binding, &vouch(&bob, &phone))
            .await
            .is_err()
    );
    allow_epoch_key_writes(&admin);

    let (_tablet, tablet) = begin_link(&bob, &root.path().join("tablet")).await;
    admin
        .add_device(&tablet.key_package, &tablet.binding, &vouch(&bob, &tablet))
        .await
        .unwrap();

    admin.sync().await;
    bob.sync().await;

    assert_eq!(bob.status().error, None);
    assert_eq!(epoch_of(&bob), epoch_of(&admin));
    for member in [&admin, &bob] {
        let store = &member.state().store;
        assert_eq!(store.person_of(&phone.device).unwrap(), bob.me());
        assert_eq!(store.person_of(&tablet.device).unwrap(), bob.me());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_device_after_its_half_settled_link_goes_through() {
    let (root, _bucket, admin, bob) = admin_and_bob().await;
    let (_phone, phone) = begin_link(&bob, &root.path().join("phone")).await;
    fail_epoch_key_writes(&admin);
    assert!(
        admin
            .add_device(&phone.key_package, &phone.binding, &vouch(&bob, &phone))
            .await
            .is_err()
    );
    allow_epoch_key_writes(&admin);

    admin
        .remove_devices(&[crate::views::member_id(&phone.device)])
        .await
        .unwrap();

    assert!(!admin.state().mls.is_member(&phone.device).unwrap());
    assert!(admin.state().mls.is_member(&bob.me()).unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invite_approved_after_a_half_settled_commit_goes_through() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let invite = admin
        .create_test_invite("Dave", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &root.path().join("dave"), &bucket, "Dave", false);
    wait_for_request(&admin, &token).await;
    fail_epoch_key_writes(&admin);
    assert!(admin.remove_member(&carol.my_id()).await.is_err());
    allow_epoch_key_writes(&admin);

    admin.approve_invite(&token).await.unwrap();

    let dave = joining.await.unwrap().unwrap();
    assert_eq!(epoch_of(&dave), epoch_of(&admin));
    assert!(!admin.state().mls.is_member(&carol.me()).unwrap());
}

/// A member's sync pass finishes a half-settled epoch too, so its writes
/// don't wait for the admin's next commit.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_writes_again_after_a_half_settled_commit_once_a_pass_runs() {
    let (_root, _bucket, _admin, bob, _carol, from_epoch) = carol_removed_while_bob_is_away().await;
    bob.state().store.execute_for_test(
        "CREATE TRIGGER failing BEFORE INSERT ON frozen_authors BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
    );
    bob.sync().await;
    assert_eq!(epoch_of(&bob), from_epoch + 1, "MLS moved on");
    bob.state().store.execute_for_test("DROP TRIGGER failing");

    bob.sync().await;

    bob.send_message(&channel_id(&bob, "general"), "back", None)
        .unwrap();
    assert_eq!(bob.status().error, None);
}

/// The admin's sync pass finishes a half-settled epoch, so the admin's
/// writes don't wait for its next membership change or a restart.
#[tokio::test(flavor = "multi_thread")]
async fn the_admin_writes_again_after_a_half_settled_commit_once_a_pass_runs() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    fail_epoch_key_writes(&admin);
    assert!(admin.remove_member(&carol.my_id()).await.is_err());
    allow_epoch_key_writes(&admin);

    admin.sync().await;

    let general = channel_id(&admin, "general");
    admin.send_message(&general, "back to work", None).unwrap();
    assert_eq!(admin.status().error, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_removed_by_a_commit_still_undoes_what_the_commit_froze() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let general = channel_id(&carol, "general");
    // Written but never uploaded: the admin's freeze ends Carol's log before it.
    carol.send_message(&general, "unsent", None).unwrap();
    let last_uploaded = admin.state().store.last_seq(&carol.me()).unwrap();
    admin.remove_member(&carol.my_id()).await.unwrap();

    carol.sync().await;

    assert!(carol.status().removed);
    assert_eq!(
        carol.state().store.frozen_last_seq(&carol.me()).unwrap(),
        Some(last_uploaded)
    );
    assert!(!texts_in(&carol, &general).contains(&"unsent".to_string()));
    drop(bucket);
    drop(root);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_view_rebuild_is_retried_and_holds_nothing_else_up() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let general = channel_id(&admin, "general");
    // Only a device that knows a channel writes into it.
    carol.sync().await;
    carol.send_message(&general, "kept", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    // Carol's last op reaches Bob live but not the bucket, so the admin
    // freezes her log just before it.
    carol
        .send_message(&general, "sent just before the removal", None)
        .unwrap();
    let live = carol.state().store.unpushed(&carol.me()).unwrap().pop().unwrap();
    bob.receive(live).unwrap();
    let from_epoch = epoch_of(&admin);
    admin.remove_member(&carol.my_id()).await.unwrap();
    bob.state().store.execute_for_test(
        "CREATE TRIGGER failing BEFORE DELETE ON messages BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
    );

    bob.sync().await;

    assert_eq!(epoch_of(&bob), from_epoch + 1);
    assert!(bob.status().error.unwrap().contains("the disk is full"));
    bob.send_message(&general, "still writing", None).unwrap();
    let _dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    bob.sync().await;
    assert_eq!(epoch_of(&bob), epoch_of(&admin), "later commits are followed");

    bob.state().store.execute_for_test("DROP TRIGGER failing");
    bob.sync().await;

    assert_eq!(bob.status().error, None);
    let texts = texts_in(&bob, &general);
    assert!(texts.contains(&"kept".to_string()));
    assert!(!texts.contains(&"sent just before the removal".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn view_work_left_by_a_removal_is_done_when_the_app_opens() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let general = channel_id(&admin, "general");
    // Only a device that knows a channel writes into it.
    carol.sync().await;
    carol
        .send_message(&general, "sent just before the removal", None)
        .unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let mut freeze = frozen_at_last_seq(&admin, &carol.me());
    freeze.last_seq -= 1;
    let from_epoch = epoch_of(&admin);
    let binding = lists_binding(&admin, from_epoch, &[freeze]);
    let (_, removal) = stage_removal_unchecked(&admin, &carol.me(), &binding, &[freeze]);
    bucket
        .put_commit(
            from_epoch,
            wrap_as_admin(&admin, from_epoch, removal, vec![freeze]),
        )
        .await
        .unwrap();
    bob.state().store.execute_for_test(
        "CREATE TRIGGER failing BEFORE DELETE ON messages BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
    );
    bob.sync().await;
    assert_eq!(epoch_of(&bob), from_epoch + 1);
    bob.state().store.execute_for_test("DROP TRIGGER failing");
    drop(bob);

    let reopened = Workspace::open_with(
        &data_dir(&root.path().join("bob")),
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();

    assert!(!reopened.state().store.has_view_rebuild_pending().unwrap());
    let texts = texts_in(&reopened, &general);
    assert!(!texts.contains(&"sent just before the removal".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn private_channels_are_not_tended_while_a_removals_rebuild_is_pending() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let general = channel_id(&admin, "general");
    // Only a device that knows a channel writes into it.
    carol.sync().await;
    carol
        .send_message(&general, "sent just before the removal", None)
        .unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    bob.create_private_channel("plans", &[admin.my_id(), carol.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let mut freeze = frozen_at_last_seq(&admin, &carol.me());
    freeze.last_seq -= 1;
    let from_epoch = epoch_of(&admin);
    let binding = lists_binding(&admin, from_epoch, &[freeze]);
    let (_, removal) = stage_removal_unchecked(&admin, &carol.me(), &binding, &[freeze]);
    bucket
        .put_commit(
            from_epoch,
            wrap_as_admin(&admin, from_epoch, removal, vec![freeze]),
        )
        .await
        .unwrap();
    bob.state().store.execute_for_test(
        "CREATE TRIGGER failing BEFORE DELETE ON messages BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
    );
    let ops_before = bob.state().store.last_seq(&bob.me()).unwrap();

    bob.sync().await;
    bob.sync().await;

    assert_eq!(epoch_of(&bob), from_epoch + 1);
    assert_eq!(bob.state().store.last_seq(&bob.me()).unwrap(), ops_before);
    let error = bob.status().error.unwrap();
    assert!(!error.contains("private channels wait"), "{error}");

    bob.state().store.execute_for_test("DROP TRIGGER failing");
    bob.sync().await;
    assert_eq!(bob.status().error, None);
    assert!(
        bob.state().store.last_seq(&bob.me()).unwrap() > ops_before,
        "Carol is rotated out"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrapper_mls_refuses_is_never_republished_and_the_admins_repair_is_followed() {
    let (_root, bucket, admin, bob, _carol, from_epoch) = carol_removed_while_bob_is_away().await;
    let genuine = bucket.commit(from_epoch).await.unwrap().unwrap();
    let removal = commit::verify(&genuine, from_epoch, &signer_of(&admin.inner.identity)).unwrap();
    // The authenticated data still matches; the encrypted part doesn't open.
    let mut broken = removal.commit.clone();
    *broken.last_mut().unwrap() ^= 1;
    let broken = wrap_as_admin(&admin, from_epoch, broken, removal.frozen.clone());
    bucket.put_commit(from_epoch, broken).await.unwrap();
    bob.sync().await;
    assert_eq!(epoch_of(&bob), from_epoch);
    assert!(bob.status().error.unwrap().contains("invalid commit"));

    // The admin repairs the slot; Bob must not write his saved copy back.
    bucket.put_commit(from_epoch, genuine.to_vec()).await.unwrap();
    bob.republish_commits().await.unwrap();
    assert_eq!(bucket.commit(from_epoch).await.unwrap().unwrap(), genuine);

    bob.sync().await;
    assert_eq!(epoch_of(&bob), epoch_of(&admin));

    // A commit Bob has left behind is put back when it goes missing.
    bucket.put_commit(from_epoch, b"junk".to_vec()).await.unwrap();
    bob.republish_commits().await.unwrap();
    assert_eq!(bucket.commit(from_epoch).await.unwrap().unwrap(), genuine);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unbound_commit_is_never_followed() {
    let (_root, bucket, admin, bob, carol, dave) = four_members().await;
    let freeze = frozen_at_last_seq(&admin, &carol.me());
    let (from_epoch, removal) = stage_removal_unchecked(&admin, &carol.me(), &[], &[freeze]);
    bucket
        .put_commit(
            from_epoch,
            wrap_as_admin(&admin, from_epoch, removal, vec![freeze]),
        )
        .await
        .unwrap();

    bob.sync().await;
    dave.sync().await;

    for member in [&bob, &dave] {
        assert_eq!(epoch_of(member), from_epoch);
        let error = member.status().error.unwrap();
        assert!(error.contains("don't match"), "{error}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_commit_with_junk_authenticated_data_is_ignored() {
    let (_root, bucket, admin, bob, carol, _dave) = four_members().await;
    let freeze = frozen_at_last_seq(&admin, &carol.me());
    let (from_epoch, removal) = stage_removal_unchecked(&admin, &carol.me(), b"junk!", &[freeze]);
    bucket
        .put_commit(
            from_epoch,
            wrap_as_admin(&admin, from_epoch, removal, vec![freeze]),
        )
        .await
        .unwrap();

    bob.sync().await;

    assert_eq!(epoch_of(&bob), from_epoch);
    assert!(bob.status().error.unwrap().contains("don't match"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mismatched_wrapper_handed_over_by_a_member_is_ignored_too() {
    let (_root, _bucket, admin, bob, carol, _dave) = four_members().await;
    let freeze = frozen_at_last_seq(&admin, &carol.me());
    let from_epoch = epoch_of(&admin);
    let binding = lists_binding(&admin, from_epoch, &[freeze]);
    let (_, removal) = stage_removal_unchecked(&admin, &carol.me(), &binding, &[freeze]);
    let hiding_the_freeze = wrap_as_admin(&admin, from_epoch, removal, Vec::new());
    let settings = Forger::new(&admin).seal(Op::StorageSettings {
        bucket: test_bucket_config(),
    });
    let answer = crate::sync::key_handoff::KeyAnswer::Settings {
        commits: vec![(from_epoch, hiding_the_freeze)],
        settings,
    };

    let error = bob.take_key_answer(answer).unwrap_err();

    assert!(format!("{error:#}").contains("don't match"), "{error:#}");
    assert_eq!(epoch_of(&bob), from_epoch);
}

/// Admin, Bob, Carol and Erin; Bob's phone is linked to him by a commit
/// every member followed.
async fn bob_with_a_phone() -> (
    tempfile::TempDir,
    Bucket,
    Workspace,
    Workspace,
    Workspace,
    Workspace,
    SecretKey,
) {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    sync_all(&[&admin, &bob, &carol, &erin]).await;
    let phone = SecretKey::generate();
    let from_epoch = epoch_of(&admin);
    let certificate = device_certificate(&bob.inner.identity, &bob.me(), &phone, from_epoch);
    let (_, signed) =
        stage_device_add_unchecked(&admin, &phone, root.path(), &[certificate], MapKeyChoice::Admins);
    bucket.put_commit(from_epoch, signed).await.unwrap();
    sync_all(&[&bob, &carol, &erin]).await;
    (root, bucket, admin, bob, carol, erin, phone)
}

#[tokio::test(flavor = "multi_thread")]
async fn every_member_counts_a_linked_devices_certificate_from_its_commit() {
    let (_root, _bucket, admin, bob, carol, erin, phone) = bob_with_a_phone().await;
    for member in [&admin, &bob, &carol, &erin] {
        assert_eq!(epoch_of(member), epoch_of(&admin));
        assert_eq!(member.state().store.person_of(&phone.public()).unwrap(), bob.me());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forged_certificate_in_a_commit_leaves_the_device_its_own_person() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let phone = SecretKey::generate();
    let from_epoch = epoch_of(&admin);
    // The admin vouches for the phone as Bob's.
    let forged = device_certificate(&admin.inner.identity, &bob.me(), &phone, from_epoch);
    let (_, signed) =
        stage_device_add_unchecked(&admin, &phone, root.path(), &[forged], MapKeyChoice::Admins);
    bucket.put_commit(from_epoch, signed).await.unwrap();

    sync_all(&[&bob, &carol]).await;

    for member in [&admin, &bob, &carol] {
        assert_eq!(epoch_of(member), from_epoch + 1, "the commit is followed");
        assert_eq!(
            member.state().store.person_of(&phone.public()).unwrap(),
            phone.public()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_never_shows_under_another_persons_id_without_a_counted_record() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let phone = SecretKey::generate();
    let from_epoch = epoch_of(&admin);
    // The admin's own certificate for the phone as Bob's counts nowhere.
    let forged = device_certificate(&admin.inner.identity, &bob.me(), &phone, from_epoch);
    let (_, signed) =
        stage_device_add_unchecked(&admin, &phone, root.path(), &[forged], MapKeyChoice::Admins);
    bucket.put_commit(from_epoch, signed).await.unwrap();
    sync_all(&[&bob, &carol]).await;
    let general = channel_id(&admin, "general");
    let (epoch, key) = current_key(&carol);
    let body = OpBody {
        lamport: 80_000,
        timestamp_ms: now_ms().unwrap(),
        op: Op::Message {
            id: crate::ops::new_owned_id(&phone.public()),
            channel: general.clone(),
            text: "as Bob?".into(),
            reply_to: None,
        },
    };
    let from_phone = seal_as(&phone, &key, epoch, 1, &body).unwrap();
    let unread_in_general = |member: &Workspace| {
        member
            .channels()
            .unwrap()
            .into_iter()
            .find(|channel| channel.id == general)
            .unwrap()
            .unread
    };
    let bobs_unread = unread_in_general(&bob);

    for member in [&bob, &carol] {
        member.receive(from_phone.clone()).unwrap();
        let shown = member
            .messages(&general, None, 50)
            .unwrap()
            .into_iter()
            .find(|message| message.text == "as Bob?")
            .unwrap();
        assert_eq!(shown.author, crate::views::member_id(&phone.public()));
        assert_ne!(shown.author, bob.my_id());
    }
    // Not taken for Bob's own, so it's unread for him.
    assert_eq!(unread_in_general(&bob), bobs_unread + 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_with_a_different_device_map_cannot_follow_and_says_so() {
    let (root, bucket, admin, _bob, carol, _erin, _phone) = bob_with_a_phone().await;
    let tablet = SecretKey::generate();
    let from_epoch = epoch_of(&admin);
    let (_, signed) = stage_device_add_unchecked(
        &admin,
        &tablet,
        &root.path().join("t"),
        &[],
        MapKeyChoice::Other([9; 32]),
    );
    bucket.put_commit(from_epoch, signed).await.unwrap();

    carol.sync().await;

    assert_eq!(epoch_of(&carol), from_epoch);
    let error = carol.status().error.unwrap();
    assert!(
        error.contains("members and devices don't match the workspace's"),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_commit_without_the_device_map_key_is_ignored() {
    let (root, bucket, admin, _bob, carol, _erin, _phone) = bob_with_a_phone().await;
    // Carol's map is wrong, which only the key would show.
    carol.state().store.execute_for_test("DELETE FROM devices");
    let tablet = SecretKey::generate();
    let from_epoch = epoch_of(&admin);
    let (_, signed) = stage_device_add_unchecked(
        &admin,
        &tablet,
        &root.path().join("t"),
        &[],
        MapKeyChoice::Missing,
    );
    bucket.put_commit(from_epoch, signed).await.unwrap();

    carol.sync().await;

    assert_eq!(epoch_of(&carol), from_epoch);
    let error = carol.status().error.unwrap();
    assert!(error.contains("pre-shared keys don't match"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn every_commit_binds_the_device_map_before_any_device_is_linked() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    admin.remove_member(&dave.my_id()).await.unwrap();
    carol.sync().await;
    assert_eq!(epoch_of(&carol), epoch_of(&admin));
    carol
        .state()
        .store
        .execute_for_test("UPDATE frozen_authors SET last_seq = last_seq + 1");
    let from_epoch = epoch_of(&admin);

    admin.remove_member(&bob.my_id()).await.unwrap();
    carol.sync().await;

    assert_eq!(epoch_of(&carol), from_epoch);
    let error = carol.status().error.unwrap();
    assert!(
        error.contains("members and devices don't match the workspace's"),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_whose_bound_freezes_differ_cannot_follow_the_next_commit() {
    let (root, bucket, admin, _bob, carol, erin, _phone) = bob_with_a_phone().await;
    admin.remove_member(&erin.my_id()).await.unwrap();
    carol.sync().await;
    assert_eq!(epoch_of(&carol), epoch_of(&admin));
    carol
        .state()
        .store
        .execute_for_test("UPDATE frozen_authors SET last_seq = last_seq + 1");
    let tablet = SecretKey::generate();
    let from_epoch = epoch_of(&admin);
    let (_, signed) =
        stage_device_add_unchecked(&admin, &tablet, &root.path().join("t"), &[], MapKeyChoice::Admins);
    bucket.put_commit(from_epoch, signed).await.unwrap();

    carol.sync().await;

    assert_eq!(epoch_of(&carol), from_epoch);
    let error = carol.status().error.unwrap();
    assert!(
        error.contains("members and devices don't match the workspace's"),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_learns_whose_devices_are_whose() {
    let (root, bucket, admin, bob, carol, erin, phone) = bob_with_a_phone().await;

    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;

    assert_eq!(dave.state().store.person_of(&phone.public()).unwrap(), bob.me());
    assert_eq!(
        dave.state().store.device_records().unwrap(),
        admin.state().store.device_records().unwrap()
    );
    admin.remove_member(&erin.my_id()).await.unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    assert_eq!(epoch_of(&dave), epoch_of(&admin));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_stores_the_records_as_given_without_judging_them_again() {
    let (root, bucket, admin, bob, _carol, _erin, phone) = bob_with_a_phone().await;
    // Enough membership changes that the phone's certificate would now be
    // stale, if the newcomer ran the checks again at its own epoch.
    for name in ["Fay", "Gus", "Hal", "Ivy"] {
        join(&admin, &root.path().join(name), &bucket, name, false).await;
    }

    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;

    assert_eq!(dave.state().store.person_of(&phone.public()).unwrap(), bob.me());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_given_a_trimmed_device_map_cannot_join() {
    let (root, bucket, admin, ..) = bob_with_a_phone().await;
    let (dir, joined) =
        join_with_tampered_grant(&admin, root.path(), &bucket, |grant| grant.devices.clear()).await;
    assert_join_refused_and_cleared(&dir, joined);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_given_a_false_added_epoch_cannot_join() {
    let (root, bucket, admin, ..) = bob_with_a_phone().await;
    let (dir, joined) = join_with_tampered_grant(&admin, root.path(), &bucket, |grant| {
        grant.devices[0].added_epoch -= 1;
    })
    .await;
    assert_join_refused_and_cleared(&dir, joined);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_not_told_of_a_stolen_devices_freeze_cannot_join() {
    let (root, bucket, admin, bob, carol, erin, _phone) = bob_with_a_phone().await;
    admin.remove_member(&erin.my_id()).await.unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    assert_eq!(admin.state().store.bound_freezes().unwrap().len(), 1);
    let (dir, joined) =
        join_with_tampered_grant(&admin, root.path(), &bucket, |grant| grant.bound_frozen.clear()).await;
    assert_join_refused_and_cleared(&dir, joined);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_whose_map_does_not_match_writes_uploads_and_announces_nothing() {
    let (root, bucket, admin, bob, carol, erin, phone) = bob_with_a_phone().await;
    let known = [admin.me(), bob.me(), carol.me(), erin.me(), phone.public()];
    let (dir, joined) =
        join_with_tampered_grant(&admin, root.path(), &bucket, |grant| grant.devices.clear()).await;
    assert_join_refused_and_cleared(&dir, joined);

    let dave = admin
        .state()
        .mls
        .members()
        .unwrap()
        .into_iter()
        .find(|member| !known.contains(member))
        .unwrap();
    assert!(bucket.list_segments(&dave, None).await.unwrap().is_empty());
    assert!(bucket.peers().await.unwrap().iter().all(|peer| peer.peer != dave));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_swapped_digest_in_the_answer_is_refused_before_the_welcome_is_touched_and_the_real_answer_still_works()
 {
    let (root, bucket, admin, bob, ..) = bob_with_a_phone().await;
    let invite = admin
        .create_test_invite("Dave", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &root.path().join("dave"), &bucket, "Dave", false);
    wait_for_request(&admin, &token).await;
    admin
        .inner
        .fail_next_answer_upload
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(
        admin.approve_invite(&token).await.is_err(),
        "the answer didn't go up"
    );

    // Someone with the bucket keys copies the real answer, changing one
    // part or dropping the signature, or puts it in the unsigned form
    // 0.1.5 still sent to older apps. Someone who can also forge the
    // admin's Ed25519 signatures signs it Ed25519 alone, or with an ML-DSA
    // key of their own, or replays an admin signature made for another
    // purpose.
    let (dave, _, payload) = admin.state().store.deliveries().unwrap().remove(0);
    let delivery = crate::membership::admin::Delivery::decode(&payload).unwrap();
    let sealed_grant = delivery.sealed_grant.unwrap();
    let real_digest = delivery.map_digest;
    let bytes = crate::membership::invite::accepted_bytes(
        &admin.inner.config.workspace_id,
        &token,
        &dave,
        &real_digest,
        &delivery.welcome,
        &sealed_grant,
    )
    .unwrap();
    let admins_keys = crate::signing::SigningKeys::derive(&admin.inner.identity).unwrap();
    let signed_for =
        |keys: &crate::signing::SigningKeys, purpose| keys.sign(purpose, &bytes).unwrap().to_bytes().unwrap();
    let signature = signed_for(&admins_keys, Purpose::InviteAccepted);
    let forged_keys = crate::signing::SigningKeys::forged(&admin.inner.identity, &SecretKey::generate());
    let accepted = |map_digest: [u8; 32], sealed_grant: Vec<u8>, signature: Vec<u8>| {
        postcard::to_stdvec(&crate::membership::invite::Answer::Accepted {
            welcome: delivery.welcome.clone(),
            sealed_grant,
            map_digest,
            signature,
        })
        .unwrap()
    };
    let unsigned_as_in_0_1_5 = postcard::to_stdvec(&(0u8, &delivery.welcome, &sealed_grant)).unwrap();
    let forgeries = [
        accepted([9; 32], sealed_grant.clone(), signature.clone()),
        accepted(real_digest, b"junk".to_vec(), signature.clone()),
        accepted(real_digest, sealed_grant.clone(), Vec::new()),
        unsigned_as_in_0_1_5,
        accepted(
            real_digest,
            sealed_grant.clone(),
            admin.inner.identity.sign(&bytes).to_bytes().to_vec(),
        ),
        accepted(
            real_digest,
            sealed_grant.clone(),
            signed_for(&forged_keys, Purpose::InviteAccepted),
        ),
        accepted(
            real_digest,
            sealed_grant.clone(),
            signed_for(&admins_keys, Purpose::InviteDeclined),
        ),
        accepted(
            real_digest,
            sealed_grant.clone(),
            signed_for(&admins_keys, Purpose::MlsKeyBinding),
        ),
    ];
    for forged in forgeries {
        bucket.put_invite_answer(&token, forged).await.unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(!joining.is_finished(), "the forged answer is ignored");
    }

    admin.inner.answers_sent.lock().unwrap().clear();
    admin.sync().await;
    let dave = joining.await.unwrap().unwrap();
    let phone = admin.state().store.device_records().unwrap()[0]
        .certificate
        .device;
    assert_eq!(dave.state().store.person_of(&phone).unwrap(), bob.me());
}

/// An invite whose admin pin isn't the admin's: the admin's real answer is
/// refused before MLS sees its Welcome, so the joiner's key isn't spent
/// and it waits on until it stops.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_not_signed_with_the_invites_admin_pin_is_ignored_and_keeps_the_key() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let invite = crate::membership::invite::Invite {
        admin_key_hash: signer_of(&SecretKey::generate()).key_hash,
        ..admin
            .create_test_invite("Dave", Duration::from_secs(600))
            .unwrap()
    };
    let token = invite.token.clone();
    let cancel = crate::JoinCancel::new();
    let joining = start_cancellable_join(
        invite,
        &root.path().join("dave"),
        &bucket,
        "Dave",
        false,
        cancel.clone(),
    );
    wait_for_request(&admin, &token).await;

    admin.approve_invite(&token).await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!joining.is_finished(), "the answer is ignored");

    cancel.cancel();
    let error = joining.await.unwrap().err().unwrap().to_string();
    assert!(error.contains("cancelled"), "{error}");
}

/// Someone with the bucket keys who can forge the admin's Ed25519
/// signatures, and their MLS ones, answers a join request with a Welcome
/// into a group of their own under the workspace's id. Signed Ed25519
/// alone, or with an ML-DSA key of theirs, the answer is ignored before
/// MLS sees it, and the admin's real answer still lets the joiner in.
#[tokio::test(flavor = "multi_thread")]
async fn a_welcome_into_a_fake_group_from_an_ed25519_forger_is_ignored() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let invite = admin
        .create_test_invite("Dave", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &root.path().join("dave"), &bucket, "Dave", false);
    wait_for_request(&admin, &token).await;
    let pending = admin
        .state()
        .store
        .pending_request(&token, now_ms().unwrap())
        .unwrap()
        .unwrap();
    let request = crate::membership::invite::JoinRequest::decode(&pending.request).unwrap();
    let workspace_id = admin.inner.config.workspace_id.clone();
    let welcome = {
        let state = admin.state();
        let (_, key_package) = state
            .mls
            .verify_key_package(&request.key_package, &request.binding)
            .unwrap();
        state
            .mls
            .welcome_into_a_fake_group(workspace_id.as_bytes(), key_package)
            .unwrap()
    };
    let (map_digest, sealed_grant) = ([5; 32], b"a grant of the forger's".to_vec());
    let bytes = crate::membership::invite::accepted_bytes(
        &workspace_id,
        &token,
        &pending.joiner,
        &map_digest,
        &welcome,
        &sealed_grant,
    )
    .unwrap();
    let forged_keys = crate::signing::SigningKeys::forged(&admin.inner.identity, &SecretKey::generate());
    let signatures = [
        admin.inner.identity.sign(&bytes).to_bytes().to_vec(),
        forged_keys
            .sign(Purpose::InviteAccepted, &bytes)
            .unwrap()
            .to_bytes()
            .unwrap(),
    ];

    for signature in signatures {
        let forged = crate::membership::invite::Answer::Accepted {
            welcome: welcome.clone(),
            sealed_grant: sealed_grant.clone(),
            map_digest,
            signature,
        };
        bucket
            .put_invite_answer(&token, postcard::to_stdvec(&forged).unwrap())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(!joining.is_finished(), "the forged answer is ignored");
    }

    admin.approve_invite(&token).await.unwrap();
    let dave = joining.await.unwrap().unwrap();
    sync_all(&[&admin, &bob, &dave]).await;
    assert_eq!(epoch_of(&dave), epoch_of(&admin));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_joins_after_a_bound_removal_and_follows_the_next_commit() {
    let (root, bucket, admin, bob, carol, erin, _phone) = bob_with_a_phone().await;
    admin.remove_member(&erin.my_id()).await.unwrap();
    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    admin.remove_member(&carol.my_id()).await.unwrap();

    sync_all(&[&admin, &bob, &dave]).await;

    assert_eq!(epoch_of(&dave), epoch_of(&admin));
    assert_eq!(epoch_of(&dave), 7);
}

#[tokio::test(flavor = "multi_thread")]
async fn recomputing_the_map_ignores_commits_from_before_the_join() {
    let (root, bucket, admin, bob, carol, _erin, phone) = bob_with_a_phone().await;
    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    // The admin signs another wrapper for the commit that linked the
    // phone, naming Carol as its person, and Dave somehow holds it.
    let from_epoch = admin.state().store.device_records().unwrap()[0].added_epoch - 1;
    let signed = bucket.commit(from_epoch).await.unwrap().unwrap();
    let mls_commit = commit::verify(&signed, from_epoch, &signer_of(&admin.inner.identity))
        .unwrap()
        .commit;
    let carols = device_certificate(&carol.inner.identity, &carol.me(), &phone, from_epoch);
    let epoch_key = admin.state().store.epoch_key(from_epoch).unwrap().unwrap();
    let other = commit::sign(
        &signing_keys(&admin),
        &epoch_key,
        from_epoch,
        mls_commit,
        Vec::new(),
        &[carols],
    )
    .unwrap();
    dave.state().store.put_commit_record(from_epoch, &other).unwrap();

    dave.state()
        .store
        .recompute_device_map(&admin.inner.config.workspace_id, &admin.me())
        .unwrap();

    assert_eq!(dave.state().store.person_of(&phone.public()).unwrap(), bob.me());
}

/// Joins Dave while the admin's app changes the grant with `tamper`.
async fn join_with_tampered_grant(
    admin: &Workspace,
    root: &std::path::Path,
    bucket: &Bucket,
    tamper: impl FnOnce(&mut crate::membership::invite::GrantWithDevices) + Send + 'static,
) -> (PathBuf, anyhow::Result<Workspace>) {
    *admin.inner.tamper_next_grant.lock().unwrap() = Some(Box::new(tamper));
    let dir = root.join("dave");
    let invite = admin
        .create_test_invite("Dave", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &dir, bucket, "Dave", false);
    wait_for_request(admin, &token).await;
    admin.approve_invite(&token).await.unwrap();
    (dir, joining.await.unwrap())
}

fn assert_join_refused_and_cleared(dir: &std::path::Path, joined: anyhow::Result<Workspace>) {
    let error = joined.err().unwrap().to_string();
    assert!(error.contains("doesn't match this workspace"), "{error}");
    for database in ["shy.db", "mls.db"] {
        assert!(!dir.join(database).exists(), "{database} is cleared");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_linked_device_keeps_its_own_row_when_it_recomputes_the_map() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let before = phone.state().store.device_records().unwrap();

    phone
        .state()
        .store
        .recompute_device_map(&admin.inner.config.workspace_id, &admin.me())
        .unwrap();

    assert_eq!(phone.state().store.device_records().unwrap(), before);
    assert_eq!(phone.my_person(), bob.me());
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &phone, &carol]).await;
    assert_eq!(epoch_of(&phone), epoch_of(&admin));
}

/// A device linked while the admin is removing its person goes with them:
/// the person's devices are read once no other commit can land.
#[tokio::test(flavor = "multi_thread")]
async fn removing_a_person_while_their_device_is_linked_removes_that_device_too() {
    let (root, _bucket, admin, bob) = admin_and_bob().await;
    let (_phone, phone) = begin_link(&bob, &root.path().join("phone")).await;
    let certificate = vouch(&bob, &phone);
    let bob_id = bob.my_id();

    // Both wait for the lock, the link first, so it commits first.
    let held = admin.inner.sync_lock.lock().await;
    let mut linking = Box::pin(admin.add_device(&phone.key_package, &phone.binding, &certificate));
    assert!(futures_lite::future::poll_once(&mut linking).await.is_none());
    let mut removing = Box::pin(admin.remove_member(&bob_id));
    assert!(futures_lite::future::poll_once(&mut removing).await.is_none());
    drop(held);
    let (linked, removed) = tokio::join!(linking, removing);
    linked.unwrap();
    removed.unwrap();

    let state = admin.state();
    assert!(!state.mls.is_member(&bob.me()).unwrap());
    assert!(!state.mls.is_member(&phone.device).unwrap(), "the phone went too");
    assert!(state.store.frozen_last_seq(&phone.device).unwrap().is_some());
}

/// Runs `change` queued behind the link of a new device of Bob's whose settle
/// fails, so the link is half settled when `change` takes the lock. Returns
/// the new device.
async fn behind_a_half_settled_link<T>(
    admin: &Workspace,
    bob: &Workspace,
    dir: &std::path::Path,
    change: impl std::future::Future<Output = anyhow::Result<T>>,
) -> (iroh::PublicKey, anyhow::Result<T>) {
    let (_enrollment, phone) = begin_link(bob, dir).await;
    let certificate = vouch(bob, &phone);
    let held = admin.inner.sync_lock.lock().await;
    let mut linking = Box::pin(admin.add_device(&phone.key_package, &phone.binding, &certificate));
    assert!(futures_lite::future::poll_once(&mut linking).await.is_none());
    let mut change = Box::pin(change);
    assert!(futures_lite::future::poll_once(&mut change).await.is_none());
    fail_epoch_key_writes(admin);
    drop(held);
    assert!(linking.await.is_err(), "the link's settle failed");
    allow_epoch_key_writes(admin);
    (phone.device, change.await)
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_person_while_their_device_link_half_settles_removes_that_device_too() {
    let (root, _bucket, admin, bob) = admin_and_bob().await;
    let bob_id = bob.my_id();

    let (phone, removed) = behind_a_half_settled_link(
        &admin,
        &bob,
        &root.path().join("phone"),
        admin.remove_member(&bob_id),
    )
    .await;
    removed.unwrap();

    let state = admin.state();
    assert!(!state.mls.is_member(&bob.me()).unwrap());
    assert!(!state.mls.is_member(&phone).unwrap(), "the phone went too");
    assert!(state.store.frozen_last_seq(&phone).unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_invite_approved_while_a_link_half_settles_goes_through() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let invite = admin
        .create_test_invite("Dave", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &root.path().join("dave"), &bucket, "Dave", false);
    wait_for_request(&admin, &token).await;

    let (phone, approved) = behind_a_half_settled_link(
        &admin,
        &bob,
        &root.path().join("phone"),
        admin.approve_invite(&token),
    )
    .await;
    approved.unwrap();

    let dave = joining.await.unwrap().unwrap();
    assert_eq!(epoch_of(&dave), epoch_of(&admin));
    assert_eq!(admin.state().store.person_of(&phone).unwrap(), bob.me());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_linked_while_another_link_half_settles_goes_through() {
    let (root, _bucket, admin, bob) = admin_and_bob().await;
    let (_tablet, tablet) = begin_link(&bob, &root.path().join("tablet")).await;
    let certificate = vouch(&bob, &tablet);

    let linking_tablet = admin.add_device(&tablet.key_package, &tablet.binding, &certificate);
    let (phone, linked) =
        behind_a_half_settled_link(&admin, &bob, &root.path().join("phone"), linking_tablet).await;
    linked.unwrap();

    let store = &admin.state().store;
    assert_eq!(store.person_of(&phone).unwrap(), bob.me());
    assert_eq!(store.person_of(&tablet.device).unwrap(), bob.me());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_keys_only_commit_while_a_link_half_settles_goes_through() {
    let (root, _bucket, admin, bob) = admin_and_bob().await;
    let from_epoch = epoch_of(&admin);

    let (phone, committed) =
        behind_a_half_settled_link(&admin, &bob, &root.path().join("phone"), admin.commit_keys_only()).await;
    committed.unwrap();

    assert_eq!(epoch_of(&admin), from_epoch + 2);
    assert_eq!(admin.state().store.person_of(&phone).unwrap(), bob.me());
}

/// Lets a sync pass run, then loses `admin` and restores it from `kit`:
/// the restored device must reach the epoch the lost one was at.
async fn restore_after_a_pass(
    admin: Workspace,
    kit: &str,
    bucket: &Bucket,
    dir: &std::path::Path,
) -> Workspace {
    admin.sync().await;
    let epoch = epoch_of(&admin);
    drop(admin);
    let restored = Workspace::restore_with(&data_dir(dir), kit, connector(bucket), Networking::Offline)
        .await
        .unwrap();
    assert_eq!(epoch_of(&restored), epoch, "the snapshot covers the last commit");
    restored
}

/// Approves Dave's request with a settle that fails after the commit
/// merged; returns the invite's token and Dave's join, still waiting.
async fn approve_with_a_failed_settle(
    admin: &Workspace,
    root: &std::path::Path,
    bucket: &Bucket,
) -> (String, tokio::task::JoinHandle<anyhow::Result<Workspace>>) {
    let invite = admin
        .create_test_invite("Dave", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &root.join("dave"), bucket, "Dave", false);
    wait_for_request(admin, &token).await;
    fail_epoch_key_writes(admin);
    assert!(admin.approve_invite(&token).await.is_err());
    allow_epoch_key_writes(admin);
    (token, joining)
}

/// The joiner's workspace, once the admin's answer let them in.
async fn joined(joining: tokio::task::JoinHandle<anyhow::Result<Workspace>>) -> Workspace {
    tokio::time::timeout(Duration::from_secs(30), joining)
        .await
        .expect("the joiner got an answer")
        .unwrap()
        .unwrap()
}

/// The joiner is in the group once an approval's commit merged, so a
/// rejection after its settle failed is refused rather than leaving them
/// there under a rejected invite.
#[tokio::test(flavor = "multi_thread")]
async fn rejecting_an_invite_whose_approval_half_settled_is_refused() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let (token, joining) = approve_with_a_failed_settle(&admin, root.path(), &bucket).await;

    assert!(admin.reject_invite(&token).await.is_err());

    admin.sync().await;
    let dave = joined(joining).await;
    assert_eq!(epoch_of(&dave), epoch_of(&admin));
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_an_invite_whose_approval_half_settled_is_refused() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let (token, joining) = approve_with_a_failed_settle(&admin, root.path(), &bucket).await;

    assert!(admin.revoke_invite(&token).await.is_err());

    admin.sync().await;
    let dave = joined(joining).await;
    assert_eq!(epoch_of(&dave), epoch_of(&admin));
}

/// A removal's commit flags the removed person's bucket key and marks the
/// recovery snapshot stale in its own transaction, so a settle that fails
/// after it merged skips neither: the next pass refreshes the snapshot
/// before it puts the commit up.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_whose_settle_failed_still_rotates_the_bucket_key_and_reaches_the_snapshot() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let kit = admin.recovery_kit().await.unwrap();
    fail_epoch_key_writes(&admin);
    assert!(admin.remove_member(&carol.my_id()).await.is_err());
    allow_epoch_key_writes(&admin);

    assert!(
        admin.storage_rotation().await.unwrap().is_some(),
        "Carol's bucket key is due for rotation"
    );
    let restored = restore_after_a_pass(admin, &kit, &bucket, &root.path().join("ada-new-laptop")).await;
    assert!(!restored.state().mls.is_member(&carol.me()).unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_keys_only_commit_whose_settle_failed_still_rotates_the_bucket_key_and_reaches_the_snapshot() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    fail_epoch_key_writes(&admin);
    assert!(admin.commit_keys_only().await.is_err());
    allow_epoch_key_writes(&admin);

    assert!(admin.storage_rotation().await.unwrap().is_some());
    restore_after_a_pass(admin, &kit, &bucket, &root.path().join("ada-new-laptop")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_whose_settle_failed_still_reaches_the_snapshot() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let (_phone, phone) = begin_link(&bob, &root.path().join("phone")).await;
    fail_epoch_key_writes(&admin);
    assert!(
        admin
            .add_device(&phone.key_package, &phone.binding, &vouch(&bob, &phone))
            .await
            .is_err()
    );
    allow_epoch_key_writes(&admin);

    restore_after_a_pass(admin, &kit, &bucket, &root.path().join("ada-new-laptop")).await;
}

/// An approval's settle that fails after its commit merged leaves the
/// joiner in the group; the next pass seals their grant and answers.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_whose_settle_failed_still_lets_the_joiner_in() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let (token, joining) = approve_with_a_failed_settle(&admin, root.path(), &bucket).await;

    admin.sync().await;

    let dave = joined(joining).await;
    assert_eq!(epoch_of(&dave), epoch_of(&admin));
    let invite = admin
        .invites()
        .unwrap()
        .into_iter()
        .find(|invite| invite.token == token)
        .unwrap();
    assert_eq!(invite.state, crate::views::InviteState::Accepted);
    restore_after_a_pass(admin, &kit, &bucket, &root.path().join("ada-new-laptop")).await;
}

/// An add saved but never merged (MLS refused it, or the app stopped in
/// between) leaves its answer unsealed, owed in an epoch the group can
/// still reach by another commit; it is never sealed for someone outside
/// the group.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_from_an_add_that_never_merged_is_never_sealed() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let invite = admin
        .create_test_invite("Dave", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let _joining = start_join(invite, &root.path().join("dave"), &bucket, "Dave", false);
    wait_for_request(&admin, &token).await;
    let joiner = admin
        .state()
        .store
        .pending_request(&token, now_ms().unwrap())
        .unwrap()
        .unwrap()
        .joiner;
    let never_merged = crate::membership::admin::Delivery {
        welcome: Vec::new(),
        sealed_grant: None,
        map_digest: [0; 32],
        epoch: epoch_of(&admin) + 1,
    };
    admin
        .state()
        .store
        .put_delivery(&joiner, &token, &postcard::to_stdvec(&never_merged).unwrap())
        .unwrap();

    admin.commit_keys_only().await.unwrap();
    admin.sync().await;

    let invite = admin
        .invites()
        .unwrap()
        .into_iter()
        .find(|invite| invite.token == token)
        .unwrap();
    assert_eq!(invite.state, crate::views::InviteState::Requested);
    assert!(admin.state().store.deliveries().unwrap().is_empty());
}

/// A pass whose sealing fails keeps an answer whose grant can still be
/// sealed, for the next pass to seal and send.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_waits_while_its_grant_can_still_be_sealed() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let (_token, joining) = approve_with_a_failed_settle(&admin, root.path(), &bucket).await;
    admin.state().store.execute_for_test(
        "CREATE TRIGGER failing_deliveries BEFORE INSERT ON deliveries BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
    );
    admin.sync().await;
    admin
        .state()
        .store
        .execute_for_test("DROP TRIGGER failing_deliveries");

    admin.sync().await;

    let dave = joined(joining).await;
    assert_eq!(epoch_of(&dave), epoch_of(&admin));
}

/// `member`'s device as it opens again after a restart.
async fn restarted(member: Workspace, dir: &std::path::Path, bucket: &Bucket) -> Workspace {
    drop(member);
    Workspace::open_with(&data_dir(dir), connector(bucket), Networking::Offline)
        .await
        .unwrap()
}

/// Approves Dave's request while the admin's MLS store refuses `which`
/// rows; returns the invite's token and Dave's join, still waiting.
async fn approve_with_a_failed_merge(
    admin: &Workspace,
    root: &std::path::Path,
    bucket: &Bucket,
    which: &str,
) -> (String, tokio::task::JoinHandle<anyhow::Result<Workspace>>) {
    let invite = admin
        .create_test_invite("Dave", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &root.join("dave"), bucket, "Dave", false);
    wait_for_request(admin, &token).await;
    let from_epoch = epoch_of(admin);
    fail_mls_writes(admin, which);
    assert!(admin.approve_invite(&token).await.is_err());
    assert_eq!(epoch_of(admin), from_epoch, "the merge failed whole");
    (token, joining)
}

/// Makes the admin's removal of `carol` fail partway (a full disk), at the
/// merge or, after it, at the settle, then lets writes through again.
async fn remove_with_a_late_finish(admin: &Workspace, carol: &Workspace, is_merge_failing: bool) {
    match is_merge_failing {
        true => fail_mls_writes(admin, MERGES_FIRST_WRITE),
        false => fail_epoch_key_writes(admin),
    }
    assert!(admin.remove_member(&carol.my_id()).await.is_err());
    match is_merge_failing {
        true => allow_mls_writes(admin),
        false => allow_epoch_key_writes(admin),
    }
}

/// A commit finished at a later pass goes up at that pass, even a quick
/// one, not at the next slow pass ten minutes on, so members follow it at
/// once.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_finished_at_a_later_pass_goes_up_at_that_pass() {
    for is_merge_failing in [false, true] {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
        sync_all(&[&admin, &bob, &carol]).await;
        // Starts the interval of the slow duties, which put back missing
        // commits.
        admin.check().await;
        remove_with_a_late_finish(&admin, &carol, is_merge_failing).await;

        admin.check().await;
        bob.sync().await;

        assert_eq!(
            epoch_of(&bob),
            epoch_of(&admin),
            "merge failing: {is_merge_failing}"
        );
        assert!(!bob.state().mls.is_member(&carol.me()).unwrap());
    }
}

/// A commit finished late by the admin's next change goes up with that
/// change's own commit, so members can follow both.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_finished_by_the_next_change_goes_up_with_it() {
    for is_merge_failing in [false, true] {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
        sync_all(&[&admin, &bob, &carol]).await;
        remove_with_a_late_finish(&admin, &carol, is_merge_failing).await;

        let (_phone, phone) = begin_link(&bob, &root.path().join("phone")).await;
        admin
            .add_device(&phone.key_package, &phone.binding, &vouch(&bob, &phone))
            .await
            .unwrap();
        bob.sync().await;

        assert_eq!(
            epoch_of(&bob),
            epoch_of(&admin),
            "merge failing: {is_merge_failing}"
        );
        assert!(!bob.state().mls.is_member(&carol.me()).unwrap());
        assert!(bob.state().mls.is_member(&phone.device).unwrap());
    }
}

/// A commit finished at a later pass never goes up before the recovery
/// snapshot that covers it, not even at a slow pass, and goes up at the
/// first pass whose snapshot does: a restore from an older snapshot would
/// split the group.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_finished_late_waits_for_the_snapshot_that_covers_it() {
    for is_merge_failing in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, _bob, carol) = on_a_flaky_store(root.path()).await;
        admin.recovery_kit().await.unwrap();
        admin.check().await;
        let from_epoch = epoch_of(&admin);
        remove_with_a_late_finish(&admin, &carol, is_merge_failing).await;
        *store.refuse_puts_under.lock().unwrap() = Some("recovery/".to_owned());

        admin.check().await;
        admin.make_slow_duties_due();
        admin.check().await;
        assert!(
            bucket.commit(from_epoch).await.unwrap().is_none(),
            "merge failing: {is_merge_failing}"
        );

        *store.refuse_puts_under.lock().unwrap() = None;
        admin.check().await;
        assert!(
            bucket.commit(from_epoch).await.unwrap().is_some(),
            "merge failing: {is_merge_failing}"
        );
    }
}

/// Re-uploading commits puts up only those the last recovery snapshot
/// covers, whatever finished since: an epoch finished outside the sync
/// lock, after a pass refreshed the snapshot and before it re-uploads
/// commits, waits for the next snapshot, and goes up at the next quick
/// pass.
#[tokio::test(flavor = "multi_thread")]
async fn commits_go_back_up_only_as_far_as_the_snapshot_covers() {
    let root = tempfile::tempdir().unwrap();
    let (_store, bucket, admin, _bob, carol) = on_a_flaky_store(root.path()).await;
    admin.recovery_kit().await.unwrap();
    // Starts the interval of the slow duties, so the last pass is a quick
    // one.
    admin.check().await;
    let from_epoch = epoch_of(&admin);
    remove_with_a_late_finish(&admin, &carol, false).await;

    admin.finish_unsettled_epoch().unwrap();
    admin.republish_commits().await.unwrap();
    assert!(bucket.commit(from_epoch).await.unwrap().is_none());

    admin.check().await;
    assert!(bucket.commit(from_epoch).await.unwrap().is_some());
}

/// A change that went through isn't reported as failed because putting
/// back an earlier commit finished late failed: the next pass does that.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_succeeds_when_a_late_commit_cant_go_up_with_it() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
    let invite = admin
        .create_test_invite("Dave", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join_with(
        invite,
        &root.path().join("dave"),
        &bucket,
        "Dave",
        false,
        crate::JoinCancel::new(),
        Networking::Offline.into(),
    );
    wait_for_request(&admin, &token).await;
    let from_epoch = epoch_of(&admin);
    remove_with_a_late_finish(&admin, &carol, false).await;
    *store.fail_next_list_under.lock().unwrap() = Some("mls/commit".to_owned());

    admin.approve_invite(&token).await.unwrap();

    let dave = joining.await.unwrap().unwrap();
    assert!(admin.current_members().unwrap().contains(&dave.me()));
    assert!(bucket.commit(from_epoch).await.unwrap().is_none());
    admin.check().await;
    bob.sync().await;
    assert_eq!(epoch_of(&bob), epoch_of(&admin));
}

/// A removal whose merge or settle failed (a full disk) says it finishes
/// later, and the pass that finishes it tells the screens the members
/// changed.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_finished_at_a_later_pass_shows_in_the_member_list() {
    for is_merge_failing in [false, true] {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
        sync_all(&[&admin, &bob, &carol]).await;
        match is_merge_failing {
            true => fail_mls_writes(&admin, MERGES_FIRST_WRITE),
            false => fail_epoch_key_writes(&admin),
        }
        let refused = admin.remove_member(&carol.my_id()).await.unwrap_err();
        assert!(
            format!("{refused:#}").contains("will be tried again at the next sync"),
            "{refused:#}"
        );
        match is_merge_failing {
            true => allow_mls_writes(&admin),
            false => allow_epoch_key_writes(&admin),
        }
        let mut changes = admin.subscribe();

        admin.sync().await;

        let mut is_told = false;
        while let Ok(change) = changes.try_recv() {
            is_told |= change == crate::views::Change::Members;
        }
        assert!(is_told, "the member list is told to reload");
        let members = admin.members().unwrap();
        assert!(
            !members
                .iter()
                .any(|member| member.id == carol.my_id() && member.active)
        );
    }
}

/// Makes the admin's sealed grants fail to save, as a full disk would: the
/// first write of a joiner's delivery goes through with the commit, the one
/// with the sealed grant doesn't.
fn fail_grant_writes(admin: &Workspace) {
    admin.state().store.execute_for_test(
        "CREATE TRIGGER failing_grants BEFORE INSERT ON deliveries
             WHEN EXISTS (SELECT 1 FROM deliveries WHERE joiner = NEW.joiner)
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
    );
}

fn allow_grant_writes(admin: &Workspace) {
    admin
        .state()
        .store
        .execute_for_test("DROP TRIGGER failing_grants");
}

/// An approval whose joiner's grant can't be sealed once the add settled (a
/// full disk) says it finishes later and shows the joiner at once; the next
/// quick pass seals and sends the answer, names the joiner and puts the
/// commit up, so members follow without waiting for the slow duties.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_whose_grant_failed_to_seal_finishes_at_the_next_pass() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let invite = admin
        .create_test_invite("Dave", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &root.path().join("dave"), &bucket, "Dave", false);
    wait_for_request(&admin, &token).await;
    let from_epoch = epoch_of(&admin);
    let members_before = admin.members().unwrap().len();
    fail_grant_writes(&admin);
    let mut changes = admin.subscribe();

    let refused = admin.approve_invite(&token).await.unwrap_err();

    assert!(
        format!("{refused:#}").contains("will finish at the next sync"),
        "{refused:#}"
    );
    assert!(is_told_members_changed(&mut changes));
    assert_eq!(admin.members().unwrap().len(), members_before + 1);
    allow_grant_writes(&admin);

    admin.check().await;

    assert!(is_told_members_changed(&mut changes));
    assert!(
        admin
            .members()
            .unwrap()
            .iter()
            .any(|member| member.name == "Dave" && member.active)
    );
    assert!(bucket.commit(from_epoch).await.unwrap().is_some());
    let dave = joined(joining).await;
    bob.sync().await;
    assert_eq!(epoch_of(&bob), epoch_of(&dave));
}

/// ... also after a restart, which forgets that the commit is owed: the
/// pass that seals the grant puts the commit up, even a quick one.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_whose_grant_failed_to_seal_goes_up_after_a_restart() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let invite = admin
        .create_test_invite("Dave", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &root.path().join("dave"), &bucket, "Dave", false);
    // Its sweeps start the interval of the slow duties, so the check below is a quick one.
    wait_for_request(&admin, &token).await;
    let from_epoch = epoch_of(&admin);
    fail_grant_writes(&admin);
    assert!(admin.approve_invite(&token).await.is_err());
    allow_grant_writes(&admin);
    let admin = restarted(admin, &root.path().join("ada"), &bucket).await;

    admin.check().await;

    assert!(bucket.commit(from_epoch).await.unwrap().is_some());
    let dave = joined(joining).await;
    bob.sync().await;
    assert_eq!(epoch_of(&bob), epoch_of(&dave));
}

/// An MLS merge runs in one transaction: one that fails leaves the commit
/// staged, with its record saved, and the next pass merges and settles it,
/// so a restart after that finds it whole.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_whose_merge_failed_lets_the_joiner_in_at_the_next_pass() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let (_token, joining) =
        approve_with_a_failed_merge(&admin, root.path(), &bucket, MERGES_FIRST_WRITE).await;
    allow_mls_writes(&admin);

    admin.sync().await;

    let dave = joined(joining).await;
    assert_eq!(epoch_of(&dave), epoch_of(&admin));
    let epoch = epoch_of(&admin);
    let admin = restarted(admin, &root.path().join("ada"), &bucket).await;
    assert_eq!(epoch_of(&admin), epoch);
    assert!(admin.state().mls.is_member(&dave.me()).unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_whose_merge_failed_partway_freezes_the_removed_log_at_the_next_pass() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let from_epoch = epoch_of(&admin);
    fail_mls_writes(&admin, A_WRITE_PARTWAY_THROUGH_A_MERGE);
    assert!(admin.remove_member(&carol.my_id()).await.is_err());
    assert_eq!(epoch_of(&admin), from_epoch, "the merge failed whole");
    allow_mls_writes(&admin);

    admin.sync().await;

    let is_removed = |admin: &Workspace| {
        let state = admin.state();
        !state.mls.is_member(&carol.me()).unwrap()
            && state.store.frozen_last_seq(&carol.me()).unwrap().is_some()
    };
    assert!(is_removed(&admin), "Carol is out, her log frozen");
    bob.sync().await;
    assert_eq!(epoch_of(&bob), epoch_of(&admin));
    let epoch = epoch_of(&admin);
    let admin = restarted(admin, &root.path().join("ada"), &bucket).await;
    assert_eq!(epoch_of(&admin), epoch);
    assert!(is_removed(&admin));
    let general = channel_id(&admin, "general");
    admin.send_message(&general, "after a restart", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    assert!(
        bob.messages(&general, None, 50)
            .unwrap()
            .iter()
            .any(|message| message.text == "after a restart")
    );
}

/// A member's merge of a followed commit runs in one transaction too: one
/// that fails, at its first write or partway, leaves the member in the
/// epoch before, and the next pass follows the commit again.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_whose_merge_failed_follows_the_commit_at_the_next_pass() {
    for which in [MERGES_FIRST_WRITE, A_WRITE_PARTWAY_THROUGH_A_MERGE] {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
        sync_all(&[&admin, &bob, &carol]).await;
        let from_epoch = epoch_of(&bob);
        admin.remove_member(&carol.my_id()).await.unwrap();
        fail_mls_writes(&bob, which);
        bob.sync().await;
        assert_eq!(epoch_of(&bob), from_epoch, "the merge failed whole: {which}");
        allow_mls_writes(&bob);

        bob.sync().await;

        assert_eq!(epoch_of(&bob), epoch_of(&admin), "{which}");
        let bob = restarted(bob, &root.path().join("bob"), &bucket).await;
        assert_eq!(epoch_of(&bob), epoch_of(&admin), "{which}");
        let general = channel_id(&admin, "general");
        admin.send_message(&general, "after a restart", None).unwrap();
        sync_all(&[&admin, &bob]).await;
        assert!(
            bob.messages(&general, None, 50)
                .unwrap()
                .iter()
                .any(|message| message.text == "after a restart"),
            "{which}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_member_whose_merge_failed_learns_it_at_the_next_pass() {
    for which in [REMOVALS_FIRST_WRITE, A_WRITE_PARTWAY_THROUGH_A_MERGE] {
        let (root, bucket, admin, _bob) = admin_and_bob().await;
        let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
        sync_all(&[&admin, &carol]).await;
        admin.remove_member(&carol.my_id()).await.unwrap();
        fail_mls_writes(&carol, which);
        carol.sync().await;
        assert!(!carol.status().removed, "the merge failed whole: {which}");
        allow_mls_writes(&carol);

        carol.sync().await;

        assert!(carol.status().removed, "{which}");
        let carol = restarted(carol, &root.path().join("carol"), &bucket).await;
        assert!(!carol.state().mls.is_active(), "{which}");
    }
}

/// A recovery kit made while a commit was still staged took a snapshot of
/// the epoch before it: once the commit merges, a newer snapshot goes up
/// before the commit does, so the kit still restores.
#[tokio::test(flavor = "multi_thread")]
async fn a_kit_made_while_a_commit_was_staged_restores_once_it_merged() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let (_token, joining) =
        approve_with_a_failed_merge(&admin, root.path(), &bucket, MERGES_FIRST_WRITE).await;
    allow_mls_writes(&admin);
    let kit = admin.recovery_kit().await.unwrap();

    admin.make_slow_duties_due();
    admin.sync().await;

    let dave = joined(joining).await;
    let restored = restore_after_a_pass(admin, &kit, &bucket, &root.path().join("ada-new-laptop")).await;
    assert!(restored.state().mls.is_member(&dave.me()).unwrap());
}

/// The same, when a restart merges the commit.
#[tokio::test(flavor = "multi_thread")]
async fn a_kit_made_while_a_commit_was_staged_restores_once_a_restart_merged_it() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let (_token, joining) =
        approve_with_a_failed_merge(&admin, root.path(), &bucket, MERGES_FIRST_WRITE).await;
    allow_mls_writes(&admin);
    let kit = admin.recovery_kit().await.unwrap();

    let admin = restarted(admin, &root.path().join("ada"), &bucket).await;
    admin.make_slow_duties_due();
    admin.sync().await;

    let dave = joined(joining).await;
    let restored = restore_after_a_pass(admin, &kit, &bucket, &root.path().join("ada-new-laptop")).await;
    assert!(restored.state().mls.is_member(&dave.me()).unwrap());
}

/// A commit staged but never saved is dropped at start, even beside a
/// record for its epoch left by a saved commit MLS lost: only a commit
/// whose epoch is still to be settled is merged.
#[tokio::test(flavor = "multi_thread")]
async fn an_unsaved_staged_commit_beside_a_stale_record_is_dropped_at_start() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let (_token, _joining) =
        approve_with_a_failed_merge(&admin, root.path(), &bucket, MERGES_FIRST_WRITE).await;
    allow_mls_writes(&admin);
    // MLS lost the saved commit, so the next pass takes it as refused.
    admin.state().mls.discard_pending_commit().unwrap();
    admin.sync().await;
    admin.state().mls.update_keys(&[], &[0; 32]).unwrap();

    let admin = restarted(admin, &root.path().join("ada"), &bucket).await;

    assert!(!admin.state().mls.has_pending_commit());
}

/// A pass whose retried merge fails again keeps the answer its add owes.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_waits_while_its_commit_is_still_staged() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let (_token, joining) =
        approve_with_a_failed_merge(&admin, root.path(), &bucket, MERGES_FIRST_WRITE).await;
    admin.sync().await;
    allow_mls_writes(&admin);

    admin.sync().await;

    let dave = joined(joining).await;
    assert_eq!(epoch_of(&dave), epoch_of(&admin));
}

/// No member's keys are ever sealed to a device's key that X25519 alone
/// protects, which a quantum computer could later open from a recording.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_whose_key_package_uses_the_classical_suite_is_not_added() {
    let (root, _bucket, admin, bob) = admin_and_bob().await;
    let device = iroh::SecretKey::generate();
    let mls = crate::membership::mls::Mls::open(
        &root.path().join("device.db"),
        crate::storage::TEST_DB_KEY,
        &device,
        None,
        None,
    )
    .unwrap();
    let classical = openmls::prelude::Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;
    let key_package = mls.key_package_in(classical).unwrap();
    let request = crate::DeviceRequest {
        device: device.public(),
        binding: crate::membership::mls::binding_by(&device, &key_package),
        key_package,
        acceptance: crate::membership::device::accept(
            &device,
            &admin.inner.config.workspace_id,
            &bob.my_person(),
        )
        .unwrap(),
    };
    let epoch = epoch_of(&admin);

    let refused = admin
        .add_device(&request.key_package, &request.binding, &vouch(&bob, &request))
        .await
        .err()
        .unwrap();

    assert!(
        format!("{refused:#}").contains("another cipher suite"),
        "{refused:#}"
    );
    assert_eq!(epoch_of(&admin), epoch);
    assert!(!admin.state().mls.is_member(&device.public()).unwrap());
}

/// A link naming someone else's MLS key as the admin's, or another pin for
/// the admin's key, makes the admin's Welcome refused before the device
/// pins anything from it.
#[tokio::test(flavor = "multi_thread")]
async fn a_welcome_from_anyone_but_the_links_admin_is_refused() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let bobs_mls_key = bob.state().mls.signature_key_of(&bob.me()).unwrap();
    let forged_pin = signer_of(&SecretKey::generate()).key_hash;
    let links = [
        DeviceLink {
            admin_mls_key: bobs_mls_key,
            ..device_link(&bob)
        },
        DeviceLink {
            admin_key_hash: forged_pin,
            ..device_link(&bob)
        },
    ];
    for (index, link) in links.into_iter().enumerate() {
        let dir = root.path().join(format!("phone-{index}"));
        let (enrollment, request) = crate::DeviceEnrollment::begin(data_dir(&dir), link)
            .await
            .unwrap();
        let welcome = admin
            .add_device(&request.key_package, &request.binding, &vouch(&bob, &request))
            .await
            .unwrap();

        let error = enrollment
            .finish_with(
                welcome,
                TEST_WORKSPACE_NAME.into(),
                connector(&bucket),
                Networking::Offline,
            )
            .await
            .err()
            .unwrap()
            .to_string();

        assert!(error.contains("admin"), "{error}");
        assert!(!dir.join("shy.db").exists(), "the folder is cleared");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_waits_for_its_join_commit_and_gives_up_only_after_a_while() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    for gives_up in [false, true] {
        let dir = root.path().join(format!("device-{gives_up}"));
        let (enrollment, request) = begin_link(&bob, &dir).await;
        let from_epoch = epoch_of(&admin);
        let welcome = admin
            .add_device(&request.key_package, &request.binding, &vouch(&bob, &request))
            .await
            .unwrap();
        let real = bucket.commit(from_epoch).await.unwrap().unwrap();
        // Junk whose first number reads as a format older than any this
        // version follows (a newer one would ask for an update instead).
        bucket.put_commit(from_epoch, b"\x00junk".to_vec()).await.unwrap();
        if !gives_up {
            let (bucket, real) = (bucket.clone(), real.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                bucket.put_commit(from_epoch, real.to_vec()).await.unwrap();
            });
        }

        let finished = enrollment
            .finish_with(
                welcome,
                TEST_WORKSPACE_NAME.into(),
                connector(&bucket),
                Networking::Offline,
            )
            .await;

        match gives_up {
            false => assert_eq!(finished.unwrap().my_person(), bob.me()),
            true => {
                let error = format!("{:#}", finished.err().unwrap());
                assert!(error.contains("couldn't read the commit"), "{error}");
                assert!(!dir.join("shy.db").exists(), "the folder is cleared");
                bucket.put_commit(from_epoch, real.to_vec()).await.unwrap();
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_added_while_the_bucket_is_down_still_gets_its_welcome() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let (enrollment, request) = begin_link(&bob, &root.path().join("phone")).await;
    admin
        .inner
        .fail_next_commit_upload
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let error = admin
        .add_device(&request.key_package, &request.binding, &vouch(&bob, &request))
        .await
        .unwrap_err();
    let unpublished = error.downcast::<crate::UnpublishedDevice>().unwrap();
    // The device starts at once and waits, well past its tries for a slot
    // that holds something else, until a pass publishes the commit.
    let finishing = tokio::spawn(enrollment.finish_with(
        unpublished.welcome,
        TEST_WORKSPACE_NAME.into(),
        connector(&bucket),
        Networking::Offline,
    ));
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    assert!(!finishing.is_finished());
    admin.sync().await;

    let phone = finishing.await.unwrap().unwrap();
    assert_eq!(phone.my_person(), bob.me());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_started_again_after_an_abandoned_one_makes_a_new_key() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (enrollment, first) = begin_link(&bob, &dir).await;
    let from_epoch = epoch_of(&admin);
    let welcome = admin
        .add_device(&first.key_package, &first.binding, &vouch(&bob, &first))
        .await
        .unwrap();
    // Its commit slot is empty, so the device waits, and the app quits.
    bucket.delete_commit(from_epoch).await.unwrap();
    let waiting = tokio::spawn(enrollment.finish_with(
        welcome,
        TEST_WORKSPACE_NAME.into(),
        connector(&bucket),
        Networking::Offline,
    ));
    tokio::time::sleep(Duration::from_millis(300)).await;
    waiting.abort();
    assert!(waiting.await.err().is_some_and(|error| error.is_cancelled()));

    let (enrollment, again) = begin_link(&bob, &dir).await;
    assert_ne!(again.device, first.device, "a new key");
    let welcome = admin
        .add_device(&again.key_package, &again.binding, &vouch(&bob, &again))
        .await
        .unwrap();
    let phone = enrollment
        .finish_with(
            welcome,
            TEST_WORKSPACE_NAME.into(),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();

    assert_eq!(phone.my_person(), bob.me());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clearing_stopped_partway_is_finished_by_the_next_link() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (abandoned, first) = begin_link(&bob, &dir).await;
    drop(abandoned);
    crate::workspace::CUT_SHORT_CLEARINGS
        .lock()
        .unwrap()
        .push(dir.clone());
    let stopped = crate::DeviceEnrollment::begin(data_dir(&dir), device_link(&bob)).await;
    assert!(format!("{:#}", stopped.err().unwrap()).contains("simulated stop"));
    crate::workspace::CUT_SHORT_CLEARINGS
        .lock()
        .unwrap()
        .retain(|cut| *cut != dir);

    let (enrollment, again) = begin_link(&bob, &dir).await;
    assert_ne!(again.device, first.device, "a new key");
    let welcome = admin
        .add_device(&again.key_package, &again.binding, &vouch(&bob, &again))
        .await
        .unwrap();
    let phone = enrollment
        .finish_with(
            welcome,
            TEST_WORKSPACE_NAME.into(),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();

    assert_eq!(phone.my_person(), bob.me());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_never_clears_a_workspace_whose_mark_is_gone() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let dir = root.path().join("carol");
    let carol = join(&admin, &dir, &bucket, "Carol", false).await;
    let general = channel_id(&admin, "general");
    // Only a device that knows a channel writes into it.
    carol.sync().await;
    carol.send_message(&general, "kept", None).unwrap();
    drop(carol);
    std::fs::remove_file(dir.join("workspace.json")).unwrap();
    let size = std::fs::metadata(dir.join("shy.db")).unwrap().len();

    let refused = crate::DeviceEnrollment::begin(data_dir(&dir), device_link(&bob))
        .await
        .err()
        .unwrap();

    assert!(
        format!("{refused:#}").contains("workspace.json is missing"),
        "{refused:#}"
    );
    assert_eq!(std::fs::metadata(dir.join("shy.db")).unwrap().len(), size);
    assert!(dir.join("mls.db").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_never_clears_a_folder_a_join_is_waiting_in() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let dir = root.path().join("carol");
    let invite = admin
        .create_test_invite("Carol", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &dir, &bucket, "Carol", false);
    wait_for_request(&admin, &token).await;

    let refused = crate::DeviceEnrollment::begin(data_dir(&dir), device_link(&bob))
        .await
        .err()
        .unwrap();
    assert!(
        format!("{refused:#}").contains("in progress in this folder"),
        "{refused:#}"
    );

    admin.approve_invite(&token).await.unwrap();
    let carol = joining.await.unwrap().unwrap();
    assert_eq!(carol.status().error, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_whose_join_commit_is_from_a_newer_version_is_told_to_update() {
    for newer in [Newer::Rules, Newer::Format] {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let (enrollment, request) = begin_link(&bob, &root.path().join("phone")).await;
        let from_epoch = epoch_of(&admin);
        let welcome = admin
            .add_device(&request.key_package, &request.binding, &vouch(&bob, &request))
            .await
            .unwrap();
        bucket
            .put_commit(from_epoch, newer.commit(&admin, from_epoch))
            .await
            .unwrap();

        let error = enrollment
            .finish_with(
                welcome,
                TEST_WORKSPACE_NAME.into(),
                connector(&bucket),
                Networking::Offline,
            )
            .await
            .err()
            .unwrap()
            .to_string();

        assert!(error.contains("update shyspace"), "{newer:?}: {error}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_grant_whose_members_differ_from_the_welcomes_group_is_refused() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (enrollment, request) = begin_link(&bob, &dir).await;
    let bobs_key = bob.me();
    *admin.inner.tamper_next_grant.lock().unwrap() = Some(Box::new(move |grant| {
        let newest = grant.grant.history.epochs.last_mut().unwrap();
        newest.members.retain(|member| *member != bobs_key);
    }));
    let welcome = admin
        .add_device(&request.key_package, &request.binding, &vouch(&bob, &request))
        .await
        .unwrap();

    let error = enrollment
        .finish_with(
            welcome,
            TEST_WORKSPACE_NAME.into(),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .err()
        .unwrap()
        .to_string();

    assert!(error.contains("members don't match"), "{error}");
    assert!(!dir.join("shy.db").exists(), "the folder is cleared");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_finds_itself_a_stranger_fails_to_join_and_clears_its_folder() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let phone_key = SecretKey::generate();
    let dir = root.path().join("phone");
    data_dir(&dir).use_identity_for_test(&phone_key).await.unwrap();
    // The phone asks to be Bob's, but the link goes through as Carol's.
    let (enrollment, request) = begin_link(&bob, &dir).await;
    let carols = device_certificate(&carol.inner.identity, &carol.me(), &phone_key, epoch_of(&carol));
    let welcome = admin
        .add_device(&request.key_package, &request.binding, &carols)
        .await
        .unwrap();

    let error = enrollment
        .finish_with(
            welcome,
            TEST_WORKSPACE_NAME.into(),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .err()
        .unwrap()
        .to_string();

    assert!(
        error.contains("didn't link this device to that person"),
        "{error}"
    );
    for database in ["shy.db", "mls.db"] {
        assert!(!dir.join(database).exists(), "{database} is cleared");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_cannot_attach_a_device_to_another_person() {
    let (root, _bucket, admin, bob) = admin_and_bob().await;
    let (_enrollment, request) = begin_link(&bob, &root.path().join("phone")).await;
    let workspace_id = admin.inner.config.workspace_id.clone();
    let epoch = epoch_of(&admin);
    let vouched = |voucher: &SecretKey, epoch: u64| {
        DeviceCertificate::vouch(
            voucher,
            &workspace_id,
            bob.me(),
            request.device,
            epoch,
            request.acceptance.clone(),
        )
        .unwrap()
    };
    // Signed by the admin, who isn't Bob; or dated after the epoch it's for.
    for certificate in [
        vouched(&admin.inner.identity, epoch),
        vouched(&bob.inner.identity, epoch + 1),
    ] {
        let refused = admin
            .add_device(&request.key_package, &request.binding, &certificate)
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("rules every member checks"),
            "{refused:#}"
        );
    }
    // A person the device never agreed to belong to can't vouch at all.
    let stranger = SecretKey::generate();
    let by_a_stranger = DeviceCertificate::vouch(
        &stranger,
        &workspace_id,
        stranger.public(),
        request.device,
        epoch,
        request.acceptance.clone(),
    );
    assert!(by_a_stranger.is_err());
    assert_eq!(epoch_of(&admin), epoch, "nothing was committed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_whose_code_starts_like_a_members_is_refused() {
    let (grace_key, phone_key) = (seeded_key(3504), seeded_key(21786));
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let grace_dir = root.path().join("grace");
    data_dir(&grace_dir)
        .use_identity_for_test(&grace_key)
        .await
        .unwrap();
    let _grace = join(&admin, &grace_dir, &bucket, "Grace", false).await;
    sync_all(&[&admin, &bob]).await;
    let phone_dir = root.path().join("phone");
    data_dir(&phone_dir)
        .use_identity_for_test(&phone_key)
        .await
        .unwrap();
    let (_enrollment, request) = begin_link(&bob, &phone_dir).await;

    let refused = admin
        .add_device(&request.key_package, &request.binding, &vouch(&bob, &request))
        .await
        .unwrap_err();

    assert!(format!("{refused:#}").contains("safety code"), "{refused:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_and_the_devices_it_linked_are_removed_in_one_commit() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let tablet = link_device(&admin, &phone, &root.path().join("tablet"), &bucket).await;
    sync_all(&[&admin, &bob, &phone, &tablet]).await;
    assert_eq!(admin.state().store.person_of(&tablet.me()).unwrap(), bob.me());
    let epoch = epoch_of(&admin);

    admin
        .remove_devices(&[phone.my_device_id(), tablet.my_device_id()])
        .await
        .unwrap();
    for device in [&bob, &phone, &tablet] {
        device.sync().await;
    }

    assert_eq!(epoch_of(&admin), epoch + 1, "one commit");
    assert!(phone.status().removed);
    assert!(tablet.status().removed);
    assert!(!bob.status().removed);
    assert_eq!(epoch_of(&bob), epoch_of(&admin));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_cannot_remove_their_own_person_or_the_device_in_use() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let admins_phone = link_device(&admin, &admin, &root.path().join("phone"), &bucket).await;

    let refused = admin.remove_member(&admins_phone.my_id()).await.unwrap_err();
    assert!(
        refused.to_string().contains("cannot remove themselves"),
        "{refused:#}"
    );
    let refused = admin.remove_devices(&[admin.my_device_id()]).await.unwrap_err();
    assert!(
        refused.to_string().contains("device they're using"),
        "{refused:#}"
    );

    admin
        .remove_devices(&[admins_phone.my_device_id()])
        .await
        .unwrap();
    admins_phone.sync().await;
    assert!(admins_phone.status().removed);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admins_app_refuses_a_sixth_link_in_a_day() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    for round in 0..5 {
        let device = link_device(
            &admin,
            &bob,
            &root.path().join(format!("device-{round}")),
            &bucket,
        )
        .await;
        admin.remove_devices(&[device.my_device_id()]).await.unwrap();
        bob.sync().await;
    }
    let (_enrollment, request) = begin_link(&bob, &root.path().join("sixth")).await;
    let epoch = epoch_of(&admin);

    let refused = admin
        .add_device(&request.key_package, &request.binding, &vouch(&bob, &request))
        .await
        .unwrap_err();

    assert!(refused.to_string().contains("in the last day"), "{refused:#}");
    assert_eq!(epoch_of(&admin), epoch, "nothing was committed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_whose_code_starts_like_a_person_whose_first_device_is_gone_is_refused() {
    let (grace_key, mallory_key) = (seeded_key(3504), seeded_key(21786));
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let grace_dir = root.path().join("grace");
    data_dir(&grace_dir)
        .use_identity_for_test(&grace_key)
        .await
        .unwrap();
    let grace = join(&admin, &grace_dir, &bucket, "Grace", false).await;
    let _phone = link_device(&admin, &grace, &root.path().join("phone"), &bucket).await;
    // Grace's first device is lost; her person lives on in the phone.
    admin.remove_devices(&[grace.my_device_id()]).await.unwrap();

    let mallory_dir = root.path().join("mallory");
    data_dir(&mallory_dir)
        .use_identity_for_test(&mallory_key)
        .await
        .unwrap();
    let invite = admin.create_test_invite("", Duration::from_secs(600)).unwrap();
    let token = invite.token.clone();
    let _joining = start_join(invite, &mallory_dir, &bucket, "Grace", false);
    wait_for_request(&admin, &token).await;

    let refused = admin.approve_invite(&token).await.unwrap_err();

    assert!(format!("{refused:#}").contains("safety code"), "{refused:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_whose_stored_map_was_damaged_recomputes_it_and_follows() {
    let (_root, _bucket, admin, bob, carol, erin, phone) = bob_with_a_phone().await;
    carol.state().store.execute_for_test("DELETE FROM devices");

    admin.remove_member(&erin.my_id()).await.unwrap();
    carol.sync().await;

    assert_eq!(carol.status().error, None);
    assert_eq!(epoch_of(&carol), epoch_of(&admin));
    assert_eq!(carol.state().store.person_of(&phone.public()).unwrap(), bob.me());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_removed_by_a_commit_learns_it_without_the_key() {
    let (_root, _bucket, admin, _bob, _carol, erin, phone) = bob_with_a_phone().await;
    // A map no recompute can mend: a row as if from the grant.
    let stranger = SecretKey::generate();
    let record = DeviceRecord {
        certificate: device_certificate(&stranger, &stranger.public(), &phone, 0).certificate,
        added_epoch: 1,
    };
    erin.state().store.execute_for_test("DELETE FROM devices");
    erin.state()
        .store
        .put_device(&record, DeviceSource::Grant, 0)
        .unwrap();

    admin.remove_member(&erin.my_id()).await.unwrap();
    erin.sync().await;

    assert!(erin.status().removed);
}

/// No version since 0.1.8 writes a commit in a format older than 0.1.8's,
/// such as 0.1.7's format 4, so an admin-signed one can only be tampering:
/// it never verifies, and nobody is told to update.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_in_an_older_format_is_never_followed() {
    let (_root, bucket, admin, bob) = admin_and_bob().await;
    let from_epoch = epoch_of(&bob);
    for format in [4, commit::OLDEST_COMMIT_FORMAT - 1] {
        let older = commit::sign_in_format(&signing_keys(&admin), from_epoch, format, DEVICE_RULES).unwrap();
        let refused = commit::verify(&older, from_epoch, &signer_of(&admin.inner.identity)).unwrap_err();
        assert!(
            refused.to_string().contains("older version of shyspace"),
            "format {format}: {refused:#}"
        );
        bucket.put_commit(from_epoch, older).await.unwrap();
        bob.sync().await;
        assert!(!bob.status().needs_update, "format {format}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_commit_in_a_newer_format_or_under_newer_rules_asks_for_an_update() {
    for newer in [Newer::Format, Newer::Rules] {
        let (_root, bucket, admin, bob) = admin_and_bob().await;
        let from_epoch = epoch_of(&bob);
        bucket
            .put_commit(from_epoch, newer.commit(&admin, from_epoch))
            .await
            .unwrap();

        bob.sync().await;

        let status = bob.status();
        assert!(status.needs_update, "{newer:?}");
        assert_eq!(status.needs_update_from, vec![admin.my_id()]);
        assert_eq!(epoch_of(&bob), from_epoch);
    }
}

#[derive(Debug, Clone, Copy)]
enum Newer {
    Format,
    Rules,
}

impl Newer {
    fn commit(self, admin: &Workspace, from_epoch: u64) -> Vec<u8> {
        match self {
            Newer::Format => commit::in_a_newer_format(b"anything").unwrap(),
            Newer::Rules => commit::sign_in_format(
                &signing_keys(admin),
                from_epoch,
                commit::COMMIT_FORMAT,
                DEVICE_RULES + 1,
            )
            .unwrap(),
        }
    }
}

/// Nobody can check a newer format's signature, so anyone who can write
/// the bucket can put one in the next slot. It may ask for an update, but
/// the admin's next commit replaces it and is followed.
#[tokio::test(flavor = "multi_thread")]
async fn a_fake_commit_in_a_newer_format_does_not_stop_a_member_following() {
    let (_root, bucket, admin, bob) = admin_and_bob().await;
    let from_epoch = epoch_of(&bob);
    bucket
        .put_commit(from_epoch, Newer::Format.commit(&admin, from_epoch))
        .await
        .unwrap();
    bob.sync().await;

    admin.commit_keys_only().await.unwrap();
    bob.sync().await;

    assert_eq!(epoch_of(&bob), from_epoch + 1);
    assert_eq!(bob.status().error, None);
    assert!(!bob.status().needs_update);
}

/// The admin's app clears its next commit slot of anything it didn't put
/// there, so a fake newer-format commit holds members up only until the
/// admin's 10-minute duties, not its next commit.
#[tokio::test(flavor = "multi_thread")]
async fn the_admin_clears_a_fake_commit_from_its_next_slot() {
    let (_root, bucket, admin, bob) = admin_and_bob().await;
    let from_epoch = epoch_of(&admin);
    bucket
        .put_commit(from_epoch, Newer::Format.commit(&admin, from_epoch))
        .await
        .unwrap();
    bob.sync().await;
    assert!(bob.status().needs_update);

    admin.sync().await;
    bob.sync().await;

    assert!(bucket.commit(from_epoch).await.unwrap().is_none());
    assert!(!bob.status().needs_update);
    assert_eq!(bob.status().error, None);
    assert_eq!(epoch_of(&bob), from_epoch);
}

/// A commit under newer rules with the admin's whole signature can only
/// come from a device holding the admin's key, so the admin leaves that in
/// its next slot too.
#[tokio::test(flavor = "multi_thread")]
async fn the_admin_never_clears_a_commit_under_newer_rules_it_signed() {
    let (_root, bucket, admin, _bob) = admin_and_bob().await;
    let from_epoch = epoch_of(&admin);
    let newer = Newer::Rules.commit(&admin, from_epoch);
    bucket.put_commit(from_epoch, newer.clone()).await.unwrap();

    admin.sync().await;

    let left = bucket.commit(from_epoch).await.unwrap();
    assert_eq!(left.as_deref(), Some(newer.as_slice()));
    let error = admin.status().error.unwrap_or_default();
    assert!(error.contains("another device is acting as admin"), "{error}");
}

/// The check runs only every 10 minutes, but its warning stays up in
/// between, until a later check finds the slot changed.
#[tokio::test(flavor = "multi_thread")]
async fn the_warning_of_another_admin_device_stays_until_the_slot_changes() {
    let (_root, bucket, admin, _bob) = admin_and_bob().await;
    let from_epoch = epoch_of(&admin);
    bucket
        .put_commit(from_epoch, Newer::Rules.commit(&admin, from_epoch))
        .await
        .unwrap();
    admin.sync().await;

    admin.check().await;
    admin.check().await;

    let error = admin.status().error.unwrap_or_default();
    assert!(error.contains("another device is acting as admin"), "{error}");

    bucket.delete_commit(from_epoch).await.unwrap();
    admin.sync().await;

    assert_eq!(admin.status().error, None);
}

/// Writing over a commit made with the admin's key that this device never
/// made could leave members who followed it and members who didn't in
/// different groups, so the admin makes no commit of its own while one is
/// there, and goes on once it is gone.
#[tokio::test(flavor = "multi_thread")]
async fn the_admin_makes_no_commit_while_another_device_acts_as_admin() {
    let (_root, bucket, admin, bob) = admin_and_bob().await;
    let from_epoch = epoch_of(&admin);
    let others = commit::sign_in_format(
        &signing_keys(&admin),
        from_epoch,
        commit::COMMIT_FORMAT,
        DEVICE_RULES,
    )
    .unwrap();
    bucket.put_commit(from_epoch, others.clone()).await.unwrap();

    let refused = admin.remove_member(&bob.my_id()).await.unwrap_err();

    assert!(
        format!("{refused:#}").contains("another device is acting as admin"),
        "{refused:#}"
    );
    assert_eq!(epoch_of(&admin), from_epoch);
    let left = bucket.commit(from_epoch).await.unwrap();
    assert_eq!(left.as_deref(), Some(others.as_slice()));

    bucket.delete_commit(from_epoch).await.unwrap();
    admin.remove_member(&bob.my_id()).await.unwrap();
    assert!(epoch_of(&admin) > from_epoch);
}

/// Anyone with the bucket keys, a member about to be removed too, can put
/// an object in the admin's next slot that a plain GET is refused. The
/// admin can't tell whose it is, so it still commits, writing over it.
#[tokio::test(flavor = "multi_thread")]
async fn a_slot_the_admin_cant_read_doesnt_stop_its_commits() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    let from_epoch = epoch_of(&admin);
    store
        .plant_unreadable(&format!("mls/commit/{from_epoch:020}"), b"junk")
        .await;

    admin.remove_member(&bob.my_id()).await.unwrap();

    assert!(epoch_of(&admin) > from_epoch);
}

/// A read of its next slot that fails on the way proves nothing about what
/// is there, so the admin waits and tries again rather than write over what
/// may be another admin device's commit.
#[tokio::test(flavor = "multi_thread")]
async fn the_admin_waits_out_a_failed_read_of_its_next_slot() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    let from_epoch = epoch_of(&admin);
    store
        .fail_next_get_of
        .lock()
        .unwrap()
        .insert(format!("mls/commit/{from_epoch:020}"));

    assert!(admin.remove_member(&bob.my_id()).await.is_err());
    assert_eq!(epoch_of(&admin), from_epoch);

    admin.remove_member(&bob.my_id()).await.unwrap();
    assert!(epoch_of(&admin) > from_epoch);
}

/// A restore from an old snapshot, made possible by deleting the commit
/// after it, leaves the restored admin without a saved commit for the slot
/// its lost device filled. Once a member puts that commit back, the
/// restored admin never clears it, and says that another device acted as
/// admin.
#[tokio::test(flavor = "multi_thread")]
async fn the_admin_never_clears_a_commit_it_signed() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let old_snapshot = bucket.recovery_snapshot().await.unwrap().unwrap();
    let from_epoch = epoch_of(&admin);
    join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob]).await;
    let real = bucket.commit(from_epoch).await.unwrap().unwrap();
    drop(admin);
    bucket.put_recovery_snapshot(old_snapshot.to_vec()).await.unwrap();
    bucket.delete_commit(from_epoch).await.unwrap();
    let restored = Workspace::restore_with(
        &data_dir(&root.path().join("ada-restored")),
        &kit,
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();
    bucket.put_commit(from_epoch, real.to_vec()).await.unwrap();

    restored.sync().await;

    assert_eq!(bucket.commit(from_epoch).await.unwrap(), Some(real));
    let error = restored.status().error.unwrap_or_default();
    assert!(error.contains("another device is acting as admin"), "{error}");
}

/// A next slot the admin can't clear doesn't keep it from putting back the
/// commits members follow.
#[tokio::test(flavor = "multi_thread")]
async fn a_slot_the_admin_cant_clear_doesnt_hold_up_repairs() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket, admin, _bob, _carol) = on_a_flaky_store(root.path()).await;
    let from_epoch = epoch_of(&admin);
    let earlier = from_epoch - 1;
    bucket.delete_commit(earlier).await.unwrap();
    bucket
        .put_commit(from_epoch, Newer::Format.commit(&admin, from_epoch))
        .await
        .unwrap();
    *store.refuse_deletes_under.lock().unwrap() = Some("mls/commit/".into());

    admin.sync().await;

    assert!(bucket.commit(earlier).await.unwrap().is_some(), "put back");
    assert!(
        bucket.commit(from_epoch).await.unwrap().is_some(),
        "couldn't be cleared"
    );
}

/// A commit the admin saved but couldn't merge yet is its own, wherever it
/// came from: the slot it is in is never cleared.
#[tokio::test(flavor = "multi_thread")]
async fn the_admin_keeps_its_saved_commit_in_its_next_slot() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let from_epoch = epoch_of(&admin);
    fail_mls_writes(&admin, MERGES_FIRST_WRITE);
    assert!(admin.remove_member(&carol.my_id()).await.is_err());
    let saved = admin.state().store.commit_record(from_epoch).unwrap().unwrap();
    bucket.put_commit(from_epoch, saved.clone()).await.unwrap();

    admin.sync().await;

    assert_eq!(epoch_of(&admin), from_epoch, "the merge still fails");
    assert_eq!(
        bucket.commit(from_epoch).await.unwrap().unwrap().as_ref(),
        saved.as_slice()
    );
    allow_mls_writes(&admin);
    admin.sync().await;
    bob.sync().await;
    assert_eq!(epoch_of(&bob), from_epoch + 1);
}

/// Junk copies of an op this device already applied fail on their own: the
/// stored op, a large hybrid one maybe, is never opened for them.
#[tokio::test(flavor = "multi_thread")]
async fn junk_copies_of_an_applied_op_never_open_the_stored_one() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let rename = Forger::new(&bob).seal(Op::ChannelRename {
        id: general,
        name: "renamed".into(),
    });
    admin.receive(rename.clone()).unwrap();
    let opened_before = crypto::OPENED.with(std::cell::Cell::get);

    let copies: u8 = 3;
    for byte in 0..copies {
        let junk = Envelope {
            ciphertext: vec![byte; rename.ciphertext.len()],
            ..rename.clone()
        };
        assert!(admin.receive(junk).is_err());
    }

    let opened = crypto::OPENED.with(std::cell::Cell::get) - opened_before;
    assert_eq!(opened, usize::from(copies), "only the copies");
}

/// Anyone who can write the bucket can put an envelope in the admin's log
/// whose clear header claims a newer format, with nothing behind it. Past
/// the admin's next change it proves nothing, so a restore goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_newer_format_claim_far_ahead_in_the_admins_log_doesnt_stop_a_restore() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob]).await;
    let mut forger = Forger::new(&admin);
    forger.next_seq += 5;
    let real = forger.seal(Op::Message {
        id: crate::ops::new_owned_id(&admin.me()),
        channel: general,
        text: "never sent".into(),
        reply_to: None,
    });
    let planted = in_a_newer_format(Envelope {
        ciphertext: b"anything at all".to_vec(),
        ..real
    });
    bucket.put_segment(&[planted]).await.unwrap();
    drop(admin);

    let restored = Workspace::restore_with(
        &data_dir(&root.path().join("ada-restored")),
        &kit,
        connector(&bucket),
        Networking::Offline,
    )
    .await;

    assert!(restored.is_ok(), "{:#}", restored.err().unwrap());
}

/// The admin's lost device may have run a newer version and committed in
/// its format. This version can't tell that from a fake, and restoring past
/// it would commit into a slot members already followed (and clear it), so
/// any newer-format commit from the snapshot's epoch on refuses the restore,
/// before anything is written.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_past_a_commit_in_a_newer_format_is_refused() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let epoch = epoch_of(&admin);
    let newer = Newer::Format.commit(&admin, epoch);
    drop(admin);

    // In the next slot, or only a later one if the next was deleted.
    for slot in [epoch, epoch + 1] {
        bucket.put_commit(slot, newer.clone()).await.unwrap();
        let dir = root.path().join(format!("ada-new-laptop-{slot}"));

        let refused = Workspace::restore_with(&data_dir(&dir), &kit, connector(&bucket), Networking::Offline)
            .await
            .err()
            .unwrap();

        assert!(
            format!("{refused:#}").contains("update shyspace, then restore"),
            "{refused:#}"
        );
        assert!(!dir.exists(), "nothing is written");
        assert_eq!(
            bucket.commit(slot).await.unwrap().as_deref(),
            Some(newer.as_slice())
        );
        bucket.delete_commit(slot).await.unwrap();
    }
}

/// Only the admin's whole signature makes newer rules a reason to stop:
/// one forged by someone who broke Ed25519 is junk.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_under_newer_rules_with_a_forged_signature_is_ignored() {
    let (_root, bucket, admin, bob) = admin_and_bob().await;
    let from_epoch = epoch_of(&bob);
    let forged = SigningKeys::forged(&admin.inner.identity, &bob.inner.identity);
    let fake = commit::sign_in_format(&forged, from_epoch, commit::COMMIT_FORMAT, DEVICE_RULES + 1).unwrap();
    bucket.put_commit(from_epoch, fake).await.unwrap();

    bob.sync().await;

    assert!(!bob.status().needs_update);
    admin.commit_keys_only().await.unwrap();
    bob.sync().await;
    assert_eq!(epoch_of(&bob), from_epoch + 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn recomputing_the_device_map_from_commits_gives_the_same_table() {
    let (root, bucket, admin, bob, carol, erin, _phone) = bob_with_a_phone().await;
    let tablet = SecretKey::generate();
    let from_epoch = epoch_of(&admin);
    let certificate = device_certificate(&carol.inner.identity, &carol.me(), &tablet, from_epoch);
    let (_, signed) = stage_device_add_unchecked(
        &admin,
        &tablet,
        &root.path().join("t"),
        &[certificate],
        MapKeyChoice::Admins,
    );
    bucket.put_commit(from_epoch, signed).await.unwrap();
    sync_all(&[&bob, &carol, &erin]).await;
    let before = erin.state().store.device_records().unwrap();
    assert_eq!(before.len(), 2);

    erin.state()
        .store
        .recompute_device_map(TEST_WORKSPACE_ID, &admin.me())
        .unwrap();

    assert_eq!(erin.state().store.device_records().unwrap(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn private_writes_wait_while_a_removals_rebuild_is_pending() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let general = channel_id(&admin, "general");
    // Only a device that knows a channel writes into it.
    carol.sync().await;
    carol
        .send_message(&general, "sent just before the removal", None)
        .unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let plans = bob.create_private_channel("plans", &[admin.my_id()]).unwrap();
    let mut freeze = frozen_at_last_seq(&admin, &carol.me());
    freeze.last_seq -= 1;
    let from_epoch = epoch_of(&admin);
    let binding = lists_binding(&admin, from_epoch, &[freeze]);
    let (_, removal) = stage_removal_unchecked(&admin, &carol.me(), &binding, &[freeze]);
    bucket
        .put_commit(
            from_epoch,
            wrap_as_admin(&admin, from_epoch, removal, vec![freeze]),
        )
        .await
        .unwrap();
    bob.state().store.execute_for_test(
        "CREATE TRIGGER failing BEFORE DELETE ON messages BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
    );
    bob.sync().await;

    let ops_before = bob.state().store.last_seq(&bob.me()).unwrap();
    let refusals = [
        bob.send_message(&plans, "secret", None).map(drop),
        bob.rotate_private_channel_key(&plans),
        bob.create_private_channel("more plans", &[admin.my_id()])
            .map(drop),
    ];
    for refused in refusals {
        let refused = refused.unwrap_err();
        assert!(
            refused.to_string().contains("private channels wait"),
            "{refused:#}"
        );
    }
    // Not even a key grant ahead of the refused op.
    assert_eq!(bob.state().store.last_seq(&bob.me()).unwrap(), ops_before);
    bob.send_message(&general, "public goes on", None).unwrap();

    bob.state().store.execute_for_test("DROP TRIGGER failing");
    bob.sync().await;
    bob.send_message(&plans, "secret", None).unwrap();
}

// ---- Certificates that count as strangers, as every member sees them ----

/// A device going online reads who is in the workspace before its network
/// starts. Someone removed meanwhile must not get in.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_removed_while_a_device_goes_online_cant_connect_to_it() {
    let (_root, _bucket, admin, bob, carol) = bob_and_carol().await;
    let (going, resume) = going_online_held(&bob).await;

    admin.remove_member(&carol.my_id()).await.unwrap();
    bob.sync().await;
    resume.send(()).unwrap();
    going.await.unwrap().unwrap();

    let net = bob.net().expect("Bob went online");
    assert!(!net.admits(&carol.me()), "Carol was let in after her removal");
    assert!(net.admits(&admin.me()));
}

/// Bob and Carol in Ada's workspace, all up to date.
async fn bob_and_carol() -> (tempfile::TempDir, Bucket, Workspace, Workspace, Workspace) {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    (root, bucket, admin, bob, carol)
}

/// The admin's app adds `device` with `certificates`, skipping its own
/// checks. Every member follows the commit; returns `device`'s person as
/// each of them (the admin first) then sees it.
async fn added_with(
    root: &std::path::Path,
    bucket: &Bucket,
    admin: &Workspace,
    members: &[&Workspace],
    device: &SecretKey,
    certificates: &[CarriedCertificate],
) -> Vec<iroh::PublicKey> {
    let from_epoch = epoch_of(admin);
    let dir = root.join(format!(
        "device-{}",
        &crate::views::member_id(&device.public())[..8]
    ));
    let (_, signed) = stage_device_add_unchecked(admin, device, &dir, certificates, MapKeyChoice::Admins);
    bucket.put_commit(from_epoch, signed).await.unwrap();
    for member in members {
        member.sync().await;
        assert_eq!(member.status().error, None);
        assert_eq!(epoch_of(member), from_epoch + 1, "the commit is followed");
    }
    std::iter::once(admin)
        .chain(members.iter().copied())
        .map(|member| member.state().store.person_of(&device.public()).unwrap())
        .collect()
}

fn is_a_stranger_everywhere(persons: &[iroh::PublicKey], device: &SecretKey) -> bool {
    persons.iter().all(|person| *person == device.public())
}

type Alteration = Box<dyn Fn(&mut CarriedCertificate)>;

/// Each alteration passes every other rule (the voucher is still one of
/// Bob's devices, the certificate still names the added leaf), so only the
/// signatures can stop it.
#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_altered_after_signing_counts_as_a_stranger() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let laptop = link_device(&admin, &bob, &root.path().join("laptop"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &laptop]).await;
    let bobs_laptop = laptop.me();
    let alterations: [Alteration; 8] = [
        Box::new(|carried| carried.certificate.epoch -= 1),
        Box::new(move |carried| carried.certificate.voucher = bobs_laptop),
        Box::new(|carried| carried.certificate.voucher_signature[0] ^= 1),
        Box::new(|carried| carried.certificate.device_signature[0] ^= 1),
        Box::new(|carried| carried.halves.voucher.ml_dsa[0] ^= 1),
        Box::new(|carried| carried.halves.device.ml_dsa[0] ^= 1),
        Box::new(|carried| carried.halves.voucher.ml_dsa.clear()),
        Box::new(|carried| carried.halves.device.ml_dsa_public.clear()),
    ];
    for alter in alterations {
        let phone = SecretKey::generate();
        let mut certificate = device_certificate(&bob.inner.identity, &bob.me(), &phone, epoch_of(&admin));
        alter(&mut certificate);
        let persons = added_with(
            root.path(),
            &bucket,
            &admin,
            &[&bob, &carol],
            &phone,
            &[certificate],
        )
        .await;
        assert!(is_a_stranger_everywhere(&persons, &phone), "{persons:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_for_another_person_or_device_counts_as_a_stranger() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let alterations: [fn(&mut DeviceCertificate, &Workspace); 2] = [
        // The voucher isn't one of Carol's devices.
        |certificate, carol| certificate.person = carol.me(),
        // It names no leaf the commit adds.
        |certificate, _| certificate.device = SecretKey::generate().public(),
    ];
    for alter in alterations {
        let phone = SecretKey::generate();
        let mut certificate = device_certificate(&bob.inner.identity, &bob.me(), &phone, epoch_of(&admin));
        alter(&mut certificate.certificate, &carol);
        let persons = added_with(
            root.path(),
            &bucket,
            &admin,
            &[&bob, &carol],
            &phone,
            &[certificate],
        )
        .await;
        assert!(is_a_stranger_everywhere(&persons, &phone), "{persons:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_from_another_workspace_counts_as_a_stranger() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = SecretKey::generate();
    let elsewhere = "fedcba9876543210";
    let acceptance = crate::membership::device::accept(&phone, elsewhere, &bob.me()).unwrap();
    let certificate = DeviceCertificate::vouch(
        &bob.inner.identity,
        elsewhere,
        bob.me(),
        phone.public(),
        epoch_of(&admin),
        acceptance,
    )
    .unwrap();

    let persons = added_with(
        root.path(),
        &bucket,
        &admin,
        &[&bob, &carol],
        &phone,
        &[certificate],
    )
    .await;

    assert!(is_a_stranger_everywhere(&persons, &phone), "{persons:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_replayed_for_another_key_counts_as_a_stranger() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let certified = SecretKey::generate();
    let certificate = device_certificate(&bob.inner.identity, &bob.me(), &certified, epoch_of(&admin));
    let other = SecretKey::generate();

    let persons = added_with(
        root.path(),
        &bucket,
        &admin,
        &[&bob, &carol],
        &other,
        &[certificate],
    )
    .await;

    assert!(is_a_stranger_everywhere(&persons, &other), "{persons:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_older_than_four_epochs_or_from_the_future_counts_as_a_stranger() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let stale_from = epoch_of(&admin);
    for name in ["Dan", "Eve", "Fay", "Gus", "Hal"] {
        join(&admin, &root.path().join(name), &bucket, name, false).await;
    }
    sync_all(&[&admin, &bob, &carol]).await;
    assert!(epoch_of(&admin) >= stale_from + 5);
    // Each commit moves the epoch on, so each date is taken just before.
    let dates: [fn(u64) -> u64; 2] = [|now| now - 5, |now| now + 1];
    for date in dates {
        let epoch = date(epoch_of(&admin));
        let phone = SecretKey::generate();
        let certificate = device_certificate(&bob.inner.identity, &bob.me(), &phone, epoch);
        let persons = added_with(
            root.path(),
            &bucket,
            &admin,
            &[&bob, &carol],
            &phone,
            &[certificate],
        )
        .await;
        assert!(
            is_a_stranger_everywhere(&persons, &phone),
            "epoch {epoch}: {persons:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sixth_device_counts_as_a_stranger() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    for round in 0..5 {
        let device = SecretKey::generate();
        let certificate = device_certificate(&bob.inner.identity, &bob.me(), &device, epoch_of(&admin));
        let persons = added_with(
            root.path(),
            &bucket,
            &admin,
            &[&bob, &carol],
            &device,
            &[certificate],
        )
        .await;
        match round {
            // Bob's first device and four more make five.
            0..4 => assert!(persons.iter().all(|person| *person == bob.me()), "{persons:?}"),
            _ => assert!(is_a_stranger_everywhere(&persons, &device), "{persons:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_whose_person_is_a_linked_device_or_an_unknown_key_counts_as_a_stranger() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = SecretKey::generate();
    let certificate = device_certificate(&bob.inner.identity, &bob.me(), &phone, epoch_of(&admin));
    added_with(
        root.path(),
        &bucket,
        &admin,
        &[&bob, &carol],
        &phone,
        &[certificate],
    )
    .await;
    let unknown = SecretKey::generate();
    for (voucher, person) in [(&phone, phone.public()), (&unknown, unknown.public())] {
        let tablet = SecretKey::generate();
        let certificate = device_certificate(voucher, &person, &tablet, epoch_of(&admin));
        let persons = added_with(
            root.path(),
            &bucket,
            &admin,
            &[&bob, &carol],
            &tablet,
            &[certificate],
        )
        .await;
        assert!(is_a_stranger_everywhere(&persons, &tablet), "{persons:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_was_a_member_cannot_come_back_as_someones_device() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let carols_key = carol.inner.identity.clone();
    admin.remove_member(&carol.my_id()).await.unwrap();
    sync_all(&[&admin, &bob]).await;
    let certificate = device_certificate(&bob.inner.identity, &bob.me(), &carols_key, epoch_of(&admin));

    let persons = added_with(root.path(), &bucket, &admin, &[&bob], &carols_key, &[certificate]).await;

    assert!(is_a_stranger_everywhere(&persons, &carols_key), "{persons:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_cannot_claim_a_newcomers_key_as_their_device() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let newcomer = SecretKey::generate();
    // The newcomer agreed to be Carol's, not Bob's.
    let mut certificate = device_certificate(&bob.inner.identity, &bob.me(), &newcomer, epoch_of(&admin));
    let for_carol = HybridSignature::from_bytes(
        &crate::membership::device::accept(&newcomer, &admin.inner.config.workspace_id, &carol.me()).unwrap(),
    )
    .unwrap();
    (
        certificate.certificate.device_signature,
        certificate.halves.device,
    ) = for_carol.into_halves();

    let persons = added_with(
        root.path(),
        &bucket,
        &admin,
        &[&bob, &carol],
        &newcomer,
        &[certificate],
    )
    .await;

    assert!(is_a_stranger_everywhere(&persons, &newcomer), "{persons:?}");
}

/// Someone who broke Ed25519 can sign as Bob's device or as the new device,
/// but only with an ML-DSA key of their own. The certificate then names
/// that key's hash, which isn't the pin the group holds, so it counts for
/// no one.
#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_with_a_forged_ed25519_half_counts_as_a_stranger() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let workspace_id = admin.inner.config.workspace_id.clone();
    let forger = SecretKey::generate();
    for forged_part in ["voucher", "device"] {
        let phone = SecretKey::generate();
        let (voucher_keys, device_keys) = match forged_part {
            "voucher" => (
                SigningKeys::forged(&bob.inner.identity, &forger),
                SigningKeys::derive(&phone).unwrap(),
            ),
            _ => (signing_keys(&bob), SigningKeys::forged(&phone, &forger)),
        };
        let acceptance =
            crate::membership::device::accept_as(&device_keys, &workspace_id, &bob.me()).unwrap();
        let certificate = DeviceCertificate::vouch_as(
            &voucher_keys,
            &workspace_id,
            bob.me(),
            phone.public(),
            epoch_of(&admin),
            acceptance,
        )
        .unwrap();
        certificate.verify(&workspace_id).unwrap();

        let persons = added_with(
            root.path(),
            &bucket,
            &admin,
            &[&bob, &carol],
            &phone,
            &[certificate],
        )
        .await;

        assert!(
            is_a_stranger_everywhere(&persons, &phone),
            "{forged_part}: {persons:?}"
        );
    }
}

/// The admin's app binds each certificate's ML-DSA halves into the MLS
/// commit, so a wrapper around the same commit with halves that fail can't
/// make some members count a device that others don't.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrapper_with_other_certificate_halves_is_ignored() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = SecretKey::generate();
    let from_epoch = epoch_of(&admin);
    let certificate = device_certificate(&bob.inner.identity, &bob.me(), &phone, from_epoch);
    let (_, genuine) = stage_device_add_unchecked(
        &admin,
        &phone,
        &root.path().join("phone"),
        std::slice::from_ref(&certificate),
        MapKeyChoice::Admins,
    );
    let mls_commit = commit::verify(&genuine, from_epoch, &signer_of(&admin.inner.identity))
        .unwrap()
        .commit;
    let mut broken = certificate.clone();
    broken.halves.voucher.ml_dsa[0] ^= 1;
    let key = admin.state().store.epoch_key(from_epoch).unwrap().unwrap();
    let rewrapped = commit::sign(
        &signing_keys(&admin),
        &key,
        from_epoch,
        mls_commit,
        Vec::new(),
        &[broken],
    )
    .unwrap();

    bucket.put_commit(from_epoch, rewrapped).await.unwrap();
    bob.sync().await;
    assert_eq!(epoch_of(&bob), from_epoch);
    assert!(bob.status().error.unwrap().contains("invalid commit"));

    bucket.put_commit(from_epoch, genuine).await.unwrap();
    sync_all(&[&bob, &carol]).await;
    for member in [&bob, &carol] {
        assert_eq!(epoch_of(member), from_epoch + 1);
        assert_eq!(member.state().store.person_of(&phone.public()).unwrap(), bob.me());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_demoted_device_cannot_be_bound_by_a_later_commit() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = SecretKey::generate();
    let forged = device_certificate(&admin.inner.identity, &bob.me(), &phone, epoch_of(&admin));
    let persons = added_with(root.path(), &bucket, &admin, &[&bob, &carol], &phone, &[forged]).await;
    assert!(is_a_stranger_everywhere(&persons, &phone));

    // A valid certificate for it, in the next commit that adds a device.
    let tablet = SecretKey::generate();
    let valid = device_certificate(&bob.inner.identity, &bob.me(), &phone, epoch_of(&admin));
    let tablets = device_certificate(&bob.inner.identity, &bob.me(), &tablet, epoch_of(&admin));
    let tablets_person = added_with(
        root.path(),
        &bucket,
        &admin,
        &[&bob, &carol],
        &tablet,
        &[valid, tablets],
    )
    .await;
    assert!(
        tablets_person.iter().all(|person| *person == bob.me()),
        "the tablet did become Bob's"
    );

    for member in [&admin, &bob, &carol] {
        assert_eq!(
            member.state().store.person_of(&phone.public()).unwrap(),
            phone.public()
        );
    }
}

// ---- Removing devices, and the gaps the docs name ----

/// Whether `member` shows a message with `text` in `channel`.
fn shows(member: &Workspace, channel: &str, text: &str) -> bool {
    member
        .messages(channel, None, 50)
        .unwrap()
        .iter()
        .any(|message| message.text == text)
}

/// A message `device` seals as its next op, with the epoch key it holds.
fn written_by(device: &Workspace, channel: &str, text: &str) -> crate::ops::Envelope {
    Forger::new(device).seal(Op::Message {
        id: crate::ops::new_owned_id(&device.me()),
        channel: channel.to_owned(),
        text: text.into(),
        reply_to: None,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_keeps_working_until_the_admin_commits_its_removal() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob, &carol, &phone]).await;

    // Stolen, and not removed yet: its writes count as Bob's.
    phone.send_message(&general, "before the removal", None).unwrap();
    sync_all(&[&admin, &carol, &phone]).await;
    assert!(shows(&carol, &general, "before the removal"));

    // Sealed while it still holds the epoch key, delivered after.
    let late = written_by(&phone, &general, "after the removal");
    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &carol]).await;
    phone.sync().await;
    assert!(phone.status().removed);
    // Refused outright or kept out of the views: either way it never shows.
    let _ = carol.receive(late);
    assert!(!shows(&carol, &general, "after the removal"));
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_a_removed_device_sent_just_before_removal_are_undone() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob, &carol, &phone]).await;
    let before = phone.state().store.last_seq(&phone.me()).unwrap();
    phone
        .send_message(&general, "sent live just before", None)
        .unwrap();
    // It reaches Carol live, but not the admin or the bucket.
    for envelope in phone.state().store.envelopes_after(&phone.me(), before).unwrap() {
        carol.receive(envelope).unwrap();
    }
    assert!(shows(&carol, &general, "sent live just before"));

    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    carol.sync().await;

    assert!(!shows(&carol, &general, "sent live just before"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_cannot_write_while_its_siblings_can() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob, &carol, &phone]).await;

    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    // With the epoch key it still holds, past where its log was frozen.
    let late = written_by(&phone, &general, "from the removed phone");
    let _ = carol.receive(late);
    bob.send_message(&general, "from the laptop", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    assert!(!shows(&carol, &general, "from the removed phone"));
    assert!(shows(&carol, &general, "from the laptop"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_persons_second_device_cannot_backdate_ops() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob, &carol, &phone]).await;

    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &carol]).await;
    let _ = carol.receive(written_by(&phone, &general, "backdated by the phone"));

    assert!(!shows(&carol, &general, "backdated by the phone"));
    assert!(
        carol
            .state()
            .store
            .frozen_last_seq(&phone.me())
            .unwrap()
            .is_some()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_persons_removed_first_device_cannot_speak_for_them_again() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob, &carol, &phone]).await;

    admin.remove_devices(&[bob.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &carol, &phone]).await;
    let _ = carol.receive(written_by(&bob, &general, "from the lost laptop"));
    phone.send_message(&general, "from the phone", None).unwrap();
    sync_all(&[&admin, &carol, &phone]).await;

    assert!(!shows(&carol, &general, "from the lost laptop"));
    let from_phone = carol
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .find(|message| message.text == "from the phone")
        .unwrap();
    assert_eq!(from_phone.author, bob.my_id(), "the phone still speaks for Bob");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_stays_its_persons_after_its_voucher_is_removed() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let tablet = link_device(&admin, &phone, &root.path().join("tablet"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &phone, &tablet]).await;

    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob, &carol, &tablet]).await;

    for member in [&admin, &bob, &carol, &tablet] {
        assert_eq!(member.state().store.person_of(&tablet.me()).unwrap(), bob.me());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_added_again_stays_frozen() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob, &carol, &phone]).await;
    let phone_key = phone.inner.identity.clone();
    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let frozen_at = carol
        .state()
        .store
        .frozen_last_seq(&phone_key.public())
        .unwrap()
        .unwrap();

    let certificate = device_certificate(&bob.inner.identity, &bob.me(), &phone_key, epoch_of(&admin));
    let persons = added_with(
        root.path(),
        &bucket,
        &admin,
        &[&bob, &carol],
        &phone_key,
        &[certificate],
    )
    .await;

    // Its old record stands, and the new certificate counts for nothing.
    assert!(persons.iter().all(|person| *person == bob.me()), "{persons:?}");
    // Its log stays frozen where it was, even in the new epoch.
    let (epoch, key) = current_key(&carol);
    let body = OpBody {
        lamport: 99_000,
        timestamp_ms: now_ms().unwrap(),
        op: Op::Message {
            id: crate::ops::new_owned_id(&phone_key.public()),
            channel: general.clone(),
            text: "back again".into(),
            reply_to: None,
        },
    };
    let _ = carol.receive(seal_as(&phone_key, &key, epoch, frozen_at + 1, &body).unwrap());
    assert!(!shows(&carol, &general, "back again"));
}

#[tokio::test(flavor = "multi_thread")]
async fn known_gap_members_see_how_many_devices_a_person_has_and_which_wrote() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob, &carol, &phone]).await;
    phone.send_message(&general, "from the phone", None).unwrap();
    sync_all(&[&admin, &carol, &phone]).await;

    assert_eq!(
        carol.state().store.devices_of(&bob.me()).unwrap(),
        [bob.me(), phone.me()]
    );
    let shown = carol
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .find(|message| message.text == "from the phone")
        .unwrap();
    assert_eq!(shown.device, phone.my_device_id());
}

/// A changed admin app can't end a current member's log for a newcomer,
/// nor move where a removed one's ends: the only freezes a grant brings are
/// those the device map's digest covers, so either stops the join before
/// anything is stored.
#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_takes_no_freeze_the_device_map_doesnt_cover() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    admin.remove_member(&carol.my_id()).await.unwrap();
    sync_all(&[&admin, &bob]).await;
    let (bobs_key, carols_key) = (bob.me(), carol.me());
    let bobs_last = bob.state().store.last_seq(&bobs_key).unwrap();
    let epoch = epoch_of(&admin);
    type Tamper = Box<dyn FnOnce(&mut crate::membership::invite::GrantWithDevices) + Send>;
    let freezing_bob: Tamper = Box::new(move |grant| {
        grant.bound_frozen.push(BoundFreeze {
            member: bobs_key,
            last_seq: bobs_last,
            hybrid_count: 0,
            epoch,
        });
    });
    let moving_carols: Tamper = Box::new(move |grant| {
        for freeze in &mut grant.bound_frozen {
            if freeze.member == carols_key {
                freeze.last_seq += 1;
            }
        }
    });

    for (attempt, tamper) in [("freezing", freezing_bob), ("moving", moving_carols)] {
        let (dir, joined) =
            join_with_tampered_grant(&admin, &root.path().join(attempt), &bucket, tamper).await;
        assert_join_refused_and_cleared(&dir, joined);
    }

    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    let frozen = |member: &Workspace, key| member.state().store.frozen_last_seq(&key).unwrap();
    assert_eq!(frozen(&dave, carols_key), frozen(&admin, carols_key));
    assert_eq!(frozen(&dave, bobs_key), None);
}

/// Dave joins after Bob and Carol with a grant whose history `tamper`
/// changed (given Bob's key) before the epoch Dave joins at: the digest
/// covers those epochs, so the join is refused and leaves nothing.
async fn refuse_a_grant_with_earlier_epochs_changed(
    tamper: impl FnOnce(&mut Vec<crate::membership::keyring::KeyringEntry>, iroh::PublicKey) + Send + 'static,
) {
    let (root, bucket, admin, bob, _carol) = bob_and_carol().await;
    let bobs_key = bob.me();

    let (refused, has_left_a_store) =
        join_with_a_tampered_grant(&admin, &bucket, root.path(), move |grant| {
            let (_, earlier) = grant.grant.history.epochs.split_last_mut().unwrap();
            let mut entries: Vec<_> = earlier.iter().map(copy_entry).collect();
            tamper(&mut entries, bobs_key);
            let join_epoch = grant.grant.history.epochs.pop().unwrap();
            entries.push(join_epoch);
            grant.grant.history.epochs = entries;
        })
        .await;

    assert!(refused.contains("doesn't match this workspace"), "{refused}");
    assert!(!has_left_a_store);
}

fn copy_entry(entry: &crate::membership::keyring::KeyringEntry) -> crate::membership::keyring::KeyringEntry {
    crate::membership::keyring::KeyringEntry {
        epoch: entry.epoch,
        key: entry.key,
        members: entry.members.clone(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_refuses_a_grant_leaving_a_member_out_of_an_earlier_epoch() {
    refuse_a_grant_with_earlier_epochs_changed(|earlier, bob| {
        let last_earlier = earlier.last_mut().unwrap();
        assert!(last_earlier.members.contains(&bob));
        last_earlier.members.retain(|member| *member != bob);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_refuses_a_grant_listing_a_stranger_in_an_earlier_epoch() {
    let stranger = SecretKey::generate().public();
    refuse_a_grant_with_earlier_epochs_changed(move |earlier, _| earlier[0].members.push(stranger)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_refuses_a_grant_with_a_wrong_key_for_an_earlier_epoch() {
    refuse_a_grant_with_earlier_epochs_changed(|earlier, _| earlier[0].key = [7; 32]).await;
}

/// Still one entry per epoch, ending at the join epoch: only the fold
/// shows what's missing.
#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_refuses_a_grant_missing_its_first_epochs() {
    refuse_a_grant_with_earlier_epochs_changed(|earlier, _| {
        earlier.remove(0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_refuses_a_grant_swapping_two_earlier_epochs_members() {
    refuse_a_grant_with_earlier_epochs_changed(|earlier, _| {
        let count = earlier.len();
        assert!(count >= 2, "two earlier epochs to swap");
        let (first, second) = earlier.split_at_mut(count - 1);
        assert_ne!(first[count - 2].members.len(), second[0].members.len());
        std::mem::swap(&mut first[count - 2].members, &mut second[0].members);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_linked_device_refuses_a_grant_whose_earlier_epochs_differ() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (enrollment, request) = begin_link(&bob, &dir).await;
    let stranger = SecretKey::generate().public();
    *admin.inner.tamper_next_grant.lock().unwrap() = Some(Box::new(move |grant| {
        grant.grant.history.epochs[0].members.push(stranger);
    }));
    let welcome = admin
        .add_device(&request.key_package, &request.binding, &vouch(&bob, &request))
        .await
        .unwrap();

    let error = enrollment
        .finish_with(
            welcome,
            TEST_WORKSPACE_NAME.into(),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .err()
        .unwrap()
        .to_string();

    assert!(error.contains("doesn't match this workspace"), "{error}");
    assert!(!dir.join("shy.db").exists(), "the folder is cleared");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_whose_history_fold_differs_cannot_follow_the_next_commit() {
    let (_root, _bucket, admin, bob, carol) = bob_and_carol().await;
    let from_epoch = epoch_of(&carol);
    carol.state().store.execute_for_test(&format!(
        "UPDATE epoch_keys SET history_fold = zeroblob(32) WHERE epoch = {from_epoch}"
    ));

    admin.commit_keys_only().await.unwrap();
    bob.sync().await;
    carol.sync().await;

    assert_eq!(epoch_of(&bob), from_epoch + 1);
    assert_eq!(epoch_of(&carol), from_epoch);
    let error = carol.status().error.unwrap();
    assert!(
        error.contains("members and devices don't match the workspace's"),
        "{error}"
    );
}

/// However a device came by its history, it folds to the admin's.
#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_after_links_and_removals_holds_the_admins_history_fold() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    admin.remove_member(&carol.my_id()).await.unwrap();
    admin.commit_keys_only().await.unwrap();

    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    sync_all(&[&admin, &bob, &phone, &dave]).await;

    let folds = history_folds(&admin);
    assert_eq!(folds.first().map(|(epoch, _)| *epoch), Some(0));
    assert_eq!(folds.last().map(|(epoch, _)| *epoch), Some(epoch_of(&admin)));
    for member in [&bob, &phone, &dave] {
        assert_eq!(history_folds(member), folds);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_member_cannot_read_the_certificates_of_later_commits() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let carols_epoch = epoch_of(&carol);
    admin.remove_member(&carol.my_id()).await.unwrap();
    carol.sync().await;
    assert!(carol.status().removed);
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let from_epoch = admin.state().store.device_records().unwrap()[0].added_epoch - 1;
    assert!(from_epoch > carols_epoch);

    let signed = bucket.commit(from_epoch).await.unwrap().unwrap();
    let verified = commit::verify(&signed, from_epoch, &signer_of(&admin.inner.identity)).unwrap();
    // Carol holds keys only up to her removal; the list is sealed with the
    // key of the epoch the commit leaves.
    assert!(carol.state().store.epoch_key(from_epoch).unwrap().is_none());
    let her_newest = carol.state().store.epoch_keys().unwrap().last().unwrap().1;
    assert!(verified.certificates(from_epoch, &her_newest).is_err());
    assert!(!signed.windows(32).any(|window| window == phone.me().as_bytes()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_refuses_a_record_that_differs_from_the_members_map() {
    let (root, bucket, admin, bob, _carol) = bob_and_carol().await;
    let _phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob]).await;
    *admin.inner.tamper_next_grant.lock().unwrap() = Some(Box::new(|grant| {
        grant.devices[0].certificate.device_signature = vec![0; 64];
    }));
    let dir = root.path().join("dave");
    let invite = admin
        .create_test_invite("Dave", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &dir, &bucket, "Dave", false);
    wait_for_request(&admin, &token).await;
    admin.approve_invite(&token).await.unwrap();

    let refused = joining.await.unwrap().err().unwrap().to_string();

    assert!(refused.contains("doesn't match"), "{refused}");
    assert!(!dir.join("shy.db").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_gives_the_same_views_on_a_device_that_learned_the_map_from_a_grant() {
    let (root, bucket, admin, bob, _carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob, &phone]).await;
    phone.send_message(&general, "from the phone", None).unwrap();
    let said = bob.send_message(&general, "from the laptop", None).unwrap();
    phone.react(&said, "👍", true).unwrap();
    sync_all(&[&admin, &bob, &phone]).await;
    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    sync_all(&[&admin, &dave]).await;
    let views = |member: &Workspace| {
        let messages: Vec<_> = member
            .messages(&general, None, 50)
            .unwrap()
            .into_iter()
            .map(|message| {
                (
                    message.text,
                    message.author,
                    message.author_name,
                    message.reactions.len(),
                )
            })
            .collect();
        let members: Vec<_> = member
            .members()
            .unwrap()
            .into_iter()
            .map(|shown| (shown.id, shown.name))
            .collect();
        (messages, members)
    };
    let before = views(&dave);

    dave.state().store.rebuild_views(dave.apply_context()).unwrap();

    assert_eq!(views(&dave), before);
    assert_eq!(views(&admin), before, "the same as a member who saw every commit");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_crash_after_applying_a_devices_commit_keeps_the_device_bound() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let from_epoch = epoch_of(&admin);
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let signed = bucket.commit(from_epoch).await.unwrap().unwrap();
    let verified = commit::verify(&signed, from_epoch, &signer_of(&admin.inner.identity)).unwrap();
    {
        let mut state = carol.state();
        let map_key = state
            .map_key(verified.rules, &carol.inner.config.workspace_id, from_epoch, &[])
            .unwrap();
        state.mls.store_map_key(&map_key).unwrap();
        state.save_commit(from_epoch, &signed).unwrap();
        state
            .mls
            .process_commit(&verified.commit, &admin.me(), |_| Ok(()))
            .unwrap();
    }
    // Stopped before settling: the device isn't anyone's yet.
    assert_eq!(carol.state().store.person_of(&phone.me()).unwrap(), phone.me());

    carol.shutdown().await.unwrap();
    drop(carol);
    let reopened = Workspace::open_with(
        &data_dir(&root.path().join("carol")),
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();

    assert_eq!(reopened.state().store.person_of(&phone.me()).unwrap(), bob.me());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_commit_flooded_with_certificates_still_counts_only_its_device() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = SecretKey::generate();
    let epoch = epoch_of(&admin);
    let decoy = device_certificate(&bob.inner.identity, &bob.me(), &SecretKey::generate(), epoch);
    let mut certificates: Vec<_> = (0..300)
        .map(|_| {
            let mut flood = decoy.clone();
            flood.certificate.device = SecretKey::generate().public();
            flood
        })
        .collect();
    certificates.push(device_certificate(&bob.inner.identity, &bob.me(), &phone, epoch));

    let persons = added_with(
        root.path(),
        &bucket,
        &admin,
        &[&bob, &carol],
        &phone,
        &certificates,
    )
    .await;

    assert!(persons.iter().all(|person| *person == bob.me()), "{persons:?}");
    for member in [&admin, &bob, &carol] {
        assert_eq!(
            member.state().store.devices_of(&bob.me()).unwrap(),
            [bob.me(), phone.public()]
        );
    }
}

/// Dave joining, with the admin's app changing his grant first. Returns why
/// the join failed, and whether it left a store behind.
async fn join_with_a_tampered_grant(
    admin: &Workspace,
    bucket: &Bucket,
    root: &std::path::Path,
    tamper: impl FnOnce(&mut crate::membership::invite::GrantWithDevices) + Send + 'static,
) -> (String, bool) {
    *admin.inner.tamper_next_grant.lock().unwrap() = Some(Box::new(tamper));
    let dir = root.join("dave");
    let invite = admin
        .create_test_invite("Dave", Duration::from_secs(600))
        .unwrap();
    let token = invite.token.clone();
    let joining = start_join(invite, &dir, bucket, "Dave", false);
    wait_for_request(admin, &token).await;
    admin.approve_invite(&token).await.unwrap();
    let refused = format!("{:#}", joining.await.unwrap().err().unwrap());
    (refused, dir.join("shy.db").exists())
}

fn pad_join_epoch(grant: &mut crate::membership::invite::GrantWithDevices, padded: iroh::PublicKey) {
    let join_epoch = grant.grant.history.epochs.last_mut().unwrap();
    join_epoch.members.push(padded);
}

/// The key the admin pads Dave's list with, to link it later as Bob's
/// device: everyone but Dave would count it as Bob's.
#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_refuses_a_grant_listing_someone_not_in_the_group_it_joined() {
    let (root, bucket, admin, bob, _carol) = bob_and_carol().await;
    let _phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob]).await;
    let padded = SecretKey::generate().public();

    let (refused, has_left_a_store) =
        join_with_a_tampered_grant(&admin, &bucket, root.path(), move |grant| {
            pad_join_epoch(grant, padded)
        })
        .await;

    assert!(refused.contains("members don't match the group"), "{refused}");
    assert!(!has_left_a_store);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_refuses_a_padded_grant_in_a_workspace_without_devices() {
    let (root, bucket, admin, _bob, _carol) = bob_and_carol().await;
    let padded = SecretKey::generate().public();

    let (refused, has_left_a_store) =
        join_with_a_tampered_grant(&admin, &bucket, root.path(), move |grant| {
            pad_join_epoch(grant, padded)
        })
        .await;

    assert!(refused.contains("members don't match the group"), "{refused}");
    assert!(!has_left_a_store);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_refuses_a_grant_whose_key_for_its_epoch_is_wrong() {
    let (root, bucket, admin, bob, _carol) = bob_and_carol().await;
    let _phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob]).await;

    let (refused, has_left_a_store) = join_with_a_tampered_grant(&admin, &bucket, root.path(), |grant| {
        let join_epoch = grant.grant.history.epochs.last_mut().unwrap();
        join_epoch.key = [7; 32];
    })
    .await;

    assert!(refused.contains("key doesn't match the group"), "{refused}");
    assert!(!has_left_a_store);
}

/// The digest can't catch this: the admin committed with the forged map, so
/// the grant matches it. Only the newcomer's own signature check does.
#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_refuses_a_forged_record_even_in_the_map_the_admin_committed_with() {
    let (root, bucket, admin, bob, _carol) = bob_and_carol().await;
    let _phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob]).await;
    let epoch = epoch_of(&admin);
    let mut forged = device_certificate(&bob.inner.identity, &bob.me(), &SecretKey::generate(), epoch);
    forged.certificate.device_signature = vec![0; 64];
    let record = crate::membership::device::DeviceRecord {
        certificate: forged.certificate,
        added_epoch: epoch,
    };
    admin
        .state()
        .store
        .put_device(&record, crate::storage::DeviceSource::Commit, 1)
        .unwrap();

    let (refused, has_left_a_store) = join_with_a_tampered_grant(&admin, &bucket, root.path(), |_| {}).await;

    assert!(refused.contains("doesn't match"), "{refused}");
    assert!(!has_left_a_store);
}

/// A history listing Bob's phone in an epoch before its link (a grant can't
/// bring one now, so here Dave's store is changed by hand): an edit the
/// phone backdates into that epoch is still judged by who the phone was
/// then, not yet Bob's.
#[tokio::test(flavor = "multi_thread")]
async fn a_backdated_edit_through_a_padded_history_is_judged_as_of_its_epoch() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let general = channel_id(&admin, "general");
    let said = bob.send_message(&general, "as written", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let before_link = epoch_of(&admin);
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &phone]).await;
    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    sync_all(&[&admin, &dave]).await;
    dave.state().store.execute_for_test(&format!(
        "INSERT INTO epoch_members (epoch, member) VALUES ({before_link}, X'{}')",
        crate::views::member_id(&phone.me())
    ));
    let old_key = phone.state().store.epoch_key(before_link).unwrap().unwrap();
    let seq = phone.state().store.next_seq(&phone.me()).unwrap();
    let body = OpBody {
        lamport: 50_000,
        timestamp_ms: now_ms().unwrap(),
        op: Op::MessageEdit {
            id: said.clone(),
            text: "backdated".into(),
        },
    };

    let _ = dave.receive(seal_as(&phone.inner.identity, &old_key, before_link, seq, &body).unwrap());

    let shown = dave
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .find(|message| message.id == said)
        .unwrap();
    assert_eq!(shown.text, "as written");
}

// ---- Vouchers, commits that change several leaves, and removals in flight ----

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_cannot_vouch_for_another() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &phone]).await;
    let phone_key = phone.inner.identity.clone();
    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let tablet = SecretKey::generate();
    let certificate = device_certificate(&phone_key, &bob.me(), &tablet, epoch_of(&admin));

    let persons = added_with(
        root.path(),
        &bucket,
        &admin,
        &[&bob, &carol],
        &tablet,
        &[certificate],
    )
    .await;

    assert!(is_a_stranger_everywhere(&persons, &tablet), "{persons:?}");
}

/// Members follow `signed` out of `from_epoch`, put in the bucket.
async fn followed(bucket: &Bucket, members: &[&Workspace], from_epoch: u64, signed: Vec<u8>) {
    bucket.put_commit(from_epoch, signed).await.unwrap();
    for member in members {
        member.sync().await;
        assert_eq!(member.status().error, None);
        assert_eq!(epoch_of(member), from_epoch + 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_from_a_voucher_removed_in_the_same_commit_counts_for_nobody() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &phone]).await;
    let tablet = SecretKey::generate();
    let certificate = device_certificate(&phone.inner.identity, &bob.me(), &tablet, epoch_of(&admin));
    let tablet_dir = root.path().join("tablet");

    let (from_epoch, signed) =
        stage_devices_change_unchecked(&admin, &[(&tablet, &tablet_dir)], &[phone.me()], &[certificate]);
    followed(&bucket, &[&bob, &carol], from_epoch, signed).await;

    for member in [&admin, &bob, &carol] {
        assert_eq!(
            member.state().store.person_of(&tablet.public()).unwrap(),
            tablet.public()
        );
    }
}

/// A removed device says its person is still in only if the members its
/// removal left hold one of that person's devices, and a device counts as
/// theirs only by a certificate from one of their own devices. So a
/// stranger a dishonest admin added while Bob's phone was still in, vouched
/// for as Bob's, can't make the admin's later commit removing Bob's own
/// devices look to the phone like its removal alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_the_admin_claims_is_yours_cant_make_your_removal_look_like_your_phones() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &phone]).await;
    let stranger = SecretKey::generate();
    let forged = device_certificate(&admin.inner.identity, &bob.me(), &stranger, epoch_of(&admin));
    let (from_epoch, signed) = stage_devices_change_unchecked(
        &admin,
        &[(&stranger, &root.path().join("stranger"))],
        &[],
        &[forged],
    );
    followed(&bucket, &[&bob, &phone], from_epoch, signed).await;

    let (from_epoch, signed) = stage_devices_change_unchecked(&admin, &[], &[bob.me(), phone.me()], &[]);
    bucket.put_commit(from_epoch, signed).await.unwrap();
    phone.sync().await;

    assert!(phone.status().removed);
    assert!(phone.state().mls.members().unwrap().contains(&stranger.public()));
    assert!(!phone.is_only_this_device_removed().unwrap());
}

/// Covers a voucher added by the same commit and a device hidden beside a
/// newcomer: a commit that adds two leaves counts no certificate at all.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_added_beside_another_leaf_counts_for_nobody() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let (laptop, tablet) = (SecretKey::generate(), SecretKey::generate());
    let epoch = epoch_of(&admin);
    let certificates = [
        device_certificate(&bob.inner.identity, &bob.me(), &laptop, epoch),
        device_certificate(&laptop, &bob.me(), &tablet, epoch),
    ];
    let (laptop_dir, tablet_dir) = (root.path().join("laptop"), root.path().join("tablet"));

    let (from_epoch, signed) = stage_devices_change_unchecked(
        &admin,
        &[(&laptop, &laptop_dir), (&tablet, &tablet_dir)],
        &[],
        &certificates,
    );
    followed(&bucket, &[&bob, &carol], from_epoch, signed).await;

    for member in [&admin, &bob, &carol] {
        for device in [&laptop, &tablet] {
            assert_eq!(
                member.state().store.person_of(&device.public()).unwrap(),
                device.public()
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_republishes_a_devices_commit_it_has_left_behind() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let from_epoch = epoch_of(&admin);
    let _phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    carol.sync().await;
    let signed = bucket.commit(from_epoch).await.unwrap().unwrap();
    bucket.delete_commit(from_epoch).await.unwrap();

    carol.republish_commits().await.unwrap();

    assert_eq!(bucket.commit(from_epoch).await.unwrap().unwrap(), signed);
}

/// The admin reads where to freeze a device and commits the freeze in one
/// hold: an op that arrives while the removal is under way lands before the
/// freeze and counts everywhere, never between the two.
#[tokio::test(flavor = "multi_thread")]
async fn an_op_arriving_while_its_author_is_removed_counts_everywhere_or_nowhere() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob, &carol, &phone]).await;
    phone
        .send_message(&general, "sent during the removal", None)
        .unwrap();
    let in_flight = phone.state().store.unpushed(&phone.me()).unwrap().pop().unwrap();
    let (paused, wait_paused) = std::sync::mpsc::channel();
    let (resume, wait_resume) = std::sync::mpsc::channel();
    *admin.inner.removal_pause.lock().unwrap() = Some((paused, wait_resume));
    let removing = {
        let admin = admin.clone();
        let phone_id = phone.my_device_id();
        tokio::spawn(async move { admin.remove_devices(&[phone_id]).await })
    };
    tokio::task::spawn_blocking(move || wait_paused.recv().unwrap())
        .await
        .unwrap();

    admin.receive(in_flight.clone()).unwrap();
    carol.receive(in_flight.clone()).unwrap();
    resume.send(()).unwrap();
    removing.await.unwrap().unwrap();
    sync_all(&[&admin, &carol]).await;

    let frozen_at = admin.state().store.frozen_last_seq(&phone.me()).unwrap().unwrap();
    assert!(
        frozen_at >= in_flight.seq,
        "the freeze covers what arrived before it"
    );
    for member in [&admin, &carol] {
        assert!(texts_in(member, &general).contains(&"sent during the removal".to_string()));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_refuses_a_grant_with_a_second_entry_for_its_join_epoch() {
    let (root, bucket, admin, bob, _carol) = bob_and_carol().await;
    let _phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob]).await;
    let padded = SecretKey::generate().public();

    let (refused, has_left_a_store) =
        join_with_a_tampered_grant(&admin, &bucket, root.path(), move |grant| {
            let last = grant.grant.history.epochs.last().unwrap();
            let mut members = last.members.clone();
            members.push(padded);
            let second = crate::membership::keyring::KeyringEntry {
                epoch: last.epoch,
                key: last.key,
                members,
            };
            grant.grant.history.epochs.push(second);
        })
        .await;

    assert!(refused.contains("one entry per epoch"), "{refused}");
    assert!(!has_left_a_store);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_refuses_a_grant_missing_an_epoch() {
    let (root, bucket, admin, bob, _carol) = bob_and_carol().await;
    admin.commit_keys_only().await.unwrap();
    sync_all(&[&admin, &bob]).await;

    let (refused, has_left_a_store) = join_with_a_tampered_grant(&admin, &bucket, root.path(), |grant| {
        let epochs = &mut grant.grant.history.epochs;
        assert!(epochs.len() >= 3, "an epoch in between to leave out");
        epochs.remove(epochs.len() - 2);
    })
    .await;

    assert!(refused.contains("one entry per epoch"), "{refused}");
    assert!(!has_left_a_store);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_refuses_a_grant_reaching_past_its_join_epoch() {
    let (root, bucket, admin, bob, _carol) = bob_and_carol().await;
    let _phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob]).await;
    let padded = SecretKey::generate().public();

    let (refused, has_left_a_store) =
        join_with_a_tampered_grant(&admin, &bucket, root.path(), move |grant| {
            let last = grant.grant.history.epochs.last().unwrap();
            let mut members = last.members.clone();
            members.push(padded);
            let next = crate::membership::keyring::KeyringEntry {
                epoch: last.epoch + 1,
                key: [7; 32],
                members,
            };
            grant.grant.history.epochs.push(next);
        })
        .await;

    assert!(refused.contains("doesn't end at the epoch"), "{refused}");
    assert!(!has_left_a_store);
}

/// However a wrong key got in, following the next commit says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_stored_key_that_differs_from_the_groups_stops_a_member_loudly() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let next_epoch = epoch_of(&carol) + 1;
    carol.state().store.put_epoch(next_epoch, &[9; 32], &[]).unwrap();

    let _phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    carol.sync().await;

    let error = carol.status().error.unwrap_or_default();
    assert!(error.contains("doesn't match its group"), "{error}");
}

/// Someone with the bucket keys swaps the key posted for a link code for
/// their own, to read the new device's request: the new device checks it
/// against the hash in the code and posts nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_code_whose_posted_key_was_swapped_is_refused() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let swapped = crate::membership::link::LinkSecrets::new().unwrap();
    let swapped_key = crate::membership::handover::Answer::RequestKey(swapped.request_public_key().to_vec());
    bucket
        .put_link_slot(&code.token, "answer", swapped_key.encode().unwrap())
        .await
        .unwrap();
    let mailbox = BucketLinkMailbox {
        bucket: bucket.clone(),
        token: code.token,
    };

    let refused = crate::workspace::DeviceLinking::begin_with(
        data_dir(&root.path().join("phone")),
        code.clone(),
        crate::membership::link::Platform::Linux,
        mailbox,
    )
    .await;

    let refused = format!("{:#}", refused.err().expect("refused"));
    assert!(refused.contains("isn't the one the code names"), "{refused}");
    assert!(
        bucket.link_slot(&code.token, "request").await.unwrap().is_none(),
        "nothing went up"
    );
}

/// Someone with the bucket keys can read a code's posted key and every field
/// of the code the bucket shows, but not the code: a request they seal with
/// those doesn't open, so the voucher shows no check for their device.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_from_someone_who_read_the_posted_key_but_lacks_the_code_is_ignored() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let from_the_bucket = crate::membership::link::LinkCode {
        request_secret: rand::random(),
        ..code.clone()
    };
    let mailbox = BucketLinkMailbox {
        bucket: bucket.clone(),
        token: code.token,
    };

    let _mallory = crate::workspace::DeviceLinking::begin_with(
        data_dir(&root.path().join("mallory")),
        from_the_bucket,
        crate::membership::link::Platform::Linux,
        mailbox,
    )
    .await
    .unwrap();

    assert!(
        bucket.link_slot(&code.token, "request").await.unwrap().is_some(),
        "the request went up"
    );
    assert!(
        bob.pending_link().await.unwrap().is_none(),
        "the voucher showed a check for a request sent without the code"
    );
}

/// Someone who changes a link code on its way gives the new device another
/// pin for the voucher, or makes themselves the admin. The voucher signed
/// its check and hand-over under the real code, so the new device shows no
/// number and, even after a tap without looking, opens no hand-over.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_code_with_another_voucher_pin_or_admin_shows_no_number_and_opens_nothing() {
    use crate::membership::{
        handover::Answer,
        link::{CheckReading, LinkCode, read_check},
    };
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let mallory = SecretKey::generate();
    let changes: [fn(LinkCode, &SecretKey) -> LinkCode; 2] = [
        |code, mallory| LinkCode {
            voucher_key_hash: signer_of(mallory).key_hash,
            ..code
        },
        |code, mallory| LinkCode {
            admin: mallory.public(),
            admin_key_hash: signer_of(mallory).key_hash,
            ..code
        },
    ];
    for (index, change) in changes.into_iter().enumerate() {
        let code = bob.create_test_link_code().await.unwrap();
        let mailbox = BucketLinkMailbox {
            bucket: bucket.clone(),
            token: code.token,
        };
        let linking = crate::workspace::DeviceLinking::begin_with(
            data_dir(&root.path().join(format!("phone-{index}"))),
            change(code.clone(), &mallory),
            crate::membership::link::Platform::Linux,
            mailbox,
        )
        .await
        .unwrap();
        bob.pending_link().await.unwrap().unwrap();

        assert_eq!(linking.check_now().await.unwrap(), None, "no number to show");
        let slot = bucket.link_slot(&code.token, "answer").await.unwrap().unwrap();
        let Answer::Check(check) = Answer::decode(&slot).unwrap() else {
            panic!("the voucher's check is up");
        };
        let Ok(CheckReading::Code(real)) = read_check(&code, linking.request(), &check) else {
            panic!("the check answers this device's request under the real code");
        };
        bob.confirm_link(&real).await.unwrap();

        let refused = format!("{:#}", linking.handover_now().await.err().expect("refused"));
        assert!(
            refused.contains("not signed by the device that made the code"),
            "{refused}"
        );
    }
}

/// Someone who could read a new device's request puts up a copy with their
/// own key package, or with an acceptance made with their own ML-DSA key.
/// The voucher drops both as junk before showing a number: the first as
/// its binding no longer verifies, the second as its acceptance names
/// another ML-DSA key than its credential pins. The code stays open, and
/// the real request still opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_whose_linked_parts_or_key_changed_on_the_way_shows_no_number() {
    use crate::membership::{
        handover::Answer,
        link::{LinkedDevice, seal_link_request},
    };
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let mallorys_acceptance = SigningKeys::derive(&SecretKey::generate())
        .unwrap()
        .sign(Purpose::DeviceAcceptance, b"belongs to the person")
        .unwrap()
        .to_bytes()
        .unwrap();
    type Change = Box<dyn Fn(&mut LinkedDevice)>;
    let changes: [Change; 2] = [
        Box::new(|linked| linked.key_package[0] ^= 1),
        Box::new(move |linked| linked.acceptance = mallorys_acceptance.clone()),
    ];
    for (index, change) in changes.into_iter().enumerate() {
        let code = bob.create_test_link_code().await.unwrap();
        let slot = bucket.link_slot(&code.token, "answer").await.unwrap().unwrap();
        let Answer::RequestKey(posted_key) = Answer::decode(&slot).unwrap() else {
            panic!("the code's key is up");
        };
        let mailbox = BucketLinkMailbox {
            bucket: bucket.clone(),
            token: code.token,
        };
        let linking = crate::workspace::DeviceLinking::begin_with(
            data_dir(&root.path().join(format!("phone-{index}"))),
            code.clone(),
            crate::membership::link::Platform::Linux,
            mailbox,
        )
        .await
        .unwrap();
        let mut copy = linking.request().clone();
        change(&mut copy.linked);
        let put_request = |request| {
            let sealed = seal_link_request(&code, &posted_key, request).unwrap();
            bucket.put_link_slot(&code.token, "request", sealed)
        };
        put_request(&copy).await.unwrap();

        assert!(bob.pending_link().await.unwrap().is_none(), "case {index}");
        assert_eq!(linking.check_now().await.unwrap(), None, "case {index}");

        put_request(linking.request()).await.unwrap();
        assert!(bob.pending_link().await.unwrap().is_some(), "case {index}");
    }
}

/// Someone with the bucket keys who can forge Bob's Ed25519 signatures, but
/// not his ML-DSA ones, swaps answers of their own into the slot of a link
/// Bob confirmed: a stop for the new device, then a hand-over for another
/// device. Either, signed by Bob, would end the link and wipe the new
/// device. It passes over both, Bob's device puts its hand-over back, and
/// the link ends as it should.
#[tokio::test(flavor = "multi_thread")]
async fn answers_forged_with_the_vouchers_ed25519_key_alone_dont_end_a_link() {
    use crate::{
        membership::{
            handover::{Answer, forged_handover_for_test, forged_stop_for_test},
            link::Platform,
        },
        transport::bucket::read_only::ReadingConnector,
        workspace::{CheckOnNewDevice, DeviceLinking, JoinCancel, device_linking::is_an_ending},
    };
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let mailbox = BucketLinkMailbox {
        bucket: bucket.clone(),
        token: code.token,
    };
    let mut linking = DeviceLinking::begin_with(
        data_dir(&root.path().join("phone")),
        code.clone(),
        Platform::Linux,
        mailbox,
    )
    .await
    .unwrap();
    let cancel = JoinCancel::new();
    bob.pending_link().await.unwrap().unwrap();
    let CheckOnNewDevice::Code(shown) = linking.wait_for_check(&cancel).await.unwrap() else {
        panic!("the check answers this device");
    };
    bob.confirm_link(&shown).await.unwrap();
    let forger = SigningKeys::forged(&bob.inner.identity, &SecretKey::generate());
    let someone_else = SecretKey::generate().public();
    let forged = [
        Answer::Stopped(forged_stop_for_test(&forger, &code, &linking.request_device())),
        Answer::Handover(forged_handover_for_test(&forger, &code, &someone_else)),
    ];
    for (index, answer) in forged.into_iter().enumerate() {
        bucket
            .put_link_slot(&code.token, "answer", answer.encode().unwrap())
            .await
            .unwrap();

        let read = linking.handover_now().await;

        assert!(
            !matches!(&read, Err(error) if is_an_ending(error)),
            "case {index}"
        );
    }

    bob.sync().await;
    let reading = linking
        .wait_for_handover_with(&cancel, ReadingConnector::over(connector(&bucket)))
        .await
        .unwrap();
    admin.sync().await;
    let phone = linking
        .wait_until_added_with(reading, &cancel, connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    assert_eq!(phone.state().store.person_of(&phone.me()).unwrap(), bob.me());
}

/// A device clears only the slots of codes it made itself. Another
/// device's code showing at the same time, slots under a token someone
/// made up, and replies under its own code's token all stay.
#[tokio::test(flavor = "multi_thread")]
async fn clearing_link_codes_deletes_only_the_slots_of_this_devices_own_codes() {
    let (_root, bucket, admin, bob) = admin_and_bob().await;
    let own = bob.create_test_link_code().await.unwrap();
    let foreign = admin.create_test_link_code().await.unwrap();
    let forged: crate::membership::link::Token = rand::random();
    for token in [&forged, &foreign.token] {
        bucket
            .put_link_slot(token, "request", b"planted".to_vec())
            .await
            .unwrap();
    }
    bucket
        .put_link_slot(&forged, "answer", b"planted".to_vec())
        .await
        .unwrap();
    bucket
        .put_link_reply(&own.token, &admin.me(), "outcome", b"planted".to_vec())
        .await
        .unwrap();
    bob.state()
        .store
        .execute_for_test("UPDATE shown_link_codes SET answer_until_ms = 0");

    bob.sync().await;

    assert!(bucket.link_slot(&own.token, "answer").await.unwrap().is_none());
    for token in [&forged, &foreign.token] {
        for slot in ["request", "answer"] {
            assert!(
                bucket.link_slot(token, slot).await.unwrap().is_some(),
                "deleted a {slot} slot this device never made"
            );
        }
    }
    assert!(
        bucket
            .link_reply(&own.token, &admin.me(), "outcome")
            .await
            .unwrap()
            .is_some()
    );
}

/// A code whose slots can't be deleted doesn't keep the others from
/// being cleared, so a device that keeps failing to delete one can still
/// make new codes.
#[tokio::test(flavor = "multi_thread")]
async fn a_code_whose_slots_cant_be_deleted_doesnt_hold_up_the_others() {
    for failing in 0..2 {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, _admin, bob, _carol) = on_a_flaky_store(root.path()).await;
        let codes = [
            bob.create_test_link_code().await.unwrap(),
            bob.create_test_link_code().await.unwrap(),
        ];
        let (stuck, cleared) = (&codes[failing], &codes[1 - failing]);
        *store.refuse_deletes_under.lock().unwrap() = Some(format!("links/{}/", hex::encode(stuck.token)));
        bob.state()
            .store
            .execute_for_test("UPDATE shown_link_codes SET answer_until_ms = 0");

        bob.sync().await;

        assert!(
            bucket
                .link_slot(&cleared.token, "answer")
                .await
                .unwrap()
                .is_none()
        );
        assert!(bucket.link_slot(&stuck.token, "answer").await.unwrap().is_some());
        assert_eq!(bob.state().store.shown_link_code_count().unwrap(), 1);
    }
}

/// A confirmation whose hand-over can't go up is kept, says so in a way an
/// app can tell from a stop, and the next pass finishes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_confirmed_link_whose_hand_over_cant_go_up_is_kept_and_finished_later() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket, _admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    let code = bob.create_test_link_code().await.unwrap();
    let mailbox = BucketLinkMailbox {
        bucket: bucket.clone(),
        token: code.token,
    };
    let mut linking = crate::workspace::DeviceLinking::begin_with(
        data_dir(&root.path().join("phone")),
        code.clone(),
        crate::membership::link::Platform::Linux,
        mailbox,
    )
    .await
    .unwrap();
    bob.pending_link().await.unwrap().unwrap();
    let Some(crate::workspace::CheckOnNewDevice::Code(shown)) = linking.check_now().await.unwrap() else {
        panic!("the number to show");
    };
    *store.refuse_puts_under.lock().unwrap() = Some("links/".to_owned());

    let unfinished = bob.confirm_link(&shown).await.unwrap_err();

    assert!(
        unfinished
            .downcast_ref::<crate::workspace::LinkKeptUnfinished>()
            .is_some(),
        "an app can tell it's linked and finishing: {unfinished:#}"
    );
    *store.refuse_puts_under.lock().unwrap() = None;
    bob.sync().await;
    let reading = linking
        .wait_for_handover_with(
            &crate::workspace::JoinCancel::new(),
            crate::transport::bucket::read_only::ReadingConnector::over(connector(&bucket)),
        )
        .await
        .unwrap();
    assert!(reading.is_reading_only());
}

/// The voucher refuses, before showing any number, a new device whose
/// safety code starts like a member's, and tells it the link stopped.
#[tokio::test(flavor = "multi_thread")]
async fn the_voucher_refuses_a_new_device_whose_safety_code_starts_like_a_members() {
    let (grace_key, phone_key) = (seeded_key(3504), seeded_key(21786));
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let grace_dir = root.path().join("grace");
    data_dir(&grace_dir)
        .use_identity_for_test(&grace_key)
        .await
        .unwrap();
    let _grace = join(&admin, &grace_dir, &bucket, "Grace", false).await;
    sync_all(&[&admin, &bob]).await;
    let phone_dir = root.path().join("phone");
    data_dir(&phone_dir)
        .use_identity_for_test(&phone_key)
        .await
        .unwrap();
    let code = bob.create_test_link_code().await.unwrap();
    let mailbox = BucketLinkMailbox {
        bucket: bucket.clone(),
        token: code.token,
    };
    let linking = crate::workspace::DeviceLinking::begin_with(
        data_dir(&phone_dir),
        code,
        crate::membership::link::Platform::Linux,
        mailbox,
    )
    .await
    .unwrap();

    let refused = bob.pending_link().await.unwrap_err();

    assert!(format!("{refused:#}").contains("safety code"), "{refused:#}");
    assert!(
        refused
            .downcast_ref::<crate::workspace::NewDeviceRefused>()
            .is_some(),
        "an app can tell it from a passing error"
    );
    let told = linking.check_now().await.unwrap_err();
    assert!(
        told.downcast_ref::<crate::workspace::LinkRefused>().is_some(),
        "{told:#}"
    );
}

/// A refusal's outcome never goes up before the recovery snapshot that
/// holds its acted mark: a restore from an older snapshot could decide the
/// link again, after the new device had already wiped.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusals_outcome_waits_for_the_snapshot_that_holds_it() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    admin.recovery_kit().await.unwrap();
    let code = bob.create_test_link_code().await.unwrap();
    let mailbox = BucketLinkMailbox {
        bucket: bucket.clone(),
        token: code.token,
    };
    let linking = crate::workspace::DeviceLinking::begin_with(
        data_dir(&root.path().join("phone")),
        code.clone(),
        crate::membership::link::Platform::Linux,
        mailbox,
    )
    .await
    .unwrap();
    bob.pending_link().await.unwrap().unwrap();
    let Some(crate::workspace::CheckOnNewDevice::Code(shown)) = linking.check_now().await.unwrap() else {
        panic!("the number to show");
    };
    bob.confirm_link(&shown).await.unwrap();
    let phone = linking.request_device();
    bob.remove_my_device(&crate::views::member_id(&phone))
        .await
        .unwrap();
    bob.sync().await;
    *store.refuse_puts_under.lock().unwrap() = Some("recovery/".to_owned());

    admin.sync().await;
    admin.sync().await;

    assert!(
        bucket
            .link_reply(&code.token, &phone, "outcome")
            .await
            .unwrap()
            .is_none()
    );
    *store.refuse_puts_under.lock().unwrap() = None;
    admin.sync().await;
    assert!(
        bucket
            .link_reply(&code.token, &phone, "outcome")
            .await
            .unwrap()
            .is_some()
    );
}

/// A refused new device whose stop can't go up yet keeps its code refused:
/// every poll still says so (the dialog never falls back to waiting), and
/// the stop goes up once the bucket takes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_whose_stop_cant_go_up_stays_refused_until_it_does() {
    let (grace_key, phone_key) = (seeded_key(3504), seeded_key(21786));
    let root = tempfile::tempdir().unwrap();
    let (store, bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    let grace_dir = root.path().join("grace");
    data_dir(&grace_dir)
        .use_identity_for_test(&grace_key)
        .await
        .unwrap();
    let _grace = join(&admin, &grace_dir, &bucket, "Grace", false).await;
    sync_all(&[&admin, &bob]).await;
    let phone_dir = root.path().join("phone");
    data_dir(&phone_dir)
        .use_identity_for_test(&phone_key)
        .await
        .unwrap();
    let code = bob.create_test_link_code().await.unwrap();
    let mailbox = BucketLinkMailbox {
        bucket: bucket.clone(),
        token: code.token,
    };
    let linking = crate::workspace::DeviceLinking::begin_with(
        data_dir(&phone_dir),
        code.clone(),
        crate::membership::link::Platform::Linux,
        mailbox,
    )
    .await
    .unwrap();
    *store.refuse_puts_under.lock().unwrap() = Some("links/".to_owned());

    for _ in 0..2 {
        let refused = bob.pending_link().await.unwrap_err();
        assert!(
            refused
                .downcast_ref::<crate::workspace::NewDeviceRefused>()
                .is_some(),
            "{refused:#}"
        );
    }
    *store.refuse_puts_under.lock().unwrap() = None;
    assert!(bob.pending_link().await.is_err());

    let told = linking.check_now().await.unwrap_err();
    assert!(
        told.downcast_ref::<crate::workspace::LinkRefused>().is_some(),
        "{told:#}"
    );
}

/// Bob confirms a phone and then cancels it, so the admin's app refuses it
/// with an outcome; returns the code and the phone's key.
async fn a_cancelled_link_on_a_flaky_store(
    root: &std::path::Path,
    bucket: &Bucket,
    bob: &Workspace,
) -> (crate::membership::link::LinkCode, iroh::PublicKey) {
    let code = bob.create_test_link_code().await.unwrap();
    let mailbox = BucketLinkMailbox {
        bucket: bucket.clone(),
        token: code.token,
    };
    let linking = crate::workspace::DeviceLinking::begin_with(
        data_dir(&root.join("phone")),
        code.clone(),
        crate::membership::link::Platform::Linux,
        mailbox,
    )
    .await
    .unwrap();
    bob.pending_link().await.unwrap().unwrap();
    let Some(crate::workspace::CheckOnNewDevice::Code(shown)) = linking.check_now().await.unwrap() else {
        panic!("the number to show");
    };
    bob.confirm_link(&shown).await.unwrap();
    let phone = linking.request_device();
    bob.remove_my_device(&crate::views::member_id(&phone))
        .await
        .unwrap();
    bob.sync().await;
    (code, phone)
}

/// An outcome whose upload fails is tried again on the next pass, not after
/// the pause between checks: the pause starts once it is seen up.
#[tokio::test(flavor = "multi_thread")]
async fn an_outcome_whose_upload_failed_goes_up_on_the_next_pass() {
    let root = tempfile::tempdir().unwrap();
    let (store, bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    let (code, phone) = a_cancelled_link_on_a_flaky_store(root.path(), &bucket, &bob).await;
    *store.refuse_puts_under.lock().unwrap() = Some("links/".to_owned());
    admin.sync().await;
    admin.sync().await;
    assert!(
        bucket
            .link_reply(&code.token, &phone, "outcome")
            .await
            .unwrap()
            .is_none()
    );

    *store.refuse_puts_under.lock().unwrap() = None;
    admin.sync().await;

    assert!(
        bucket
            .link_reply(&code.token, &phone, "outcome")
            .await
            .unwrap()
            .is_some()
    );
}

/// A refused device whose code was replaced before its stop could go up is
/// still told: the next poll of the new code puts the stop up.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_codes_stop_goes_up_after_a_new_code_replaces_it() {
    let (grace_key, phone_key) = (seeded_key(3504), seeded_key(21786));
    let root = tempfile::tempdir().unwrap();
    let (store, bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    let grace_dir = root.path().join("grace");
    data_dir(&grace_dir)
        .use_identity_for_test(&grace_key)
        .await
        .unwrap();
    let _grace = join(&admin, &grace_dir, &bucket, "Grace", false).await;
    sync_all(&[&admin, &bob]).await;
    let phone_dir = root.path().join("phone");
    data_dir(&phone_dir)
        .use_identity_for_test(&phone_key)
        .await
        .unwrap();
    let code = bob.create_test_link_code().await.unwrap();
    let refused_code_slots = format!("links/{}/", hex::encode(code.token));
    let mailbox = BucketLinkMailbox {
        bucket: bucket.clone(),
        token: code.token,
    };
    let linking = crate::workspace::DeviceLinking::begin_with(
        data_dir(&phone_dir),
        code,
        crate::membership::link::Platform::Linux,
        mailbox,
    )
    .await
    .unwrap();
    *store.refuse_puts_under.lock().unwrap() = Some(refused_code_slots);
    assert!(bob.pending_link().await.is_err());
    bob.create_test_link_code().await.unwrap();
    *store.refuse_puts_under.lock().unwrap() = None;

    bob.pending_link().await.unwrap();

    let told = linking.check_now().await.unwrap_err();
    assert!(
        told.downcast_ref::<crate::workspace::LinkRefused>().is_some(),
        "{told:#}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_admin_sees_or_removes_another_members_devices() {
    let (root, bucket, admin, bob, carol) = bob_and_carol().await;
    let phone = link_device(&admin, &carol, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &phone]).await;

    assert!(bob.member_devices(&carol.my_id()).is_err());
    assert!(bob.remove_member_device(&phone.my_device_id()).await.is_err());
    assert!(
        bob.remove_member_device_and_its_links(&carol.my_device_id())
            .await
            .is_err()
    );
    sync_all(&[&admin, &bob, &carol, &phone]).await;
    let members = admin.current_members().unwrap();
    assert!(members.contains(&phone.me()) && members.contains(&carol.me()));
}

/// Every device of a person descends from their first through who linked
/// whom, so a first device's links are all the rest.
#[tokio::test(flavor = "multi_thread")]
async fn the_admin_never_removes_a_members_last_device_through_its_links() {
    let (root, bucket, admin, bob, _carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &phone]).await;

    let refused = admin
        .remove_member_device_and_its_links(&bob.my_device_id())
        .await;

    let error = format!("{:#}", refused.expect_err("refused"));
    assert!(error.contains("remove them from the workspace"), "{error}");
    let members = admin.current_members().unwrap();
    assert!(members.contains(&bob.me()) && members.contains(&phone.me()));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_cannot_remove_a_device_that_already_left_as_a_members() {
    let (root, bucket, admin, bob, _carol) = bob_and_carol().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let tablet = link_device(&admin, &bob, &root.path().join("tablet"), &bucket).await;
    sync_all(&[&admin, &bob, &phone, &tablet]).await;
    admin.remove_member_device(&phone.my_device_id()).await.unwrap();
    let epoch = epoch_of(&admin);

    let refused = admin.remove_member_device(&phone.my_device_id()).await;

    let error = format!("{:#}", refused.expect_err("refused"));
    assert!(error.contains("not a member"), "{error}");
    assert_eq!(epoch_of(&admin), epoch, "no commit for it");
}

mod fork_proof_names {
    //! Fork proofs go up under names nobody can know beforehand (see
    //! `sync/forks.rs`).

    use super::*;

    /// Two versions of Bob's next op, neither in his log.
    fn two_versions(admin: &Workspace, bob: &Workspace) -> (Envelope, Envelope) {
        let general = channel_id(admin, "general");
        let message = |text: &str| Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: text.into(),
            reply_to: None,
        };
        let one = Forger::new(bob).seal(message("one version"));
        let other = Forger::new(bob).seal(message("another version"));
        (one, other)
    }

    fn proof_downloads(store: &FlakyStore, bob: &Workspace) -> usize {
        let prefix = format!("ops/forks/{}/", bob.my_id());
        let downloads = store.downloads.lock().unwrap();
        downloads.iter().filter(|key| key.starts_with(&prefix)).count()
    }

    /// Bob knows both versions, so he could compute the proof and its old
    /// name; on a bucket that refuses overwrites, junk he put there first
    /// would have kept the real proof out for good.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_forking_author_cant_take_the_proofs_name_first_on_a_locked_bucket() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        *store.refuse_overwrites_under.lock().unwrap() = Some("ops/".into());
        let (one, other) = two_versions(&admin, &bob);
        for (first, second) in [(&one, &other), (&other, &one)] {
            let proof = encode_fork_proof(first, second).unwrap();
            let predictable = format!(
                "ops/forks/{}/{:020}/{}",
                bob.my_id(),
                one.seq,
                blake3::hash(&proof).to_hex()
            );
            bucket.put_raw(&predictable, b"junk".to_vec()).await.unwrap();
        }

        admin.receive(one.clone()).unwrap();
        admin.receive(other).unwrap();
        carol.receive(one.clone()).unwrap();
        admin.sync().await;
        carol.sync().await;

        assert!(is_forked(&carol, &bob.me(), one.seq));
    }

    /// Junk names, even empty ones, cost one download each, ever, also
    /// across a restart, and don't hold the real proof back.
    #[tokio::test(flavor = "multi_thread")]
    async fn junk_names_cost_one_download_each_ever() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        let junk = 200;
        for index in 0..junk {
            let name = format!("ops/forks/{}/{:020}/junk-{index}", bob.my_id(), one.seq);
            bucket.put_raw(&name, Vec::new()).await.unwrap();
        }
        admin.receive(one.clone()).unwrap();
        admin.receive(other).unwrap();
        carol.receive(one.clone()).unwrap();
        admin.sync().await;
        store.downloads.lock().unwrap().clear();

        carol.sync().await;
        assert!(is_forked(&carol, &bob.me(), one.seq));
        let first = proof_downloads(&store, &bob);
        assert!(first <= junk + 1, "each once: {first}");
        carol.sync().await;
        drop(carol);
        let carol = Workspace::open_with(
            &data_dir(&root.path().join("carol")),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();
        carol.sync().await;

        let junk_downloads = store
            .downloads
            .lock()
            .unwrap()
            .iter()
            .filter(|key| key.contains("/junk-"))
            .count();
        assert_eq!(junk_downloads, junk, "each junk name once, never again");
        // Besides, Carol checks once a run that the bucket holds her proof.
        assert!(proof_downloads(&store, &bob) <= first + 1);
    }

    /// A proof in a newer format, or with an op in a newer format, can't be
    /// checked: it is only a hint. This version downloads it once, ever,
    /// like junk, and doesn't take it as a proof; an app that reads what it
    /// claimed downloads it again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_proof_in_a_newer_format_waits_for_an_app_that_reads_it() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        carol.receive(one.clone()).unwrap();
        let newer_proofs = [
            postcard::to_stdvec(&(FORK_PROOF_FORMAT + 1, b"anything at all")).unwrap(),
            encode_fork_proof(&one, &in_a_newer_format(other)).unwrap(),
        ];
        let mut paths = Vec::new();
        for proof in newer_proofs {
            let (path, _) = bucket.put_fork_proof(&bob.me(), one.seq, proof).await.unwrap();
            paths.push(path);
        }
        let downloads_of = |store: &FlakyStore, path: &str| {
            let downloads = store.downloads.lock().unwrap();
            downloads.iter().filter(|key| key.as_str() == path).count()
        };

        carol.sync().await;
        drop(carol);
        let carol = Workspace::open_with(
            &data_dir(&root.path().join("carol")),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();
        carol.sync().await;

        for path in &paths {
            assert_eq!(
                downloads_of(&store, path),
                1,
                "once, also across a restart: {path}"
            );
        }
        assert!(!is_forked(&carol, &bob.me(), one.seq));

        // As if Carol's app were updated to read the formats they claimed.
        carol.state().store.execute_for_test(
            "UPDATE fork_proofs_checked
             SET newer_proof_format = newer_proof_format - 1, newer_op_format = newer_op_format - 1",
        );
        carol.sync().await;
        for path in &paths {
            assert_eq!(downloads_of(&store, path), 2, "read again: {path}");
        }
    }

    /// The admin, holding the proof, keeps one copy in the bucket however
    /// often it syncs or restarts.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_holder_puts_up_its_proof_once_across_restarts() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        admin.receive(one).unwrap();
        admin.receive(other).unwrap();
        for _ in 0..3 {
            admin.sync().await;
        }
        drop(admin);
        let admin = Workspace::open_with(
            &data_dir(&root.path().join("ada")),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();
        admin.sync().await;

        let copies = store.keys_under(&format!("ops/forks/{}/", bob.my_id())).await;
        assert_eq!(copies.len(), 1, "{copies:?}");
    }

    /// Junk named like a copy of the proof (its hash, then anything) is
    /// checked, found not to hold it, and the real proof still goes up.
    #[tokio::test(flavor = "multi_thread")]
    async fn junk_named_after_the_proof_doesnt_stop_it_going_up() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        *store.refuse_overwrites_under.lock().unwrap() = Some("ops/".into());
        let (one, other) = two_versions(&admin, &bob);
        for proof in [(one.clone(), other.clone()), (other.clone(), one.clone())] {
            let hash = blake3::hash(&postcard::to_stdvec(&proof).unwrap()).to_hex();
            let lookalike = format!("ops/forks/{}/{:020}/{hash}-junk", bob.my_id(), one.seq);
            bucket.put_raw(&lookalike, b"junk".to_vec()).await.unwrap();
        }

        admin.receive(one.clone()).unwrap();
        admin.receive(other).unwrap();
        carol.receive(one.clone()).unwrap();
        admin.sync().await;
        carol.sync().await;

        assert!(is_forked(&carol, &bob.me(), one.seq));
    }

    /// A real proof whose downloads fail for a while (a slow link, or a
    /// bucket refusing it) waits longer after each failure, also across a
    /// restart, and is tried again once the wait is over, never given up
    /// on for good.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_proof_that_failed_to_download_is_tried_again_after_a_wait() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        admin.receive(one.clone()).unwrap();
        admin.receive(other).unwrap();
        carol.receive(one.clone()).unwrap();
        admin.sync().await;
        let proof = store
            .keys_under(&format!("ops/forks/{}/", bob.my_id()))
            .await
            .pop()
            .unwrap();
        store.unreadable.lock().unwrap().insert(proof);
        for _ in 0..4 {
            carol.sync().await;
        }
        assert!(!is_forked(&carol, &bob.me(), one.seq));
        store.unreadable.lock().unwrap().clear();
        drop(carol);
        let carol = Workspace::open_with(
            &data_dir(&root.path().join("carol")),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();
        store.downloads.lock().unwrap().clear();

        carol.sync().await;
        assert_eq!(
            proof_downloads(&store, &bob),
            0,
            "still waiting after the restart"
        );
        carol.state().store.make_fork_proof_retries_due().unwrap();
        carol.sync().await;

        assert!(is_forked(&carol, &bob.me(), one.seq));
    }

    /// Objects are fetched oldest first, by the bucket's clock, so junk put
    /// after the proof, however much, however small and however it sorts by
    /// name, can't keep it out of a pass.
    #[tokio::test(flavor = "multi_thread")]
    async fn junk_put_after_the_proof_cant_hold_it_back() {
        let root = tempfile::tempdir().unwrap();
        let (_store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        admin.receive(one.clone()).unwrap();
        admin.receive(other).unwrap();
        carol.receive(one.clone()).unwrap();
        admin.sync().await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        for index in 0..1_001 {
            let name = format!("ops/forks/{}/{:020}/0-junk-{index}", bob.my_id(), one.seq);
            bucket.put_raw(&name, Vec::new()).await.unwrap();
        }

        carol.sync().await;

        assert!(is_forked(&carol, &bob.me(), one.seq));
    }

    /// Junk put before the proof that can't be downloaded costs each reader
    /// one try per name and holds the proof back one pass per thousand, and
    /// its failures are remembered across a restart, so it doesn't cost the
    /// same passes again.
    #[tokio::test(flavor = "multi_thread")]
    async fn unreadable_junk_put_before_the_proof_delays_it_once() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        for index in 0..1_000 {
            let name = format!("ops/forks/{}/{:020}/junk-{index}", bob.my_id(), one.seq);
            bucket.put_raw(&name, Vec::new()).await.unwrap();
            store.unreadable.lock().unwrap().insert(name);
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        admin.receive(one.clone()).unwrap();
        admin.receive(other).unwrap();
        carol.receive(one.clone()).unwrap();
        admin.sync().await;
        store.downloads.lock().unwrap().clear();

        carol.sync().await;
        assert!(!is_forked(&carol, &bob.me(), one.seq));
        drop(carol);
        let carol = Workspace::open_with(
            &data_dir(&root.path().join("carol")),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();
        carol.sync().await;

        assert!(is_forked(&carol, &bob.me(), one.seq));
        assert_eq!(proof_downloads(&store, &bob), 1_001, "each junk name tried once");
    }

    /// Bob knows the proof's hash, so he can name any amount of junk after
    /// it. A device holding the proof never downloads any of it, and keeps
    /// one copy up however often it syncs or restarts.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_holder_never_fetches_junk_named_after_its_proof() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        for (order, proof) in [(one.clone(), other.clone()), (other.clone(), one.clone())]
            .iter()
            .enumerate()
        {
            let hash = blake3::hash(&encode_fork_proof(&proof.0, &proof.1).unwrap()).to_hex();
            for index in 0..500 {
                let name = format!(
                    "ops/forks/{}/{:020}/{hash}-junk-{order}-{index}",
                    bob.my_id(),
                    one.seq
                );
                bucket.put_raw(&name, b"junk".to_vec()).await.unwrap();
            }
        }
        admin.receive(one).unwrap();
        admin.receive(other).unwrap();

        for _ in 0..3 {
            admin.sync().await;
        }
        drop(admin);
        let admin = Workspace::open_with(
            &data_dir(&root.path().join("ada")),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();
        admin.sync().await;

        assert_eq!(proof_downloads(&store, &bob), 0);
        let copies: Vec<_> = store
            .keys_under(&format!("ops/forks/{}/", bob.my_id()))
            .await
            .into_iter()
            .filter(|key| !key.contains("-junk-"))
            .collect();
        assert_eq!(copies.len(), 1, "{copies:?}");
    }

    /// Junk named after a proof the holder has takes none of a pass's
    /// room, so a real proof put after it is still learned at once.
    #[tokio::test(flavor = "multi_thread")]
    async fn junk_named_after_a_held_proof_takes_no_room_in_a_pass() {
        let root = tempfile::tempdir().unwrap();
        let (_store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        carol.receive(one.clone()).unwrap();
        carol.receive(other.clone()).unwrap();
        let held = carol.state().store.fork_proofs().unwrap().pop().unwrap().proof;
        let hash = blake3::hash(&held).to_hex();
        for index in 0..1_000 {
            let name = format!("ops/forks/{}/{:020}/{hash}-junk-{index}", bob.my_id(), one.seq);
            bucket.put_raw(&name, b"junk".to_vec()).await.unwrap();
        }
        let mut forger = Forger::new(&bob);
        forger.next_seq = one.seq + 1;
        let general = channel_id(&admin, "general");
        let later = |text: &str| Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: text.into(),
            reply_to: None,
        };
        let first = forger.seal(later("first"));
        forger.next_seq = one.seq + 1;
        let second = forger.seal(later("second"));
        tokio::time::sleep(Duration::from_millis(10)).await;
        let proof = encode_fork_proof(&first, &second).unwrap();
        bucket
            .put_fork_proof(&bob.me(), one.seq + 1, proof)
            .await
            .unwrap();

        carol.sync().await;

        assert!(is_forked(&carol, &bob.me(), one.seq + 1));
    }

    /// A proof for a place more than 1,000 past what a reader holds of its
    /// author's log isn't fetched until the log gets that close, so proofs
    /// planted far ahead cost nothing until then.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_proof_far_ahead_of_a_log_waits_until_it_gets_close() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let general = channel_id(&admin, "general");
        let held = carol.state().store.last_seq(&bob.me()).unwrap();
        assert_eq!(held, bob.state().store.last_seq(&bob.me()).unwrap());
        let far = held + 1_001;
        let versions = ["one", "other"].map(|text| {
            let mut forger = Forger::new(&bob);
            forger.next_seq = far;
            forger.seal(Op::Message {
                id: crate::ops::new_owned_id(&bob.me()),
                channel: general.clone(),
                text: text.into(),
                reply_to: None,
            })
        });
        let proof = encode_fork_proof(&versions[0], &versions[1]).unwrap();
        bucket.put_fork_proof(&bob.me(), far, proof).await.unwrap();

        carol.sync().await;
        assert_eq!(proof_downloads(&store, &bob), 0);
        assert!(!is_forked(&carol, &bob.me(), far));

        bob.send_message(&general, "closer", None).unwrap();
        bob.push().await.unwrap();
        // A pass looks at proofs before it reads the logs.
        carol.sync().await;
        carol.sync().await;
        assert!(is_forked(&carol, &bob.me(), far));
    }

    /// Several copies of one proof are listed; a reader downloads one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pass_downloads_one_copy_of_a_proof() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        let proof = encode_fork_proof(&one, &other).unwrap();
        for _ in 0..3 {
            bucket
                .put_fork_proof(&bob.me(), one.seq, proof.clone())
                .await
                .unwrap();
        }

        carol.sync().await;

        assert!(is_forked(&carol, &bob.me(), one.seq));
        assert_eq!(proof_downloads(&store, &bob), 1);
    }

    /// A place holding a pair is still searched, for a fork, but the
    /// object the pair came from isn't fetched again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pair_is_downloaded_once() {
        let root = tempfile::tempdir().unwrap();
        let (store, _bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let general = channel_id(&admin, "general");
        let forged = Forger::new(&bob).seal(Op::Message {
            id: crate::ops::new_owned_id(&bob.me()),
            channel: general.clone(),
            text: "forged".into(),
            reply_to: None,
        });
        bob.rename_channel(&general, "renamed").unwrap();
        bob.push().await.unwrap();
        admin.sync().await;
        admin.receive(forged.clone()).unwrap();
        admin.sync().await;
        store.downloads.lock().unwrap().clear();

        for _ in 0..3 {
            carol.sync().await;
        }

        assert_eq!(
            carol.state().store.rival(&bob.me(), forged.seq).unwrap(),
            Some(forged),
            "the pair was learned"
        );
        assert_eq!(proof_downloads(&store, &bob), 1);
    }

    /// In a bucket without a lock, junk put over the copy a holder counts
    /// on, even junk nobody can download, holds the proof back only until
    /// the holder's next pass, which puts up a new copy, once.
    #[tokio::test(flavor = "multi_thread")]
    async fn junk_put_over_a_holders_copy_doesnt_keep_the_proof_out() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        admin.receive(one.clone()).unwrap();
        admin.receive(other).unwrap();
        admin.sync().await;
        let copy = store
            .keys_under(&format!("ops/forks/{}/", bob.my_id()))
            .await
            .pop()
            .unwrap();
        bucket.put_raw(&copy, b"junk".to_vec()).await.unwrap();
        store.unreadable.lock().unwrap().insert(copy.clone());

        for _ in 0..3 {
            admin.sync().await;
        }
        carol.sync().await;

        assert!(is_forked(&carol, &bob.me(), one.seq));
        let copies = store.keys_under(&format!("ops/forks/{}/", bob.my_id())).await;
        assert_eq!(copies.len(), 2, "{copies:?}");
    }

    /// A seq or an epoch too large for the store, in a name or inside a
    /// proof, is refused like any junk; it never stops the pass, so other
    /// proofs are still learned and put up.
    #[tokio::test(flavor = "multi_thread")]
    async fn numbers_too_large_for_the_store_dont_stop_fork_proofs() {
        let root = tempfile::tempdir().unwrap();
        let (_store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        let huge_seq = format!("ops/forks/{}/{}/0-junk", bob.my_id(), u64::MAX);
        bucket.put_raw(&huge_seq, b"junk".to_vec()).await.unwrap();
        // Bob can sign two versions of an op at any seq, so that proof checks out.
        let general = channel_id(&admin, "general");
        let at_the_end = |text: &str| {
            let mut forger = Forger::new(&bob);
            forger.next_seq = u64::MAX - 1;
            forger.seal_at(
                1,
                Op::Message {
                    id: crate::ops::new_owned_id(&bob.me()),
                    channel: general.clone(),
                    text: text.into(),
                    reply_to: None,
                },
            )
        };
        let signed_at_the_end = encode_fork_proof(&at_the_end("one"), &at_the_end("another")).unwrap();
        bucket
            .put_fork_proof(&bob.me(), u64::MAX - 1, signed_at_the_end)
            .await
            .unwrap();
        let mut far_off = other.clone();
        far_off.epoch = u64::MAX;
        let huge_epoch = encode_fork_proof(&one, &far_off).unwrap();
        let huge_epoch_name = format!("ops/forks/{}/{:020}/0-junk", bob.my_id(), one.seq);
        bucket.put_raw(&huge_epoch_name, huge_epoch).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        admin.receive(one.clone()).unwrap();
        admin.receive(other).unwrap();
        carol.receive(one.clone()).unwrap();

        admin.sync().await;
        carol.sync().await;
        carol.sync().await;

        assert!(is_forked(&carol, &bob.me(), one.seq));
    }

    /// A pass fetches up to two of the largest segments' worth of bytes, so
    /// a large object put before the proof takes a pass to itself.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pass_fetches_a_bounded_number_of_bytes() {
        let root = tempfile::tempdir().unwrap();
        let (_store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        let large = vec![0; usize::try_from(crate::transport::bucket::MAX_FORK_PROOF_BYTES).unwrap()];
        let name = format!("ops/forks/{}/{:020}/0-junk", bob.my_id(), one.seq);
        bucket.put_raw(&name, large).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        admin.receive(one.clone()).unwrap();
        admin.receive(other).unwrap();
        carol.receive(one.clone()).unwrap();
        admin.sync().await;

        carol.sync().await;
        assert!(!is_forked(&carol, &bob.me(), one.seq));
        carol.sync().await;

        assert!(is_forked(&carol, &bob.me(), one.seq));
    }

    /// An object listed larger than any proof is never downloaded.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_object_listed_larger_than_any_proof_is_never_downloaded() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let (one, _other) = two_versions(&admin, &bob);
        let too_large = vec![0; usize::try_from(crate::transport::bucket::MAX_FORK_PROOF_BYTES + 1).unwrap()];
        let name = format!("ops/forks/{}/{:020}/0-junk", bob.my_id(), one.seq);
        bucket.put_raw(&name, too_large).await.unwrap();

        carol.sync().await;
        carol.sync().await;

        assert_eq!(proof_downloads(&store, &bob), 0);
    }

    /// The copy a holder relies on, written again with a proof in it (or
    /// listed under another form of version), is fetched once and still
    /// counts: no new copy goes up.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_copy_written_again_with_the_proof_still_counts() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        admin.receive(one).unwrap();
        admin.receive(other).unwrap();
        admin.sync().await;
        let copy = store
            .keys_under(&format!("ops/forks/{}/", bob.my_id()))
            .await
            .pop()
            .unwrap();
        let proof = bucket
            .fork_proof(&copy, crate::transport::bucket::MAX_FORK_PROOF_BYTES)
            .await
            .unwrap()
            .unwrap();
        bucket.put_raw(&copy, proof.to_vec()).await.unwrap();
        store.downloads.lock().unwrap().clear();

        for _ in 0..3 {
            admin.sync().await;
        }

        assert_eq!(proof_downloads(&store, &bob), 1);
        let copies = store.keys_under(&format!("ops/forks/{}/", bob.my_id())).await;
        assert_eq!(copies, vec![copy]);
    }

    /// A real proof whose first download failed waits behind no more junk
    /// that failed before it than a pass of new objects does.
    #[tokio::test(flavor = "multi_thread")]
    async fn junk_that_failed_before_cant_starve_a_proofs_retry() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        for index in 0..1_000 {
            let name = format!("ops/forks/{}/{:020}/0-junk-{index}", bob.my_id(), one.seq);
            bucket.put_raw(&name, Vec::new()).await.unwrap();
            store.unreadable.lock().unwrap().insert(name);
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        admin.receive(one.clone()).unwrap();
        admin.receive(other).unwrap();
        carol.receive(one.clone()).unwrap();
        admin.sync().await;
        let proof = store
            .keys_under(&format!("ops/forks/{}/", bob.my_id()))
            .await
            .into_iter()
            .find(|key| !key.contains("-junk-"))
            .unwrap();
        carol.sync().await;
        store.unreadable_once.lock().unwrap().insert(proof);
        carol.sync().await;
        assert!(!is_forked(&carol, &bob.me(), one.seq));

        for _ in 0..2 {
            carol.state().store.make_fork_proof_retries_due().unwrap();
            carol.sync().await;
        }

        assert!(is_forked(&carol, &bob.me(), one.seq));
    }

    /// A device keeps its proofs in the bucket even when learning from the
    /// bucket fails, say on a disk error.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_holder_puts_its_proof_up_even_when_learning_fails() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
        let (one, other) = two_versions(&admin, &bob);
        let junk = format!("ops/forks/{}/{:020}/0-junk", bob.my_id(), one.seq + 1);
        bucket.put_raw(&junk, b"junk".to_vec()).await.unwrap();
        admin.receive(one).unwrap();
        admin.receive(other).unwrap();
        admin.state().store.execute_for_test(
            "CREATE TRIGGER failing BEFORE INSERT ON fork_proofs_checked
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
        );

        admin.sync().await;

        let copies: Vec<_> = store
            .keys_under(&format!("ops/forks/{}/", bob.my_id()))
            .await
            .into_iter()
            .filter(|key| *key != junk)
            .collect();
        assert_eq!(copies.len(), 1, "{copies:?}");
    }

    /// What a device learned about objects the bucket no longer lists is
    /// forgotten, so its store doesn't keep every name junk ever had.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_device_forgets_objects_the_bucket_no_longer_lists() {
        let root = tempfile::tempdir().unwrap();
        let (store, bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
        let (one, _other) = two_versions(&admin, &bob);
        let mut names = Vec::new();
        for index in 0..3 {
            let name = format!("ops/forks/{}/{:020}/0-junk-{index}", bob.my_id(), one.seq);
            bucket.put_raw(&name, b"junk".to_vec()).await.unwrap();
            names.push(name);
        }
        let unreadable = names[2].clone();
        store.unreadable.lock().unwrap().insert(unreadable);
        carol.sync().await;
        assert_eq!(carol.state().store.settled_fork_proofs().unwrap().len(), 2);
        assert_eq!(carol.state().store.fork_proof_failures().unwrap().len(), 1);

        for name in &names {
            bucket.delete_raw(name).await.unwrap();
        }
        carol.sync().await;

        assert!(carol.state().store.settled_fork_proofs().unwrap().is_empty());
        assert!(carol.state().store.fork_proof_failures().unwrap().is_empty());
    }
}

/// A code, kit or store from a version this one doesn't accept is refused
/// before anything is written, saying which way that version lies.
mod other_versions {
    use super::*;
    use crate::{
        membership::link::Platform,
        workspace::{DeviceLinking, Profile},
        workspaces::Workspaces,
    };

    const OLDER: &str = "made by an older version of shyspace";
    const NEWER: &str = "made by a newer version of shyspace. Update shyspace.";

    /// `code` with the version in its prefix (after `tag`) set to `version`.
    fn with_version(code: &str, tag: &str, version: &str) -> String {
        let after_tag = code.strip_prefix(tag).unwrap();
        let payload = &after_tag[after_tag.find('_').unwrap()..];
        format!("{tag}{version}{payload}")
    }

    /// The same payload under older and newer versions, and with no prefix.
    fn other_versions_of(code: &str, tag: &str, unrecognised: &str) -> Vec<(String, String)> {
        let current: u64 = code
            .strip_prefix(tag)
            .and_then(|rest| rest.split('_').next())
            .unwrap()
            .parse()
            .unwrap();
        vec![
            (
                with_version(code, tag, &(current - 1).to_string()),
                OLDER.to_owned(),
            ),
            (with_version(code, tag, "1"), OLDER.to_owned()),
            (
                with_version(code, tag, &(current + 1).to_string()),
                NEWER.to_owned(),
            ),
            (
                with_version(code, tag, "99999999999999999999999"),
                NEWER.to_owned(),
            ),
            (
                code[code.find('_').unwrap() + 1..].to_owned(),
                unrecognised.to_owned(),
            ),
        ]
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_invite_from_another_version_is_refused_before_anything_is_written() {
        let (root, _bucket, admin, _bob) = admin_and_bob().await;
        let invite = admin
            .create_test_invite("for Carol", Duration::from_secs(600))
            .unwrap()
            .encode()
            .unwrap();
        for (code, expected) in other_versions_of(&invite, "shy", "not a shyspace invite code") {
            let data = data_dir(&root.path().join("carol"));

            let refused = Workspace::join(
                &data,
                &code,
                Profile {
                    name: "Carol",
                    is_bot: false,
                },
                Networking::Offline,
            )
            .await
            .err()
            .unwrap();

            assert!(refused.to_string().contains(&expected), "{code}: {refused:#}");
            assert!(!data.path.exists(), "{code}: nothing written");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_link_code_from_another_version_is_refused_before_anything_is_written() {
        let (root, _bucket, _admin, bob) = admin_and_bob().await;
        let link_code = bob.create_test_link_code().await.unwrap().encode().unwrap();
        for (code, expected) in other_versions_of(&link_code, "shyl", "This isn't a link code") {
            let read = Workspaces::read_link_code(&code).unwrap_err();
            assert!(read.to_string().contains(&expected), "{code}: {read:#}");
            let data = data_dir(&root.path().join("phone"));

            let refused = DeviceLinking::begin(data.clone(), &code, Platform::Linux)
                .await
                .err()
                .unwrap();

            let expected = expected.replace("This isn't a link code", "not a shyspace link code");
            assert!(refused.to_string().contains(&expected), "{code}: {refused:#}");
            assert!(!data.path.exists(), "{code}: nothing written");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_recovery_kit_from_another_version_is_refused_before_anything_is_written() {
        let (root, bucket, admin, _bob) = admin_and_bob().await;
        let kit = admin.recovery_kit().await.unwrap();
        for (code, expected) in other_versions_of(&kit, "shyrec", "not a shyspace recovery kit") {
            let data = data_dir(&root.path().join("new-admin-device"));

            let refused = Workspace::restore_with(&data, &code, connector(&bucket), Networking::Offline)
                .await
                .err()
                .unwrap();

            assert!(refused.to_string().contains(&expected), "{code}: {refused:#}");
            assert!(!data.path.exists(), "{code}: nothing written");
        }
    }

    /// Its log holds ops in another format, so it is refused, whichever way
    /// that version lies, and left as it was for that version to open.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_workspace_from_another_version_is_refused_and_left_as_it_was() {
        for (format, expected, refusal) in [
            (
                crypto::OLDEST_OP_FORMAT - 1,
                "made by an older version of shyspace, which this version can't open. Remove it from this device and set it up again.",
                crate::storage::StoreVersionRefusal::Older,
            ),
            (
                crypto::OP_FORMAT + 1,
                "opened by a newer version of shyspace. Update shyspace to open it.",
                crate::storage::StoreVersionRefusal::Newer,
            ),
        ] {
            let (root, bucket, _admin, bob) = admin_and_bob().await;
            bob.state().store.execute_for_test(&format!(
                "UPDATE meta SET value = x'{}' WHERE key = 'op_format'",
                hex::encode(format.to_le_bytes())
            ));
            bob.shutdown().await.unwrap();
            drop(bob);
            let data = data_dir(&root.path().join("bob"));

            for attempt in ["first", "second"] {
                let refused = Workspace::open_with(&data, connector(&bucket), Networking::Offline)
                    .await
                    .err()
                    .unwrap();

                assert!(
                    refused.to_string().contains(expected),
                    "{format}, {attempt}: {refused:#}"
                );
                assert_eq!(
                    crate::storage::StoreVersionRefusal::of(&refused),
                    Some(refusal),
                    "{format}, {attempt}"
                );
            }
        }
    }
}

/// A join or link whose key package pins a key other than the one its
/// binding was made with is refused by the admin's app.
#[tokio::test(flavor = "multi_thread")]
async fn the_admin_refuses_a_key_package_whose_credential_pins_another_key() {
    let (root, _bucket, admin, _bob) = admin_and_bob().await;
    let joiner = SecretKey::generate();
    let mls = crate::membership::mls::Mls::open(
        &root.path().join("joiner.db"),
        crate::storage::TEST_DB_KEY,
        &joiner,
        None,
        None,
    )
    .unwrap();
    let pinning_another_key = crate::signing::SignerId {
        key_hash: signer_of(&SecretKey::generate()).key_hash,
        ..signer_of(&joiner)
    };
    let key_package = mls.key_package_naming(&pinning_another_key).unwrap();
    let binding = crate::membership::mls::binding_by(&joiner, &key_package);

    let refused = admin
        .state()
        .verify_key_package(&key_package, &binding)
        .unwrap_err();

    assert!(
        format!("{refused:#}").contains("signed by the identity"),
        "{refused:#}"
    );
}

/// Someone who can forge Carol's Ed25519 signatures, and a dishonest admin
/// app, re-add Carol's key with an ML-DSA key of the forger's: the admin's
/// own app refuses it, and every member refuses to follow the commit, so
/// Carol's pin never changes and the forger never signs as her. That holds
/// for a member and a device that arrived after her removal too, so members
/// don't split over it.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_re_adding_a_member_under_another_key_is_refused_by_every_member() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let carols_pin = signer_of(&carol.inner.identity);
    admin.remove_member(&carol.my_id()).await.unwrap();
    sync_all(&[&admin, &bob]).await;
    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    let bobs_laptop = link_device(&admin, &bob, &root.path().join("bobs-laptop"), &bucket).await;
    sync_all(&[&admin, &bob, &dave, &bobs_laptop]).await;
    let forger = SecretKey::generate();
    let forged_keys = crate::signing::SigningKeys::forged(&carol.inner.identity, &forger);
    let mls = crate::membership::mls::Mls::open(
        &root.path().join("forged-carol.db"),
        crate::storage::TEST_DB_KEY,
        &carol.inner.identity,
        None,
        None,
    )
    .unwrap();
    let key_package = mls.key_package_naming(&forged_keys.signer_id()).unwrap();
    let binding = crate::membership::mls::identity_binding(&forged_keys, &key_package).unwrap();

    let refused = admin
        .state()
        .verify_key_package(&key_package, &binding)
        .unwrap_err();
    assert!(format!("{refused:#}").contains("already pinned"), "{refused:#}");

    let (from_epoch, signed) = stage_key_package_add_unchecked(&admin, &key_package, &binding);
    bucket.put_commit(from_epoch, signed).await.unwrap();

    for member in [&bob, &dave, &bobs_laptop] {
        member.sync().await;
        assert_eq!(epoch_of(member), from_epoch);
        let error = member.status().error.unwrap();
        assert!(error.contains("already pinned"), "{error}");
        let pinned = member
            .state()
            .store
            .signing_key_hash(&carols_pin.ed25519, carols_pin.scheme)
            .unwrap();
        assert_eq!(pinned, Some(carols_pin.key_hash));
    }
}

/// A key package from a fresh MLS store in `dir`, naming `keys`' signer
/// and bound by them.
fn key_package_bound_by(dir: &std::path::Path, keys: &crate::signing::SigningKeys) -> (Vec<u8>, Vec<u8>) {
    std::fs::create_dir_all(dir).unwrap();
    let mls = crate::membership::mls::Mls::open(
        &dir.join("mls.db"),
        crate::storage::TEST_DB_KEY,
        &SecretKey::generate(),
        None,
        None,
    )
    .unwrap();
    let key_package = mls.key_package_naming(&keys.signer_id()).unwrap();
    let binding = crate::membership::mls::identity_binding(keys, &key_package).unwrap();
    (key_package, binding)
}

type DuplicateAdds = fn(&SecretKey, &SecretKey) -> Vec<crate::signing::SigningKeys>;

/// A dishonest admin app's commit putting one Ed25519 key in two leaves,
/// with two pins or one. Members would pin one leaf's key and then fail,
/// for good, to store the other. Instead every member refuses the commit
/// and stays at its epoch, and still opens after a restart.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_putting_one_key_in_two_leaves_is_refused_by_every_member() {
    fn derive(identity: &SecretKey) -> crate::signing::SigningKeys {
        crate::signing::SigningKeys::derive(identity).unwrap()
    }
    let cases: [(&str, DuplicateAdds); 3] = [
        ("two adds with two pins", |mallory, _| {
            vec![
                derive(mallory),
                crate::signing::SigningKeys::forged(mallory, &SecretKey::generate()),
            ]
        }),
        ("two adds with one pin", |mallory, _| {
            vec![derive(mallory), derive(mallory)]
        }),
        ("an add of a member's key", |_, carol| vec![derive(carol)]),
    ];
    for (case, adds) in cases {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
        sync_all(&[&admin, &bob, &carol]).await;
        let key_packages = adds(&SecretKey::generate(), &carol.inner.identity)
            .iter()
            .enumerate()
            .map(|(index, keys)| key_package_bound_by(&root.path().join(format!("add-{index}")), keys))
            .collect::<Vec<_>>();

        let (from_epoch, signed) = stage_commit_unchecked(&admin, |mls, lists, map_key| {
            let adds = key_packages
                .iter()
                .map(|(key_package, binding)| {
                    mls.verify_key_package(key_package, binding)
                        .map(|(_, valid)| valid)
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            mls.commit_adds_and_removals(adds, &[], lists, map_key)
        });
        bucket.put_commit(from_epoch, signed).await.unwrap();

        for member in [&bob, &carol] {
            member.sync().await;
            assert_eq!(epoch_of(member), from_epoch, "{case}");
            let error = member.status().error.unwrap();
            assert!(
                error.contains("one member's key in two leaves"),
                "{case}: {error}"
            );
        }
        drop(bob);
        let restarted = Workspace::open_with(
            &data_dir(&root.path().join("bob")),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();
        assert_eq!(epoch_of(&restarted), from_epoch, "{case}");
    }
}

/// A dishonest admin app's key-only commit whose update path changes the
/// admin's own credential: to pin another ML-DSA key under the admin's
/// Ed25519 key, to name Bob's, or to name a fresh key nobody pinned (which
/// would stall the workspace, as every later commit comes from a key that
/// isn't the admin's). Every member refuses it and stays at its epoch.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_changing_the_admins_own_credential_is_refused_by_every_member() {
    for case in ["another pin", "bob's key", "a fresh key"] {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
        sync_all(&[&admin, &bob, &carol]).await;
        let (signer, expected) = match case {
            "another pin" => (
                crate::signing::SigningKeys::forged(&admin.inner.identity, &SecretKey::generate())
                    .signer_id(),
                "already pinned",
            ),
            "bob's key" => (
                signer_of(&bob.inner.identity),
                "changes a member's key in their leaf",
            ),
            _ => (
                signer_of(&SecretKey::generate()),
                "changes a member's key in their leaf",
            ),
        };

        let (from_epoch, signed) = stage_commit_unchecked(&admin, |mls, lists, map_key| {
            mls.update_own_credential(&signer, lists, map_key)
        });
        bucket.put_commit(from_epoch, signed).await.unwrap();

        for member in [&bob, &carol] {
            member.sync().await;
            assert_eq!(epoch_of(member), from_epoch, "{case}");
            let error = member.status().error.unwrap();
            assert!(error.contains(expected), "{case}: {error}");
        }
    }
}

/// Every member pins every member's key from the tree: the creator their
/// own, a joiner everyone in the Welcome, and the others the newcomer from
/// the commit.
#[tokio::test(flavor = "multi_thread")]
async fn every_member_pins_every_members_signing_key() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let members = [&admin, &bob, &carol];
    for holder in members {
        for member in members {
            let signer = signer_of(&member.inner.identity);
            let pinned = holder
                .state()
                .store
                .signing_key_hash(&signer.ed25519, signer.scheme)
                .unwrap();
            assert_eq!(pinned, Some(signer.key_hash));
        }
    }
}

/// A grant whose pins differ from the ones every member holds, one changed
/// or one left out, is refused before the newcomer stores anything.
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_with_other_pins_is_refused() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    admin.remove_member(&carol.my_id()).await.unwrap();
    sync_all(&[&admin, &bob]).await;
    let bobs = signer_of(&bob.inner.identity);
    let carols = signer_of(&carol.inner.identity);
    let elsewhere = signer_of(&SecretKey::generate()).key_hash;
    let tampers: [crate::membership::admin::GrantTamper; 2] = [
        Box::new(move |grant| {
            let bob_pin = grant.signing_keys.iter_mut().find(|pin| **pin == bobs).unwrap();
            bob_pin.key_hash = elsewhere;
        }),
        Box::new(move |grant| grant.signing_keys.retain(|pin| *pin != carols)),
    ];
    for (attempt, tamper) in tampers.into_iter().enumerate() {
        let attempt_root = root.path().join(format!("attempt-{attempt}"));
        std::fs::create_dir_all(&attempt_root).unwrap();
        let (dir, joined) = join_with_tampered_grant(&admin, &attempt_root, &bucket, tamper).await;
        assert_join_refused_and_cleared(&dir, joined);
    }
}

/// Someone who can forge a joiner's Ed25519 signatures asks to join in
/// their name with an ML-DSA key of their own: the admin is shown another
/// safety code than the one the joiner reads out.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_pinning_another_key_shows_another_safety_code() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    let joiner = SecretKey::generate();
    let joiners_code = crate::views::safety_code(&signer_of(&joiner));
    let forged = crate::signing::SigningKeys::forged(&joiner, &SecretKey::generate()).signer_id();
    let invite = admin
        .create_test_invite("Joiner", Duration::from_secs(600))
        .unwrap();
    admin
        .state()
        .store
        .record_join_request(&invite.token, &forged, "Joiner", false, b"request")
        .unwrap();

    let shown = admin
        .invites()
        .unwrap()
        .into_iter()
        .find(|shown| shown.token == invite.token)
        .unwrap();

    assert_eq!(
        shown.requester_id.unwrap(),
        crate::views::member_id(&forged.ed25519)
    );
    assert_ne!(shown.requester_safety_code.unwrap(), joiners_code);
}

/// A newcomer takes the pins of members removed before it joined from its
/// grant, so it holds the same pins as everyone and follows the next commit.
#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_pins_members_removed_before_it_joined() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    admin.remove_member(&carol.my_id()).await.unwrap();
    sync_all(&[&admin, &bob]).await;
    let dave = join(&admin, &root.path().join("dave"), &bucket, "Dave", false).await;
    sync_all(&[&admin, &bob, &dave]).await;

    let carols = signer_of(&carol.inner.identity);
    let pinned = dave
        .state()
        .store
        .signing_key_hash(&carols.ed25519, carols.scheme)
        .unwrap();
    assert_eq!(pinned, Some(carols.key_hash));
    assert_eq!(
        dave.state().store.signing_keys().unwrap(),
        bob.state().store.signing_keys().unwrap()
    );
    let erin = join(&admin, &root.path().join("erin"), &bucket, "Erin", false).await;
    sync_all(&[&admin, &bob, &dave, &erin]).await;
    assert_eq!(epoch_of(&dave), epoch_of(&admin));
}

/// One member flooding a conversation keeps at most 20 alerts there, and
/// someone else's alert in another conversation still stands.
#[tokio::test(flavor = "multi_thread")]
async fn a_flood_in_one_conversation_keeps_twenty_alerts_and_pushes_out_nobody() {
    use super::background_check::{Backdated, checked_admin_and_bob, previews};
    let (root, bucket, admin, bob) = checked_admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let plans = carol.create_channel("plans").unwrap();
    carol.send_message(&plans, "honest", None).unwrap();
    sync_all(&[&admin, &carol]).await;
    let general = channel_id(&admin, "general");
    let mut flood = Backdated::new(&bob);

    for number in 0..100 {
        admin
            .receive(flood.message(&general, &format!("flood {number}"), 60_000))
            .unwrap();
    }

    let rows = admin.state().store.pending_alert_rows(now_ms().unwrap()).unwrap();
    assert_eq!(rows.len(), 21);
    let alerts = admin.pending_alerts().unwrap();
    assert!(previews(&alerts).contains(&"honest".to_string()), "{alerts:?}");
}

/// One member writing in many conversations at once sounds the phone once,
/// and their next burst within 30 seconds not at all.
#[tokio::test(flavor = "multi_thread")]
async fn a_flood_across_conversations_sounds_once() {
    use super::background_check::checked_admin_and_bob;
    async fn flood(bob: &Workspace, admin: &Workspace, numbers: std::ops::Range<usize>) {
        for number in numbers {
            let channel = bob.create_channel(&format!("flood-{number}")).unwrap();
            bob.send_message(&channel, "flood", None).unwrap();
        }
        bob.sync().await;
        admin.sync().await;
    }
    let loud =
        |alerts: &crate::views::PendingAlerts| alerts.alerts.iter().filter(|alert| alert.is_loud).count();
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;

    flood(&bob, &admin, 0..5).await;
    let first = admin.pending_alerts().unwrap();
    let receipts: Vec<_> = first.alerts.iter().map(|alert| alert.receipt.clone()).collect();
    admin.confirm_alerts(&receipts).unwrap();
    flood(&bob, &admin, 5..10).await;
    let next = admin.pending_alerts().unwrap();

    assert_eq!((first.alerts.len(), loud(&first)), (5, 1));
    assert_eq!((next.alerts.len(), loud(&next)), (5, 0));
}

/// One member flooding many conversations keeps alerts in only their 10
/// newest, and loses their own oldest first.
#[tokio::test(flavor = "multi_thread")]
async fn a_flood_across_conversations_pushes_out_the_flooders_own_alerts_first() {
    use super::background_check::checked_admin_and_bob;
    let (root, bucket, admin, bob) = checked_admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &carol]).await;
    carol
        .send_message(&channel_id(&admin, "general"), "honest", None)
        .unwrap();
    sync_all(&[&admin, &carol]).await;

    for number in 0..60 {
        let channel = bob.create_channel(&format!("flood-{number}")).unwrap();
        bob.send_message(&channel, "flood", None).unwrap();
    }
    bob.sync().await;
    admin.sync().await;

    let rows = admin.state().store.pending_alert_rows(now_ms().unwrap()).unwrap();
    let conversations: std::collections::HashSet<_> =
        rows.iter().map(|row| row.conversation.clone()).collect();
    assert_eq!(conversations.len(), 11, "Bob's 10 newest and Carol's");
    assert!(
        conversations.contains(&channel_id(&admin, "general")),
        "Carol's alert stays"
    );
}

/// A flood in a conversation someone else also wrote in pushes out only the
/// flooder's own alerts there, however early that someone wrote.
#[tokio::test(flavor = "multi_thread")]
async fn a_flood_in_a_shared_conversation_keeps_the_others_alert() {
    use super::background_check::{Backdated, checked_admin_and_bob};
    let (root, bucket, admin, bob) = checked_admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &carol]).await;
    let general = channel_id(&admin, "general");
    let honest = carol.send_message(&general, "honest", None).unwrap();
    sync_all(&[&admin, &carol]).await;
    let mut flood = Backdated::new(&bob);

    for number in 0..100 {
        admin
            .receive(flood.message(&general, &format!("flood {number}"), 60_000))
            .unwrap();
    }

    let rows = admin.state().store.pending_alert_rows(now_ms().unwrap()).unwrap();
    assert_eq!(rows.len(), 20);
    assert!(rows.iter().any(|row| row.item == honest), "Carol's alert stays");
}

/// When the flooder's oldest alert sits in a conversation they share, going
/// past their 10 conversations takes only their alerts there.
#[tokio::test(flavor = "multi_thread")]
async fn a_flood_across_conversations_keeps_the_others_alert_where_the_flooder_began() {
    use super::background_check::checked_admin_and_bob;
    let (root, bucket, admin, bob) = checked_admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "first", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    let honest = carol.send_message(&general, "honest", None).unwrap();
    sync_all(&[&admin, &carol]).await;

    for number in 0..60 {
        let channel = bob.create_channel(&format!("flood-{number}")).unwrap();
        bob.send_message(&channel, "flood", None).unwrap();
    }
    bob.sync().await;
    admin.sync().await;

    let rows = admin.state().store.pending_alert_rows(now_ms().unwrap()).unwrap();
    let conversations: std::collections::HashSet<_> =
        rows.iter().map(|row| row.conversation.clone()).collect();
    assert_eq!(conversations.len(), 11, "Bob's 10 newest and Carol's");
    assert!(rows.iter().any(|row| row.item == honest), "Carol's alert stays");
}

/// An object a member plants that can never be downloaded doesn't keep a
/// device's first background check from counting: a phone checks in a
/// fresh run each time, so it would never give the object up.
#[tokio::test(flavor = "multi_thread")]
async fn a_planted_unreadable_object_doesnt_hold_off_the_first_check() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, _carol) = on_a_flaky_store(root.path()).await;
    bob.send_message(&channel_id(&admin, "general"), "news", None)
        .unwrap();
    bob.sync().await;
    plant_far_ahead(&store, &bob).await;

    let is_complete = admin.sync_once(Duration::from_secs(20)).await.unwrap();

    assert!(is_complete);
    assert!(admin.state().store.has_checked_in_background().unwrap());
}

/// A planted object doesn't hide a real failure reading someone else's log
/// in the same check.
#[tokio::test(flavor = "multi_thread")]
async fn a_planted_unreadable_object_doesnt_hide_a_failed_read() {
    let root = tempfile::tempdir().unwrap();
    let (store, _bucket, admin, bob, carol) = on_a_flaky_store(root.path()).await;
    let general = channel_id(&admin, "general");
    bob.send_message(&general, "news", None).unwrap();
    carol.send_message(&general, "more news", None).unwrap();
    sync_all(&[&bob, &carol]).await;
    plant_far_ahead(&store, &bob).await;
    *store.fail_next_list_under.lock().unwrap() = Some(format!("ops/{}", carol.my_id()));

    let is_complete = admin.sync_once(Duration::from_secs(20)).await.unwrap();

    assert!(!is_complete);
    assert!(!admin.state().store.has_checked_in_background().unwrap());
}

/// Keeps a message alert from `author` (a stand-in person id) in
/// `conversation`, as receiving it would.
fn earn_alert_from(store: &crate::storage::Store, author: u8, conversation: &str, item: &str) {
    let now = now_ms().unwrap();
    store
        .keep_pending_alert(crate::storage::EarnedAlert {
            kind: crate::views::AlertKind::Message,
            conversation,
            item,
            author: &[author; 32],
            received_ms: now,
            written_ms: now,
        })
        .unwrap();
}

fn alert_conversations_of(store: &crate::storage::Store, author: u8) -> std::collections::HashSet<String> {
    store
        .pending_alert_rows(now_ms().unwrap())
        .unwrap()
        .into_iter()
        .filter(|row| row.author == [author; 32])
        .map(|row| row.conversation)
        .collect()
}

/// One person's alerts are spread over at most 10 conversations, so a
/// flood of one message in each of many new channels keeps only 10.
#[tokio::test(flavor = "multi_thread")]
async fn a_flood_spread_thin_holds_at_most_ten_conversations() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    let store = &admin.state().store;

    for number in 0..60 {
        earn_alert_from(store, 9, &format!("flood-{number}"), &format!("f{number}"));
    }

    let conversations = alert_conversations_of(store, 9);
    assert_eq!(conversations.len(), 10);
    assert!(conversations.contains("flood-59"), "the newest stay");
}

/// With the table nearly full, a flooder holding as many alerts as a busy
/// colleague loses the tie, so adding one-message conversations pushes out
/// the flooder's own, never the colleague's.
#[tokio::test(flavor = "multi_thread")]
async fn a_flood_spread_thin_loses_ties_to_a_busy_colleague() {
    let (_root, _bucket, admin, _bob) = admin_and_bob().await;
    let store = &admin.state().store;
    for number in 0..6 {
        earn_alert_from(store, 1, &format!("colleague-{number}"), &format!("c{number}"));
    }
    for filler in 0..39 {
        let author = 10 + u8::try_from(filler / 5).unwrap();
        earn_alert_from(store, author, &format!("quiet-{filler}"), &format!("q{filler}"));
    }

    for number in 0..30 {
        earn_alert_from(store, 9, &format!("flood-{number}"), &format!("f{number}"));
    }

    assert_eq!(
        alert_conversations_of(store, 1).len(),
        6,
        "the colleague keeps all"
    );
}

/// An author's clock can say anything: a message dated a year ahead is
/// kept as if written when it arrived, so it neither outlives the week
/// nor sorts ahead of what arrived after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_future_dated_message_neither_outlives_nor_outranks_others() {
    use super::background_check::{Backdated, checked_admin_and_bob, previews};
    let (root, bucket, admin, bob) = checked_admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    let plans = carol.create_channel("plans").unwrap();
    sync_all(&[&admin, &carol]).await;
    let year_ms = 365 * 24 * 60 * 60 * 1000;

    admin
        .receive(Backdated::new(&bob).message(&channel_id(&admin, "general"), "from the future", -year_ms))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    carol.send_message(&plans, "arrived later", None).unwrap();
    carol.sync().await;
    admin.sync().await;

    assert_eq!(
        previews(&admin.pending_alerts().unwrap()),
        vec!["arrived later", "from the future"]
    );
    let now = now_ms().unwrap();
    let rows = admin.state().store.pending_alert_rows(now).unwrap();
    assert!(rows.iter().all(|row| row.written_ms <= row.received_ms));
    let a_week_and_a_day = now + 8 * 24 * 60 * 60 * 1000;
    assert!(
        admin
            .state()
            .store
            .pending_alert_rows(a_week_and_a_day)
            .unwrap()
            .is_empty()
    );
}

/// A message taken back (a pasted password) never shows in an alert,
/// whether it was deleted before or after this device saw it.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_deleted_after_it_was_written_never_alerts() {
    use super::background_check::checked_admin_and_bob;
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let before = bob.send_message(&general, "hunter2", None).unwrap();
    bob.delete_message(&before).unwrap();
    bob.sync().await;
    admin.sync_once(Duration::from_secs(20)).await.unwrap();
    assert!(admin.pending_alerts().unwrap().alerts.is_empty());

    let after = bob.send_message(&general, "hunter3", None).unwrap();
    bob.sync().await;
    admin.sync_once(Duration::from_secs(20)).await.unwrap();
    bob.delete_message(&after).unwrap();
    bob.sync().await;

    admin.sync_once(Duration::from_secs(20)).await.unwrap();
    assert!(admin.pending_alerts().unwrap().alerts.is_empty());
}

/// Ops a removed member writes past their frozen log never count, so they
/// never alert.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_members_late_ops_never_alert() {
    use super::background_check::{Backdated, checked_admin_and_bob};
    let (_root, _bucket, admin, bob) = checked_admin_and_bob().await;
    let general = channel_id(&admin, "general");
    admin.remove_member(&bob.my_id()).await.unwrap();

    let late = Backdated::new(&bob).message(&general, "after removal", 0);
    let _refused_or_dropped = admin.receive(late);

    assert!(!texts_in(&admin, &general).contains(&"after removal".to_string()));
    assert!(admin.pending_alerts().unwrap().alerts.is_empty());
}

/// Seals `notice` from `author` with `notice_key`, signed for `device` in
/// `workspace_id`.
fn notice_sealed(
    author: &Workspace,
    workspace_id: &str,
    device: &iroh::PublicKey,
    notice_key: &[u8],
    notice: &crate::notices::format::Notice,
) -> Vec<u8> {
    crate::notices::format::seal_notice(
        &author.inner.identity,
        crate::notices::format::Recipient { workspace_id, device },
        notice_key,
        notice,
    )
    .unwrap()
}

/// A notice opens only on the device, in the workspace and with the key it
/// was sealed and signed for, so one can't be replayed to someone else.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_opens_only_where_it_was_sent() {
    use super::notice_registration::{current_notice_public, notice_from, registered};
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&admin);
    registered(&bob);
    let workspace_id = admin.inner.config.workspace_id.clone();
    let notice = notice_from(&admin);
    let bob_key = current_notice_public(&bob);
    let admin_key = current_notice_public(&admin);

    let to_bob = notice_sealed(&admin, &workspace_id, &bob.me(), &bob_key, &notice);
    assert!(bob.open_notice(&to_bob).is_ok());

    let misdirected = [
        (
            "to another device",
            notice_sealed(&admin, &workspace_id, &admin.me(), &admin_key, &notice),
        ),
        (
            "signed for another device",
            notice_sealed(&admin, &workspace_id, &admin.me(), &bob_key, &notice),
        ),
        (
            "from another workspace",
            notice_sealed(&admin, "another", &bob.me(), &bob_key, &notice),
        ),
    ];
    for (name, wire) in misdirected {
        assert!(bob.open_notice(&wire).is_err(), "{name}");
    }
}

/// A notice changed anywhere on its way is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_changed_notice_never_opens() {
    use super::notice_registration::{current_notice_public, notice_from, registered};
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let workspace_id = admin.inner.config.workspace_id.clone();
    let wire = notice_sealed(
        &admin,
        &workspace_id,
        &bob.me(),
        &current_notice_public(&bob),
        &notice_from(&admin),
    );

    for at in [0, 1, wire.len() / 2, wire.len() - 1] {
        let mut changed = wire.clone();
        changed[at] ^= 1;
        assert!(bob.open_notice(&changed).is_err(), "byte {at}");
    }
    assert!(bob.open_notice(&wire[..wire.len() - 1]).is_err(), "cut");
}

/// A phone shows a notice's preview before it syncs the message, so the
/// preview comes out on one line with nothing that hides or reorders text,
/// whatever the sender put in it.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_preview_cant_hide_or_reorder_text() {
    use super::notice_registration::{current_notice_public, notice_from, registered};
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let workspace_id = admin.inner.config.workspace_id.clone();
    let notice = crate::notices::format::Notice {
        preview: "pay\u{202E}gnp.exe\nnow\u{2028}\u{0007}ok \u{2067}left\u{2069} 👩\u{200D}💻".into(),
        ..notice_from(&admin)
    };
    let wire = notice_sealed(
        &admin,
        &workspace_id,
        &bob.me(),
        &current_notice_public(&bob),
        &notice,
    );

    let opened = bob.open_notice(&wire).unwrap();

    assert_eq!(opened.preview, "paygnp.exe now ok left 👩\u{200D}💻");
}

/// What right-to-left and other scripts need comes through untouched, as
/// it does in chat: direction marks, the zero-width non-joiner Persian
/// spelling uses, and variation selectors.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_preview_keeps_what_honest_text_needs() {
    use super::notice_registration::{current_notice_public, notice_from, registered};
    let (_root, _bucket, admin, bob) = admin_and_bob().await;
    registered(&bob);
    let workspace_id = admin.inner.config.workspace_id.clone();
    let honest = "می\u{200C}خواهم ساعت ۳ \u{200F}(meeting)\u{200E} \u{061C}x ❤\u{FE0F} 葛\u{E0100}\u{200B}";
    let notice = crate::notices::format::Notice {
        preview: honest.into(),
        ..notice_from(&admin)
    };
    let wire = notice_sealed(
        &admin,
        &workspace_id,
        &bob.me(),
        &current_notice_public(&bob),
        &notice,
    );

    assert_eq!(bob.open_notice(&wire).unwrap().preview, honest);
}

/// One version signed with Ed25519 alone and one signed hybrid at one place
/// in an author's log (#315). The hybrid one counts when its number is in
/// order, so someone who can forge Ed25519 can't block or replace a hybrid
/// op; and numbers are dense and cut at a removal, so a removed member
/// can't write a late op back into their log.
mod versions_of_both_kinds {
    use super::*;
    use crate::{membership::device_change::DeviceChange, ops::new_owned_id, storage::ProofKind};

    fn message(author: &Workspace, channel: &str, text: &str) -> Op {
        Op::Message {
            id: new_owned_id(&author.me()),
            channel: channel.to_owned(),
            text: text.into(),
            reply_to: None,
        }
    }

    fn rename(channel: &str, name: &str) -> Op {
        Op::ChannelRename {
            id: channel.to_owned(),
            name: name.to_owned(),
        }
    }

    fn name_of(member: &Workspace, channel: &str) -> String {
        let channels = member.channels().unwrap();
        channels
            .into_iter()
            .find(|shown| shown.id == channel)
            .map(|shown| shown.name)
            .unwrap()
    }

    fn texts(member: &Workspace, channel: &str) -> Vec<String> {
        member
            .messages(channel, None, 50)
            .unwrap()
            .into_iter()
            .map(|message| message.text)
            .collect()
    }

    async fn has_proof_in_bucket(bucket: &Bucket, author: &iroh::PublicKey, seq: u64) -> bool {
        bucket
            .fork_proofs()
            .await
            .unwrap()
            .iter()
            .any(|listed| listed.author == *author && listed.seq == seq)
    }

    /// Puts up a proof that `author` signed two Ed25519 versions of their op
    /// `seq`, as someone who can forge their signature could.
    async fn plant_fork(bucket: &Bucket, author: &Workspace, channel: &str, seq: u64) -> Vec<u8> {
        let versions = ["one", "other"].map(|text| {
            let mut forger = Forger::new(author);
            forger.next_seq = seq;
            forger.seal(message(author, channel, text))
        });
        let proof = encode_fork_proof(&versions[0], &versions[1]).unwrap();
        bucket
            .put_fork_proof(&author.me(), seq, proof.clone())
            .await
            .unwrap();
        proof
    }

    /// `author`'s own envelope at `seq`.
    fn stored(author: &Workspace, seq: u64) -> Envelope {
        author
            .state()
            .store
            .envelopes_between(&author.me(), seq, seq)
            .unwrap()
            .pop()
            .unwrap()
    }

    /// Seals `op` as `author`'s at `seq` in `epoch`, numbered `number` if
    /// it is hybrid: written back into their log.
    fn written_back(author: &Workspace, epoch: u64, seq: u64, number: u64, op: Op) -> Envelope {
        let mut forger = Forger::new(author).in_epoch(epoch).numbered(number);
        forger.next_seq = seq;
        forger.seal(op)
    }

    /// Whoever can forge Bob's Ed25519 signature gets a message to Carol
    /// first, at the place of Bob's real rename. Every device ends with the
    /// rename, whichever version it saw first, and the pair is shared. Bob
    /// is told.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_forged_ed25519_op_cant_take_the_place_of_a_hybrid_one() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let seq = bob.state().store.next_seq(&bob.me()).unwrap();
        let forged = Forger::new(&bob).seal(message(&bob, &general, "forged"));
        carol.receive(forged.clone()).unwrap();
        assert_eq!(texts(&carol, &general), ["forged"]);

        bob.rename_channel(&general, "renamed").unwrap();
        bob.push().await.unwrap();
        admin.sync().await;
        admin.receive(forged).unwrap();
        sync_all_with_one_warned(&[&admin, &carol], &bob).await;

        for member in [&admin, &bob, &carol] {
            assert_eq!(name_of(member, &general), "renamed");
            assert!(texts(member, &general).is_empty());
        }
        assert!(has_proof_in_bucket(&bucket, &bob.me(), seq).await);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_forged_ed25519_op_cant_stop_a_device_removal() {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
        let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
        sync_all(&[&admin, &bob, &carol, &phone]).await;
        let general = channel_id(&admin, "general");
        let removal = Forger::new(&bob).seal(Op::DeviceChange {
            change: DeviceChange::Remove {
                devices: vec![phone.me()],
            },
        });
        let forged = Forger::new(&bob).seal(message(&bob, &general, "forged"));

        carol.receive(forged.clone()).unwrap();
        carol.receive(removal.clone()).unwrap();
        admin.receive(removal.clone()).unwrap();
        admin.receive(forged).unwrap();
        sync_all(&[&admin, &carol]).await;

        for member in [&admin, &carol] {
            let kept = member.state().store.device_changes().unwrap();
            assert!(
                kept.iter()
                    .any(|change| change.author == bob.me() && change.seq == removal.seq),
                "the removal still counts"
            );
            assert!(texts(member, &general).is_empty());
        }
    }

    /// A forged message too large for its kind is kept as a header alone,
    /// with nothing to compare; the hybrid op still takes its place, and
    /// the device that saw both whole shares the pair. Bob is told.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_forged_ed25519_op_too_large_to_keep_cant_block_a_hybrid_one() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let seq = bob.state().store.next_seq(&bob.me()).unwrap();
        let too_large = message(&bob, &general, &"x".repeat(300_000));
        let forged = Forger::new(&bob).seal(too_large.clone());
        assert!(!forged.fits_size_limit(&too_large));
        carol.receive(forged.clone()).unwrap();

        bob.rename_channel(&general, "renamed").unwrap();
        bob.push().await.unwrap();
        admin.sync().await;
        admin.receive(forged).unwrap();
        sync_all_with_one_warned(&[&admin, &carol], &bob).await;

        for member in [&admin, &bob, &carol] {
            assert_eq!(name_of(member, &general), "renamed");
        }
        assert!(has_proof_in_bucket(&bucket, &bob.me(), seq).await);
    }

    /// Two forged Ed25519 versions are a fork, as before, but a fork of
    /// that kind alone: the hybrid op at their place still counts. Bob
    /// signed neither, so he is told.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_forged_ed25519_versions_cant_block_a_hybrid_op() {
        let (_root, _bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let one = Forger::new(&bob).seal(message(&bob, &general, "one"));
        let other = Forger::new(&bob).seal(message(&bob, &general, "other"));
        carol.receive(one.clone()).unwrap();
        carol.receive(other.clone()).unwrap();
        assert!(texts(&carol, &general).is_empty());

        bob.rename_channel(&general, "renamed").unwrap();
        bob.push().await.unwrap();
        admin.sync().await;
        admin.receive(one).unwrap();
        admin.receive(other).unwrap();
        sync_all_with_one_warned(&[&admin, &carol], &bob).await;

        for member in [&admin, &bob, &carol] {
            assert_eq!(name_of(member, &general), "renamed");
            assert!(texts(member, &general).is_empty());
        }
    }

    /// Two Ed25519 versions at a place still leave it open to a hybrid
    /// fork. Bob signs two at his rename's place, which Carol sees, and a
    /// second hybrid version, which only Ada sees: Carol still fetches
    /// Ada's proof, and the place drops everywhere.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_device_holding_an_ed25519_fork_still_learns_a_hybrid_fork_there() {
        let (_root, _bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let number = bob.state().store.next_hybrid_number(&bob.me()).unwrap();
        bob.rename_channel(&general, "real").unwrap();
        let seq = bob.state().store.last_seq(&bob.me()).unwrap();
        sync_all(&[&admin, &bob, &carol]).await;
        for text in ["one", "other"] {
            let mut forger = Forger::new(&bob);
            forger.next_seq = seq;
            carol.receive(forger.seal(message(&bob, &general, text))).unwrap();
        }
        carol.sync().await;
        assert_eq!(name_of(&carol, &general), "real");

        let second = written_back(&bob, epoch_of(&bob), seq, number, rename(&general, "second"));
        admin.receive(second).unwrap();
        for _ in 0..2 {
            sync_all(&[&admin, &carol]).await;
        }

        for member in [&admin, &carol] {
            assert_eq!(name_of(member, &general), "general");
        }
    }

    /// Someone who can forge Bob's Ed25519 signature puts two versions at
    /// his next place, which Carol takes in. Bob's hybrid op there reaches
    /// her only in the pair Ada shares; she still fetches it, so it counts,
    /// and so does his next hybrid op.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_device_holding_an_ed25519_fork_still_learns_the_hybrid_op_there() {
        let (_root, _bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let one = Forger::new(&bob).seal(message(&bob, &general, "one"));
        let other = Forger::new(&bob).seal(message(&bob, &general, "other"));
        carol.receive(one.clone()).unwrap();
        carol.receive(other).unwrap();
        carol.sync().await;

        bob.rename_channel(&general, "first").unwrap();
        bob.rename_channel(&general, "second").unwrap();
        admin.receive(stored(&bob, one.seq)).unwrap();
        admin.receive(one.clone()).unwrap();
        admin.sync().await;
        carol.receive(stored(&bob, one.seq + 1)).unwrap();
        for _ in 0..2 {
            carol.sync().await;
        }

        assert_eq!(name_of(&carol, &general), "second");
        assert!(texts(&carol, &general).is_empty());
    }

    /// Proofs of both kinds at one place: a pass that learns the Ed25519
    /// fork first still fetches the hybrid one.
    #[tokio::test(flavor = "multi_thread")]
    async fn one_pass_learns_every_kind_of_fork_at_a_place() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let number = bob.state().store.next_hybrid_number(&bob.me()).unwrap();
        bob.rename_channel(&general, "real").unwrap();
        let seq = bob.state().store.last_seq(&bob.me()).unwrap();
        sync_all(&[&admin, &bob, &carol]).await;
        let ed25519_versions = ["one", "other"].map(|text| {
            let mut forger = Forger::new(&bob);
            forger.next_seq = seq;
            forger.seal(message(&bob, &general, text))
        });
        let second = written_back(&bob, epoch_of(&bob), seq, number, rename(&general, "second"));
        for (first, other) in [
            (&ed25519_versions[0], &ed25519_versions[1]),
            (&stored(&bob, seq), &second),
        ] {
            let proof = encode_fork_proof(first, other).unwrap();
            bucket.put_fork_proof(&bob.me(), seq, proof).await.unwrap();
            // Fetched oldest first, by the time the bucket gives each.
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        carol.sync().await;

        assert_eq!(name_of(&carol, &general), "general");
    }

    /// Someone who can forge Bob's Ed25519 signature plants forks at his
    /// next places. His writes go on, public and private: what lands on a
    /// forked place drops on every device, the next ones count.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_forged_fork_at_our_next_place_doesnt_stop_us_writing() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let plans = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
        sync_all(&[&admin, &bob, &carol]).await;

        for (channel, texts) in [
            (&general, ["dropped", "counted"]),
            (&plans, ["dropped too", "counted too"]),
        ] {
            let next = bob.state().store.next_seq(&bob.me()).unwrap();
            plant_fork(&bucket, &bob, &general, next).await;
            bob.sync().await;
            let [dropped, counted] = texts;
            bob.set_draft(channel, dropped).unwrap();
            bob.send_message(channel, dropped, None).unwrap();
            let drafts: Vec<_> = bob
                .drafts()
                .unwrap()
                .into_iter()
                .map(|draft| draft.text)
                .collect();
            assert_eq!(drafts, [dropped], "the draft of what didn't count stays");
            bob.send_message(channel, counted, None).unwrap();
        }
        bob.sync().await;
        assert_warned_signed_as_this_device(&bob);
        sync_all(&[&admin, &carol]).await;

        for member in [&admin, &bob, &carol] {
            assert_eq!(texts(member, &general), ["counted"]);
        }
        for member in [&bob, &carol] {
            assert_eq!(texts(member, &plans), ["counted too"]);
        }
    }

    /// A hybrid op Bob writes on a forged fork at his next place counts,
    /// on his own device at once too.
    #[tokio::test(flavor = "multi_thread")]
    async fn our_hybrid_op_on_a_forged_fork_counts_at_once() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let next = bob.state().store.next_seq(&bob.me()).unwrap();
        plant_fork(&bucket, &bob, &general, next).await;
        bob.sync().await;

        bob.rename_channel(&general, "renamed").unwrap();

        assert_eq!(name_of(&bob, &general), "renamed");
        bob.push().await.unwrap();
        sync_all(&[&admin, &carol]).await;
        for member in [&admin, &carol] {
            assert_eq!(name_of(member, &general), "renamed");
        }
    }

    /// One pass learns a fork ahead of Bob's log, which changes nothing
    /// yet, and then one at his message: the message still drops.
    #[tokio::test(flavor = "multi_thread")]
    async fn forks_learned_in_one_pass_settle_from_the_earliest() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.send_message(&general, "hello", None).unwrap();
        let seq = bob.state().store.last_seq(&bob.me()).unwrap();
        sync_all(&[&admin, &bob, &carol]).await;
        assert_eq!(texts(&carol, &general), ["hello"]);

        plant_fork(&bucket, &bob, &general, seq + 5).await;
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        plant_fork(&bucket, &bob, &general, seq).await;
        carol.sync().await;

        assert!(texts(&carol, &general).is_empty());
    }

    /// A fork at one of Bob's places shows someone signing as his device,
    /// as it signs one version of each op: his app says so, also after a
    /// restart.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_fork_at_a_members_own_place_warns_for_good() {
        let (root, bucket, admin, bob, _carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.send_message(&general, "mine", None).unwrap();
        let mine = bob.state().store.last_seq(&bob.me()).unwrap();
        let mut forger = Forger::new(&bob);
        forger.next_seq = mine;
        bob.receive(forger.seal(message(&bob, &general, "against mine")))
            .unwrap();
        bob.sync().await;
        assert!(is_forked(&bob, &bob.me(), mine));
        assert_warned_signed_as_this_device(&bob);

        drop(bob);
        let bob = Workspace::open_with(
            &data_dir(&root.path().join("bob")),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();
        bob.sync().await;
        assert_warned_signed_as_this_device(&bob);
    }

    /// A forged Ed25519 version that reaches Bob beside his rename is kept
    /// as its rival, and tells him someone signed as his device.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_forged_version_beside_a_members_hybrid_op_warns_them() {
        let (_root, _bucket, admin, bob, _carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.rename_channel(&general, "renamed").unwrap();
        let place = bob.state().store.last_seq(&bob.me()).unwrap();
        let mut forger = Forger::new(&bob);
        forger.next_seq = place;

        bob.receive(forger.seal(message(&bob, &general, "forged")))
            .unwrap();
        bob.sync().await;

        let rival = bob.state().store.rival(&bob.me(), place);
        assert!(rival.unwrap().is_some());
        assert_eq!(name_of(&bob, &general), "renamed");
        assert_warned_signed_as_this_device(&bob);
    }

    /// A restore that lost ops can make the admin's device sign a second
    /// version, so a fork against a version it holds doesn't warn it; one
    /// at a place it hasn't written does.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_admin_is_warned_only_of_forks_without_its_version() {
        let (_root, bucket, admin, _bob, _carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        admin.send_message(&general, "mine", None).unwrap();
        let mine = admin.state().store.last_seq(&admin.me()).unwrap();
        let mut forger = Forger::new(&admin);
        forger.next_seq = mine;
        admin
            .receive(forger.seal(message(&admin, &general, "against mine")))
            .unwrap();
        admin.sync().await;
        assert!(is_forked(&admin, &admin.me(), mine));
        assert_eq!(admin.status().error, None);

        plant_fork(&bucket, &admin, &general, mine + 1).await;
        admin.sync().await;

        assert_warned_signed_as_this_device(&admin);
    }

    /// The warning has a place of its own in Bob's sync status: a pass
    /// with nothing else wrong still counts as synced, and a real failure
    /// shows as one beside it rather than behind it.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_signed_as_this_device_warning_hides_no_other_status() {
        let (_root, _bucket, admin, bob, _carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let synced_before = bob.status().last_sync_ms;
        assert!(
            bob.receive(Forger::new(&bob).seal(message(&bob, &general, "forged")))
                .is_err()
        );
        bob.sync().await;
        assert_warned_signed_as_this_device(&bob);
        assert!(
            bob.status().last_sync_ms > synced_before,
            "the pass counts as synced"
        );

        bob.state().store.execute_for_test(
            "CREATE TRIGGER fail_applying BEFORE INSERT ON ops
             BEGIN SELECT RAISE(ABORT, 'a simulated full disk'); END;",
        );
        admin.send_message(&general, "from the admin", None).unwrap();
        admin.sync().await;
        bob.sync().await;
        bob.sync().await;

        let status = bob.status();
        assert!(status.signed_as_this_device);
        let error = status.error.unwrap();
        assert!(error.contains("a simulated full disk"), "{error}");
    }

    /// An op signed as Bob at a place he hasn't written was signed by
    /// someone else: his device refuses it and says so. Junk under his name
    /// proves nothing, so it is refused quietly.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_op_signed_as_this_device_that_it_never_wrote_is_refused() {
        let (_root, _bucket, admin, bob, _carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let next = bob.state().store.next_seq(&bob.me()).unwrap();
        let forged = Forger::new(&bob).seal(message(&bob, &general, "forged"));
        assert_eq!(forged.seq, next);
        let mut junk = forged.clone();
        junk.ciphertext[0] ^= 1;

        assert!(bob.receive(junk).is_err());
        bob.sync().await;
        assert_eq!(bob.status().error, None, "junk proves nothing");
        assert!(bob.receive(forged).is_err());
        bob.sync().await;

        assert_warned_signed_as_this_device(&bob);
        assert!(texts(&bob, &general).is_empty());
        bob.send_message(&general, "real", None).unwrap();
        assert_eq!(bob.state().store.last_seq(&bob.me()).unwrap(), next);
    }

    /// Only a restored admin takes in ops of its own it never wrote: one
    /// never restored wrote every op of its own, like any other device.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_admin_never_restored_refuses_an_op_of_its_own_it_never_wrote() {
        let (_root, _bucket, admin, _bob, _carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let forged = Forger::new(&admin).seal(message(&admin, &general, "forged"));

        assert!(admin.receive(forged).is_err());
        admin.sync().await;

        assert_warned_signed_as_this_device(&admin);
        assert!(!texts(&admin, &general).contains(&"forged".to_string()));
    }

    /// A restored admin takes in only validly signed ops of its own that it
    /// never wrote: junk under its name is still refused quietly, and its
    /// next op takes that place.
    #[tokio::test(flavor = "multi_thread")]
    async fn junk_under_a_restored_admins_name_is_still_refused() {
        let (root, bucket, admin, _bob) = admin_and_bob().await;
        let kit = admin.recovery_kit().await.unwrap();
        let general = channel_id(&admin, "general");
        drop(admin);
        let restored = Workspace::restore_with(
            &data_dir(&root.path().join("ada-new-laptop")),
            &kit,
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();
        let next = restored.state().store.next_seq(&restored.me()).unwrap();
        let mut junk = Forger::new(&restored).seal(message(&restored, &general, "junk"));
        junk.ciphertext[0] ^= 1;

        assert!(restored.receive(junk).is_err());
        restored.sync().await;

        assert_eq!(restored.status().error, None);
        restored.send_message(&general, "real", None).unwrap();
        assert_eq!(restored.state().store.last_seq(&restored.me()).unwrap(), next);
    }

    /// Someone puts a real proof of a fork at Bob's rename's place under a
    /// name taken from a proof at another place, which every device holds.
    /// A name counts only at its own place, so every device still learns
    /// the fork.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_real_proof_named_after_a_held_one_still_reaches_every_device() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.send_message(&general, "hello", None).unwrap();
        let held_at = bob.state().store.last_seq(&bob.me()).unwrap();
        let number = bob.state().store.next_hybrid_number(&bob.me()).unwrap();
        bob.rename_channel(&general, "renamed").unwrap();
        let place = bob.state().store.last_seq(&bob.me()).unwrap();
        bob.push().await.unwrap();
        let held = plant_fork(&bucket, &bob, &general, held_at).await;
        sync_all(&[&admin, &carol]).await;
        for member in [&admin, &carol] {
            assert!(is_forked(member, &bob.me(), held_at));
            assert_eq!(name_of(member, &general), "renamed");
        }

        let other = written_back(&bob, epoch_of(&bob), place, number, rename(&general, "other"));
        let proof = encode_fork_proof(&stored(&bob, place), &other).unwrap();
        let name = format!(
            "ops/forks/{}/{place:020}/{}-chosen",
            bob.my_id(),
            blake3::hash(&held).to_hex()
        );
        bucket.put_raw(&name, proof).await.unwrap();
        sync_all(&[&admin, &carol]).await;

        for member in [&admin, &carol] {
            let is_forked_there = member
                .state()
                .store
                .has_proof(&bob.me(), place, ProofKind::Hybrid);
            assert!(is_forked_there.unwrap());
            assert_eq!(name_of(member, &general), "general");
        }
    }

    /// Ada holds proofs at Bob's rename's place when a real proof of a fork
    /// there goes up named after one of them, so she passes it over. Carol,
    /// who holds none there, learns the fork from it and, as it isn't named
    /// after what it holds, puts up a copy of her own: Ada learns it too.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_device_learning_from_a_misnamed_proof_puts_up_its_own_copy() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let number = bob.state().store.next_hybrid_number(&bob.me()).unwrap();
        bob.rename_channel(&general, "renamed").unwrap();
        let place = bob.state().store.last_seq(&bob.me()).unwrap();
        sync_all(&[&admin, &bob, &carol]).await;
        for text in ["one", "other"] {
            let mut forger = Forger::new(&bob);
            forger.next_seq = place;
            admin.receive(forger.seal(message(&bob, &general, text))).unwrap();
        }
        let held = admin
            .state()
            .store
            .fork_proofs()
            .unwrap()
            .into_iter()
            .find(|fork| fork.kind == ProofKind::Ed25519)
            .unwrap();

        let other = written_back(&bob, epoch_of(&bob), place, number, rename(&general, "other"));
        let proof = encode_fork_proof(&stored(&bob, place), &other).unwrap();
        let name = format!(
            "ops/forks/{}/{place:020}/{}-chosen",
            bob.my_id(),
            held.name_hashes[0]
        );
        bucket.put_raw(&name, proof).await.unwrap();
        sync_all(&[&carol, &admin]).await;

        for member in [&admin, &carol] {
            let is_forked_there = member
                .state()
                .store
                .has_proof(&bob.me(), place, ProofKind::Hybrid);
            assert!(is_forked_there.unwrap());
            assert_eq!(name_of(member, &general), "general");
        }
    }

    /// Someone writes another proof of the same fork, of the same size,
    /// over Carol's copy. Named after her proof, it no longer holds it, so
    /// she puts up a new copy.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_copy_rewritten_with_another_proof_goes_up_again() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.send_message(&general, "hello", None).unwrap();
        let seq = bob.state().store.last_seq(&bob.me()).unwrap();
        sync_all(&[&admin, &bob, &carol]).await;
        let held = plant_fork(&bucket, &bob, &general, seq).await;
        carol.sync().await;
        let copy = carol
            .state()
            .store
            .fork_proof_copy(&bob.me(), seq, ProofKind::Ed25519);
        let (path, _) = copy.unwrap().unwrap();

        let versions = ["two", "fifth"].map(|text| {
            let mut forger = Forger::new(&bob);
            forger.next_seq = seq;
            forger.seal(message(&bob, &general, text))
        });
        let another = encode_fork_proof(&versions[0], &versions[1]).unwrap();
        assert_eq!(another.len(), held.len());
        bucket.put_raw(&path, another).await.unwrap();
        carol.sync().await;

        let copy = carol
            .state()
            .store
            .fork_proof_copy(&bob.me(), seq, ProofKind::Ed25519);
        let (new_path, _) = copy.unwrap().unwrap();
        assert_ne!(new_path, path);
        let named_after = blake3::hash(&held).to_hex().to_string();
        assert!(new_path.rsplit('/').next().unwrap().starts_with(&named_after));
    }

    /// Carol learns two pairs in one pass, and keeping the first's version
    /// fails: the second's version is still kept, and the failure shows.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pair_that_fails_doesnt_lose_the_next_ones_version() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let mut places = Vec::new();
        for name in ["one", "two"] {
            bob.rename_channel(&general, name).unwrap();
            places.push(bob.state().store.last_seq(&bob.me()).unwrap());
        }
        sync_all(&[&admin, &bob, &carol]).await;
        for &place in &places {
            let mut forger = Forger::new(&bob);
            forger.next_seq = place;
            let forged = forger.seal(message(&bob, &general, "forged"));
            let proof = encode_fork_proof(&forged, &stored(&bob, place)).unwrap();
            bucket.put_fork_proof(&bob.me(), place, proof).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        carol.state().store.execute_for_test(&format!(
            "CREATE TRIGGER fail_keeping_a_rival BEFORE UPDATE OF rival ON ops WHEN NEW.seq = {}
             BEGIN SELECT RAISE(ABORT, 'a simulated full disk'); END;",
            places[0]
        ));

        carol.sync().await;

        assert!(carol.status().error.is_some());
        let rival = carol.state().store.rival(&bob.me(), places[1]);
        assert!(rival.unwrap().is_some());
    }

    /// Keeping a pair's version fails once: the next pass fetches the pair
    /// again and keeps it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pair_that_fails_is_taken_in_at_the_next_pass() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.rename_channel(&general, "renamed").unwrap();
        let place = bob.state().store.last_seq(&bob.me()).unwrap();
        sync_all(&[&admin, &bob, &carol]).await;
        let mut forger = Forger::new(&bob);
        forger.next_seq = place;
        let forged = forger.seal(message(&bob, &general, "forged"));
        let proof = encode_fork_proof(&forged, &stored(&bob, place)).unwrap();
        bucket.put_fork_proof(&bob.me(), place, proof).await.unwrap();
        carol.state().store.execute_for_test(
            "CREATE TRIGGER fail_keeping_a_rival BEFORE UPDATE OF rival ON ops
             BEGIN SELECT RAISE(ABORT, 'a simulated full disk'); END;",
        );
        carol.sync().await;
        assert!(carol.status().error.is_some());
        assert!(carol.state().store.rival(&bob.me(), place).unwrap().is_none());

        carol
            .state()
            .store
            .execute_for_test("DROP TRIGGER fail_keeping_a_rival");
        carol.sync().await;

        assert_eq!(carol.status().error, None);
        assert!(carol.state().store.rival(&bob.me(), place).unwrap().is_some());
    }

    /// Carol's pass fails after fetching a proof, before recording it: the
    /// object isn't taken as settled, so the next pass learns the fork.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pass_cut_short_after_fetching_a_proof_fetches_it_again() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.send_message(&general, "hello", None).unwrap();
        let seq = bob.state().store.last_seq(&bob.me()).unwrap();
        sync_all(&[&admin, &bob, &carol]).await;
        plant_fork(&bucket, &bob, &general, seq).await;
        carol.state().store.execute_for_test(
            "CREATE TRIGGER fail_recording_a_fork BEFORE INSERT ON forks
             BEGIN SELECT RAISE(ABORT, 'a simulated full disk'); END;",
        );
        carol.sync().await;
        assert!(carol.status().error.is_some());
        assert!(!is_forked(&carol, &bob.me(), seq));

        carol
            .state()
            .store
            .execute_for_test("DROP TRIGGER fail_recording_a_fork");
        carol.sync().await;

        assert!(is_forked(&carol, &bob.me(), seq));
        assert!(texts(&carol, &general).is_empty());
    }

    /// The database gives up Carol's pass while she keeps her second pair's
    /// version, as a full disk can, which takes back the first's too: the
    /// pass leaves nothing behind, so the next one keeps both.
    #[tokio::test(flavor = "multi_thread")]
    async fn pairs_taken_back_with_a_dropped_transaction_are_kept_at_the_next_pass() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let mut places = Vec::new();
        for name in ["one", "two"] {
            bob.rename_channel(&general, name).unwrap();
            places.push(bob.state().store.last_seq(&bob.me()).unwrap());
        }
        sync_all(&[&admin, &bob, &carol]).await;
        for &place in &places {
            let mut forger = Forger::new(&bob);
            forger.next_seq = place;
            let forged = forger.seal(message(&bob, &general, "forged"));
            let proof = encode_fork_proof(&forged, &stored(&bob, place)).unwrap();
            bucket.put_fork_proof(&bob.me(), place, proof).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        carol.state().store.execute_for_test(&format!(
            "CREATE TRIGGER drop_the_transaction BEFORE UPDATE OF rival ON ops WHEN NEW.seq = {}
             BEGIN SELECT RAISE(ROLLBACK, 'a simulated full disk'); END;",
            places[1]
        ));
        carol.sync().await;
        assert!(carol.status().error.is_some());
        assert!(carol.state().store.rival(&bob.me(), places[0]).unwrap().is_none());

        carol
            .state()
            .store
            .execute_for_test("DROP TRIGGER drop_the_transaction");
        carol.sync().await;

        assert_eq!(carol.status().error, None);
        for &place in &places {
            let rival = carol.state().store.rival(&bob.me(), place).unwrap();
            assert!(rival.is_some(), "place {place}");
        }
    }

    /// Carol learns a pair at Bob's rename's place before the rename reaches
    /// her, and keeping its version fails when it arrives: the rename waits,
    /// with the failure showing, and the next pass applies it and keeps the
    /// version.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_known_pair_that_fails_when_its_op_arrives_is_kept_at_the_next_pass() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.rename_channel(&general, "renamed").unwrap();
        let place = bob.state().store.last_seq(&bob.me()).unwrap();
        let mut forger = Forger::new(&bob);
        forger.next_seq = place;
        let forged = forger.seal(message(&bob, &general, "forged"));
        let proof = encode_fork_proof(&forged, &stored(&bob, place)).unwrap();
        bucket.put_fork_proof(&bob.me(), place, proof).await.unwrap();
        carol.sync().await;
        assert!(!carol.state().store.is_applied(&bob.me(), place).unwrap());
        assert!(
            carol
                .state()
                .store
                .pair_proof(&bob.me(), place)
                .unwrap()
                .is_some()
        );
        carol.state().store.execute_for_test(
            "CREATE TRIGGER fail_keeping_a_rival BEFORE UPDATE OF rival ON ops
             BEGIN SELECT RAISE(ABORT, 'a simulated full disk'); END;",
        );
        bob.sync().await;
        carol.sync().await;
        assert!(carol.status().error.is_some());
        assert!(carol.state().store.rival(&bob.me(), place).unwrap().is_none());

        carol
            .state()
            .store
            .execute_for_test("DROP TRIGGER fail_keeping_a_rival");
        carol.sync().await;

        assert_eq!(carol.status().error, None);
        assert!(carol.state().store.is_applied(&bob.me(), place).unwrap());
        assert!(carol.state().store.rival(&bob.me(), place).unwrap().is_some());
    }

    /// Carol learns a pair at Bob's rename's place, then junk signed as Bob
    /// reaches her there, and keeping the pair's version fails: the junk
    /// waits, with the failure showing, and the next pass takes in the
    /// place with the rename counting.
    #[tokio::test(flavor = "multi_thread")]
    async fn junk_at_a_known_pairs_place_that_fails_is_taken_in_at_the_next_pass() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.rename_channel(&general, "renamed").unwrap();
        let place = bob.state().store.last_seq(&bob.me()).unwrap();
        let mut forger = Forger::new(&bob);
        forger.next_seq = place;
        let forged = forger.seal(message(&bob, &general, "forged"));
        let proof = encode_fork_proof(&forged, &stored(&bob, place)).unwrap();
        bucket.put_fork_proof(&bob.me(), place, proof).await.unwrap();
        carol.sync().await;
        assert!(
            carol
                .state()
                .store
                .pair_proof(&bob.me(), place)
                .unwrap()
                .is_some()
        );
        let (epoch, key) = current_key(&bob);
        let not_an_op = postcard::to_stdvec("not an op").unwrap();
        let junk = seal_bytes_as(&bob.inner.identity, &key, epoch, place, not_an_op).unwrap();
        carol.state().store.execute_for_test(
            "CREATE TRIGGER fail_keeping_a_rival BEFORE UPDATE OF rival ON ops
             BEGIN SELECT RAISE(ABORT, 'a simulated full disk'); END;",
        );
        assert!(carol.receive(junk).is_err());
        carol.sync().await;
        assert!(carol.status().error.is_some());
        assert!(!carol.state().store.is_applied(&bob.me(), place).unwrap());

        carol
            .state()
            .store
            .execute_for_test("DROP TRIGGER fail_keeping_a_rival");
        carol.sync().await;

        assert_eq!(carol.status().error, None);
        assert!(carol.state().store.rival(&bob.me(), place).unwrap().is_some());
        let name = carol
            .channels()
            .unwrap()
            .into_iter()
            .find(|listed| listed.id == general)
            .unwrap()
            .name;
        assert_eq!(name, "renamed");
    }

    /// Junk Carol parked at a known pair's place fails again when she
    /// retries what she parked: the admin's message parked behind it still
    /// applies in that pass.
    #[tokio::test(flavor = "multi_thread")]
    async fn junk_that_fails_again_doesnt_hold_up_the_ops_parked_behind_it() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.rename_channel(&general, "renamed").unwrap();
        let place = bob.state().store.last_seq(&bob.me()).unwrap();
        let mut forger = Forger::new(&bob);
        forger.next_seq = place;
        let forged = forger.seal(message(&bob, &general, "forged"));
        let proof = encode_fork_proof(&forged, &stored(&bob, place)).unwrap();
        bucket.put_fork_proof(&bob.me(), place, proof).await.unwrap();
        carol.sync().await;
        let (epoch, key) = current_key(&bob);
        let not_an_op = postcard::to_stdvec("not an op").unwrap();
        let junk = seal_bytes_as(&bob.inner.identity, &key, epoch, place, not_an_op).unwrap();
        carol.state().store.execute_for_test(
            "CREATE TRIGGER fail_keeping_a_rival BEFORE UPDATE OF rival ON ops
             BEGIN SELECT RAISE(ABORT, 'a simulated full disk'); END;",
        );
        assert!(carol.receive(junk).is_err());
        admin.send_message(&general, "behind the junk", None).unwrap();
        let admins_seq = admin.state().store.last_seq(&admin.me()).unwrap();
        assert!(admins_seq > place, "retried after the junk");
        carol
            .inner
            .fail_next_apply
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(carol.receive(stored(&admin, admins_seq)).is_err());

        carol.sync().await;

        assert!(carol.status().error.is_some());
        assert!(!carol.state().store.is_applied(&bob.me(), place).unwrap());
        assert!(texts(&carol, &general).contains(&"behind the junk".to_string()));
    }

    /// Rows Carol writes taking in `renames` renames of Bob's, each with a
    /// forged Ed25519 version beside it that she learns of first.
    async fn row_writes_taking_in_paired_renames(renames: u64) -> usize {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let first = bob.state().store.last_seq(&bob.me()).unwrap() + 1;
        for index in 0..renames {
            bob.rename_channel(&general, &format!("name-{index}")).unwrap();
        }
        bob.sync().await;
        for seq in first..first + renames {
            let mut forger = Forger::new(&bob);
            forger.next_seq = seq;
            let forged = forger.seal(message(&bob, &general, "forged"));
            let proof = encode_fork_proof(&forged, &stored(&bob, seq)).unwrap();
            bucket.put_fork_proof(&bob.me(), seq, proof).await.unwrap();
        }

        let writes = carol.state().store.count_row_writes();
        carol.sync().await;

        assert_eq!(name_of(&carol, &general), format!("name-{}", renames - 1));
        assert!(carol.state().store.rival(&bob.me(), first).unwrap().is_some());
        writes.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Each op settles from its own place, so a log twice as long takes
    /// about twice the work, however many pairs arrived before their ops.
    #[tokio::test(flavor = "multi_thread")]
    async fn taking_in_ops_after_their_pairs_stays_linear() {
        let shorter = row_writes_taking_in_paired_renames(30).await;
        let longer = row_writes_taking_in_paired_renames(60).await;

        assert!(
            longer <= 2 * shorter + shorter / 10,
            "{shorter} row writes for 30 ops, {longer} for 60"
        );
    }

    /// Two pairs at one place, each with another forged Ed25519 version: a
    /// device that took in the first still takes in the second's version,
    /// so it learns that Ed25519 fork too.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_pair_at_a_place_still_brings_its_version() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.rename_channel(&general, "renamed").unwrap();
        let seq = bob.state().store.last_seq(&bob.me()).unwrap();
        sync_all(&[&admin, &bob, &carol]).await;
        let real = stored(&bob, seq);
        for text in ["one", "other"] {
            let mut forger = Forger::new(&bob);
            forger.next_seq = seq;
            let forged = forger.seal(message(&bob, &general, text));
            let proof = encode_fork_proof(&forged, &real).unwrap();
            bucket.put_fork_proof(&bob.me(), seq, proof).await.unwrap();
            carol.sync().await;
        }

        assert!(is_forked(&carol, &bob.me(), seq));
        assert_eq!(name_of(&carol, &general), "renamed");
    }

    /// Ada's lost device renamed twice, seen by Bob alone. Her restored
    /// device, reading her log back, found a forged Ed25519 op at the first
    /// rename's place, and another that beat the second, which waits beside
    /// it. It numbers past the second, so its own rename takes no number
    /// twice: it counts for Bob at once, and for itself once the pairs Bob
    /// shares arrive.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_restored_device_whose_op_is_hidden_doesnt_reuse_its_number() {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let kit = admin.recovery_kit().await.unwrap();
        let general = channel_id(&admin, "general");
        sync_all(&[&admin, &bob]).await;
        let mut forger = Forger::new(&admin);
        let forged = forger.seal(message(&admin, &general, "forged"));
        let forged_later = forger.seal(message(&admin, &general, "forged later"));
        admin.rename_channel(&general, "real").unwrap();
        admin.rename_channel(&general, "later").unwrap();
        let later = stored(&admin, forged.seq + 1);
        bob.receive(stored(&admin, forged.seq)).unwrap();
        bob.receive(later.clone()).unwrap();
        bob.receive(forged.clone()).unwrap();
        drop(admin);

        let restored = Workspace::restore_without_catching_up(
            &data_dir(&root.path().join("ada-new-laptop")),
            &kit,
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();
        restored.receive(forged).unwrap();
        restored.receive(forged_later).unwrap();
        restored.receive(later).unwrap();
        // The first pass reads its log back, applying what waited after it;
        // the next finishes catching up.
        for _ in 0..2 {
            restored.sync().await;
        }
        assert!(!restored.state().store.is_catching_up().unwrap());
        restored.rename_channel(&general, "after").unwrap();
        assert_eq!(name_of(&restored, &general), "general", "not yet counted here");
        for _ in 0..2 {
            sync_all(&[&restored, &bob]).await;
        }

        for member in [&restored, &bob] {
            assert_eq!(name_of(member, &general), "after");
        }
    }

    /// Hybrid numbers count only in order: one past the next is void, and
    /// the author's later ops aren't held up.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hybrid_op_numbered_past_the_next_counts_for_nothing() {
        let (_root, _bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let next = bob.state().store.next_hybrid_number(&bob.me()).unwrap();
        let mut forger = Forger::new(&bob).numbered(next + 1);
        let skipping = forger.seal(rename(&general, "skipping"));
        let after = forger.seal(message(&bob, &general, "after"));

        carol.receive(skipping).unwrap();
        carol.receive(after).unwrap();

        assert_eq!(name_of(&carol, &general), "general");
        assert_eq!(texts(&carol, &general), ["after"]);
    }

    /// Bob, removed, writes a rename back into the place of his last
    /// message, numbered next. Carol counts it until she follows the
    /// removal, whose count it is past; then the message counts again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_late_hybrid_op_stops_counting_once_the_removal_is_followed() {
        let (_root, _bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.send_message(&general, "before the removal", None).unwrap();
        let seq = bob.state().store.last_seq(&bob.me()).unwrap();
        let next = bob.state().store.next_hybrid_number(&bob.me()).unwrap();
        let epoch = epoch_of(&bob);
        sync_all(&[&admin, &bob, &carol]).await;
        admin.remove_member(&bob.my_id()).await.unwrap();
        let late = written_back(&bob, epoch, seq, next, rename(&general, "late"));

        carol.receive(late.clone()).unwrap();
        assert_eq!(name_of(&carol, &general), "late");
        assert!(texts(&carol, &general).is_empty());

        carol.sync().await;
        assert_eq!(name_of(&carol, &general), "general");
        assert_eq!(texts(&carol, &general), ["before the removal"]);
        admin.receive(late).unwrap();
        sync_all(&[&admin, &carol]).await;
        for member in [&admin, &carol] {
            assert_eq!(name_of(member, &general), "general");
            assert_eq!(texts(member, &general), ["before the removal"]);
        }
    }

    /// Bob, removed, writes a rename back into his message's place with the
    /// number of his real rename after it, and shares the pair: a number
    /// taken twice, so neither place counts on any device.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_removed_member_reusing_a_number_drops_both_places() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.send_message(&general, "message", None).unwrap();
        let message_seq = bob.state().store.last_seq(&bob.me()).unwrap();
        let number = bob.state().store.next_hybrid_number(&bob.me()).unwrap();
        bob.rename_channel(&general, "real").unwrap();
        let epoch = epoch_of(&bob);
        sync_all(&[&admin, &bob, &carol]).await;
        admin.remove_member(&bob.my_id()).await.unwrap();
        sync_all(&[&admin, &carol]).await;
        let late = written_back(&bob, epoch, message_seq, number, rename(&general, "late"));

        let proof = encode_fork_proof(&late, &stored(&bob, message_seq)).unwrap();
        bucket
            .put_fork_proof(&bob.me(), message_seq, proof)
            .await
            .unwrap();
        carol.receive(late).unwrap();
        sync_all(&[&admin, &carol]).await;

        for member in [&admin, &carol] {
            assert_eq!(name_of(member, &general), "general");
            assert!(texts(member, &general).is_empty());
        }
    }

    /// A member still in the workspace gains nothing by writing an op back
    /// either: its number is taken by the op after it, so both drop, and
    /// their later ops count. Their device, which never signed it, says so.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_member_writing_back_a_hybrid_op_forks_their_log() {
        let (_root, _bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.send_message(&general, "message", None).unwrap();
        let message_seq = bob.state().store.last_seq(&bob.me()).unwrap();
        let number = bob.state().store.next_hybrid_number(&bob.me()).unwrap();
        bob.rename_channel(&general, "real").unwrap();
        sync_all(&[&admin, &bob, &carol]).await;
        let late = written_back(
            &bob,
            epoch_of(&bob),
            message_seq,
            number,
            rename(&general, "late"),
        );

        carol.receive(late).unwrap();
        sync_all_with_one_warned(&[&admin, &carol], &bob).await;
        bob.rename_channel(&general, "next").unwrap();
        bob.send_message(&general, "after", None).unwrap();
        sync_all_with_one_warned(&[&admin, &carol], &bob).await;

        for member in [&admin, &bob, &carol] {
            assert_eq!(name_of(member, &general), "next");
            assert_eq!(texts(member, &general), ["after"]);
        }
    }

    /// Bob, removed, signs a second version of his real rename, so that
    /// place is forked and no single version there holds its number, then
    /// writes a rename back into his message's place with that number. In
    /// a frozen log with such a fork, a place holding versions of both
    /// kinds drops both.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_removed_member_cant_hide_a_number_by_forking_its_place() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.send_message(&general, "message", None).unwrap();
        let message_seq = bob.state().store.last_seq(&bob.me()).unwrap();
        let number = bob.state().store.next_hybrid_number(&bob.me()).unwrap();
        bob.rename_channel(&general, "real").unwrap();
        let rename_seq = bob.state().store.last_seq(&bob.me()).unwrap();
        let epoch = epoch_of(&bob);
        sync_all(&[&admin, &bob, &carol]).await;
        admin.remove_member(&bob.my_id()).await.unwrap();
        sync_all(&[&admin, &carol]).await;
        let second = written_back(&bob, epoch, rename_seq, number, rename(&general, "second"));
        let late = written_back(&bob, epoch, message_seq, number, rename(&general, "late"));

        for (version, seq) in [(&second, rename_seq), (&late, message_seq)] {
            let proof = encode_fork_proof(version, &stored(&bob, seq)).unwrap();
            bucket.put_fork_proof(&bob.me(), seq, proof).await.unwrap();
        }
        sync_all(&[&admin, &carol]).await;

        for member in [&admin, &carol] {
            assert_eq!(name_of(member, &general), "general");
            assert!(texts(member, &general).is_empty());
        }
    }

    /// Carol reads a pair proof for Bob's rename while she holds no pin
    /// for him, as can't happen but for a damaged store: it waits for the
    /// pin rather than being passed over for good, and is fetched again
    /// only after a while, like one that failed to download, not every pass.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pair_proof_read_without_its_authors_pin_is_tried_again_after_a_while() {
        let (_root, bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        bob.rename_channel(&general, "renamed").unwrap();
        let place = bob.state().store.last_seq(&bob.me()).unwrap();
        sync_all(&[&admin, &bob, &carol]).await;
        carol.state().store.execute_for_test(&format!(
            "DELETE FROM member_signing_keys WHERE member = x'{}'",
            hex::encode(bob.me().as_bytes())
        ));
        let mut forger = Forger::new(&bob);
        forger.next_seq = place;
        let forged = forger.seal(message(&bob, &general, "forged"));
        let proof = encode_fork_proof(&forged, &stored(&bob, place)).unwrap();
        bucket.put_fork_proof(&bob.me(), place, proof).await.unwrap();
        carol.sync().await;
        assert!(
            carol
                .state()
                .store
                .pair_proof(&bob.me(), place)
                .unwrap()
                .is_none()
        );

        assert_eq!(carol.state().store.fork_proof_failures().unwrap().len(), 1);

        carol
            .state()
            .store
            .pin_signing_key(&signer_of(&bob.inner.identity))
            .unwrap();
        carol.sync().await;
        assert!(
            carol
                .state()
                .store
                .pair_proof(&bob.me(), place)
                .unwrap()
                .is_none(),
            "not fetched again every pass"
        );

        carol.state().store.make_fork_proof_retries_due().unwrap();
        carol.sync().await;

        assert!(
            carol
                .state()
                .store
                .pair_proof(&bob.me(), place)
                .unwrap()
                .is_some()
        );
        assert!(carol.state().store.fork_proof_failures().unwrap().is_empty());
        assert_eq!(name_of(&carol, &general), "renamed");
    }

    /// Bob's next place gets `first` and a `real` op, Admin in that order
    /// and Carol the other way round, then Bob's next hybrid op after it,
    /// renaming #general to "next". What each shows at that place (taken,
    /// the channel's name, its messages), then again after rebuilding.
    async fn shown_after_bobs_place_gets(
        first: impl Fn(&Workspace, u64, u64) -> Envelope,
        real: impl Fn(&Workspace) -> Envelope,
    ) -> Vec<(bool, String, Vec<String>)> {
        let (_root, _bucket, admin, bob, carol) = bob_and_carol().await;
        let general = channel_id(&admin, "general");
        let place = bob.state().store.next_seq(&bob.me()).unwrap();
        let number = bob.state().store.next_hybrid_number(&bob.me()).unwrap();
        let first = first(&bob, place, number);
        let real = real(&bob);
        let mut after = Forger::new(&bob).numbered(number + 1);
        after.next_seq = place + 1;
        let after = after.seal(rename(&general, "next"));

        admin.receive(first.clone()).unwrap();
        admin.receive(real.clone()).unwrap();
        carol.receive(real).unwrap();
        carol.receive(first).unwrap();
        let at_the_place = |member: &Workspace| {
            let is_taken = member.state().store.is_applied(&bob.me(), place).unwrap();
            (is_taken, name_of(member, &general), texts(member, &general))
        };
        let mut shown = Vec::new();
        for member in [&admin, &carol] {
            member.receive(after.clone()).unwrap();
            shown.push(at_the_place(member));
            member
                .state()
                .store
                .rebuild_views(member.apply_context())
                .unwrap();
            shown.push(at_the_place(member));
        }
        shown
    }

    /// Signed bytes of a kind of op no version reads yet, at `place`.
    fn of_an_unknown_kind(author: &Workspace, place: u64, hybrid_number: Option<u64>) -> Envelope {
        let (epoch, key) = current_key(author);
        let body = postcard::to_stdvec(&(9_000 + place, 0i64, 200u32, "a new kind")).unwrap();
        crypto::seal_bytes(
            &author.inner.signing_keys,
            &key,
            epoch,
            place,
            hybrid_number,
            body,
        )
        .unwrap()
    }

    /// Someone who can forge Ed25519 signs a rename at Bob's next place
    /// with it alone. It is kept and never applied, exactly as an op of a
    /// kind the app doesn't know, so an app that knows the kind and one
    /// from before it agree: Bob's real rename at that place still counts,
    /// whichever arrives first, and so does his next hybrid op.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_ed25519_op_of_a_hybrid_kind_counts_as_an_unknown_kind() {
        let real = |bob: &Workspace| Forger::new(bob).seal(rename(&channel_id(bob, "general"), "renamed"));
        let wrong_kind = shown_after_bobs_place_gets(
            |bob, _, _| {
                Forger::new(bob)
                    .signing_as(SignatureKind::Ed25519)
                    .seal(rename(&channel_id(bob, "general"), "forged"))
            },
            real,
        )
        .await;
        let unknown_kind =
            shown_after_bobs_place_gets(|bob, place, _| of_an_unknown_kind(bob, place, None), real).await;

        assert_eq!(wrong_kind, unknown_kind);
        assert_eq!(wrong_kind, vec![(true, "next".to_owned(), Vec::new()); 4]);
    }

    /// Bob signs a message at his next place hybrid, numbered next. It is
    /// kept and never applied, exactly as an op of a kind the app doesn't
    /// know: it takes his number, so his next hybrid op counts everywhere,
    /// and as the hybrid version of the place it stands in for his real
    /// message there, whichever arrives first, as any hybrid op of his
    /// could.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hybrid_op_of_a_frequent_kind_counts_as_an_unknown_kind() {
        let real = |bob: &Workspace| Forger::new(bob).seal(message(bob, &channel_id(bob, "general"), "real"));
        let wrong_kind = shown_after_bobs_place_gets(
            |bob, _, _| {
                Forger::new(bob).signing_as(SignatureKind::Hybrid).seal(message(
                    bob,
                    &channel_id(bob, "general"),
                    "signed hybrid",
                ))
            },
            real,
        )
        .await;
        let unknown_kind = shown_after_bobs_place_gets(
            |bob, place, number| of_an_unknown_kind(bob, place, Some(number)),
            real,
        )
        .await;

        assert_eq!(wrong_kind, unknown_kind);
        assert_eq!(wrong_kind, vec![(true, "next".to_owned(), Vec::new()); 4]);
    }
}

/// Ada mentions Bob in #general and Bob's phone, registered for notices,
/// hasn't synced it yet; Carol is a third member.
async fn notice_setting() -> (
    tempfile::TempDir,
    Bucket,
    Workspace,
    Workspace,
    Workspace,
    crate::notices::format::Notice,
) {
    use super::{
        notice_registration::registered,
        notices::{mentioning, notice_of_last},
    };
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    registered(&bob);
    let general = channel_id(&admin, "general");
    let message = admin
        .send_message(&general, &mentioning(&bob, "lunch?"), None)
        .unwrap();
    let notice = notice_of_last(
        &admin,
        &general,
        &message,
        crate::notices::format::Reason::Mention,
    );
    (root, bucket, admin, bob, carol, notice)
}

fn is_dropped(outcome: crate::views::NoticeOutcome) -> bool {
    outcome == crate::views::NoticeOutcome::Drop
}

/// A device that isn't a member here never gets a notice shown, not even
/// as "New message": its notices ask for a sync at most once a minute.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_from_a_device_unknown_here_never_shows() {
    use crate::notices::format::{Notice, Recipient, seal_notice};
    let (_root, _bucket, _admin, bob, _carol, honest) = notice_setting().await;
    let stranger = iroh::SecretKey::generate();
    let forged = Notice {
        author: stranger.public(),
        message: crate::ops::new_owned_id(&stranger.public()),
        ..honest
    };
    let wire = seal_notice(
        &stranger,
        Recipient {
            workspace_id: &bob.inner.config.workspace_id,
            device: &bob.me(),
        },
        &super::notice_registration::current_notice_public(&bob),
        &forged,
    )
    .unwrap();

    assert_eq!(
        bob.receive_notice(&wire).unwrap(),
        crate::views::NoticeOutcome::Sync
    );
    assert!(
        is_dropped(bob.receive_notice(&wire).unwrap()),
        "one sync a minute"
    );
    assert!(is_dropped(bob.receive_notice_after_sync(&wire).unwrap()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_notice_from_a_removed_member_never_shows() {
    use super::notices::{notice_of_last, sealed};
    let (_root, _bucket, admin, bob, carol, honest) = notice_setting().await;
    let message = carol.send_message(&honest.channel, "still here", None).unwrap();
    let notice = notice_of_last(&carol, &honest.channel, &message, honest.reason);
    admin.remove_member(&carol.my_id()).await.unwrap();
    sync_all(&[&admin, &bob]).await;

    assert!(is_dropped(
        bob.receive_notice(&sealed(&carol, &bob, &notice)).unwrap()
    ));
}

/// A notice signed by one of this person's own devices never shows: you
/// wrote it.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_from_my_own_device_is_dropped() {
    use super::notices::{notice_of_last, sealed};
    let (_root, _bucket, _admin, bob, _carol, honest) = notice_setting().await;
    let message = bob.send_message(&honest.channel, "note to self", None).unwrap();
    let mine = notice_of_last(&bob, &honest.channel, &message, honest.reason);

    assert!(is_dropped(
        bob.receive_notice(&sealed(&bob, &bob, &mine)).unwrap()
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_notice_older_than_a_week_is_dropped() {
    use super::notices::sealed;
    let (_root, _bucket, admin, bob, _carol, honest) = notice_setting().await;
    let old = crate::notices::format::Notice {
        sent_ms: honest.sent_ms - 8 * 24 * 60 * 60 * 1000,
        ..honest
    };

    assert!(is_dropped(
        bob.receive_notice(&sealed(&admin, &bob, &old)).unwrap()
    ));
}

/// The same notice twice shows once. One for a message already synced
/// shows the stored message, never its claim, and nothing once the saved
/// alert for that message showed.
#[tokio::test(flavor = "multi_thread")]
async fn a_replayed_notice_shows_once() {
    use super::notices::{notice_of_last, sealed, shown};
    let (_root, _bucket, admin, bob, _carol, honest) = notice_setting().await;
    let wire = sealed(&admin, &bob, &honest);

    assert!(!is_dropped(bob.receive_notice(&wire).unwrap()));
    assert!(is_dropped(bob.receive_notice(&wire).unwrap()), "seen");
    let next = admin.send_message(&honest.channel, "again", None).unwrap();
    let synced = sealed(
        &admin,
        &bob,
        &notice_of_last(&admin, &honest.channel, &next, honest.reason),
    );
    sync_all(&[&admin, &bob]).await;
    let crate::views::AlertSubject::Message { preview, .. } =
        shown(bob.receive_notice(&synced).unwrap()).subject
    else {
        panic!("a message");
    };
    assert_eq!(preview, "again", "the stored message, not the claim");
    assert!(is_dropped(bob.receive_notice(&synced).unwrap()), "seen");

    let last = admin.send_message(&honest.channel, "and again", None).unwrap();
    let confirmed = notice_of_last(&admin, &honest.channel, &last, honest.reason);
    sync_all(&[&admin, &bob]).await;
    let receipts: Vec<_> = bob
        .pending_alerts()
        .unwrap()
        .alerts
        .into_iter()
        .map(|alert| alert.receipt)
        .collect();
    bob.confirm_alerts(&receipts).unwrap();
    assert!(
        is_dropped(bob.receive_notice(&sealed(&admin, &bob, &confirmed)).unwrap()),
        "its saved alert showed"
    );
}

/// A notice can only name its author's own message, in its own channel,
/// under a thread root in that channel.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_naming_another_place_or_someone_elses_message_is_dropped() {
    use super::notices::sealed;
    let (_root, _bucket, admin, bob, carol, honest) = notice_setting().await;
    let carols = carol.send_message(&honest.channel, "mine", None).unwrap();
    let elsewhere = admin.create_channel("elsewhere").unwrap();
    let other_root = admin.send_message(&elsewhere, "root", None).unwrap();
    let dm = admin.open_dm(&[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let forged = [
        (
            "someone else's message",
            crate::notices::format::Notice {
                message: carols,
                ..honest.clone()
            },
        ),
        (
            "a private id in a public channel",
            crate::notices::format::Notice {
                message: format!("{dm}/{}", honest.message),
                ..honest.clone()
            },
        ),
        (
            "a public id in a DM",
            crate::notices::format::Notice {
                channel: dm.clone(),
                ..honest.clone()
            },
        ),
        (
            "a root in another channel",
            crate::notices::format::Notice {
                thread_root: Some(other_root),
                ..honest.clone()
            },
        ),
        (
            "the message as its own root",
            crate::notices::format::Notice {
                thread_root: Some(honest.message.clone()),
                ..honest.clone()
            },
        ),
    ];

    for (name, notice) in forged {
        assert!(
            is_dropped(bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap()),
            "{name}"
        );
    }
}

/// A notice in a DM shows only if its author and this person are both in
/// it, and in a private channel only while both are members.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_in_a_conversation_one_side_isnt_in_is_dropped() {
    use super::notices::{notice_of_last, sealed};
    let (_root, _bucket, admin, bob, carol, honest) = notice_setting().await;
    let bob_and_carol = bob.open_dm(&[carol.my_id()]).unwrap();
    let plans = admin.create_private_channel("plans", &[bob.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let not_in_dm = crate::notices::format::Notice {
        channel: bob_and_carol.clone(),
        message: crate::private::ids::new_private_message_id(&bob_and_carol, &admin.me()),
        reason: crate::notices::format::Reason::Dm,
        ..honest.clone()
    };
    admin.remove_from_private_channel(&plans, &bob.my_id()).unwrap();
    let message = admin.send_message(&plans, "secret", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    let after_removal = crate::notices::format::Notice {
        seq: honest.seq + 100,
        ..notice_of_last(&admin, &plans, &message, honest.reason)
    };

    assert!(
        is_dropped(bob.receive_notice(&sealed(&admin, &bob, &not_in_dm)).unwrap()),
        "DM"
    );
    assert!(
        is_dropped(bob.receive_notice(&sealed(&admin, &bob, &after_removal)).unwrap()),
        "private"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_notice_in_a_deleted_channel_is_dropped() {
    use super::notices::sealed;
    let (_root, _bucket, admin, bob, _carol, honest) = notice_setting().await;
    let doomed = admin.create_channel("doomed").unwrap();
    sync_all(&[&admin, &bob]).await;
    admin.delete_channel(&doomed).unwrap();
    sync_all(&[&admin, &bob]).await;
    let notice = crate::notices::format::Notice {
        channel: doomed,
        seq: honest.seq + 100,
        ..honest
    };

    assert!(is_dropped(
        bob.receive_notice(&sealed(&admin, &bob, &notice)).unwrap()
    ));
}

/// One author device shows at most 20 notices a minute, and one group
/// mention per channel in 10 minutes.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_flooding_notices_is_cut_off() {
    use super::notices::sealed;
    use crate::notices::format::{Notice, Reason};
    let (_root, _bucket, admin, bob, carol, honest) = notice_setting().await;
    let flood = |number: u64, reason: Reason| Notice {
        seq: honest.seq + 100 + number,
        message: crate::ops::new_owned_id(&admin.me()),
        reason,
        ..honest.clone()
    };

    let shown = (0..25)
        .filter(|number| {
            !is_dropped(
                bob.receive_notice(&sealed(&admin, &bob, &flood(*number, Reason::Mention)))
                    .unwrap(),
            )
        })
        .count();
    assert_eq!(shown, 20);

    let carols = |number: u64, reason: Reason| Notice {
        author: carol.me(),
        seq: 1_000 + number,
        message: crate::ops::new_owned_id(&carol.me()),
        reason,
        ..honest.clone()
    };
    let from_carol = |number: u64, reason: Reason| {
        bob.receive_notice(&sealed(&carol, &bob, &carols(number, reason)))
            .unwrap()
    };
    assert!(!is_dropped(from_carol(0, Reason::Mention)));
    assert!(
        !is_dropped(from_carol(1, Reason::GroupMention)),
        "a mention isn't a group mention"
    );
    assert!(is_dropped(from_carol(2, Reason::GroupMention)), "group mention");
}

/// A notice for a message already deleted here never shows, even before
/// the message itself arrives.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_for_a_message_deleted_here_is_dropped() {
    use super::notices::sealed;
    let (_root, _bucket, admin, bob, carol, honest) = notice_setting().await;
    sync_all(&[&admin, &bob]).await;
    let unseen = crate::ops::new_owned_id(&carol.me());
    let delete = Forger::new(&admin).seal(Op::Delete { id: unseen.clone() });
    bob.receive(delete).unwrap();
    assert!(
        bob.state().store.is_deleted(&unseen).unwrap(),
        "the delete is kept"
    );
    let notice = crate::notices::format::Notice {
        author: carol.me(),
        seq: carol.state().store.last_seq(&carol.me()).unwrap() + 1,
        message: unseen,
        ..honest
    };

    assert!(is_dropped(
        bob.receive_notice(&sealed(&carol, &bob, &notice)).unwrap()
    ));
}

/// A notice claiming a DM in a place not known here, which can't be a DM,
/// is dropped, also when the sync can't run.
#[tokio::test(flavor = "multi_thread")]
async fn a_dm_claimed_in_a_channel_not_known_here_is_dropped() {
    use super::notices::sealed;
    let (_root, _bucket, admin, bob, _carol, honest) = notice_setting().await;
    let unknown = crate::notices::format::Notice {
        channel: crate::ops::new_owned_id(&admin.me()),
        reason: crate::notices::format::Reason::Dm,
        ..honest
    };

    assert!(is_dropped(
        bob.receive_notice_after_sync(&sealed(&admin, &bob, &unknown))
            .unwrap()
    ));
}

/// Notices shown while this phone's clock ran ahead don't count once it is
/// set back: they hold no author's rate, group mention or sound.
#[tokio::test(flavor = "multi_thread")]
async fn notices_shown_before_the_clock_went_back_dont_count() {
    use super::notices::{sealed, shown};
    use crate::notices::format::{Notice, Reason};
    let (_root, _bucket, admin, bob, _carol, honest) = notice_setting().await;
    let now = now_ms().unwrap();
    let ahead = now + 365 * 24 * 60 * 60 * 1000;
    let notice = |offset: u64, reason: Reason, sent_ms: i64| Notice {
        seq: honest.seq + offset,
        message: crate::ops::new_owned_id(&admin.me()),
        reason,
        sent_ms,
        ..honest.clone()
    };
    for offset in 0..20 {
        let reason = match offset {
            0 => Reason::GroupMention,
            _ => Reason::Mention,
        };
        let wire = sealed(&admin, &bob, &notice(offset, reason, ahead));
        assert!(!is_dropped(bob.receive_notice_at(&wire, ahead).unwrap()));
    }

    let wire = sealed(&admin, &bob, &notice(20, Reason::GroupMention, now));
    let back = shown(bob.receive_notice_at(&wire, now).unwrap());

    assert!(back.should_sound);
}

/// A notice dated well ahead of this phone's clock is dropped; one a
/// little ahead shows as sent now.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_dated_ahead_of_this_clock_is_dropped() {
    use super::notices::{sealed, shown};
    let (_root, _bucket, admin, bob, _carol, honest) = notice_setting().await;
    let now = now_ms().unwrap();
    let minute = 60 * 1000;
    let far = crate::notices::format::Notice {
        sent_ms: now + 10 * minute,
        ..honest.clone()
    };
    let near = crate::notices::format::Notice {
        sent_ms: now + 2 * minute,
        ..honest
    };

    assert!(is_dropped(
        bob.receive_notice_at(&sealed(&admin, &bob, &far), now).unwrap()
    ));
    let shown = shown(bob.receive_notice_at(&sealed(&admin, &bob, &near), now).unwrap());
    assert_eq!(shown.sent_ms, now);
}

/// A notice turns too old before its record as shown can go, even from a
/// sender whose clock runs a little ahead, so it can't be shown again.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_turns_too_old_before_its_record_as_shown_goes() {
    use super::notices::sealed;
    let (_root, _bucket, admin, bob, _carol, honest) = notice_setting().await;
    let now = now_ms().unwrap();
    let nearly_a_week_old = crate::notices::format::Notice {
        sent_ms: now - 7 * 24 * 60 * 60 * 1000 + 2 * 60 * 1000,
        ..honest
    };

    assert!(is_dropped(
        bob.receive_notice_at(&sealed(&admin, &bob, &nearly_a_week_old), now)
            .unwrap()
    ));
}

/// What a notice claimed gives way after the sync: a notice naming a
/// message its author's log doesn't hold, one naming the author's real
/// message at another place in their log or in another channel, and one
/// whose message was deleted, all go.
#[tokio::test(flavor = "multi_thread")]
async fn a_shown_notice_the_log_doesnt_back_is_removed_after_the_sync() {
    use super::notices::{from_notices, mentioning, notice_of_last, sealed};
    use crate::views::ShownCheck;
    let (_root, _bucket, admin, bob, _carol, honest) = notice_setting().await;
    sync_all(&[&admin, &bob]).await;
    let older = honest.message.clone();
    let invented = admin
        .send_message(&honest.channel, &mentioning(&bob, "real words"), None)
        .unwrap();
    let invented_notice = crate::notices::format::Notice {
        message: crate::ops::new_owned_id(&admin.me()),
        preview: "words never written".into(),
        ..notice_of_last(&admin, &honest.channel, &invented, honest.reason)
    };
    let random = admin.create_channel("random").unwrap();
    let moved = admin
        .send_message(&random, &mentioning(&bob, "elsewhere"), None)
        .unwrap();
    let moved_notice = notice_of_last(&admin, &honest.channel, &moved, honest.reason);
    let deleted = admin
        .send_message(&honest.channel, &mentioning(&bob, "oops"), None)
        .unwrap();
    let deleted_notice = notice_of_last(&admin, &honest.channel, &deleted, honest.reason);
    let renamed = crate::notices::format::Notice {
        message: older.clone(),
        preview: "words never written".into(),
        seq: deleted_notice.seq + 1,
        ..deleted_notice.clone()
    };
    for notice in [&invented_notice, &moved_notice, &deleted_notice, &renamed] {
        assert!(!is_dropped(
            bob.receive_notice(&sealed(&admin, &bob, notice)).unwrap()
        ));
    }
    admin.delete_message(&deleted).unwrap();
    sync_all(&[&admin, &bob]).await;

    let checks = bob
        .check_shown(&from_notices(&[
            &invented_notice.message,
            &moved,
            &deleted,
            &older,
        ]))
        .unwrap();

    assert_eq!(checks, vec![ShownCheck::Remove; 4]);
}

/// A notice can't keep a saved alert from showing: one naming the
/// message at another place in its author's log, and one claiming a
/// mention the message doesn't hold, both leave their alerts to show.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_whose_claim_fails_cant_hide_a_saved_alert() {
    use super::notices::{notice_of_last, sealed, shown};
    let (_root, _bucket, admin, bob, _carol, honest) = notice_setting().await;
    let plain = admin
        .send_message(&honest.channel, "no mention here", None)
        .unwrap();
    let false_mention = notice_of_last(&admin, &honest.channel, &plain, honest.reason);
    let misplaced = crate::notices::format::Notice {
        seq: false_mention.seq + 1,
        ..honest.clone()
    };
    for notice in [&misplaced, &false_mention] {
        shown(bob.receive_notice(&sealed(&admin, &bob, notice)).unwrap());
    }
    sync_all(&[&admin, &bob]).await;

    let after = bob.notifications_after_sync(&[], &[], None).unwrap();

    let [alert] = after.alerts.alerts.as_slice() else {
        panic!("one conversation: {after:?}");
    };
    assert_eq!(alert.more, 1, "{after:?}");
    for message in [&honest.message, &plain] {
        assert!(bob.state().store.has_message_alert(message).unwrap());
    }
}

/// Carol's notice for a message she never wrote, in the conversation
/// where Ada's mention shows, can't keep Ada's message off Bob's phone:
/// only a notification the app still reports as showing keeps a saved
/// alert from showing, so whatever became of Ada's, her saved alert shows
/// her message.
#[tokio::test(flavor = "multi_thread")]
async fn a_fake_notice_in_the_same_conversation_cant_hide_anothers_alert() {
    use super::notices::{from_notices, notice_of_last, sealed, shown};
    use crate::views::{AlertSubject, ShownCheck};
    let (_root, _bucket, admin, bob, carol, honest) = notice_setting().await;
    shown(bob.receive_notice(&sealed(&admin, &bob, &honest)).unwrap());
    let unwritten_seq = carol.state().store.next_seq(&carol.me()).unwrap();
    let fake = crate::notices::format::Notice {
        message: crate::ops::new_owned_id(&carol.me()),
        seq: unwritten_seq,
        preview: "words never written".into(),
        ..notice_of_last(&carol, &honest.channel, &honest.message, honest.reason)
    };
    shown(bob.receive_notice(&sealed(&carol, &bob, &fake)).unwrap());
    sync_all(&[&admin, &carol, &bob]).await;

    let after = bob
        .notifications_after_sync(&[], &from_notices(&[&fake.message]), None)
        .unwrap();

    assert_eq!(after.shown, vec![ShownCheck::Remove]);
    let alerted: Vec<_> = after
        .alerts
        .alerts
        .iter()
        .filter_map(|alert| match &alert.subject {
            AlertSubject::Message { message, .. } => Some(message.clone()),
            AlertSubject::PageMention { .. } => None,
        })
        .collect();
    assert_eq!(alerted, vec![honest.message]);
}

/// A notice can't stay by claiming a place in its author's log that the
/// log never reaches: the next sync that catches up removes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_claiming_a_place_far_ahead_goes_at_the_next_caught_up_sync() {
    use super::notices::{from_notices, sealed};
    use crate::views::ShownCheck;
    let (_root, _bucket, admin, bob, _carol, honest) = notice_setting().await;
    let far_ahead = crate::notices::format::Notice {
        seq: honest.seq + 1_000,
        ..honest
    };
    assert!(!is_dropped(
        bob.receive_notice(&sealed(&admin, &bob, &far_ahead)).unwrap()
    ));
    let shown = from_notices(&[&far_ahead.message]);
    assert_eq!(bob.check_shown(&shown).unwrap(), vec![ShownCheck::NotYet]);

    let is_complete = bob.sync_once(std::time::Duration::from_secs(20)).await.unwrap();

    assert!(is_complete);
    assert_eq!(bob.check_shown(&shown).unwrap(), vec![ShownCheck::Remove]);
}

/// With no sync to check it, a claim still goes after a day, and at once
/// if this device's clock went back past when it showed, which would
/// otherwise keep every later sync from counting.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_no_sync_checks_goes_after_a_day_or_when_the_clock_goes_back() {
    use super::notices::{from_notices, sealed};
    use crate::views::ShownCheck;
    let (_root, _bucket, admin, bob, _carol, honest) = notice_setting().await;
    let shown_ms = crate::ops::now_ms().unwrap();
    assert!(!is_dropped(
        bob.receive_notice_at(&sealed(&admin, &bob, &honest), shown_ms)
            .unwrap()
    ));
    let shown = from_notices(&[&honest.message]);
    let check_at = |now_ms: i64| bob.check_shown_at(&shown, now_ms).unwrap();
    const MINUTE_MS: i64 = 60 * 1000;

    assert_eq!(check_at(shown_ms + 23 * 60 * MINUTE_MS), vec![ShownCheck::NotYet]);
    assert_eq!(check_at(shown_ms - MINUTE_MS / 2), vec![ShownCheck::NotYet]);
    assert_eq!(
        check_at(shown_ms + 24 * 60 * MINUTE_MS + 1),
        vec![ShownCheck::Remove]
    );
    assert_eq!(check_at(shown_ms - 2 * MINUTE_MS), vec![ShownCheck::Remove]);
}
