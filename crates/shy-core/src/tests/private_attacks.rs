//! Attacks on private channels and DMs, from members, former members and
//! outsiders. Every rule in the "Private channels" part of docs/security.md
//! has a test here.

use super::{
    forged_ops::{add_op, creation_op, first_members, removal_op, rotation_op},
    support::*,
};
use crate::{
    Workspace,
    membership::device::BoundFreeze,
    ops::{Envelope, MAX_STORED_NUMBER, Op, SignatureKind},
    private::{
        crypto::{ChannelKey, Granting, commitment, new_channel_key, new_sealing_key_pair, seal_grant},
        ids::{dm_id, private_channel_id},
        ops::{GrantBody, Invitee, MAX_KEYS_PER_GRANT, MAX_WRAPS_PER_GRANT, PrivateOp},
        person_secrets::PrivateAccess,
    },
    storage::StoredKey,
    transport::bucket::Bucket,
};

fn texts(member: &Workspace, channel: &str) -> Vec<String> {
    member
        .messages(channel, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect()
}

pub(super) fn newest_key(member: &Workspace, channel: &str) -> StoredKey {
    member
        .state()
        .store
        .channel_keys(Some(channel))
        .unwrap()
        .pop()
        .unwrap()
}

pub(super) fn message(member: &Workspace, channel: &str, text: &str) -> Op {
    Op::Message {
        id: crate::private::ids::new_private_message_id(channel, &member.me()),
        channel: channel.to_owned(),
        text: text.into(),
        reply_to: None,
    }
}

/// A grant from `granter` to `recipient` of `key` as `channel`'s `generation`.
pub(super) fn forged_grant(
    granter: &Workspace,
    recipient: &Workspace,
    channel: &str,
    generation: u64,
    key: [u8; 32],
) -> Op {
    forged_grant_of(granter, recipient, channel, vec![(generation, key)], 0)
}

/// A grant from `granter` to `recipient` of `keys` for `channel`, with
/// `extra_wraps` more wraps for keys nobody holds.
fn forged_grant_of(
    granter: &Workspace,
    recipient: &Workspace,
    channel: &str,
    keys: Vec<(u64, ChannelKey)>,
    extra_wraps: usize,
) -> Op {
    let granting = Granting {
        workspace_id: &granter.inner.config.workspace_id,
        granter: &granter.me(),
    };
    let public = granter
        .state()
        .store
        .sealing_key_of(&recipient.me())
        .unwrap()
        .unwrap();
    let mut recipients = vec![public];
    recipients.extend((0..extra_wraps).map(|_| new_sealing_key_pair().unwrap().public));
    let body = GrantBody {
        channel: channel.to_owned(),
        keys,
        dm_members: Vec::new(),
    };
    Op::KeyGrant {
        grant: seal_grant(granting, &recipients, &postcard::to_stdvec(&body).unwrap()).unwrap(),
    }
}

fn keys_held(member: &Workspace, channel: &str) -> usize {
    member.state().store.channel_keys(Some(channel)).unwrap().len()
}

/// A grant holding more keys than any honest one is skipped whole, so one op
/// can't make its recipients store thousands of keys.
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_with_more_keys_than_the_limit_is_skipped() {
    let (_root, _bucket, _admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    let keys = |generations: std::ops::RangeInclusive<u64>| -> Vec<(u64, ChannelKey)> {
        generations
            .map(|generation| (generation, new_channel_key()))
            .collect()
    };
    let most = u64::try_from(MAX_KEYS_PER_GRANT).unwrap();
    let mut forger = Forger::new(&carol);

    dave.receive(forger.seal(forged_grant_of(&carol, &dave, &channel, keys(2..=most + 2), 0)))
        .unwrap();
    assert_eq!(keys_held(&dave, &channel), 0);

    dave.receive(forger.seal(forged_grant_of(&carol, &dave, &channel, keys(2..=most + 1), 0)))
        .unwrap();
    assert_eq!(
        keys_held(&dave, &channel),
        MAX_KEYS_PER_GRANT,
        "the limit itself is allowed"
    );
}

/// A grant with a key no honest grant carries (a channel key at generation
/// 0, or a second key in a DM's grant) is skipped whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_with_a_malformed_key_is_skipped_whole() {
    let (_root, _bucket, _admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    let mut forger = Forger::new(&carol);
    let with_generation_zero = vec![(0, new_channel_key()), (2, new_channel_key())];
    dave.receive(forger.seal(forged_grant_of(&carol, &dave, &channel, with_generation_zero, 0)))
        .unwrap();
    assert_eq!(keys_held(&dave, &channel), 0);
    let too_large = MAX_STORED_NUMBER + 1;
    dave.receive(forger.seal(forged_grant(
        &carol,
        &dave,
        &channel,
        too_large,
        new_channel_key(),
    )))
    .unwrap();
    assert_eq!(keys_held(&dave, &channel), 0);
    dave.receive(forger.seal(forged_grant(&carol, &dave, &channel, 2, new_channel_key())))
        .unwrap();
    assert_eq!(keys_held(&dave, &channel), 1);

    let members = [&carol, &dave];
    let dm = dm_id(
        &carol.inner.config.workspace_id,
        &members.map(|member| member.me()),
    );
    let two_keys = vec![(0, new_channel_key()), (0, new_channel_key())];
    dave.receive(forger.seal(forged_dm_grant_of(&carol, &dave, &members, two_keys)))
        .unwrap();
    assert_eq!(keys_held(&dave, &dm), 0);
    dave.receive(forger.seal(forged_dm_grant(&carol, &dave, &members, new_channel_key())))
        .unwrap();
    assert_eq!(keys_held(&dave, &dm), 1);
}

/// A grant with more wraps than any honest one is skipped, so one op can't
/// make every device try thousands of decryptions.
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_with_more_wraps_than_the_limit_is_skipped() {
    let (_root, _bucket, _admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    let mut forger = Forger::new(&carol);

    let too_many = MAX_WRAPS_PER_GRANT;
    dave.receive(forger.seal(forged_grant_of(
        &carol,
        &dave,
        &channel,
        vec![(2, new_channel_key())],
        too_many,
    )))
    .unwrap();
    assert_eq!(keys_held(&dave, &channel), 0);

    let most = MAX_WRAPS_PER_GRANT - 1;
    dave.receive(forger.seal(forged_grant_of(
        &carol,
        &dave,
        &channel,
        vec![(3, new_channel_key())],
        most,
    )))
    .unwrap();
    assert_eq!(keys_held(&dave, &channel), 1, "the limit itself is allowed");
}

/// The creation of `key`'s channel, sealed by its creator as their next op.
fn forged_create(forger: &mut Forger, key: &StoredKey, name: &str, members: &[&Workspace]) -> Envelope {
    let members: Vec<Invitee> = members
        .iter()
        .map(|member| Invitee {
            member: member.me(),
            after_seq: own_last_seq(member),
        })
        .collect();
    forger.seal_private(key, creation_op(name, commitment(&key.key), &members))
}

pub(super) fn own_last_seq(member: &Workspace) -> u64 {
    member.state().store.last_seq(&member.me()).unwrap()
}

/// Hands `from`'s ops after `after` straight to `to`, as gossip would, so a
/// test decides the order each device hears things in.
fn deliver(from: &Workspace, after: u64, to: &Workspace) {
    for envelope in from.state().store.envelopes_after(&from.me(), after).unwrap() {
        to.receive(envelope).unwrap();
    }
}

pub(super) fn owner(member: &Workspace, channel: &str) -> Option<String> {
    member.private_members(channel).unwrap().owner
}

pub(super) fn members_of(member: &Workspace, channel: &str) -> Vec<String> {
    member.private_members(channel).unwrap().members
}

fn listed(member: &Workspace, channel: &str) -> Option<crate::views::Channel> {
    member
        .channels()
        .unwrap()
        .into_iter()
        .find(|listed| listed.id == channel)
}

pub(super) async fn four_members() -> (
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
async fn a_sealed_payload_copied_into_another_op_opens_nowhere() {
    let (_root, _bucket, admin, bob, carol, _dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    let original = bob.send_message(&channel, "original", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let seq = bob.state().store.last_seq(&bob.me()).unwrap();
    let Op::Sealed { payload } = bob.state().store.stored_op(&bob.me(), seq).unwrap().body.op else {
        panic!("Bob's last op is sealed");
    };

    // The admin can't read it, but replays it as their own op.
    carol
        .receive(
            Forger::new(&admin)
                .signing_as(SignatureKind::Ed25519)
                .seal(Op::Sealed { payload }),
        )
        .unwrap();
    let messages = carol.messages(&channel, None, 50).unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].id, original);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_the_owner_never_announced_is_never_trusted_or_used() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    // Carol, a member but not the owner, makes up generation 2 and tries to
    // vouch for it herself.
    let fake = new_channel_key();
    let fake_key = StoredKey {
        channel: channel.clone(),
        generation: 2,
        key: fake,
    };
    let current = newest_key(&carol, &channel);
    let mut forger = Forger::new(&carol);
    dave.receive(forger.seal(forged_grant(&carol, &dave, &channel, 2, fake)))
        .unwrap();
    dave.receive(forger.seal_private(&current, rotation_op(2, 2, commitment(&fake))))
        .unwrap();
    dave.receive(forger.seal_private(
        &fake_key,
        PrivateOp::Content(message(&carol, &channel, "WHISPER")),
    ))
    .unwrap();

    assert!(
        texts(&dave, &channel).is_empty(),
        "nothing under the fake key counts"
    );
    assert_eq!(dave.state().store.latest_generation(&channel).unwrap(), 1);
    dave.send_message(&channel, "sealed with the real key", None)
        .unwrap();
    sync_all(&[&bob, &dave]).await;
    assert_eq!(texts(&bob, &channel), ["sealed with the real key"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_creator_its_id_names_can_start_a_channel() {
    let (_root, _bucket, admin, bob, carol, _dave) = four_members().await;
    let key = new_channel_key();
    let channel = private_channel_id(&bob.me(), &commitment(&key), "bobs-secrets", &[], &[]).unwrap();
    let first = StoredKey {
        channel: channel.clone(),
        generation: 1,
        key,
    };
    let mut forger = Forger::new(&carol);
    admin
        .receive(forger.seal(forged_grant(&carol, &admin, &channel, 1, key)))
        .unwrap();
    admin
        .receive(forger.seal_private(&first, creation_op("bobs-secrets", commitment(&key), &[])))
        .unwrap();
    assert!(
        admin
            .channels()
            .unwrap()
            .iter()
            .all(|listed| listed.id != channel)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn key_generations_count_up_one_at_a_time() {
    let (_root, _bucket, admin, bob, carol, _dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    let jump = new_channel_key();
    let current = newest_key(&bob, &channel);
    let mut forger = Forger::new(&bob);
    carol
        .receive(forger.seal(forged_grant(&bob, &carol, &channel, 9, jump)))
        .unwrap();
    carol
        .receive(forger.seal_private(&current, rotation_op(2, 9, commitment(&jump))))
        .unwrap();
    assert_eq!(carol.state().store.latest_generation(&channel).unwrap(), 1);
    assert_eq!(
        newest_key(&carol, &channel).generation,
        9,
        "held, but not vouched for"
    );
    carol
        .send_message(&channel, "still on generation 1", None)
        .unwrap();
    let sent = carol.state().store.last_seq(&carol.me()).unwrap();
    assert!(carol.state().store.is_private_applied(&carol.me(), sent).unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_racing_its_authors_removal_ends_up_nowhere() {
    let (_root, _bucket, admin, bob, carol, _dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), admin.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    carol.send_message(&channel, "RACING", None).unwrap();
    carol.sync().await;
    admin.sync().await;
    assert_eq!(texts(&admin, &channel), ["RACING"]);
    // Bob removes Carol before he has seen her message.
    bob.remove_from_private_channel(&channel, &carol.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    assert!(texts(&bob, &channel).is_empty());
    assert!(texts(&admin, &channel).is_empty(), "undone where it had applied");
    assert!(admin.search("RACING", 10).unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_opened_late_end_up_the_same_as_in_order() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let bob_before = bob.state().store.last_seq(&bob.me()).unwrap();
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let carol_before = carol.state().store.last_seq(&carol.me()).unwrap();
    carol.send_message(&channel, "one", None).unwrap();
    carol.send_message(&channel, "two", None).unwrap();
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();

    // Dave gets Carol's messages before Bob's grant and add.
    for envelope in carol
        .state()
        .store
        .envelopes_after(&carol.me(), carol_before)
        .unwrap()
    {
        dave.receive(envelope).unwrap();
    }
    assert!(texts(&dave, &channel).is_empty());
    for envelope in bob.state().store.envelopes_after(&bob.me(), bob_before).unwrap() {
        dave.receive(envelope).unwrap();
    }
    assert_eq!(texts(&dave, &channel), ["one", "two"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_someone_wrote_while_removed_never_counts_after_they_rejoin() {
    let (_root, _bucket, admin, bob, carol, _dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let old_key = newest_key(&carol, &channel);
    bob.remove_from_private_channel(&channel, &carol.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    let written_while_removed = Forger::new(&carol).seal_private(
        &old_key,
        PrivateOp::Content(message(&carol, &channel, "WHILE-REMOVED")),
    );
    take_in(&carol, &written_while_removed);
    bob.receive(written_while_removed).unwrap();
    bob.add_to_private_channel(&channel, &carol.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    assert!(!texts(&bob, &channel).contains(&"WHILE-REMOVED".to_string()));
    carol.send_message(&channel, "back properly", None).unwrap();
    sync_all(&[&bob, &carol]).await;
    assert_eq!(texts(&bob, &channel), ["back properly"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn outsiders_cannot_join_a_dm_by_granting_themselves_into_it() {
    let (_root, _bucket, admin, bob, carol, _dave) = four_members().await;
    let dm = bob.open_dm(&[carol.my_id()]).unwrap();
    bob.send_message(&dm, "just us", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    // The admin claims a key for Bob and Carol's DM, listing themselves in.
    let key = new_channel_key();
    let granting = Granting {
        workspace_id: &admin.inner.config.workspace_id,
        granter: &admin.me(),
    };
    let public = admin.state().store.sealing_key_of(&carol.me()).unwrap().unwrap();
    let body = GrantBody {
        channel: dm.clone(),
        keys: vec![(0, key)],
        dm_members: vec![admin.me(), bob.me(), carol.me()],
    };
    let grant = seal_grant(granting, &[public], &postcard::to_stdvec(&body).unwrap()).unwrap();
    let mut forger = Forger::new(&admin);
    carol.receive(forger.seal(Op::KeyGrant { grant })).unwrap();
    let forged_key = StoredKey {
        channel: dm.clone(),
        generation: 0,
        key,
    };
    carol
        .receive(forger.seal_private(&forged_key, PrivateOp::Content(message(&admin, &dm, "INTRUDER"))))
        .unwrap();
    assert_eq!(texts(&carol, &dm), ["just us"]);
    assert_eq!(carol.state().store.dm_members(&dm).unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_granted_under_another_label_hides_nothing() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    bob.rotate_private_channel_key(&channel).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    // Carol hands Dave the channel's real key again, labelled as an older
    // generation of it and as another channel, hoping his device files Bob's
    // ops under the wrong label and drops them.
    let real = newest_key(&carol, &channel);
    let mut forger = Forger::new(&carol);
    for (label, generation) in [(channel.as_str(), 1), ("p:!", 1)] {
        dave.receive(forger.seal(forged_grant(&carol, &dave, label, generation, real.key)))
            .unwrap();
    }
    let bob_before = own_last_seq(&bob);
    bob.send_message(&channel, "hello dave", None).unwrap();
    deliver(&bob, bob_before, &dave);
    assert_eq!(texts(&dave, &channel), ["hello dave"]);
    assert!(listed(&dave, "p:!").is_none());

    let dave_before = own_last_seq(&dave);
    dave.send_message(&channel, "hello bob", None).unwrap();
    deliver(&dave, dave_before, &bob);
    assert_eq!(texts(&bob, &channel), ["hello dave", "hello bob"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_racing_the_new_owners_leave_converges() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id(), admin.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    let (bob_before, carol_before) = (own_last_seq(&bob), own_last_seq(&carol));
    carol.leave_private_channel(&channel).unwrap();
    bob.hand_over_private_channel(&channel, &carol.my_id()).unwrap();
    // Dave hears the hand-over first, the admin hears Carol leave first.
    deliver(&bob, bob_before, &dave);
    deliver(&carol, carol_before, &dave);
    deliver(&carol, carol_before, &admin);
    deliver(&bob, bob_before, &admin);

    assert_eq!(owner(&dave, &channel), owner(&admin, &channel));
    assert_eq!(members_of(&dave, &channel), members_of(&admin, &channel));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_owners_delete_counts_where_the_hand_over_arrives_later() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id(), admin.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let daves = dave.send_message(&channel, "from dave", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    let bob_before = own_last_seq(&bob);
    bob.hand_over_private_channel(&channel, &carol.my_id()).unwrap();
    deliver(&bob, bob_before, &carol);
    let carol_before = own_last_seq(&carol);
    carol.delete_message(&daves).unwrap();
    // The admin hears Carol's delete before Bob's hand-over; Dave in order.
    deliver(&carol, carol_before, &admin);
    deliver(&bob, bob_before, &admin);
    deliver(&bob, bob_before, &dave);
    deliver(&carol, carol_before, &dave);

    assert_eq!(texts(&admin, &channel), texts(&dave, &channel));
    assert!(texts(&dave, &channel).is_empty());
}

/// An owner's delete sealed into their channel can't reach a message of
/// another channel, nor another channel itself.
#[tokio::test(flavor = "multi_thread")]
async fn an_owners_delete_counts_only_inside_their_channel() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let everyone = [&admin, &bob, &carol, &dave];
    let bobs = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    let carols = carol
        .create_private_channel("notes", &[bob.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&everyone).await;
    let daves = dave.send_message(&carols, "IN CAROL'S CHANNEL", None).unwrap();
    sync_all(&everyone).await;

    let key = newest_key(&carol, &bobs);
    let mut forger = Forger::new(&bob);
    for id in [daves, carols.clone()] {
        carol
            .receive(forger.seal_private(&key, PrivateOp::OwnerDelete { id }))
            .unwrap();
    }

    assert_eq!(texts(&carol, &carols), ["IN CAROL'S CHANNEL"]);
    assert!(carol.channels().unwrap().iter().any(|listed| listed.id == carols));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_former_owners_delete_survives_a_rebuild() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let everyone = [&admin, &bob, &carol, &dave];
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id(), admin.my_id()])
        .unwrap();
    sync_all(&everyone).await;
    let carols = carol
        .send_message(&channel, "DELETED-BY-OLD-OWNER", None)
        .unwrap();
    sync_all(&everyone).await;
    bob.delete_message(&carols).unwrap();
    bob.hand_over_private_channel(&channel, &carol.my_id()).unwrap();
    sync_all(&everyone).await;
    assert!(texts(&dave, &channel).is_empty());

    // Dave applies a message of the admin's that Carol, the new owner, hasn't
    // seen when she removes the admin, so Dave rebuilds his views.
    let admin_before = own_last_seq(&admin);
    admin.send_message(&channel, "RACING", None).unwrap();
    deliver(&admin, admin_before, &dave);
    assert_eq!(texts(&dave, &channel), ["RACING"]);
    let carol_before = own_last_seq(&carol);
    carol
        .remove_from_private_channel(&channel, &admin.my_id())
        .unwrap();
    deliver(&carol, carol_before, &dave);

    assert!(texts(&dave, &channel).is_empty(), "{:?}", texts(&dave, &channel));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_by_an_owner_behind_on_the_members_log_still_removes_them() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let everyone = [&admin, &bob, &carol, &dave];
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&everyone).await;

    // Bob has seen Dave's latest public messages when he adds him; Carol,
    // who then takes the channel over, hasn't.
    let general = channel_id(&admin, "general");
    let dave_before = own_last_seq(&dave);
    for index in 0..3 {
        dave.send_message(&general, &format!("public {index}"), None)
            .unwrap();
    }
    deliver(&dave, dave_before, &bob);
    let bob_before = own_last_seq(&bob);
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
    bob.hand_over_private_channel(&channel, &carol.my_id()).unwrap();
    deliver(&bob, bob_before, &carol);
    carol
        .remove_from_private_channel(&channel, &dave.my_id())
        .unwrap();
    sync_all(&everyone).await;

    for member in [&bob, &carol, &dave] {
        assert!(!members_of(member, &channel).contains(&dave.my_id()));
    }
    assert!(listed(&dave, &channel).is_some_and(|listed| !listed.is_member));
    let still_writing = dave.send_message(&channel, "STILL-WRITING", None);
    sync_all(&everyone).await;
    assert!(
        !texts(&bob, &channel).contains(&"STILL-WRITING".to_string()),
        "Dave wrote after his removal: {still_writing:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_undone_by_a_workspace_removal_leaves_devices_agreeing() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    admin.remove_member(&bob.my_id()).await.unwrap();
    // Bob hands the channel over live, before Carol hears of his removal;
    // the removal then undoes it. Carol acts as owner meanwhile.
    let bob_before = own_last_seq(&bob);
    bob.hand_over_private_channel(&channel, &carol.my_id()).unwrap();
    deliver(&bob, bob_before, &carol);
    carol.rotate_private_channel_key(&channel).unwrap();
    carol.send_message(&channel, "after rotate", None).unwrap();
    for _ in 0..2 {
        for member in [&carol, &admin, &dave] {
            member.sync().await;
        }
    }

    assert_eq!(texts(&carol, &channel), texts(&dave, &channel));
    assert_eq!(owner(&carol, &channel), owner(&dave, &channel));
}

#[tokio::test(flavor = "multi_thread")]
async fn starting_a_channel_twice_ends_the_same_on_every_device() {
    let (_root, _bucket, _admin, bob, carol, dave) = four_members().await;
    let [first_key, second_key] = [new_channel_key(), new_channel_key()];
    let invitees: Vec<Invitee> = [&carol, &dave]
        .iter()
        .map(|member| Invitee {
            member: member.me(),
            after_seq: own_last_seq(member),
        })
        .collect();
    // The id commits to the first start; the second claims the same channel.
    let channel = private_channel_id(
        &bob.me(),
        &commitment(&first_key),
        "first",
        &[],
        &first_members(&invitees),
    )
    .unwrap();
    let [first, second] = [first_key, second_key].map(|key| StoredKey {
        channel: channel.clone(),
        generation: 1,
        key,
    });

    // Bob starts his channel twice with different keys, handing them out in
    // a different order to Carol and Dave so each opens a different start first.
    let mut forger = Forger::new(&bob);
    let ops = [
        forger.seal(forged_grant(&bob, &carol, &channel, 1, first.key)),
        forged_create(&mut forger, &first, "first", &[&carol, &dave]),
        forger.seal(forged_grant(&bob, &dave, &channel, 1, second.key)),
        forged_create(&mut forger, &second, "second", &[&carol, &dave]),
        forger.seal(forged_grant(&bob, &dave, &channel, 1, first.key)),
        forger.seal(forged_grant(&bob, &carol, &channel, 1, second.key)),
    ];
    for envelope in ops {
        carol.receive(envelope.clone()).unwrap();
        dave.receive(envelope).unwrap();
    }

    let name = |member: &Workspace| listed(member, &channel).map(|listed| listed.name);
    assert_eq!(name(&carol), name(&dave));
}

#[tokio::test(flavor = "multi_thread")]
async fn two_owner_ops_for_one_position_end_the_same_everywhere() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    // Bob writes position 2 twice: first an add sealed with a key that only
    // the second (a new key generation) announces, so devices open them in
    // the opposite order to his log.
    let gen1 = newest_key(&bob, &channel);
    let gen2 = StoredKey {
        channel: channel.clone(),
        generation: 2,
        key: new_channel_key(),
    };
    let mut forger = Forger::new(&bob);
    let mut ops = Vec::new();
    for member in [&carol, &dave] {
        ops.push(forger.seal(forged_grant(&bob, member, &channel, 2, gen2.key)));
    }
    ops.push(forger.seal_private(
        &gen2,
        add_op(
            2,
            crate::private::ops::Invitee {
                member: admin.me(),
                after_seq: own_last_seq(&admin),
            },
            1,
        ),
    ));
    ops.push(forger.seal_private(&gen1, rotation_op(2, 2, commitment(&gen2.key))));
    for envelope in ops {
        carol.receive(envelope.clone()).unwrap();
        dave.receive(envelope).unwrap();
    }

    for member in [&carol, &dave] {
        let store = &member.state().store;
        assert_eq!(store.latest_generation(&channel).unwrap(), 2);
        assert_eq!(store.next_position(&channel).unwrap(), 3);
    }
    assert_eq!(members_of(&carol, &channel), members_of(&dave, &channel));
}

/// Dave, removed from the channel, kept its old key and can forge Ed25519.
/// He signs owner ops as Bob's device with Ed25519 alone: a rotation to a
/// key of his, his own re-add, a hand-over to himself, and a new channel in
/// Bob's name sealed with a key he granted. None carries Bob's hybrid
/// signature, so none counts or takes a place in the owner log, and Bob's
/// next owner op still counts. Bob's device, which never wrote them,
/// refuses them and shows the warning.
#[tokio::test(flavor = "multi_thread")]
async fn owner_ops_forged_with_ed25519_alone_count_nowhere() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let old_key = newest_key(&dave, &channel);
    bob.remove_from_private_channel(&channel, &dave.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let position = carol.state().store.next_position(&channel).unwrap();
    let generation = carol.state().store.latest_generation(&channel).unwrap();
    let daves_key = new_channel_key();
    let invitee = Invitee {
        member: dave.me(),
        after_seq: own_last_seq(&dave),
    };
    let hand_over = PrivateOp::Owner {
        position,
        change: crate::private::ops::OwnerChange::HandOver {
            to: dave.me(),
            old_siblings: Vec::new(),
            new_devices: Vec::new(),
        },
    };
    let new_key = new_channel_key();
    let new_channel = private_channel_id(&bob.me(), &commitment(&new_key), "bobs-secrets", &[], &[]).unwrap();
    let new_first = StoredKey {
        channel: new_channel.clone(),
        generation: 1,
        key: new_key,
    };

    let mut as_bob = Forger::new(&bob).signing_as(SignatureKind::Ed25519);
    let mut forged = vec![
        as_bob.seal_private(
            &old_key,
            rotation_op(position, generation + 1, commitment(&daves_key)),
        ),
        as_bob.seal_private(&old_key, add_op(position, invitee, generation)),
        as_bob.seal_private(&old_key, hand_over),
        as_bob.seal_private(
            &new_first,
            creation_op("bobs-secrets", commitment(&new_key), &[invitee]),
        ),
    ];
    forged.push(Forger::new(&dave).seal(forged_grant(&dave, &carol, &new_channel, 1, new_key)));
    for envelope in &forged {
        carol.receive(envelope.clone()).unwrap();
        let is_refused = bob.receive(envelope.clone()).is_err();
        assert_eq!(
            is_refused,
            envelope.author == bob.me(),
            "Bob's device never wrote it"
        );
    }

    for member in [&bob, &carol] {
        let state = member.state();
        assert_eq!(state.store.latest_generation(&channel).unwrap(), generation);
        assert_eq!(
            state.store.next_position(&channel).unwrap(),
            position,
            "no place taken"
        );
        drop(state);
        assert_eq!(owner(member, &channel), Some(bob.my_id()));
        assert!(!members_of(member, &channel).contains(&dave.my_id()));
        assert!(listed(member, &new_channel).is_none());
    }
    bob.add_to_private_channel(&channel, &admin.my_id()).unwrap();
    sync_all_with_one_warned(&[&carol], &bob).await;
    assert!(members_of(&carol, &channel).contains(&admin.my_id()));
    assert_eq!(carol.state().store.next_position(&channel).unwrap(), position + 1);
}

/// A sealed op's signature must suit the private op inside, both ways: a
/// message signed hybrid, or a leave signed with Ed25519 alone, counts
/// for nothing, and its author's later ops still apply.
#[tokio::test(flavor = "multi_thread")]
async fn a_private_op_signed_with_the_wrong_kind_counts_for_nothing() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let key = newest_key(&carol, &channel);

    let wrong = [
        Forger::new(&carol)
            .signing_as(SignatureKind::Hybrid)
            .seal_private(
                &key,
                PrivateOp::Content(message(&carol, &channel, "signed hybrid")),
            ),
        Forger::new(&dave)
            .signing_as(SignatureKind::Ed25519)
            .seal_private(&key, PrivateOp::Leave { siblings: Vec::new() }),
    ];
    for member in [&bob, &carol, &dave] {
        for envelope in &wrong {
            take_in(member, envelope);
        }
    }
    carol
        .send_message(&channel, "signed as it should be", None)
        .unwrap();
    sync_all(&[&bob, &carol, &dave]).await;

    assert_eq!(texts(&bob, &channel), ["signed as it should be"]);
    assert!(
        members_of(&bob, &channel).contains(&dave.my_id()),
        "still a member"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_no_owner_announced_are_never_trusted() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let announced = newest_key(&dave, &channel);

    // Carol grants many keys as generation 1, contradicting the owner's.
    let mut forger = Forger::new(&carol);
    for _ in 0..40 {
        dave.receive(forger.seal(forged_grant(&carol, &dave, &channel, 1, new_channel_key())))
            .unwrap();
    }

    let store = &dave.state().store;
    assert_eq!(store.channel_keys(Some(&channel)).unwrap().len(), 1 + 40);
    let vouched = store.vouched_keys(&channel).unwrap();
    assert_eq!(vouched.len(), 1);
    assert_eq!(vouched[0].key, announced.key, "only the announced key is trusted");
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_can_plant_a_key_in_someone_s_notes_before_they_open_them() {
    let (_root, _bucket, admin, bob, _carol, _dave) = four_members().await;
    let notes = crate::private::ids::dm_id(&bob.inner.config.workspace_id, &[bob.me()]);
    // The admin wraps a key for Bob's notes to Bob, hoping he'll use it.
    let planted = new_channel_key();
    let granting = Granting {
        workspace_id: &admin.inner.config.workspace_id,
        granter: &admin.me(),
    };
    let bobs_sealing_key = admin.state().store.sealing_key_of(&bob.me()).unwrap().unwrap();
    let body = GrantBody {
        channel: notes.clone(),
        keys: vec![(0, planted)],
        dm_members: vec![bob.me()],
    };
    let mut forger = Forger::new(&admin);
    bob.receive(
        forger.seal(Op::KeyGrant {
            grant: seal_grant(
                granting,
                &[bobs_sealing_key],
                &postcard::to_stdvec(&body).unwrap(),
            )
            .unwrap(),
        }),
    )
    .unwrap();
    bob.receive(forger.seal_private(
        &StoredKey {
            channel: notes.clone(),
            generation: 0,
            key: planted,
        },
        PrivateOp::Content(message(&admin, &notes, "planted")),
    ))
    .unwrap();

    assert_eq!(bob.open_notes().unwrap(), notes);
    bob.send_message(&notes, "my secret", None).unwrap();

    let keys = bob.state().store.channel_keys(Some(&notes)).unwrap();
    assert!(
        keys.iter().all(|key| key.key != planted),
        "Bob's notes never use the planted key"
    );
    assert_eq!(texts(&bob, &notes), ["my secret"]);
}

/// A grant from `granter` to `recipient` alone of `key` for the DM of `members`.
fn forged_dm_grant(granter: &Workspace, recipient: &Workspace, members: &[&Workspace], key: [u8; 32]) -> Op {
    forged_dm_grant_of(granter, recipient, members, vec![(0, key)])
}

fn forged_dm_grant_of(
    granter: &Workspace,
    recipient: &Workspace,
    members: &[&Workspace],
    keys: Vec<(u64, ChannelKey)>,
) -> Op {
    let granting = Granting {
        workspace_id: &granter.inner.config.workspace_id,
        granter: &granter.me(),
    };
    let public = granter
        .state()
        .store
        .sealing_key_of(&recipient.me())
        .unwrap()
        .unwrap();
    let dm_members: Vec<_> = members.iter().map(|member| member.me()).collect();
    let body = GrantBody {
        channel: dm_id(&granter.inner.config.workspace_id, &dm_members),
        keys,
        dm_members,
    };
    Op::KeyGrant {
        grant: seal_grant(granting, &[public], &postcard::to_stdvec(&body).unwrap()).unwrap(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_cannot_split_a_group_dm_with_a_key_for_each_of_the_others() {
    let (_root, _bucket, _admin, bob, carol, dave) = four_members().await;
    let everyone = [&bob, &carol, &dave];
    let dm = dm_id(
        &dave.inner.config.workspace_id,
        &everyone.map(|member| member.me()),
    );

    // Dave starts the DM by giving Bob one key and Carol another; each
    // device gets both grants but can open only its own.
    let mut forger = Forger::new(&dave);
    let grants = [
        forger.seal(forged_dm_grant(&dave, &bob, &everyone, new_channel_key())),
        forger.seal(forged_dm_grant(&dave, &carol, &everyone, new_channel_key())),
    ];
    for grant in grants {
        bob.receive(grant.clone()).unwrap();
        carol.receive(grant).unwrap();
    }

    let (bob_before, carol_before) = (own_last_seq(&bob), own_last_seq(&carol));
    bob.send_message(&dm, "hi carol", None).unwrap();
    deliver(&bob, bob_before, &carol);
    carol.send_message(&dm, "hi bob", None).unwrap();
    deliver(&carol, carol_before, &bob);
    assert_eq!(texts(&bob, &dm), ["hi carol", "hi bob"]);
    assert_eq!(texts(&carol, &dm), ["hi carol", "hi bob"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_handed_to_one_member_never_carries_what_they_write() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let dm = bob.open_dm(&[carol.my_id(), dave.my_id()]).unwrap();
    bob.send_message(&dm, "first", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    // Dave gives Bob alone a key that sorts after every other.
    let mut forger = Forger::new(&dave);
    let grant = forger.seal(forged_dm_grant(&dave, &bob, &[&bob, &carol, &dave], [0xFF; 32]));
    bob.receive(grant.clone()).unwrap();
    carol.receive(grant).unwrap();

    let bob_before = own_last_seq(&bob);
    bob.send_message(&dm, "second", None).unwrap();
    deliver(&bob, bob_before, &carol);
    assert_eq!(texts(&carol, &dm), ["first", "second"]);
}

fn invited(member: &Workspace, channel: &str) -> Vec<String> {
    member.private_members(channel).unwrap().invited
}

fn message_id(op: &Op) -> String {
    let Op::Message { id, .. } = op else {
        panic!("not a message");
    };
    id.clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_listed_without_the_key_shows_as_invited() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    // Bob lists Carol and Dave but gives the key to Dave alone.
    let key = new_channel_key();
    let invitees: Vec<Invitee> = [&carol, &dave]
        .iter()
        .map(|member| Invitee {
            member: member.me(),
            after_seq: own_last_seq(member),
        })
        .collect();
    let channel = private_channel_id(
        &bob.me(),
        &commitment(&key),
        "plans",
        &[],
        &first_members(&invitees),
    )
    .unwrap();
    let first = StoredKey {
        channel: channel.clone(),
        generation: 1,
        key,
    };
    let hello = message(&bob, &channel, "hello");
    let mut forger = Forger::new(&bob);
    let ops = [
        forger.seal(forged_grant(&bob, &dave, &channel, 1, key)),
        forged_create(&mut forger, &first, "plans", &[&carol, &dave]),
        forger.seal_private(&first, PrivateOp::Content(hello.clone())),
    ];
    for envelope in ops {
        carol.receive(envelope.clone()).unwrap();
        dave.receive(envelope).unwrap();
    }

    dave.mark_read(&channel, &message_id(&hello)).unwrap();
    sync_all(&[&admin, &carol, &dave]).await;
    assert_eq!(members_of(&dave, &channel).len(), 3);
    assert_eq!(invited(&dave, &channel), [carol.my_id()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_joins_by_writing_or_by_opening_the_channel() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    assert_eq!(invited(&bob, &channel), [carol.my_id(), dave.my_id()]);

    let hello = carol.send_message(&channel, "hello", None).unwrap();
    sync_all(&[&bob, &carol, &dave]).await;
    assert_eq!(invited(&bob, &channel), [dave.my_id()], "writing counts");
    let dave_before = own_last_seq(&dave);
    sync_all(&[&dave]).await;
    assert_eq!(own_last_seq(&dave), dave_before, "being listed writes nothing");

    dave.mark_read(&channel, &hello).unwrap();
    sync_all(&[&bob, &dave]).await;
    assert!(invited(&bob, &channel).is_empty(), "opening it counts");
    let dave_joined = own_last_seq(&dave);
    sync_all(&[&dave]).await;
    let context = dave.apply_context();
    dave.state()
        .store
        .atomically(|store| store.rebuild_views(context))
        .unwrap();
    sync_all(&[&bob, &dave]).await;
    assert_eq!(own_last_seq(&dave), dave_joined, "the join is written once");
    assert!(invited(&dave, &channel).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn old_ops_never_prove_a_later_membership() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.send_message(&channel, "before", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    assert!(!invited(&dave, &channel).contains(&carol.my_id()));
    bob.remove_from_private_channel(&channel, &carol.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    // Bob lists Carol again as if from before her old ops, without a key.
    let newest = newest_key(&bob, &channel);
    let position = bob.state().store.next_position(&channel).unwrap();
    let add = Forger::new(&bob).seal_private(
        &newest,
        add_op(
            position,
            Invitee {
                member: carol.me(),
                after_seq: 0,
            },
            newest.generation,
        ),
    );
    dave.receive(add).unwrap();
    assert!(members_of(&dave, &channel).contains(&carol.my_id()));
    assert!(invited(&dave, &channel).contains(&carol.my_id()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_left_out_of_a_new_key_is_told() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    assert!(!listed(&carol, &channel).unwrap().is_missing_key);

    // Bob starts generation 2 and gives it to Dave alone.
    let current = newest_key(&bob, &channel);
    let next = new_channel_key();
    let position = bob.state().store.next_position(&channel).unwrap();
    let mut forger = Forger::new(&bob);
    let ops = [
        forger.seal(forged_grant(&bob, &dave, &channel, 2, next)),
        forger.seal_private(&current, rotation_op(position, 2, commitment(&next))),
    ];
    for envelope in ops {
        carol.receive(envelope.clone()).unwrap();
        dave.receive(envelope).unwrap();
    }
    assert!(listed(&carol, &channel).unwrap().is_missing_key);
    assert!(!listed(&dave, &channel).unwrap().is_missing_key);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_junk_key_under_the_new_number_doesnt_hide_a_missed_key() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;

    // Bob hands Carol a made-up key labelled generation 2, then starts the
    // real generation 2 for Dave alone.
    let current = newest_key(&bob, &channel);
    let real = new_channel_key();
    let position = bob.state().store.next_position(&channel).unwrap();
    let mut forger = Forger::new(&bob);
    let ops = [
        forger.seal(forged_grant(&bob, &carol, &channel, 2, new_channel_key())),
        forger.seal(forged_grant(&bob, &dave, &channel, 2, real)),
        forger.seal_private(&current, rotation_op(position, 2, commitment(&real))),
    ];
    for envelope in ops {
        carol.receive(envelope).unwrap();
    }
    assert!(listed(&carol, &channel).unwrap().is_missing_key);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_re_add_alone_never_makes_a_device_write() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    let first = bob.send_message(&channel, "first", None).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    carol.mark_read(&channel, &first).unwrap();
    sync_all(&[&bob, &carol]).await;
    assert!(!invited(&bob, &channel).contains(&carol.my_id()));

    bob.remove_from_private_channel(&channel, &carol.my_id()).unwrap();
    sync_all(&[&bob, &carol]).await;
    bob.add_to_private_channel(&channel, &carol.my_id()).unwrap();
    let carol_before = own_last_seq(&carol);
    sync_all(&[&bob, &carol]).await;
    assert_eq!(
        own_last_seq(&carol),
        carol_before,
        "her old read position doesn't count"
    );
    assert!(invited(&bob, &channel).contains(&carol.my_id()));

    let second = bob.send_message(&channel, "second", None).unwrap();
    sync_all(&[&bob, &carol]).await;
    carol.mark_read(&channel, &second).unwrap();
    sync_all(&[&bob, &carol]).await;
    assert!(!invited(&bob, &channel).contains(&carol.my_id()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_join_counts_the_same_in_any_order_and_twice() {
    let (_root, _bucket, _admin, bob, carol, dave) = four_members().await;
    let (bob_before, carol_before) = (own_last_seq(&bob), own_last_seq(&carol));
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    let hello = bob.send_message(&channel, "hello", None).unwrap();
    deliver(&bob, bob_before, &carol);
    carol.mark_read(&channel, &hello).unwrap();
    sync_all(&[&carol]).await;
    assert!(
        own_last_seq(&carol) > carol_before,
        "Carol's device wrote that she joined"
    );

    // Dave hears Carol's join before the channel exists, then all of it again.
    deliver(&carol, carol_before, &dave);
    deliver(&bob, bob_before, &dave);
    deliver(&carol, carol_before, &dave);
    assert_eq!(invited(&dave, &channel), [dave.my_id()]);
}

/// After `poison` from `author`, their next public message still reaches
/// `reader`, and the poison leaves no sync error behind.
async fn later_ops_still_arrive(
    author: &Workspace,
    reader: &Workspace,
    poison: Envelope,
    forger: &mut Forger<'_>,
) {
    let general = channel_id(reader, "general");
    let later = forger.seal(Op::Message {
        id: crate::ops::new_owned_id(&author.me()),
        channel: general.clone(),
        text: "written after the odd op".into(),
        reply_to: None,
    });
    reader.receive(poison).unwrap();
    reader.receive(later).unwrap();
    assert!(texts(reader, &general).contains(&"written after the odd op".to_string()));
    reader.sync().await;
    assert_eq!(reader.status().error, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_grant_with_a_huge_generation_does_not_stall_its_author() {
    let (_root, _bucket, admin, bob, _carol, _dave) = four_members().await;
    let channel = format!("p:{}", "ab".repeat(32));
    let mut forger = Forger::new(&bob);
    let poison = forger.seal(forged_grant(&bob, &admin, &channel, u64::MAX, [9; 32]));
    later_ops_still_arrive(&bob, &admin, poison, &mut forger).await;
}

/// Anyone can start a private channel, so a creation naming a member with
/// an impossible position in their log is the easiest way in.
#[tokio::test(flavor = "multi_thread")]
async fn a_creation_with_a_huge_number_does_not_stall_its_author() {
    for is_key_first in [true, false] {
        let (_root, _bucket, _admin, bob, carol, _dave) = four_members().await;
        let key = new_channel_key();
        let members = vec![Invitee {
            member: carol.me(),
            after_seq: u64::MAX,
        }];
        let channel = private_channel_id(
            &bob.me(),
            &commitment(&key),
            "plans",
            &[],
            &first_members(&members),
        )
        .unwrap();
        let first = StoredKey {
            channel: channel.clone(),
            generation: 1,
            key,
        };
        let creation = creation_op("plans", commitment(&key), &members);
        let mut forger = Forger::new(&bob);
        let (earlier, later) = if is_key_first {
            let grant = forger.seal(forged_grant(&bob, &carol, &channel, 1, key));
            (grant, forger.seal_private(&first, creation))
        } else {
            let created = forger.seal_private(&first, creation);
            (created, forger.seal(forged_grant(&bob, &carol, &channel, 1, key)))
        };
        carol.receive(earlier).unwrap();
        later_ops_still_arrive(&bob, &carol, later, &mut forger).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_owner_op_with_a_huge_number_does_not_stall_its_author() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let key = newest_key(&bob, &channel);
    let huge_add = add_op(
        2,
        Invitee {
            member: dave.me(),
            after_seq: u64::MAX,
        },
        1,
    );
    let huge_remove = removal_op(2, carol.me(), u64::MAX, 2, commitment(&new_channel_key()));
    let mut forger = Forger::new(&bob);
    for op in [huge_add, huge_remove] {
        let poison = forger.seal_private(&key, op);
        later_ops_still_arrive(&bob, &carol, poison, &mut forger).await;
    }
}

/// A private channel's name follows the same rule as any channel's: one
/// created with a name that breaks it (punctuation the rule doesn't allow,
/// invisible characters) is skipped, even by its members.
#[tokio::test(flavor = "multi_thread")]
async fn private_channels_created_with_names_that_break_the_rule_are_skipped() {
    let (_root, _bucket, admin, bob, _carol, _dave) = four_members().await;
    let mut forger = Forger::new(&bob);
    for (name, is_shown) in [("q&a", false), ("\u{202e}evil", false), ("fine-name", true)] {
        let key = new_channel_key();
        let invitees = [Invitee {
            member: admin.me(),
            after_seq: own_last_seq(&admin),
        }];
        let channel =
            private_channel_id(&bob.me(), &commitment(&key), name, &[], &first_members(&invitees)).unwrap();
        let first = StoredKey {
            channel: channel.clone(),
            generation: 1,
            key,
        };
        admin
            .receive(forger.seal(forged_grant(&bob, &admin, &channel, 1, key)))
            .unwrap();
        admin
            .receive(forged_create(&mut forger, &first, name, &[&admin]))
            .unwrap();

        assert_eq!(listed(&admin, &channel).is_some(), is_shown, "{name}");
    }
}

/// Files sent into a private channel by a device still waiting for its
/// person's secrets are refused with why, as a message is, not as a
/// channel it doesn't know.
#[tokio::test(flavor = "multi_thread")]
async fn a_linked_device_waiting_for_its_secrets_says_so_when_sending_files() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let channel = bob.create_private_channel("plans", &[admin.my_id()]).unwrap();
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    phone.sync().await;
    assert_eq!(phone.private_access().unwrap(), PrivateAccess::AwaitingSecrets);

    let file = crate::workspace::NewFile {
        name: "plan.txt".into(),
        media_type: "text/plain".into(),
        source: crate::workspace::FileSource::Bytes(b"too early".to_vec()),
    };
    let refused = phone
        .send_files(&channel, "", None, vec![file])
        .await
        .unwrap_err();

    assert_eq!(refused.to_string(), "Private channels and DMs arrive shortly.");
}

/// A linked device waiting for its person's secrets refuses every private
/// action rather than grant a key it couldn't open; once they arrive, it
/// makes private channels, DMs and Notes as its person.
#[tokio::test(flavor = "multi_thread")]
async fn a_linked_device_waits_for_its_secrets_then_acts_as_its_person() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let channel = bob.create_private_channel("plans", &[admin.my_id()]).unwrap();
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    phone.sync().await;
    assert_eq!(phone.private_access().unwrap(), PrivateAccess::AwaitingSecrets);

    for refused in [
        phone.create_private_channel("more", &[admin.my_id()]).map(drop),
        phone.open_notes().map(drop),
        phone.open_dm(&[admin.my_id()]).map(drop),
        phone.send_message(&channel, "too early", None).map(drop),
        phone.rotate_private_channel_key(&channel),
        phone.add_to_private_channel(&channel, &admin.my_id()),
        phone.remove_from_private_channel(&channel, &admin.my_id()),
        phone.hand_over_private_channel(&channel, &admin.my_id()),
        phone.leave_private_channel(&channel),
    ] {
        let refused = format!("{:#}", refused.unwrap_err());
        assert!(
            refused.contains("Private channels and DMs arrive shortly."),
            "{refused}"
        );
    }
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &phone]).await;
    }
    phone.finish_view_work().unwrap();
    assert_eq!(phone.private_access().unwrap(), PrivateAccess::Ready);

    let more = phone.create_private_channel("more", &[admin.my_id()]).unwrap();
    let notes = phone.open_notes().unwrap();
    assert_eq!(notes, bob.open_notes().unwrap(), "one Notes for the person");
    phone.send_message(&notes, "a note from the phone", None).unwrap();
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &phone]).await;
    }
    bob.finish_view_work().unwrap();
    bob.send_message(&more, "from the laptop", None).unwrap();
    sync_all(&[&admin, &bob, &phone]).await;
    admin.finish_view_work().unwrap();
    assert_eq!(owner(&admin, &more), Some(bob.my_id()));
    assert!(texts(&admin, &more).contains(&"from the laptop".to_string()));
    let members = members_of(&admin, &more);
    assert!(
        members.contains(&bob.my_id()) && !members.contains(&phone.my_device_id()),
        "{members:?}"
    );
    assert!(texts(&bob, &notes).contains(&"a note from the phone".to_string()));
    // Its person's sealing key is the first device's: the phone announces none.
    assert!(admin.state().store.sealing_key_of(&phone.me()).unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_add_naming_a_linked_devices_key_adds_nobody() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let channel = bob.create_private_channel("plans", &[admin.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &phone]).await;
    let key = newest_key(&bob, &channel);
    let position = bob.state().store.next_position(&channel).unwrap();

    admin
        .receive(Forger::new(&bob).seal_private(
            &key,
            add_op(
                position,
                Invitee {
                    member: phone.me(),
                    after_seq: own_last_seq(&phone),
                },
                key.generation,
            ),
        ))
        .unwrap();

    assert!(!members_of(&admin, &channel).contains(&phone.my_device_id()));
    // Bob, the person, is in it all the same, on the phone too.
    phone.finish_view_work().unwrap();
    assert!(
        !phone
            .state()
            .store
            .channel_keys(Some(&channel))
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_creation_naming_a_linked_device_leaves_it_out() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &phone]).await;
    let key = new_channel_key();
    let invitees = vec![
        Invitee {
            member: admin.me(),
            after_seq: own_last_seq(&admin),
        },
        Invitee {
            member: phone.me(),
            after_seq: own_last_seq(&phone),
        },
    ];
    let channel = private_channel_id(
        &bob.me(),
        &commitment(&key),
        "plans",
        &[],
        &first_members(&invitees),
    )
    .unwrap();
    let first = StoredKey {
        channel: channel.clone(),
        generation: 1,
        key,
    };
    let mut forger = Forger::new(&bob);
    admin
        .receive(forger.seal(forged_grant(&bob, &admin, &channel, 1, key)))
        .unwrap();
    admin
        .receive(forger.seal_private(&first, creation_op("plans", commitment(&key), &invitees)))
        .unwrap();

    let members = members_of(&admin, &channel);
    assert!(members.contains(&admin.my_id()), "{members:?}");
    assert!(!members.contains(&phone.my_device_id()), "{members:?}");
}

/// Bob's channel with Ada (and `readers`) that names the phone's key in its
/// creation, before the phone is linked to Bob. Ada and Bob have applied
/// it; the envelopes (Bob's grants, his own too, then the creation) are
/// returned for the rest.
struct NamedBeforeLink {
    phone: Workspace,
    channel: String,
    envelopes: Vec<Envelope>,
}

async fn channel_naming_a_device_before_its_link(
    root: &std::path::Path,
    bucket: &Bucket,
    admin: &Workspace,
    bob: &Workspace,
    readers: &[&Workspace],
) -> NamedBeforeLink {
    let phone_key = iroh::SecretKey::generate();
    let phone_dir = root.join("phone");
    data_dir(&phone_dir)
        .use_identity_for_test(&phone_key)
        .await
        .unwrap();
    let key = new_channel_key();
    let mut invitees: Vec<Invitee> = std::iter::once(admin)
        .chain(readers.iter().copied())
        .map(|member| Invitee {
            member: member.me(),
            after_seq: own_last_seq(member),
        })
        .collect();
    invitees.push(Invitee {
        member: phone_key.public(),
        after_seq: 0,
    });
    let channel = private_channel_id(
        &bob.me(),
        &commitment(&key),
        "plans",
        &[],
        &first_members(&invitees),
    )
    .unwrap();
    let first = StoredKey {
        channel: channel.clone(),
        generation: 1,
        key,
    };
    let mut forger = Forger::new(bob);
    let mut envelopes: Vec<Envelope> = [admin, bob]
        .into_iter()
        .chain(readers.iter().copied())
        .map(|reader| forger.seal(forged_grant(bob, reader, &channel, 1, key)))
        .collect();
    envelopes.push(forger.seal_private(&first, creation_op("plans", commitment(&key), &invitees)));
    // Bob's own app wrote them: his device holds them too, so what it writes
    // next comes after them.
    for envelope in &envelopes {
        admin.receive(envelope.clone()).unwrap();
        take_in(bob, envelope);
    }
    let phone = link_device(admin, bob, &phone_dir, bucket).await;
    assert_eq!(phone.me(), phone_key.public());
    NamedBeforeLink {
        phone,
        channel,
        envelopes,
    }
}

/// A linked device's private message counts, as its person's. A key named
/// in a channel before it belonged to the workspace still names no one.
#[tokio::test(flavor = "multi_thread")]
async fn a_linked_devices_private_message_counts_as_its_persons() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    // Bob names the phone's key in a channel before the phone is linked.
    let NamedBeforeLink {
        phone,
        channel,
        envelopes,
    } = channel_naming_a_device_before_its_link(root.path(), &bucket, &admin, &bob, &[&carol]).await;
    sync_all(&[&admin, &bob, &carol, &phone]).await;
    // Carol applies the creation only after she knows the phone is Bob's.
    // The phone gets Bob's ops too, so nothing of his waits behind them.
    for envelope in envelopes {
        carol.receive(envelope.clone()).unwrap();
        phone.receive(envelope).unwrap();
    }
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &carol, &phone]).await;
    }
    phone.finish_view_work().unwrap();
    phone
        .send_message(&channel, "from a linked device", None)
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &phone]).await;

    for member in [&admin, &carol] {
        let written = member.messages(&channel, None, 50).unwrap();
        let from_phone = written
            .iter()
            .find(|message| message.text == "from a linked device")
            .expect("the phone's message counts");
        assert_eq!(from_phone.author, bob.my_id(), "under its person's name");
    }
    // Named before it belonged to the workspace, the key is judged as of
    // that epoch: it can't be named, so it's left out, whatever the order
    // and after a rebuild.
    admin.state().store.rebuild_views(admin.apply_context()).unwrap();
    for member in [&admin, &carol] {
        assert!(
            !members_of(member, &channel).contains(&phone.my_device_id()),
            "{:?}",
            members_of(member, &channel)
        );
    }
}

/// A private op the phone seals in an epoch before it was linked counts
/// nowhere, though its person is in the channel.
#[tokio::test(flavor = "multi_thread")]
async fn a_linked_devices_private_op_from_before_its_link_counts_nowhere() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let channel = bob.create_private_channel("plans", &[admin.my_id()]).unwrap();
    sync_all(&[&admin, &bob]).await;
    let (epoch_before, epoch_key) = current_key(&admin);
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &phone]).await;
    }
    phone.finish_view_work().unwrap();
    let key = newest_key(&phone, &channel);

    let mut forger = Forger::new(&phone).in_epoch_with(epoch_before, epoch_key);
    let _ =
        admin.receive(forger.seal_private(&key, PrivateOp::Content(message(&phone, &channel, "backdated"))));
    admin.state().store.rebuild_views(admin.apply_context()).unwrap();

    assert!(!texts(&admin, &channel).contains(&"backdated".to_string()));
}

/// The phone's own app skips announcing a sealing key; a changed one
/// announces anyway.
fn announce_sealing_key_from(device: &Workspace, members: &[&Workspace]) {
    let public = crate::private::crypto::new_sealing_key_pair().unwrap().public;
    let announced = Forger::new(device).seal(Op::SealingKey { public });
    for member in members {
        member.receive(announced.clone()).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sealing_key_announced_by_a_linked_device_is_ignored_everywhere() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &phone]).await;

    announce_sealing_key_from(&phone, &[&admin, &bob]);

    for member in [&admin, &bob] {
        assert!(
            member
                .state()
                .store
                .sealing_key_of(&phone.me())
                .unwrap()
                .is_none()
        );
    }
}

/// Naming a linked device in the app names its person: they get the key
/// on all their devices. A key the phone announced as a sealing key plays
/// no part.
#[tokio::test(flavor = "multi_thread")]
async fn naming_a_linked_device_names_its_person() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    let channel = admin.create_private_channel("plans", &[bob.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &phone]).await;
    announce_sealing_key_from(&phone, &[&admin]);
    let phone_id = phone.my_device_id();

    let more = admin
        .create_private_channel("more", std::slice::from_ref(&phone_id))
        .unwrap();
    let dm = admin.open_dm(std::slice::from_ref(&phone_id)).unwrap();
    assert_eq!(dm, admin.open_dm(&[bob.my_id()]).unwrap(), "the DM with Bob");
    let already = admin.add_to_private_channel(&channel, &phone_id).unwrap_err();
    assert!(
        format!("{already:#}").contains("already in this channel"),
        "{already:#}"
    );
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &phone]).await;
    }

    phone.finish_view_work().unwrap();
    assert!(members_of(&admin, &more).contains(&bob.my_id()));
    for held in [&channel, &more, &dm] {
        assert!(
            !phone.state().store.channel_keys(Some(held)).unwrap().is_empty(),
            "{held}"
        );
    }
}

/// A linked device writes in its person's channel; once removed, nothing
/// it writes there counts.
#[tokio::test(flavor = "multi_thread")]
async fn a_linked_device_writes_in_its_persons_channel_until_removed() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let channel = bob.create_private_channel("plans", &[admin.my_id()]).unwrap();
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &phone]).await;
    }
    phone.finish_view_work().unwrap();

    phone.send_message(&channel, "from the phone", None).unwrap();
    sync_all(&[&admin, &bob, &phone]).await;
    assert!(texts(&admin, &channel).contains(&"from the phone".to_string()));

    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    sync_all(&[&admin, &bob]).await;
    let key = newest_key(&phone, &channel);
    let _ = admin.receive(Forger::new(&phone).seal_private(
        &key,
        PrivateOp::Content(message(&phone, &channel, "after its removal")),
    ));
    assert!(!texts(&admin, &channel).contains(&"after its removal".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_channel_naming_a_key_before_it_belonged_leaves_it_out_and_rotates() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone_key = iroh::SecretKey::generate();
    let phone_dir = root.path().join("phone");
    data_dir(&phone_dir)
        .use_identity_for_test(&phone_key)
        .await
        .unwrap();
    let key = new_channel_key();
    let invitees = vec![
        Invitee {
            member: admin.me(),
            after_seq: own_last_seq(&admin),
        },
        Invitee {
            member: phone_key.public(),
            after_seq: 0,
        },
    ];
    let channel = private_channel_id(
        &bob.me(),
        &commitment(&key),
        "plans",
        &[],
        &first_members(&invitees),
    )
    .unwrap();
    let first = StoredKey {
        channel: channel.clone(),
        generation: 1,
        key,
    };
    // Bob's own app wrote these before the phone was linked.
    let mut forger = Forger::new(&bob);
    let envelopes = [
        forger.seal(forged_grant(&bob, &admin, &channel, 1, key)),
        forger.seal(forged_grant(&bob, &bob, &channel, 1, key)),
        forger.seal_private(&first, creation_op("plans", commitment(&key), &invitees)),
    ];
    for envelope in &envelopes {
        admin.receive(envelope.clone()).unwrap();
        take_in(&bob, envelope);
    }
    let phone = link_device(&admin, &bob, &phone_dir, &bucket).await;
    sync_all(&[&admin, &bob, &phone]).await;
    // A key that hadn't belonged to the workspace by the creation's epoch
    // can't be named as a person: the entry adds nobody.
    assert!(
        !members_of(&bob, &channel).contains(&phone.my_device_id()),
        "named before it belonged"
    );

    bob.rotate_private_channel_key(&channel).unwrap();
    sync_all(&[&admin, &bob, &phone]).await;

    assert_eq!(newest_key(&admin, &channel).generation, 2);
    assert!(
        phone
            .state()
            .store
            .channel_keys(Some(&channel))
            .unwrap()
            .is_empty()
    );
}

/// The ops three authors wrote for one channel, each log in its own order,
/// and what its owner log should hold after them.
struct ChannelLogs {
    channel: String,
    logs: Vec<Vec<Envelope>>,
    /// Each owner op, by position: its author and seq.
    owner_ops: Vec<(iroh::PublicKey, u64)>,
    /// Each member's time, as the owner who added them last saw them.
    times: Vec<(iroh::PublicKey, crate::storage::Membership)>,
}

/// Bob makes a channel with Carol, Dave and `observers`, adds Erin, writes,
/// removes Erin, starts a new key and hands the channel to Carol. Carol,
/// now the owner, adds Erin back and starts another key; Dave writes once
/// before and once after.
async fn three_authors_logs(
    root: &std::path::Path,
    bucket: &Bucket,
    admin: &Workspace,
    bob: &Workspace,
    carol: &Workspace,
    dave: &Workspace,
    observers: &[&Workspace],
) -> ChannelLogs {
    let erin = join(admin, &root.join("erin"), bucket, "Erin", false).await;
    let mut everyone: Vec<&Workspace> = vec![admin, bob, carol, dave, &erin];
    everyone.extend(
        observers
            .iter()
            .copied()
            .filter(|member| member.me() != admin.me()),
    );
    sync_all(&everyone).await;
    let starts = [bob, carol, dave].map(|author| author.state().store.last_seq(&author.me()).unwrap());
    let seen_by =
        |viewer: &Workspace, member: &Workspace| viewer.state().store.last_seq(&member.me()).unwrap();
    let time = |after_seq, from_generation| crate::storage::Membership {
        after_seq,
        from_generation,
    };
    let mut first_members: Vec<&Workspace> = vec![carol, dave];
    first_members.extend(observers.iter().copied());
    let mut times: Vec<(iroh::PublicKey, crate::storage::Membership)> = first_members
        .iter()
        .map(|member| (member.me(), time(seen_by(bob, member), 1)))
        .collect();
    let mut owner_ops = Vec::new();
    // Each owner action writes its grants first and its owner op last.
    let mut wrote = |author: &Workspace| owner_ops.push((author.me(), seen_by(author, author)));
    let ids: Vec<String> = first_members.iter().map(|member| member.my_id()).collect();
    let channel = bob.create_private_channel("plans", &ids).unwrap();
    wrote(bob);
    times.push((bob.me(), time(seen_by(bob, bob) - 1, 1)));
    bob.add_to_private_channel(&channel, &erin.my_id()).unwrap();
    wrote(bob);
    bob.send_message(&channel, "bob before", None).unwrap();
    deliver(bob, starts[0], dave);
    dave.send_message(&channel, "dave before", None).unwrap();
    bob.remove_from_private_channel(&channel, &erin.my_id()).unwrap();
    wrote(bob);
    bob.rotate_private_channel_key(&channel).unwrap();
    wrote(bob);
    bob.hand_over_private_channel(&channel, &carol.my_id()).unwrap();
    wrote(bob);
    deliver(bob, starts[0], carol);
    deliver(dave, starts[2], carol);
    times.push((erin.me(), time(seen_by(carol, &erin), 3)));
    carol.add_to_private_channel(&channel, &erin.my_id()).unwrap();
    wrote(carol);
    carol.rotate_private_channel_key(&channel).unwrap();
    wrote(carol);
    carol.send_message(&channel, "carol after", None).unwrap();
    deliver(carol, starts[1], dave);
    dave.send_message(&channel, "dave after", None).unwrap();
    let logs = [bob, carol, dave]
        .iter()
        .zip(starts)
        .map(|(author, start)| author.state().store.envelopes_after(&author.me(), start).unwrap())
        .collect();
    ChannelLogs {
        channel,
        logs,
        owner_ops,
        times,
    }
}

/// Checks a chain's facts against what `three_authors_logs` should leave:
/// Bob owns positions 1 to 5 and Carol from 6; generations 1 to 4 were
/// announced at positions 1, 3, 4 and 7; and each member's time.
fn assert_three_authors_facts(
    facts: &impl crate::private::owner_log::OwnerFacts,
    expected: &ChannelLogs,
    bob: &Workspace,
    carol: &Workspace,
    admin: &Workspace,
) {
    assert_eq!(facts.next_position().unwrap(), 8);
    for (index, origin) in expected.owner_ops.iter().enumerate() {
        let position = u64::try_from(index).unwrap() + 1;
        assert_eq!(
            facts.position_origin(position).unwrap(),
            Some(*origin),
            "position {position}"
        );
    }
    for position in 1..=8 {
        let owner = if position <= 5 { bob.me() } else { carol.me() };
        assert_eq!(
            facts.owner_at(position).unwrap(),
            Some(owner),
            "position {position}"
        );
    }
    assert_eq!(facts.latest_generation().unwrap(), 4);
    for (generation, position) in [(1, 1), (2, 3), (3, 4), (4, 7)] {
        assert_eq!(
            facts.generation_position(generation).unwrap(),
            Some(position),
            "generation {generation}"
        );
    }
    for (member, time) in &expected.times {
        assert_eq!(facts.owner_membership(member).unwrap(), Some(*time));
    }
    assert_eq!(facts.owner_membership(&admin.me()).unwrap(), None);
}

/// What a member's device made of a channel.
fn channel_seen_by(
    member: &Workspace,
    channel: &str,
) -> (Option<String>, Vec<String>, u64, bool, Vec<String>) {
    let (generation, holds_newest) = {
        let state = member.state();
        (
            state.store.latest_generation(channel).unwrap(),
            state.store.holds_newest_key(channel).unwrap(),
        )
    };
    let mut seen_texts = texts(member, channel);
    seen_texts.sort();
    (
        owner(member, channel),
        members_of(member, channel),
        generation,
        holds_newest,
        seen_texts,
    )
}

/// Interleaves the logs one op at a time, in the order the logs are given.
fn interleaved(logs: &[&Vec<Envelope>]) -> Vec<Envelope> {
    let longest = logs.iter().map(|log| log.len()).max().unwrap_or(0);
    (0..longest)
        .flat_map(|index| logs.iter().filter_map(move |log| log.get(index).cloned()))
        .collect()
}

/// The owner log gives every member the same channel whatever order the
/// authors' ops arrive in (the new owner's before the hand-over that made
/// her owner, messages before their keys), and when each arrives twice.
#[tokio::test(flavor = "multi_thread")]
async fn owner_ops_in_any_order_and_twice_give_the_same_channel() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let gus = join(&admin, &root.path().join("gus"), &bucket, "Gus", false).await;
    let hal = join(&admin, &root.path().join("hal"), &bucket, "Hal", false).await;
    let ChannelLogs { channel, logs, .. } = three_authors_logs(
        root.path(),
        &bucket,
        &admin,
        &bob,
        &carol,
        &dave,
        &[&admin, &gus, &hal],
    )
    .await;
    let [bobs, carols, daves] = [&logs[0], &logs[1], &logs[2]];
    let mut twice = interleaved(&[carols, daves, bobs]);
    twice.extend(interleaved(&[daves, bobs, carols]));

    for envelope in bobs.iter().chain(carols).chain(daves).cloned() {
        admin.receive(envelope).unwrap();
    }
    for envelope in daves.iter().chain(carols).chain(bobs).cloned() {
        gus.receive(envelope).unwrap();
    }
    for envelope in twice {
        hal.receive(envelope).unwrap();
    }

    let seen = channel_seen_by(&admin, &channel);
    assert_eq!(seen.0, Some(carol.my_id()), "handed over");
    assert_eq!(seen.4, ["bob before", "carol after", "dave after", "dave before"]);
    assert_eq!(channel_seen_by(&gus, &channel), seen);
    assert_eq!(channel_seen_by(&hal, &channel), seen);
}

/// The owner log's machine, run over the channel's owner ops, reaches the
/// same facts the tables hold.
#[tokio::test(flavor = "multi_thread")]
async fn the_owner_log_machine_reaches_the_tables_facts() {
    use crate::private::owner_log::{
        OwnerLog, People, Writing, judge_creation, judge_owner_change, owner_effects,
    };
    /// Everyone here has one device and has belonged to the workspace.
    struct OneDeviceEach;
    impl People for OneDeviceEach {
        fn is_nameable(&self, _: &iroh::PublicKey) -> anyhow::Result<bool> {
            Ok(true)
        }
        fn designated_device(&self, person: &iroh::PublicKey) -> anyhow::Result<iroh::PublicKey> {
            Ok(*person)
        }
    }
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let gus = join(&admin, &root.path().join("gus"), &bucket, "Gus", false).await;
    let expected = three_authors_logs(root.path(), &bucket, &admin, &bob, &carol, &dave, &[&gus]).await;
    let channel = expected.channel.clone();
    for envelope in expected.logs.iter().flatten().cloned() {
        gus.receive(envelope).unwrap();
    }
    let state = gus.state();
    let store = &state.store;
    let opened = store.opened_owner_ops(&channel, gus.apply_context()).unwrap();

    let mut log = OwnerLog::default();
    for (verified, body) in &opened {
        let writing = Writing {
            author: &verified.author,
            person: &verified.author,
            generation: body.generation,
        };
        let verdict = match &body.op {
            PrivateOp::Create {
                commitment: announced,
                ..
            } => judge_creation(&log, &channel, writing, &body.op, announced).unwrap(),
            PrivateOp::Owner { position, change } => {
                judge_owner_change(&log, writing, *position, change).unwrap()
            }
            other => panic!("not an owner op: {other:?}"),
        };
        assert!(
            matches!(verdict, crate::private::owner_log::Verdict::Apply),
            "the op at seq {} counts on the machine too",
            verified.seq
        );
        let effects = owner_effects(
            &log,
            verified.author,
            verified.author,
            verified.seq,
            &body.op,
            &OneDeviceEach,
        )
        .unwrap();
        log.apply(&verified.author, verified.seq, &effects);
    }

    assert_three_authors_facts(&log, &expected, &bob, &carol, &admin);
    assert_three_authors_facts(&store.owner_facts(&channel), &expected, &bob, &carol, &admin);
    let mut members = log.members();
    let mut in_tables = store.members_in_owner_order(&channel).unwrap();
    members.sort_by_key(|member| *member.as_bytes());
    in_tables.sort_by_key(|member| *member.as_bytes());
    assert_eq!(members, in_tables);
}

/// A key that only shares a generation number with the announced one is
/// never taken for it: a device holding it, and not the announced key,
/// knows it lacks the newest key.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_sharing_a_generation_with_the_announced_one_is_not_taken_for_it() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let current = newest_key(&dave, &channel);
    dave.receive(Forger::new(&carol).seal(forged_grant(&carol, &dave, &channel, 2, new_channel_key())))
        .unwrap();

    // Bob starts generation 2 with another key, which Dave isn't given.
    let real = new_channel_key();
    dave.receive(Forger::new(&bob).seal_private(&current, rotation_op(2, 2, commitment(&real))))
        .unwrap();

    let store = &dave.state().store;
    assert_eq!(store.latest_generation(&channel).unwrap(), 2);
    assert!(!store.holds_newest_key(&channel).unwrap());
    assert!(!store.holds_keys_announced_before(&channel, 3).unwrap());
    assert!(store.holds_key(&channel, 1, &commitment(&current.key)).unwrap());
}

/// A rebuild gets back every key of a channel with many: grants come back
/// before any owner op has announced their keys.
#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_gets_back_every_key_of_a_channel_with_many() {
    let (_root, _bucket, admin, bob, carol, _dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    for _ in 0..34 {
        bob.rotate_private_channel_key(&channel).unwrap();
    }
    bob.send_message(&channel, "under the newest key", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    assert_eq!(texts(&carol, &channel), ["under the newest key"]);

    {
        let state = carol.state();
        state
            .store
            .atomically(|store| store.rebuild_views(carol.apply_context()))
            .unwrap();
    }

    assert!(carol.state().store.holds_newest_key(&channel).unwrap());
    assert_eq!(texts(&carol, &channel), ["under the newest key"]);
}

/// A key is gone after a rebuild once the grant that brought it is out of
/// the log, like the ops of a removed member past their cut.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_from_a_grant_taken_out_of_the_log_goes() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let cut = carol.state().store.last_seq(&dave.me()).unwrap();
    let hybrid_count = carol.state().store.highest_hybrid_number(&dave.me()).unwrap();
    carol
        .receive(Forger::new(&dave).seal(forged_grant(&dave, &carol, &channel, 2, new_channel_key())))
        .unwrap();
    assert_eq!(carol.state().store.channel_keys(Some(&channel)).unwrap().len(), 2);

    let epoch = epoch_of(&carol);
    carol
        .state()
        .store
        .atomically(|store| {
            assert!(
                store.freeze_log(&BoundFreeze {
                    member: dave.me(),
                    last_seq: cut,
                    hybrid_count,
                    epoch,
                })?,
                "the forged grant is taken out"
            );
            store.rebuild_views(carol.apply_context())
        })
        .unwrap();

    let kept = carol.state().store.channel_keys(Some(&channel)).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].key, newest_key(&bob, &channel).key);
}

/// A newcomer gets every older key in the grant that adds them, before
/// they can read the owner ops that announced those keys.
#[tokio::test(flavor = "multi_thread")]
async fn a_newcomer_reads_the_history_of_a_channel_with_many_keys() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.send_message(&channel, "under the first key", None).unwrap();
    for _ in 0..34 {
        bob.rotate_private_channel_key(&channel).unwrap();
    }
    bob.send_message(&channel, "under the newest key", None).unwrap();
    bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();

    sync_all(&[&admin, &bob, &carol, &dave]).await;

    assert!(dave.state().store.holds_newest_key(&channel).unwrap());
    assert_eq!(
        texts(&dave, &channel),
        ["under the first key", "under the newest key"]
    );
}

/// The announced key's bytes held under another generation number open
/// nothing (the number is part of the label), so they aren't taken for the
/// announced key either.
#[tokio::test(flavor = "multi_thread")]
async fn the_announced_keys_bytes_under_another_generation_are_not_taken_for_it() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let current = newest_key(&dave, &channel);

    // Bob starts generation 2, which Dave isn't given; Carol hands Dave its
    // bytes as generation 9.
    let real = new_channel_key();
    dave.receive(Forger::new(&bob).seal_private(&current, rotation_op(2, 2, commitment(&real))))
        .unwrap();
    dave.receive(Forger::new(&carol).seal(forged_grant(&carol, &dave, &channel, 9, real)))
        .unwrap();

    let store = &dave.state().store;
    assert_eq!(store.latest_generation(&channel).unwrap(), 2);
    assert!(!store.holds_key(&channel, 2, &commitment(&real)).unwrap());
    assert!(!store.holds_newest_key(&channel).unwrap());
    assert!(!store.holds_keys_announced_before(&channel, 3).unwrap());
}

/// Content counts only under a key held as the generation it was announced
/// as: neither a junk key granted as an announced number nor the real
/// bytes under another number make anything count, and the member's own
/// sends still use the real key.
#[tokio::test(flavor = "multi_thread")]
async fn content_counts_only_under_a_key_held_as_its_announced_generation() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let real = newest_key(&dave, &channel);
    let junk = StoredKey {
        channel: channel.clone(),
        generation: 1,
        key: new_channel_key(),
    };
    let renumbered = StoredKey {
        channel: channel.clone(),
        generation: 9,
        key: real.key,
    };

    let mut forger = Forger::new(&carol);
    for (key, text) in [(&junk, "UNDER-JUNK"), (&renumbered, "UNDER-NINE")] {
        dave.receive(forger.seal(forged_grant(&carol, &dave, &channel, key.generation, key.key)))
            .unwrap();
        dave.receive(forger.seal_private(key, PrivateOp::Content(message(&carol, &channel, text))))
            .unwrap();
    }
    assert!(texts(&dave, &channel).is_empty());

    dave.send_message(&channel, "sealed with the real key", None)
        .unwrap();
    sync_all(&[&carol, &dave]).await;
    assert_eq!(texts(&dave, &channel), ["sealed with the real key"]);
    assert_eq!(texts(&carol, &channel), ["sealed with the real key"]);
}

/// An owner op or leave listing more devices than any person may have, or
/// one device twice, counts for nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_list_past_its_bound_voids_its_op() {
    use crate::private::ops::{DeviceCut, MAX_LISTED_DEVICES, OwnerChange};
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    let key = newest_key(&carol, &channel);
    let cut = |seq| DeviceCut {
        device: iroh::SecretKey::generate().public(),
        seq,
    };
    let too_many: Vec<DeviceCut> = (0..=MAX_LISTED_DEVICES as u64).map(cut).collect();
    let twice = {
        let once = cut(1);
        vec![once, once]
    };

    let mut owner = Forger::new(&bob);
    for siblings in [too_many.clone(), twice] {
        carol
            .receive(owner.seal_private(
                &key,
                PrivateOp::Owner {
                    position: 2,
                    change: OwnerChange::Add {
                        invitee: super::owner_log::invitee(&dave, &carol),
                        from_generation: 1,
                        siblings,
                    },
                },
            ))
            .unwrap();
    }
    let mut member = Forger::new(&carol);
    bob.receive(member.seal_private(&key, PrivateOp::Leave { siblings: too_many }))
        .unwrap();

    assert!(!members_of(&carol, &channel).contains(&dave.my_id()));
    assert!(members_of(&bob, &channel).contains(&carol.my_id()));
}

/// Someone named in an owner's add must be a person who has belonged to
/// the workspace: an add naming a linked device's key, or a key that never
/// belonged, takes its place on the chain and adds nobody.
#[tokio::test(flavor = "multi_thread")]
async fn an_add_naming_a_linked_device_or_a_stranger_adds_nobody() {
    use crate::private::ops::{OwnerChange, PrivateOp};
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("carols-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &dave, &phone]).await;
    let channel = bob.create_private_channel("plans", &[dave.my_id()]).unwrap();
    sync_all(&[&bob, &dave]).await;
    let key = newest_key(&dave, &channel);
    let stranger = iroh::SecretKey::generate().public();

    let mut owner = Forger::new(&bob);
    for (position, named) in [(2, phone.me()), (3, stranger)] {
        let add = owner.seal_private(
            &key,
            PrivateOp::Owner {
                position,
                change: OwnerChange::Add {
                    invitee: Invitee {
                        member: named,
                        after_seq: 0,
                    },
                    from_generation: 1,
                    siblings: Vec::new(),
                },
            },
        );
        let add_op = (bob.me(), add.seq);
        dave.receive(add).unwrap();
        assert_eq!(
            super::owner_log::op_at(&dave, &channel, position),
            add_op,
            "it takes its place"
        );
        assert!(!members_of(&dave, &channel).contains(&crate::views::member_id(&named)));
    }
    dave.state().store.owe_view_rebuild().unwrap();
    dave.finish_view_work().unwrap();
    for named in [phone.me(), stranger] {
        assert!(
            !members_of(&dave, &channel).contains(&crate::views::member_id(&named)),
            "and after a rebuild"
        );
    }
    assert_eq!(dave.state().store.next_position(&channel).unwrap(), 4);
}

/// A DM's grant must name people who belonged to the workspace as of its
/// epoch: one naming a device's key from before it was linked, or a key
/// that never belonged, is ignored.
#[tokio::test(flavor = "multi_thread")]
async fn a_backdated_dm_grant_naming_a_not_yet_linked_device_is_ignored() {
    let (root, bucket, admin, bob, carol, _dave) = four_members().await;
    let before_the_link = carol.state().store.newest_epoch().unwrap();
    let phone = link_device(&admin, &carol, &root.path().join("carols-phone"), &bucket).await;
    sync_all(&[&admin, &bob, &carol, &phone]).await;
    let stranger = iroh::SecretKey::generate().public();
    let dm_grant = |named: iroh::PublicKey| {
        let mut members = vec![bob.me(), carol.me(), named];
        members.sort_unstable_by_key(|member| *member.as_bytes());
        let channel = dm_id(&bob.inner.config.workspace_id, &members);
        let granting = Granting {
            workspace_id: &bob.inner.config.workspace_id,
            granter: &bob.me(),
        };
        let public = bob.state().store.sealing_key_of(&carol.me()).unwrap().unwrap();
        let body = GrantBody {
            channel: channel.clone(),
            keys: vec![(0, new_channel_key())],
            dm_members: members,
        };
        let grant = seal_grant(granting, &[public], &postcard::to_stdvec(&body).unwrap()).unwrap();
        (channel, Op::KeyGrant { grant })
    };

    let now = carol.state().store.newest_epoch().unwrap();
    let mut granter = Forger::new(&bob).in_epoch(before_the_link);
    let (backdated, grant) = dm_grant(phone.me());
    carol.receive(granter.seal(grant)).unwrap();
    let mut granter = granter.in_epoch(now);
    let (strangers, grant) = dm_grant(stranger);
    carol.receive(granter.seal(grant)).unwrap();
    let (honest, grant) = dm_grant(admin.me());
    carol.receive(granter.seal(grant)).unwrap();

    let holds = |channel: &str| {
        !carol
            .state()
            .store
            .channel_keys(Some(channel))
            .unwrap()
            .is_empty()
    };
    assert!(!holds(&backdated), "a device can't be named from before its link");
    assert!(!holds(&strangers), "a key that never belonged can't be named");
    assert!(holds(&honest), "people can");
}

/// An edit or delete of a private message counts only from a device of the
/// person who wrote it: another member's, sealed with the channel's key, is
/// ignored.
#[tokio::test(flavor = "multi_thread")]
async fn another_member_cannot_edit_or_delete_a_persons_message() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let channel = bob.create_private_channel("plans", &[admin.my_id()]).unwrap();
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &phone]).await;
    }
    phone.finish_view_work().unwrap();
    let from_phone = phone.send_message(&channel, "from the phone", None).unwrap();
    sync_all(&[&admin, &bob, &phone]).await;

    let key = newest_key(&admin, &channel);
    let mut forger = Forger::new(&admin);
    for op in [
        Op::MessageEdit {
            id: from_phone.clone(),
            text: "not hers to edit".to_owned(),
        },
        Op::Delete { id: from_phone },
    ] {
        let forged = forger.seal_private(&key, PrivateOp::Content(op));
        bob.receive(forged.clone()).unwrap();
        phone.receive(forged).unwrap();
    }
    bob.finish_view_work().unwrap();
    phone.finish_view_work().unwrap();
    for member in [&bob, &phone] {
        assert_eq!(texts(member, &channel), ["from the phone"]);
    }
}

/// A leave from a linked device must list its person's first device while
/// that device is current; one that leaves it out ends nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_leave_from_a_linked_device_leaving_out_its_first_device_counts_for_nothing() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let channel = admin.create_private_channel("plans", &[bob.my_id()]).unwrap();
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &phone]).await;
    }
    phone.finish_view_work().unwrap();

    let key = newest_key(&phone, &channel);
    admin
        .receive(Forger::new(&phone).seal_private(&key, PrivateOp::Leave { siblings: Vec::new() }))
        .unwrap();
    admin.finish_view_work().unwrap();
    assert!(members_of(&admin, &channel).contains(&bob.my_id()));
}

/// A device its person asked to remove (lost, perhaps stolen) can grant a
/// DM key to its own person only; the person's other devices don't write
/// with it, so the DM's other members can read what they write.
#[tokio::test(flavor = "multi_thread")]
async fn a_dm_key_from_a_device_asked_to_remove_is_not_reused_by_its_siblings() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    for _ in 0..2 {
        sync_all(&[&admin, &bob, &phone]).await;
    }
    phone.finish_view_work().unwrap();
    bob.remove_my_device(&phone.my_device_id()).await.unwrap();
    let for_bob_only = forged_dm_grant(&phone, &bob, &[&admin, &bob], new_channel_key());
    let envelope = Forger::new(&phone).seal(for_bob_only);
    bob.receive(envelope.clone()).unwrap();
    take_in(&phone, &envelope);

    let dm = bob.open_dm(&[admin.my_id()]).unwrap();
    bob.send_message(&dm, "from the laptop", None).unwrap();
    for _ in 0..2 {
        sync_all(&[&admin, &bob]).await;
    }
    admin.finish_view_work().unwrap();
    assert_eq!(texts(&admin, &dm), ["from the laptop"]);
}

async fn settle(members: &[&Workspace]) {
    for _ in 0..2 {
        sync_all(members).await;
    }
    for member in members {
        member.finish_view_work().unwrap();
    }
}

/// A rotation by `forger` at `position` of `channel`, in the form listing
/// devices, under a new key of its own.
pub(super) fn forged_rotation(forger: &mut Forger, key: &StoredKey, position: u64) -> Envelope {
    forger.seal_private(
        key,
        PrivateOp::Owner {
            position,
            change: crate::private::ops::OwnerChange::Rotate {
                generation: key.generation + 1,
                commitment: commitment(&new_channel_key()),
            },
        },
    )
}

fn owner_op(position: u64, change: crate::private::ops::OwnerChange) -> PrivateOp {
    PrivateOp::Owner { position, change }
}

/// A second key that `granter` labels with the newest generation of
/// `channel`, granted to `recipients`, and an owner op for `position`
/// sealed with it.
fn junk_key_and_owner_op(
    granter: &Workspace,
    recipients: &[&Workspace],
    channel: &str,
    position: u64,
) -> Vec<Envelope> {
    let announced = newest_key(granter, channel);
    let junk = StoredKey {
        channel: channel.to_owned(),
        generation: announced.generation,
        key: new_channel_key(),
    };
    let mut forger = Forger::new(granter);
    let mut forged: Vec<Envelope> = recipients
        .iter()
        .map(|recipient| {
            forger.seal(forged_grant(
                granter,
                recipient,
                channel,
                junk.generation,
                junk.key,
            ))
        })
        .collect();
    forged.push(forged_rotation(&mut forger, &junk, position));
    forged
}

fn rebuild_views(member: &Workspace) {
    member.state().store.owe_view_rebuild().unwrap();
    member.finish_view_work().unwrap();
}

/// An owner removed from the workspace who left an owner op under a junk
/// key doesn't hold up the successor's claim, on members holding the junk
/// key or not.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_op_under_a_junk_key_holds_up_no_claim() {
    for is_junk_for_the_successor in [true, false] {
        let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
        let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
        bob.add_to_private_channel(&channel, &dave.my_id()).unwrap();
        settle(&[&admin, &bob, &carol, &dave]).await;
        bob.rotate_private_channel_key(&channel).unwrap();
        settle(&[&admin, &bob, &carol, &dave]).await;
        let position = carol.state().store.next_position(&channel).unwrap();
        let holder = match is_junk_for_the_successor {
            true => &carol,
            false => &dave,
        };
        let forged = junk_key_and_owner_op(&bob, &[holder], &channel, position);
        for member in [&admin, &carol, &dave] {
            for envelope in &forged {
                member.receive(envelope.clone()).unwrap();
            }
        }

        admin.remove_member(&bob.my_id()).await.unwrap();
        settle(&[&admin, &carol, &dave]).await;

        for moment in ["settled", "after a rebuild"] {
            for member in [&carol, &dave] {
                let case = format!("junk for the successor: {is_junk_for_the_successor}, {moment}");
                assert_eq!(owner(member, &channel), Some(carol.my_id()), "{case}");
                rebuild_views(member);
            }
        }
    }
}

/// A key the owner hands out that the channel never announced is never
/// tried on sealed ops: what is sealed under it never counts, also once
/// the channel moves to a real key with that number, and after a rebuild.
#[tokio::test(flavor = "multi_thread")]
async fn junk_unannounced_keys_are_never_tried_on_sealed_ops() {
    let (_root, _bucket, admin, bob, carol, dave) = four_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    settle(&[&admin, &bob, &carol, &dave]).await;
    let current = newest_key(&bob, &channel);
    let junk = StoredKey {
        channel: channel.clone(),
        generation: current.generation + 1,
        key: new_channel_key(),
    };
    let real = new_channel_key();
    let position = carol.state().store.next_position(&channel).unwrap();

    let mut forger = Forger::new(&bob);
    let forged = [
        forger.seal(forged_grant(&bob, &carol, &channel, junk.generation, junk.key)),
        forger.seal_private(&junk, PrivateOp::Content(message(&bob, &channel, "under junk"))),
    ];
    let under_junk = forged[1].seq;
    let assert_untried = |moment: &str| {
        let unmatched = carol.state().store.unmatched_sealed().unwrap();
        let is_unmatched = unmatched
            .iter()
            .any(|op| op.author == bob.me() && op.seq == under_junk);
        assert!(is_unmatched, "no key was matched to it, {moment}");
        let shown = texts(&carol, &channel);
        assert!(!shown.contains(&"under junk".to_owned()), "{moment}");
    };
    for envelope in forged {
        carol.receive(envelope).unwrap();
    }
    carol.finish_view_work().unwrap();
    assert_untried("before a rotation");
    let rotation = [
        forger.seal(forged_grant(&bob, &carol, &channel, junk.generation, real)),
        forger.seal_private(
            &current,
            owner_op(
                position,
                crate::private::ops::OwnerChange::Rotate {
                    generation: junk.generation,
                    commitment: commitment(&real),
                },
            ),
        ),
    ];
    for envelope in rotation {
        carol.receive(envelope).unwrap();
    }
    carol.finish_view_work().unwrap();
    let next = carol.state().store.next_position(&channel).unwrap();
    assert_eq!(next, position + 1, "the rotation to the real key counts");

    for moment in ["after the rotation", "after a rebuild"] {
        assert_untried(moment);
        rebuild_views(&carol);
    }
}

/// A removed device still holds its channels' keys, but can't read a
/// message sent after its removal even before the owner starts a new key:
/// the removal's commit moves the workspace to an epoch it has no key for.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_device_cannot_read_a_message_sent_before_the_next_rotation() {
    let (root, bucket, admin, bob, carol, dave) = four_members().await;
    let phone = link_device(&admin, &carol, &root.path().join("phone"), &bucket).await;
    settle(&[&admin, &bob, &carol, &dave, &phone]).await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), dave.my_id()])
        .unwrap();
    settle(&[&admin, &bob, &carol, &dave, &phone]).await;
    let held = newest_key(&phone, &channel);

    admin.remove_devices(&[phone.my_device_id()]).await.unwrap();
    settle(&[&admin, &dave]).await;
    assert!(newest_key(&dave, &channel) == held, "no new key yet");
    let before = dave.state().store.last_seq(&dave.me()).unwrap();
    dave.send_message(&channel, "after the removal", None).unwrap();
    let sent = dave.state().store.envelopes_after(&dave.me(), before).unwrap();
    for envelope in sent {
        let _ = phone.receive(envelope);
    }
    phone.finish_view_work().unwrap();

    assert!(!texts(&phone, &channel).contains(&"after the removal".to_owned()));
}
