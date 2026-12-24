//! A member who missed a bucket key change while offline gets the new key
//! from another member once the old one is deleted (#259).

use std::{sync::Mutex, time::Duration};

use anyhow::{Context, Result};
use iroh::PublicKey;

use super::{
    key_rotation::{FIRST_KEY, Provider, admin_bob_carol, change_key},
    support::*,
};
use crate::{
    Workspace,
    sync::key_handoff::{
        KeyAnswer, KeyAsker, KeyRequest, KeyState, MAX_HANDOFF_COMMITS, MAX_PAGE_COMMIT_BYTES,
    },
    transport::key_handoff::NotAMember,
    views::PresenceState,
    workspace::Networking,
};

/// Members `asker` can reach, answering as their app would: refusing the
/// connection of anyone they don't count as a member.
pub struct Peers<'a> {
    asker: PublicKey,
    reachable: Vec<&'a Workspace>,
    max_commits: usize,
    /// Members who answer this, whatever they hold.
    lies: Vec<(PublicKey, KeyAnswer)>,
    /// Members who refuse the asker as not a member, whatever they hold.
    false_refusals: Vec<PublicKey>,
    asked: Mutex<Vec<PublicKey>>,
}

impl<'a> Peers<'a> {
    pub fn new(asker: &Workspace, reachable: &[&'a Workspace]) -> Self {
        Self {
            asker: asker.me(),
            reachable: reachable.to_vec(),
            max_commits: MAX_HANDOFF_COMMITS,
            lies: Vec::new(),
            false_refusals: Vec::new(),
            asked: Mutex::default(),
        }
    }

    pub fn refusing_falsely(mut self, member: &Workspace) -> Self {
        self.false_refusals.push(member.me());
        self
    }

    fn times_asked(&self, member: &Workspace) -> usize {
        let asked = self.asked.lock().unwrap();
        asked.iter().filter(|asked| **asked == member.me()).count()
    }
}

impl KeyAsker for Peers<'_> {
    async fn ask(&self, member: PublicKey, request: KeyRequest) -> Result<KeyAnswer> {
        self.asked.lock().unwrap().push(member);
        if let Some((_, lie)) = self.lies.iter().find(|(liar, _)| *liar == member) {
            return Ok(lie.clone());
        }
        if self.false_refusals.contains(&member) {
            return Err(NotAMember.into());
        }
        let peer = self
            .reachable
            .iter()
            .find(|peer| peer.me() == member)
            .context("not online")?;
        if !peer.current_members()?.contains(&self.asker) {
            return Err(NotAMember.into());
        }
        peer.key_answer_within(&self.asker, &request, self.max_commits, MAX_PAGE_COMMIT_BYTES)
    }
}

/// The one member `asker` can reach, answering as its app would, rationed,
/// with pages of at most `max_page_bytes`.
struct RationedPeer<'a> {
    asker: PublicKey,
    peer: &'a Workspace,
    max_page_bytes: usize,
    times_asked: Mutex<usize>,
}

impl KeyAsker for RationedPeer<'_> {
    async fn ask(&self, member: PublicKey, request: KeyRequest) -> Result<KeyAnswer> {
        anyhow::ensure!(member == self.peer.me(), "not online");
        *self.times_asked.lock().unwrap() += 1;
        self.peer
            .rationed_key_answer_within(&self.asker, &request, self.max_page_bytes)?
            .context("not answered")
    }
}

fn key_in_use(member: &Workspace) -> String {
    member.storage_settings().unwrap().access_key_id
}

fn request_of(member: &Workspace) -> KeyRequest {
    member.key_request().unwrap()
}

async fn assert_reads(member: &Workspace, text: &str) {
    member.sync().await;
    assert_eq!(member.status().error, None);
    let general = channel_id(member, "general");
    let texts: Vec<String> = member
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect();
    assert!(texts.contains(&text.to_owned()), "{texts:?}");
}

