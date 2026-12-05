//! Private channels and DMs: sealing keys, grants, sealed content.

use super::support::*;
use crate::{
    Networking, Workspace,
    ops::Op,
    private::{ids::new_private_message_id, ops::PrivateOp},
};

fn newest_sealing_key(member: &Workspace) -> Vec<u8> {
    member.state().store.sealing_secrets().unwrap()[0].public.clone()
}

fn announced_sealing_key(viewer: &Workspace, member: &Workspace) -> Option<Vec<u8>> {
    viewer.state().store.sealing_key_of(&member.me()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn every_member_announces_a_sealing_key_once() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    for viewer in [&admin, &bob] {
        for member in [&admin, &bob] {
            assert_eq!(
                announced_sealing_key(viewer, member),
                Some(newest_sealing_key(member))
            );
        }
    }

    let next_seq = bob.state().store.next_seq(&bob.me()).unwrap();
    drop(bob);
    let bob = Workspace::open_with(
        &data_dir(&root.path().join("bob")),
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();
    assert_eq!(
        bob.state().store.next_seq(&bob.me()).unwrap(),
        next_seq,
        "a restart announces nothing new"
    );
    assert_eq!(bob.state().store.sealing_secrets().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restored_admin_keeps_its_sealing_key() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let kit = admin.recovery_kit().await.unwrap();
    let sealing_key = newest_sealing_key(&admin);
    drop(admin);

    let restored = Workspace::restore_with(
        &data_dir(&root.path().join("ada-new-laptop")),
        &kit,
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();
    assert_eq!(newest_sealing_key(&restored), sealing_key);
}

/// A restored admin gets back every key of a channel with many, and what
/// was written under the newest.
#[tokio::test(flavor = "multi_thread")]
async fn a_restored_admin_gets_back_every_key_of_a_channel_with_many() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let channel = bob.create_private_channel("plans", &[admin.my_id()]).unwrap();
    for _ in 0..34 {
        bob.rotate_private_channel_key(&channel).unwrap();
    }
    bob.send_message(&channel, "under the newest key", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    let kit = admin.recovery_kit().await.unwrap();
    drop(admin);

    let restored = Workspace::restore_with(
        &data_dir(&root.path().join("ada-new-laptop")),
        &kit,
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();
    sync_all(&[&restored, &bob]).await;

    assert!(restored.state().store.holds_newest_key(&channel).unwrap());
    assert_eq!(texts(&restored, &channel), ["under the newest key"]);
}

fn texts(member: &Workspace, channel: &str) -> Vec<String> {
    member
        .messages(channel, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect()
}

fn lists(member: &Workspace, channel: &str) -> bool {
    member
        .channels()
        .unwrap()
        .iter()
        .any(|listed| listed.id == channel)
}

/// Admin, Bob and Carol, all synced.
async fn three_members() -> (
    tempfile::TempDir,
    crate::transport::bucket::Bucket,
    Workspace,
    Workspace,
    Workspace,
) {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    (root, bucket, admin, bob, carol)
}

#[tokio::test(flavor = "multi_thread")]
async fn only_members_of_a_private_channel_can_read_it() {
    let (_root, _bucket, admin, bob, carol) = three_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.send_message(&channel, "PRIVATE-PLAN", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    for member in [&bob, &carol] {
        assert!(lists(member, &channel));
        assert_eq!(texts(member, &channel), ["PRIVATE-PLAN"]);
    }
    assert!(!lists(&admin, &channel), "the admin isn't in it");
    assert!(texts(&admin, &channel).is_empty());
    assert!(admin.search("PRIVATE-PLAN", 10).unwrap().is_empty());
    assert_eq!(carol.search("PRIVATE-PLAN", 10).unwrap().len(), 1);

    // Everyone still follows everyone's log past the private ops.
    bob.send_message(&channel_id(&admin, "general"), "public after private", None)
        .unwrap();
    sync_all(&[&admin, &bob]).await;
    assert!(texts(&admin, &channel_id(&admin, "general")).contains(&"public after private".to_string()));
}

#[tokio::test(flavor = "multi_thread")]
async fn someone_added_later_reads_the_history() {
    let (_root, _bucket, admin, bob, carol) = three_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.send_message(&channel, "before Ada joined", None).unwrap();
    bob.add_to_private_channel(&channel, &admin.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    assert_eq!(texts(&admin, &channel), ["before Ada joined"]);
    admin.send_message(&channel, "hello from Ada", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    assert_eq!(texts(&carol, &channel), ["before Ada joined", "hello from Ada"]);
}

/// A grant seals its keys once and wraps the key that opens them once per
/// person, however many of the channel's keys it hands over.
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_wraps_once_per_person_however_many_keys_it_carries() {
    let (_root, _bucket, admin, bob, carol) = three_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    for text in ["first key", "second key", "third key"] {
        bob.send_message(&channel, text, None).unwrap();
        bob.rotate_private_channel_key(&channel).unwrap();
    }
    let before = bob.state().store.last_seq(&bob.me()).unwrap();
    bob.add_to_private_channel(&channel, &admin.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    let wraps: Vec<usize> = {
        let state = bob.state();
        let last = state.store.last_seq(&bob.me()).unwrap();
        (before + 1..=last)
            .filter_map(
                |seq| match state.store.stored_op(&bob.me(), seq).unwrap().body.op {
                    Op::KeyGrant { grant } => Some(grant.wraps.len()),
                    _ => None,
                },
            )
            .collect()
    };
    assert_eq!(wraps, [1], "one grant, wrapped once for Ada");
    assert_eq!(texts(&admin, &channel), ["first key", "second key", "third key"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_member_cannot_read_or_write_what_comes_next() {
    let (_root, _bucket, admin, bob, carol) = three_members().await;
    let channel = bob
        .create_private_channel("plans", &[carol.my_id(), admin.my_id()])
        .unwrap();
    bob.send_message(&channel, "everyone saw this", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    bob.remove_from_private_channel(&channel, &carol.my_id()).unwrap();
    bob.send_message(&channel, "AFTER-CAROL-LEFT", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    assert_eq!(texts(&carol, &channel), ["everyone saw this"]);
    assert_eq!(texts(&admin, &channel), ["everyone saw this", "AFTER-CAROL-LEFT"]);
    assert!(carol.send_message(&channel, "still here?", None).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_can_hand_a_channel_over() {
    let (_root, _bucket, admin, bob, carol) = three_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    bob.hand_over_private_channel(&channel, &carol.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    assert!(bob.add_to_private_channel(&channel, &admin.my_id()).is_err());
    carol.add_to_private_channel(&channel, &admin.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    assert!(lists(&admin, &channel));
    bob.leave_private_channel(&channel).unwrap();
    assert!(bob.send_message(&channel, "gone", None).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dm_is_shared_by_exactly_its_members() {
    let (_root, _bucket, admin, bob, carol) = three_members().await;
    let dm = bob.open_dm(&[carol.my_id()]).unwrap();
    assert_eq!(
        bob.open_dm(&[carol.my_id()]).unwrap(),
        dm,
        "opening it again finds it"
    );
    bob.send_message(&dm, "PSST", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    assert_eq!(carol.open_dm(&[bob.my_id()]).unwrap(), dm);
    assert_eq!(texts(&carol, &dm), ["PSST"]);
    carol.send_message(&dm, "hi back", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    assert_eq!(texts(&bob, &dm), ["PSST", "hi back"]);
    assert!(texts(&admin, &dm).is_empty());
    assert!(!lists(&admin, &dm));
}

#[tokio::test(flavor = "multi_thread")]
async fn each_member_writes_a_dm_with_a_key_of_their_own() {
    let (_root, _bucket, admin, bob, carol) = three_members().await;
    let dm = bob.open_dm(&[carol.my_id(), admin.my_id()]).unwrap();
    bob.send_message(&dm, "from bob", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    carol.send_message(&dm, "from carol", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    let key_of = |member: &Workspace| member.state().store.dm_key_granted_by(&dm, &member.me()).unwrap();
    let (bobs, carols) = (key_of(&bob).unwrap(), key_of(&carol).unwrap());
    assert_ne!(bobs.key, carols.key);
    for member in [&admin, &bob, &carol] {
        assert_eq!(texts(member, &dm), ["from bob", "from carol"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_dm_key_skips_members_removed_from_the_workspace() {
    let (_root, _bucket, admin, bob, carol) = three_members().await;
    let dm = bob.open_dm(&[carol.my_id(), admin.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    admin.remove_member(&bob.my_id()).await.unwrap();
    sync_all(&[&admin, &carol]).await;

    let before = carol.state().store.last_seq(&carol.me()).unwrap();
    carol.send_message(&dm, "after bob left", None).unwrap();
    let grant = carol.state().store.stored_op(&carol.me(), before + 1).unwrap();
    let Op::KeyGrant { grant } = grant.body.op else {
        panic!("Carol's first DM send grants her key first");
    };
    assert_eq!(
        grant.wraps.len(),
        2,
        "a wrap for Carol and the admin, none for Bob"
    );
    sync_all(&[&admin, &carol]).await;
    assert_eq!(texts(&admin, &dm), ["after bob left"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dm_message_sealed_with_someone_elses_key_still_counts() {
    // Any member's DM key counts, not only the writer's own.
    let (_root, _bucket, admin, bob, carol) = three_members().await;
    let dm = bob.open_dm(&[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let openers_key = bob
        .state()
        .store
        .dm_key_granted_by(&dm, &bob.me())
        .unwrap()
        .unwrap();

    let old_style = Forger::new(&carol).seal_private(
        &openers_key,
        PrivateOp::Content(Op::Message {
            id: new_private_message_id(&dm, &carol.me()),
            channel: dm.clone(),
            text: "sealed with the opener's key".into(),
            reply_to: None,
        }),
    );
    bob.receive(old_style).unwrap();
    assert_eq!(texts(&bob, &dm), ["sealed with the opener's key"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn replies_reactions_edits_and_deletes_work_inside() {
    let (_root, _bucket, admin, bob, carol) = three_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    let root = bob.send_message(&channel, "root", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let reply = carol.send_message(&channel, "reply", Some(root.clone())).unwrap();
    carol.react(&root, "👍", true).unwrap();
    carol.edit_message(&reply, "reply, edited").unwrap();
    sync_all(&[&admin, &bob, &carol]).await;

    let messages = bob.messages(&channel, None, 50).unwrap();
    assert_eq!(messages.len(), 1, "the reply is in the thread");
    assert_eq!(messages[0].reactions.len(), 1);
    assert_eq!(messages[0].reply_count, 1);
    // The owner may delete anyone's message there; others only their own.
    assert!(carol.delete_message(&root).is_err());
    bob.delete_message(&reply).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    assert_eq!(carol.messages(&channel, None, 50).unwrap()[0].reply_count, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn someone_who_left_misses_what_comes_next_until_added_back() {
    let (_root, _bucket, admin, bob, carol) = three_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    carol.leave_private_channel(&channel).unwrap();
    assert!(carol.send_message(&channel, "gone", None).is_err());
    sync_all(&[&admin, &bob, &carol]).await;
    let generation = bob.state().store.latest_generation(&channel).unwrap();
    assert_eq!(generation, 2, "the owner made a key Carol doesn't have");

    bob.send_message(&channel, "AFTER-CAROL-LEFT", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    assert!(texts(&carol, &channel).is_empty());

    bob.add_to_private_channel(&channel, &carol.my_id()).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    assert_eq!(
        texts(&carol, &channel),
        ["AFTER-CAROL-LEFT"],
        "back, with the history"
    );
    carol.send_message(&channel, "back again", None).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    assert_eq!(texts(&bob, &channel), ["AFTER-CAROL-LEFT", "back again"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_someone_from_the_workspace_takes_them_out_of_private_channels() {
    let (_root, _bucket, admin, bob, carol) = three_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    admin.remove_member(&carol.my_id()).await.unwrap();
    sync_all(&[&admin, &bob]).await;

    let store = &bob.state().store;
    assert_eq!(store.latest_generation(&channel).unwrap(), 2);
    assert_eq!(
        store
            .private_members(&channel, crate::storage::Ending::Left)
            .unwrap(),
        [bob.me()]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_channel_list_shows_kind_membership_and_who_may_delete() {
    use crate::views::ChannelKind;
    let (_root, _bucket, admin, bob, carol) = three_members().await;
    let channel = bob.create_private_channel("plans", &[carol.my_id()]).unwrap();
    let dm = bob.open_dm(&[carol.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let find = |member: &Workspace, id: &str| {
        member
            .channels()
            .unwrap()
            .into_iter()
            .find(|listed| listed.id == id)
            .unwrap()
    };

    let seen_by_bob = find(&bob, &channel);
    assert_eq!(seen_by_bob.kind, ChannelKind::Private);
    assert!(seen_by_bob.is_member && seen_by_bob.can_delete);
    assert!(!find(&carol, &channel).can_delete, "only the owner deletes it");
    let dm_for_carol = find(&carol, &dm);
    assert_eq!(dm_for_carol.kind, ChannelKind::Dm);
    assert_eq!(dm_for_carol.dm_members, [bob.my_id()]);

    let members = carol.private_members(&channel).unwrap();
    assert_eq!(members.members, [bob.my_id(), carol.my_id()]);
    assert_eq!(members.owner, Some(bob.my_id()));
    bob.remove_from_private_channel(&channel, &carol.my_id()).unwrap();
    sync_all(&[&bob, &carol]).await;
    assert!(!find(&carol, &channel).is_member);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_add_takes_its_grant_back_with_it() {
    let (_root, _bucket, admin, bob, carol) = three_members().await;
    let channel = admin.create_private_channel("plans", &[bob.my_id()]).unwrap();
    sync_all(&[&admin, &bob, &carol]).await;
    let before = admin.state().store.last_seq(&admin.me()).unwrap();
    // The grant is made first in the batch, then the sealed add is refused.
    admin
        .inner
        .refuse_next_sealed_write
        .store(true, std::sync::atomic::Ordering::SeqCst);

    let refused = format!(
        "{:#}",
        admin
            .add_to_private_channel(&channel, &carol.my_id())
            .unwrap_err()
    );

    assert!(refused.contains("refused on purpose"), "{refused}");
    assert_eq!(
        admin.state().store.last_seq(&admin.me()).unwrap(),
        before,
        "no grant was kept"
    );
    sync_all(&[&admin, &bob, &carol]).await;
    assert!(
        carol
            .state()
            .store
            .channel_keys(Some(&channel))
            .unwrap()
            .is_empty()
    );
}