/// Dave, a fourth member on `provider`, in sync with the others.
async fn dave(root: &std::path::Path, admin: &Workspace, provider: &Provider) -> Workspace {
    let dave = join_connected(
        admin,
        &root.join("dave"),
        &provider.bucket(),
        provider.connector(),
        "Dave",
    )
    .await;
    dave.sync().await;
    dave
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_away_through_a_key_change_gets_the_new_key_from_another_member() {
    let provider = Provider::new();
    let (_root, admin, bob, carol) = admin_bob_carol(&provider).await;

    change_key(&admin, "second").await;
    sync_all(&[&admin, &bob]).await;
    provider.delete_key(FIRST_KEY);
    let general = channel_id(&admin, "general");
    admin.send_message(&general, "after the change", None).unwrap();
    admin.sync().await;
    carol.sync().await;
    assert!(carol.status().error.is_some(), "the old key is refused");

    let state = carol
        .recover_storage_key(&Peers::new(&carol, &[&bob]))
        .await
        .unwrap();

    assert_eq!(state, KeyState::Recovered);
    assert_eq!(key_in_use(&carol), "second");
    assert_reads(&carol, "after the change").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_away_through_a_removal_gets_the_new_epoch_and_key() {
    let provider = Provider::new();
    let (root, admin, bob, carol) = admin_bob_carol(&provider).await;
    let dave = dave(root.path(), &admin, &provider).await;

    admin.remove_member(&carol.my_id()).await.unwrap();
    change_key(&admin, "second").await;
    sync_all(&[&admin, &bob]).await;
    provider.delete_key(FIRST_KEY);
    let general = channel_id(&admin, "general");
    admin.send_message(&general, "without Carol", None).unwrap();
    admin.sync().await;

    let state = dave
        .recover_storage_key(&Peers::new(&dave, &[&bob]))
        .await
        .unwrap();

    assert_eq!(state, KeyState::Recovered);
    assert_eq!(
        dave.state().mls.epoch().unwrap(),
        admin.state().mls.epoch().unwrap()
    );
    assert_reads(&dave, "without Carol").await;
    assert!(!dave.current_members().unwrap().contains(&carol.me()));
}

/// Bob was away for the second change: what he hands over is newer than
/// Dave's key but refused too, so Dave asks someone else.
#[tokio::test(flavor = "multi_thread")]
async fn settings_that_are_newer_but_still_refused_send_the_asker_to_another_member() {
    let provider = Provider::new();
    let (root, admin, bob, carol) = admin_bob_carol(&provider).await;
    let dave = dave(root.path(), &admin, &provider).await;

    change_key(&admin, "second").await;
    sync_all(&[&admin, &bob, &carol]).await;
    change_key(&admin, "third").await;
    let general = channel_id(&admin, "general");
    admin.send_message(&general, "after the third key", None).unwrap();
    sync_all(&[&admin, &carol]).await;
    provider.delete_key(FIRST_KEY);
    provider.delete_key("second");

    let only_bob = Peers::new(&dave, &[&bob]);
    assert_eq!(
        dave.recover_storage_key(&only_bob).await.unwrap(),
        KeyState::Refused
    );
    assert_eq!(
        key_in_use(&dave),
        "second",
        "Bob's settings were newer, so they were taken"
    );

    // Carol comes online.
    dave.receive_heartbeat(&carol.heartbeat(PresenceState::Online).unwrap())
        .unwrap();
    let both = Peers::new(&dave, &[&bob, &carol]);
    assert_eq!(
        dave.recover_storage_key(&both).await.unwrap(),
        KeyState::Recovered
    );
    assert_eq!(key_in_use(&dave), "third");
    assert_eq!(both.times_asked(&bob), 0, "Bob already answered this round");
    assert_reads(&dave, "after the third key").await;
    assert!(
        matches!(
            dave.key_answer_for(&bob.me(), &request_of(&bob)).unwrap(),
            KeyAnswer::Settings { .. }
        ),
        "once the op itself arrived, Dave can pass the settings on"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn one_member_saying_too_far_behind_is_not_believed_over_another() {
    let provider = Provider::new();
    let (_root, admin, bob, carol) = admin_bob_carol(&provider).await;
    change_key(&admin, "second").await;
    provider.delete_key(FIRST_KEY);
    let peers = Peers {
        lies: vec![
            (bob.me(), KeyAnswer::TooFarBehind),
            (admin.me(), KeyAnswer::NothingNewer),
        ],
        ..Peers::new(&carol, &[])
    };

    assert_eq!(
        carol.recover_storage_key(&peers).await.unwrap(),
        KeyState::Refused
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn members_out_of_reach_are_tried_once_a_round_then_one_a_pass() {
    let provider = Provider::new();
    let (_root, admin, bob, carol) = admin_bob_carol(&provider).await;
    change_key(&admin, "second").await;
    provider.delete_key(FIRST_KEY);
    let nobody = Peers::new(&carol, &[]);

    assert_eq!(
        carol.recover_storage_key(&nobody).await.unwrap(),
        KeyState::Refused
    );
    assert_eq!((nobody.times_asked(&admin), nobody.times_asked(&bob)), (1, 1));
    carol.recover_storage_key(&nobody).await.unwrap();
    assert_eq!(nobody.asked.lock().unwrap().len(), 3, "one retry a pass");
}

#[tokio::test(flavor = "multi_thread")]
async fn more_commit_bytes_than_an_answer_carries_count_as_too_far_behind() {
    let provider = Provider::new();
    let (root, admin, bob, carol) = admin_bob_carol(&provider).await;
    let dave = dave(root.path(), &admin, &provider).await;
    let request = request_of(&dave);
    admin.remove_member(&carol.my_id()).await.unwrap();
    change_key(&admin, "second").await;
    sync_all(&[&admin, &bob]).await;

    assert_eq!(
        bob.key_answer_within(&dave.me(), &request, MAX_HANDOFF_COMMITS, 1)
            .unwrap(),
        KeyAnswer::TooFarBehind
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_removed_while_away_is_handed_nothing() {
    let provider = Provider::new();
    let (root, admin, bob, _carol) = admin_bob_carol(&provider).await;
    let dave = dave(root.path(), &admin, &provider).await;
    let asked_before_bob_heard = request_of(&dave);

    admin.remove_member(&dave.my_id()).await.unwrap();
    change_key(&admin, "second").await;
    provider.delete_key(FIRST_KEY);
    // Bob learns of the removal only now, after the request was made.
    bob.sync().await;

    assert!(bob.key_answer_for(&dave.me(), &asked_before_bob_heard).is_err());
    assert!(admin.key_answer_for(&dave.me(), &request_of(&dave)).is_err());
    let state = dave
        .recover_storage_key(&Peers::new(&dave, &[&admin, &bob]))
        .await
        .unwrap();
    assert_eq!(state, KeyState::LikelyRemoved);
    assert_eq!(key_in_use(&dave), FIRST_KEY);
}

/// Carol, removed while away, after the admin changed the key and deleted
/// the old one; Bob followed the removal.
async fn carol_removed_while_away(
    provider: &Provider,
) -> (tempfile::TempDir, Workspace, Workspace, Workspace) {
    let (root, admin, bob, carol) = admin_bob_carol(provider).await;
    admin.remove_member(&carol.my_id()).await.unwrap();
    change_key(&admin, "second").await;
    sync_all(&[&admin, &bob]).await;
    provider.delete_key(FIRST_KEY);
    (root, admin, bob, carol)
}

/// Refused by the bucket, and as not a member by the admin's device, whose
/// view of membership is never behind: most likely the device was removed
/// while away.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_refused_by_the_bucket_and_the_admin_is_likely_removed() {
    let provider = Provider::new();
    let (root, admin, bob, carol) = carol_removed_while_away(&provider).await;

    let state = carol
        .recover_storage_key(&Peers::new(&carol, &[&admin, &bob]))
        .await
        .unwrap();

    assert_eq!(state, KeyState::LikelyRemoved);
    let status = carol.status();
    assert!(status.likely_removed && !status.removed, "{status:?}");
    drop(carol);
    let carol = Workspace::open_with(
        &data_dir(&root.path().join("carol")),
        provider.connector(),
        Networking::Offline,
    )
    .await
    .unwrap();
    assert!(!carol.status().likely_removed, "it tries again once it opens");
}

/// The bucket and the admin's device refusing it isn't proof, so nothing is
/// deleted: the workspace is hidden, past restarts, until a pass works.
#[tokio::test(flavor = "multi_thread")]
async fn a_likely_removed_device_hides_its_workspace_until_a_pass_works() {
    let provider = Provider::new();
    let (root, admin, bob, carol) = carol_removed_while_away(&provider).await;
    assert!(!carol.status().locked);
    carol
        .recover_storage_key(&Peers::new(&carol, &[&admin, &bob]))
        .await
        .unwrap();
    assert!(carol.status().locked);
    assert!(!carol.is_to_be_erased().unwrap());
    drop(carol);
    let open = async || {
        Workspace::open_with(
            &data_dir(&root.path().join("carol")),
            provider.connector(),
            Networking::Offline,
        )
        .await
        .unwrap()
    };

    let carol = open().await;
    assert!(carol.status().locked, "hidden at the next start too");
    carol.sync().await;
    assert!(carol.status().locked, "the key is still refused");
    drop(carol);

    provider.allow_key(FIRST_KEY);
    let carol = open().await;
    carol.sync().await;
    assert!(carol.status().removed, "it reads its removal now");
    assert!(carol.is_to_be_erased().unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_hidden_by_mistake_sees_its_workspace_again_once_a_pass_works() {
    let provider = Provider::new();
    let (root, _admin, _bob, carol) = admin_bob_carol(&provider).await;
    carol.mark_likely_removed();
    drop(carol);

    let carol = Workspace::open_with(
        &data_dir(&root.path().join("carol")),
        provider.connector(),
        Networking::Offline,
    )
    .await
    .unwrap();
    assert!(carol.status().locked);
    carol.sync().await;

    assert!(!carol.status().locked, "{:?}", carol.status());
    assert!(!carol.status().removed);
}

/// A device that never followed its removal can't tell whether it went
/// alone or with its person, so it never says it went alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_likely_removed_device_never_says_it_was_removed_alone() {
    let provider = Provider::new();
    let (_root, admin, bob, carol) = carol_removed_while_away(&provider).await;

    carol
        .recover_storage_key(&Peers::new(&carol, &[&admin, &bob]))
        .await
        .unwrap();

    assert!(carol.status().likely_removed);
    assert!(!carol.is_only_this_device_removed().unwrap());
}

/// A device that may have been removed refuses new changes, saying why, and
/// stores nothing: it stopped syncing, so they would wait unseen, and never
/// go up if it was removed.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_likely_removed_refuses_new_changes_saying_why() {
    let provider = Provider::new();
    let (_root, admin, bob, carol) = carol_removed_while_away(&provider).await;
    let general = channel_id(&carol, "general");
    let state = carol
        .recover_storage_key(&Peers::new(&carol, &[&admin, &bob]))
        .await
        .unwrap();
    assert_eq!(state, KeyState::LikelyRemoved);
    let next_seq = carol.state().store.next_seq(&carol.me()).unwrap();

    let error = carol.send_message(&general, "still here?", None).unwrap_err();

    assert_eq!(
        error.to_string(),
        "This device may have been removed from the workspace, so it can't change anything here."
    );
    assert_eq!(carol.state().store.next_seq(&carol.me()).unwrap(), next_seq);
}

/// Being out of reach says nothing about membership: a device the admin
/// didn't refuse keeps asking.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_nobody_could_be_reached_from_isnt_likely_removed() {
    let provider = Provider::new();
    let (_root, _admin, _bob, carol) = carol_removed_while_away(&provider).await;
    let nobody = Peers::new(&carol, &[]);

    assert_eq!(
        carol.recover_storage_key(&nobody).await.unwrap(),
        KeyState::Refused
    );
    assert!(!carol.status().likely_removed);
}

/// A member who hasn't learned of a newly added device refuses it as not
/// a member; with the admin away, that says nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_behind_refusing_a_new_device_isnt_believed() {
    let provider = Provider::new();
    let (root, admin, bob, _carol) = admin_bob_carol(&provider).await;
    let dave = dave(root.path(), &admin, &provider).await;
    change_key(&admin, "second").await;
    provider.delete_key(FIRST_KEY);
    assert!(
        !bob.current_members().unwrap().contains(&dave.me()),
        "Bob is behind"
    );

    let only_bob = Peers::new(&dave, &[&bob]);
    for _ in 0..3 {
        assert_eq!(
            dave.recover_storage_key(&only_bob).await.unwrap(),
            KeyState::Refused
        );
    }
    assert!(!dave.status().likely_removed);
}

/// Devices removed together still count each other as members and answer
/// each other; the admin's refusal settles it anyway.
#[tokio::test(flavor = "multi_thread")]
async fn devices_removed_together_answering_each_other_are_likely_removed() {
    let provider = Provider::new();
    let (root, admin, bob, carol) = admin_bob_carol(&provider).await;
    let dave = dave(root.path(), &admin, &provider).await;
    sync_all(&[&admin, &bob, &carol, &dave]).await;
    admin.remove_member(&carol.my_id()).await.unwrap();
    admin.remove_member(&dave.my_id()).await.unwrap();
    change_key(&admin, "second").await;
    sync_all(&[&admin, &bob]).await;
    provider.delete_key(FIRST_KEY);

    for (asker, other) in [(&carol, &dave), (&dave, &carol)] {
        let peers = Peers::new(asker, &[&admin, &bob, other]);
        assert_eq!(
            asker.recover_storage_key(&peers).await.unwrap(),
            KeyState::LikelyRemoved
        );
        assert_eq!(peers.times_asked(other), 1, "the other answered");
    }
}

/// Like a removal, it stops: the network closes, the sync and heartbeat
/// loops end, and a sync asked for afterwards does nothing, so the status
/// keeps saying why.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_likely_removed_stops_syncing() {
    let provider = Provider::new();
    let (root, admin, bob, carol) = carol_removed_while_away(&provider).await;
    drop(carol);
    let carol = Workspace::open_with(
        &data_dir(&root.path().join("carol")),
        provider.connector(),
        Networking::Online,
    )
    .await
    .unwrap();
    let net = carol.net().expect("Carol opened online");
    // Online, so the admin is asked first in this call, whatever Carol's
    // own sync loop tried meanwhile.
    carol
        .receive_heartbeat(&admin.heartbeat(PresenceState::Online).unwrap())
        .unwrap();

    // Asked as a pass asks, under the sync lock: a pass of Carol's own
    // already under way ends first, rather than after this call and with
    // its own error.
    let no_other_pass = carol.inner.sync_lock.lock().await;
    let state = carol
        .recover_storage_key(&Peers::new(&carol, &[&admin, &bob]))
        .await
        .unwrap();
    drop(no_other_pass);

    assert_eq!(state, KeyState::LikelyRemoved);
    assert!(carol.net().is_none());
    let closed = tokio::time::timeout(Duration::from_secs(10), net.endpoint().closed()).await;
    assert!(closed.is_ok(), "Carol's endpoint stayed open");
    assert_eq!(carol.status().peers, 0);
    carol.inner.wake.notify_one();
    carol.inner.heartbeat_now.notify_one();
    let ended = tokio::time::timeout(Duration::from_secs(30), async {
        while !(carol.has_loop_ended("sync") && carol.has_loop_ended("heartbeat")) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(
        ended.is_ok(),
        "sync loop ended: {}, heartbeat loop ended: {}",
        carol.has_loop_ended("sync"),
        carol.has_loop_ended("heartbeat")
    );

    let before = carol.status();
    carol.sync().await;
    let after = carol.status();
    assert!(after.likely_removed);
    assert_eq!(after.error, before.error);
    assert_eq!(
        after.error.as_deref(),
        Some("The workspace admin's device no longer accepts this device. Most likely it was removed.")
    );
    assert_eq!(after.last_sync_ms, before.last_sync_ms);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_too_far_behind_is_told_so_instead_of_handed_everything() {
    let provider = Provider::new();
    let (root, admin, bob, carol) = admin_bob_carol(&provider).await;
    let dave = dave(root.path(), &admin, &provider).await;
    let erin = join_connected(
        &admin,
        &root.path().join("erin"),
        &provider.bucket(),
        provider.connector(),
        "Erin",
    )
    .await;
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;

    admin.remove_member(&carol.my_id()).await.unwrap();
    admin.remove_member(&erin.my_id()).await.unwrap();
    change_key(&admin, "second").await;
    sync_all(&[&admin, &bob]).await;
    provider.delete_key(FIRST_KEY);

    let one_commit_at_most = Peers {
        max_commits: 1,
        ..Peers::new(&dave, &[&bob])
    };
    let state = dave.recover_storage_key(&one_commit_at_most).await.unwrap();
    assert_eq!(state, KeyState::TooFarBehind);
    assert_eq!(key_in_use(&dave), FIRST_KEY);

    let request = request_of(&dave);
    assert!(matches!(
        bob.key_answer_for(&dave.me(), &request).unwrap(),
        KeyAnswer::Settings { commits, .. } if commits.len() == 2
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_behind_by_more_than_one_answer_carries_gets_the_commits_page_by_page() {
    let provider = Provider::new();
    let (root, admin, bob, carol) = admin_bob_carol(&provider).await;
    let dave = dave(root.path(), &admin, &provider).await;
    let erin = join_connected(
        &admin,
        &root.path().join("erin"),
        &provider.bucket(),
        provider.connector(),
        "Erin",
    )
    .await;
    sync_all(&[&admin, &bob, &carol, &dave, &erin]).await;
    let epoch = request_of(&dave).epoch;

    admin.remove_member(&carol.my_id()).await.unwrap();
    admin.remove_member(&erin.my_id()).await.unwrap();
    change_key(&admin, "second").await;
    sync_all(&[&admin, &bob]).await;
    provider.delete_key(FIRST_KEY);
    let commit_sizes = bob.state().store.commit_sizes_between(epoch, epoch + 2).unwrap();
    let one_commit_a_page = RationedPeer {
        asker: dave.me(),
        peer: &bob,
        max_page_bytes: *commit_sizes.iter().max().unwrap(),
        times_asked: Mutex::default(),
    };

    let state = dave.recover_storage_key(&one_commit_a_page).await.unwrap();

    assert_eq!(state, KeyState::Recovered);
    assert_eq!(
        *one_commit_a_page.times_asked.lock().unwrap(),
        2,
        "a page with the first commit, then the second with the settings"
    );
    assert_eq!(key_in_use(&dave), "second");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_handing_over_pages_that_move_nothing_is_asked_once() {
    let provider = Provider::new();
    let (_root, admin, bob, carol) = admin_bob_carol(&provider).await;
    change_key(&admin, "second").await;
    provider.delete_key(FIRST_KEY);
    let peers = Peers {
        lies: vec![
            (bob.me(), KeyAnswer::Commits(Vec::new())),
            (admin.me(), KeyAnswer::NothingNewer),
        ],
        ..Peers::new(&carol, &[])
    };

    let state = carol.recover_storage_key(&peers).await.unwrap();

    assert_eq!(state, KeyState::Refused);
    assert_eq!(peers.times_asked(&bob), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_whose_key_works_asks_nobody() {
    let provider = Provider::new();
    let (_root, admin, bob, carol) = admin_bob_carol(&provider).await;
    let peers = Peers::new(&carol, &[&admin, &bob]);

    assert_eq!(
        carol.recover_storage_key(&peers).await.unwrap(),
        KeyState::Working
    );
    assert!(peers.asked.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn members_with_nothing_newer_say_so() {
    let provider = Provider::new();
    let (_root, admin, bob, carol) = admin_bob_carol(&provider).await;
    change_key(&admin, "second").await;
    sync_all(&[&admin, &bob, &carol]).await;

    assert_eq!(
        bob.key_answer_for(&carol.me(), &request_of(&carol)).unwrap(),
        KeyAnswer::NothingNewer
    );
}

/// Settings that came with an invite have no op to hand over, and are
/// recorded so.
#[tokio::test(flavor = "multi_thread")]
async fn a_joiner_records_that_its_settings_came_with_the_invite() {
    let provider = Provider::new();
    let (root, admin, _bob, _carol) = admin_bob_carol(&provider).await;
    let dave = dave(root.path(), &admin, &provider).await;

    assert_eq!(
        crate::config::settings_op_seq(&dave.state().store).unwrap(),
        crate::config::NO_SETTINGS_OP
    );
}

/// The founder's settings came with the workspace, from no op: recorded
/// so from the start, like a joiner's.
#[tokio::test(flavor = "multi_thread")]
async fn a_founder_records_that_its_settings_came_from_no_op() {
    let provider = Provider::new();
    let (_root, admin, _bob, _carol) = admin_bob_carol(&provider).await;

    assert_eq!(
        crate::config::settings_op_seq(&admin.state().store).unwrap(),
        crate::config::NO_SETTINGS_OP
    );
}
