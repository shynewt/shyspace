//! Write passes, against a stand-in for Cloudflare R2 that checks each one:
//! members read with a key that only reads, and write with a pass their
//! admin's devices renew.

use std::path::PathBuf;

use super::{
    hardening::{let_relays_happen, see_each_other_online},
    r2::R2,
    support::{
        TEST_WORKSPACE_ID, TEST_WORKSPACE_NAME, channel_id, data_dir, is_forked, join_connected, sync_all,
        texts_in,
    },
};
use crate::{
    Networking, NewStorage, Profile, StorageKey, TwoKeys, Workspace,
    membership::{
        invite::JoinMailbox,
        link::{LinkCode, Platform},
    },
    ops::Envelope,
    transport::bucket::{login::Reach, read_only::ReadingConnector},
    views::{
        DeviceMove, OldKeyCheck, OldStorageKey, PassStage, StorageKeyKind, StorageProtection, member_id,
    },
    workspace::{CheckOnNewDevice, DeviceLinking, FileSource, JoinCancel, NewFile, StorageUpdate},
};

pub(super) const MAIN: &str = "main";
pub(super) const READING: &str = "reading";
const SHARED: &str = "shared";
pub(super) const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// A workspace on R2.
pub(super) struct Acme {
    pub root: tempfile::TempDir,
    pub r2: R2,
    pub admin: Workspace,
}

impl Acme {
    /// Made with a main key and one that only reads.
    pub async fn with_passes() -> Self {
        let r2 = R2::new();
        let keys = two_keys(&r2);
        let storage = NewStorage::entered(r2.settings(&keys.main), Some(keys.reading)).unwrap();
        Self::on(r2, storage).await
    }

    /// Made with one key everyone shares, as before passes.
    pub async fn sharing_a_key() -> Self {
        let r2 = R2::new();
        let shared = r2.make_key(SHARED, true);
        let storage = r2.settings(&shared).into();
        Self::on(r2, storage).await
    }

    async fn on(r2: R2, storage: NewStorage) -> Self {
        let root = tempfile::tempdir().unwrap();
        let admin = Workspace::create_with(
            &data_dir(&root.path().join("ada")),
            TEST_WORKSPACE_ID.into(),
            TEST_WORKSPACE_NAME,
            Profile {
                name: "Ada",
                is_bot: false,
            },
            storage,
            r2.connector(),
            Networking::Offline,
        )
        .await
        .unwrap();
        Self { root, r2, admin }
    }

    pub fn dir(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    pub async fn join(&self, name: &str) -> Workspace {
        join_connected(
            &self.admin,
            &self.dir(name),
            &self.r2.bucket(),
            self.r2.connector(),
            name,
        )
        .await
    }

    pub async fn reopen(&self, name: &str) -> Workspace {
        Workspace::open_with(
            &data_dir(&self.dir(name)),
            self.r2.connector(),
            Networking::Offline,
        )
        .await
        .unwrap()
    }

    /// Links a new device to `voucher`'s person with a code `voucher` shows,
    /// over the links in it, and has the admin's app add it.
    pub async fn link(&self, voucher: &Workspace, name: &str) -> Workspace {
        let code = LinkCode::decode(&voucher.create_link_code().await.unwrap()).unwrap();
        let mailbox = LinksInCode {
            r2: self.r2.clone(),
            code: code.clone(),
        };
        let mut linking =
            DeviceLinking::begin_with(data_dir(&self.dir(name)), code, Platform::Linux, mailbox)
                .await
                .unwrap();
        let cancel = JoinCancel::new();
        voucher.pending_link().await.unwrap().unwrap();
        let CheckOnNewDevice::Code(shown) = linking.wait_for_check(&cancel).await.unwrap() else {
            panic!("the check answers this device");
        };
        voucher.confirm_link(&shown).await.unwrap();
        let reading = linking
            .wait_for_handover_with(&cancel, ReadingConnector::over(self.r2.connector()))
            .await
            .unwrap();
        voucher.sync().await;
        self.admin.sync().await;
        linking
            .wait_until_added_with(reading, &cancel, self.r2.connector(), Networking::Offline)
            .await
            .unwrap()
    }

    /// The admin on a new laptop, from their recovery kit.
    pub async fn restore(&self, kit: &str) -> Workspace {
        let laptop = data_dir(&self.dir("new laptop"));
        Workspace::restore_with(&laptop, kit, self.r2.connector(), Networking::Offline)
            .await
            .unwrap()
    }

    /// The admin's device sends `text` to `witnesses` live, and dies before
    /// it uploads it. Returns that op.
    pub async fn lose_the_admins_device(&self, text: &str, witnesses: &[&Workspace]) -> Envelope {
        let general = channel_id(&self.admin, "general");
        self.admin.send_message(&general, text, None).unwrap();
        let unpushed = self.admin.state().store.unpushed(&self.admin.me()).unwrap();
        let live_only = unpushed.last().unwrap().clone();
        for witness in witnesses {
            witness.receive(live_only.clone()).unwrap();
        }
        self.r2.delete_key(MAIN);
        assert!(self.admin.shutdown().await.is_err(), "the upload never happened");
        self.r2.make_key(MAIN, true);
        live_only
    }

    /// Moves the bucket's clock on, and that of `issuers`, which date and
    /// renew passes by theirs.
    pub async fn let_time_pass(&self, issuers: &[&Workspace], ms: i64) {
        self.r2.let_time_pass(ms);
        for issuer in issuers {
            issuer.let_time_pass_for_passes(ms).await;
        }
    }
}

pub(super) fn two_keys(r2: &R2) -> TwoKeys {
    TwoKeys {
        main: r2.make_key(MAIN, true),
        reading: r2.make_key(READING, false),
    }
}

/// A new device's way into the bucket: the two presigned links in its code.
struct LinksInCode {
    r2: R2,
    code: LinkCode,
}

impl JoinMailbox for LinksInCode {
    async fn post_request(&self, request: Vec<u8>) -> anyhow::Result<()> {
        self.r2.put_through(&self.code.request_url, request).await
    }

    async fn fetch_answer(&self) -> anyhow::Result<Option<Vec<u8>>> {
        self.r2.get_through(&self.code.answer_url).await
    }
}

/// `writer` posts `text`, and `reader`, never online at the same time, gets
/// it from the bucket.
pub(super) async fn reaches_through_the_bucket(writer: &Workspace, reader: &Workspace, text: &str) -> bool {
    writer.sync().await;
    let general = channel_id(writer, "general");
    writer.send_message(&general, text, None).unwrap();
    writer.sync().await;
    reader.sync().await;
    texts_in(reader, &general).contains(&text.to_owned())
}

fn key_in_settings(member: &Workspace) -> String {
    member.storage_settings().unwrap().access_key_id
}

fn is_waiting(member: &Workspace) -> bool {
    member.status().waiting_for_pass
}

#[tokio::test(flavor = "multi_thread")]
async fn members_get_the_key_that_only_reads_and_write_with_a_pass_at_once() {
    let acme = Acme::with_passes().await;

    let bob = acme.join("Bob").await;

    assert_eq!(key_in_settings(&bob), READING);
    assert_eq!(bob.storage_passes().unwrap().main_key_id, None);
    assert!(
        reaches_through_the_bucket(&bob, &acme.admin, "hello").await,
        "without the admin's device doing anything more after approving"
    );
    assert_eq!(bob.bucket().reach(), Reach::OwnPlaces(bob.me()));
    sync_all(&[&acme.admin, &bob]).await;
    let passes = acme.admin.storage_passes().unwrap();
    assert_eq!(passes.stage, PassStage::On);
    assert_eq!(passes.main_key_id.as_deref(), Some(MAIN));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_reopened_goes_on_with_its_pass() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    bob.sync().await;
    bob.shutdown().await.unwrap();
    drop(bob);

    let bob = acme.reopen("Bob").await;

    assert_eq!(bob.bucket().reach(), Reach::OwnPlaces(bob.me()));
    assert!(reaches_through_the_bucket(&bob, &acme.admin, "back again").await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_member_links_a_device_through_the_place_its_pass_came_with() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;

    let phone = acme.link(&bob, "phone").await;

    assert!(reaches_through_the_bucket(&phone, &acme.admin, "from the phone").await);
    sync_all(&[&acme.admin, &bob, &phone]).await;
    assert_eq!(phone.bucket().reach(), Reach::OwnPlaces(phone.me()));
    assert_eq!(phone.state().store.person_of(&phone.me()).unwrap(), bob.me());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_renewed_daily_never_runs_out() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;

    for day in 1..=9 {
        acme.let_time_pass(&[&acme.admin], DAY_MS).await;
        acme.admin.sync().await;
        assert!(
            reaches_through_the_bucket(&bob, &acme.admin, &format!("day {day}")).await,
            "day {day}"
        );
        assert_eq!(bob.status().error, None, "day {day}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn without_an_admin_device_for_a_week_writes_wait_and_reads_go_on() {
    let acme = Acme::with_passes().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;

    acme.let_time_pass(&[], 6 * DAY_MS).await;
    assert!(reaches_through_the_bucket(&carol, &bob, "within the week").await);
    acme.let_time_pass(&[], 2 * DAY_MS).await;
    let general = channel_id(&bob, "general");
    bob.send_message(&general, "while nobody renews", None).unwrap();
    bob.sync().await;

    assert!(is_waiting(&bob));
    assert_eq!(bob.status().error, None, "nothing is wrong on Bob's side");
    assert!(!bob.status().locked && !bob.status().likely_removed);
    assert!(!texts_in(&carol, &general).contains(&"while nobody renews".to_owned()));
    acme.admin
        .send_message(&general, "the bucket still reads", None)
        .unwrap();
    acme.admin.sync().await;
    bob.sync().await;
    assert!(texts_in(&bob, &general).contains(&"the bucket still reads".to_owned()));

    acme.admin.let_time_pass_for_passes(8 * DAY_MS).await;
    acme.admin.sync().await;
    bob.sync().await;
    bob.sync().await;

    assert!(!is_waiting(&bob));
    assert_eq!(bob.status().error, None);
    acme.admin.sync().await;
    assert!(texts_in(&acme.admin, &general).contains(&"while nobody renews".to_owned()));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admins_phone_renews_passes_from_the_background() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    let phone = acme.link(&acme.admin, "Ada's phone").await;
    sync_all(&[&acme.admin, &phone, &bob]).await;
    assert_eq!(phone.bucket().reach(), Reach::Everywhere);

    acme.let_time_pass(&[&phone], 5 * DAY_MS).await;
    assert!(phone.sync_once(std::time::Duration::from_secs(60)).await.unwrap());
    bob.sync().await;
    acme.let_time_pass(&[], 4 * DAY_MS).await;

    assert!(reaches_through_the_bucket(&bob, &phone, "the laptop has been off").await);
    assert_eq!(bob.status().error, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_member_needs_no_new_key_and_gets_no_new_pass() {
    let acme = Acme::with_passes().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;

    acme.admin.remove_member(&carol.my_id()).await.unwrap();
    acme.admin.sync().await;

    assert!(acme.admin.storage_rotation().unwrap().is_none());
    let out: Vec<_> = acme.r2.bucket().storage_grants().await.unwrap();
    let devices: Vec<_> = out.iter().map(|grant| grant.device).collect();
    assert_eq!(devices, [bob.me()]);
    assert!(reaches_through_the_bucket(&bob, &acme.admin, "just us").await);
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_device_with_the_main_key_asks_for_a_new_one() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    let phone = acme.link(&acme.admin, "Ada's phone").await;
    sync_all(&[&acme.admin, &phone, &bob]).await;

    acme.admin
        .remove_my_device(&member_id(&phone.me()))
        .await
        .unwrap();
    acme.admin.sync().await;
    let rotation = acme.admin.storage_rotation().unwrap().unwrap();
    assert_eq!(
        (rotation.key, rotation.has_new_key),
        (StorageKeyKind::Main, false)
    );

    let new_main = acme.r2.make_key("new main", true);
    acme.admin.replace_main_key(&new_main).await.unwrap();
    sync_all(&[&acme.admin, &bob]).await;
    bob.check().await;

    let rotation = acme.admin.storage_rotation().unwrap().unwrap();
    assert_eq!((rotation.key, rotation.has_new_key), (StorageKeyKind::Main, true));
    assert_eq!(rotation.old_keys, [old_key(StorageKeyKind::Main, MAIN)]);
    let moves = acme.admin.storage_moves().await.unwrap();
    assert!(moves.iter().all(|device| device.has_moved));
    acme.r2.delete_key(MAIN);
    assert_eq!(
        acme.admin.check_old_key_deleted().await.unwrap(),
        OldKeyCheck::Dead
    );
    assert!(acme.admin.storage_rotation().unwrap().is_none());
    assert!(reaches_through_the_bucket(&bob, &acme.admin, "with the new key's pass").await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_main_key_is_refused_as_the_new_one() {
    let acme = Acme::with_passes().await;
    let phone = acme.link(&acme.admin, "Ada's phone").await;
    acme.admin
        .remove_my_device(&member_id(&phone.me()))
        .await
        .unwrap();
    acme.admin.sync().await;

    let same = acme.r2.make_key(MAIN, true);
    assert!(acme.admin.replace_main_key(&same).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_secret_for_the_main_key_leaves_no_key_to_delete() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    let rolled = acme.r2.roll_key(MAIN);

    acme.admin.replace_main_key(&rolled).await.unwrap();

    assert!(acme.admin.storage_rotation().unwrap().is_none());
    sync_all(&[&acme.admin, &bob]).await;
    assert!(reaches_through_the_bucket(&bob, &acme.admin, "with the new secret's pass").await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_has_the_main_keys_new_secret() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    let kit = acme.admin.recovery_kit().await.unwrap();
    let rolled = acme.r2.roll_key(MAIN);
    acme.admin.replace_main_key(&rolled).await.unwrap();
    acme.admin.shutdown().await.unwrap();

    let restored = acme.restore(&kit).await;

    assert!(reaches_through_the_bucket(&restored, &bob, "written with the new secret").await);
}

/// Whoever has the main key can sign itself a pass for anything.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_every_member_had_is_refused_as_the_main_key() {
    let acme = Acme::sharing_a_key().await;
    let shared = acme.r2.make_key(SHARED, true);
    acme.r2.make_key("shared 2", true);
    acme.admin
        .update_storage(storage_update("shared 2", "shared 2-secret"))
        .await
        .unwrap();
    let every_member_had = |refused: anyhow::Result<()>| {
        let reason = format!("{:#}", refused.unwrap_err());
        assert!(reason.contains("every member had"), "{reason}");
    };

    let with_the_old_one = TwoKeys {
        main: shared.clone(),
        ..two_keys(&acme.r2)
    };
    every_member_had(acme.admin.start_using_passes(&with_the_old_one).await);

    acme.admin.start_using_passes(&two_keys(&acme.r2)).await.unwrap();
    acme.admin.finish_moving_to_passes().await.unwrap();
    every_member_had(acme.admin.replace_main_key(&shared).await);
    let left = acme.admin.storage_rotation().unwrap().unwrap().old_keys;
    assert!(
        left.contains(&old_key(StorageKeyKind::Shared, SHARED)),
        "{left:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_key_that_only_reads_can_be_changed() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;
    let update = |key: &str| (key.to_owned(), format!("{key}-secret"));

    acme.r2.make_key("writes too", true);
    let (id, secret) = update("writes too");
    let refused = acme.admin.update_storage(storage_update(&id, &secret)).await;
    assert!(
        format!("{:#}", refused.unwrap_err()).contains("can also write"),
        "everyone would get a key that writes"
    );

    acme.r2.make_key("reading 2", false);
    let (id, secret) = update("reading 2");
    acme.admin
        .update_storage(storage_update(&id, &secret))
        .await
        .unwrap();
    sync_all(&[&acme.admin, &bob]).await;
    acme.r2.delete_key(READING);

    assert_eq!(key_in_settings(&bob), "reading 2");
    assert!(reaches_through_the_bucket(&bob, &acme.admin, "read with the new one").await);
    let rotation = acme.admin.storage_rotation().unwrap().unwrap();
    assert_eq!(rotation.key, StorageKeyKind::Reading);
}

fn storage_update<'a>(access_key_id: &'a str, secret_access_key: &'a str) -> StorageUpdate<'a> {
    StorageUpdate {
        region: "auto",
        access_key_id,
        secret_access_key,
    }
}

fn has_moved(moves: &[DeviceMove], device: &Workspace) -> bool {
    let id = member_id(&device.me());
    let found = moves.iter().find(|moving| moving.device == id);
    found.unwrap().has_moved
}

fn old_key(kind: StorageKeyKind, id: &str) -> OldStorageKey {
    OldStorageKey {
        kind,
        access_key_id: id.to_owned(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workspace_sharing_a_key_moves_over_once_every_device_has() {
    let acme = Acme::sharing_a_key().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    let phone = acme.link(&acme.admin, "Ada's phone").await;
    sync_all(&[&acme.admin, &phone, &bob, &carol]).await;
    assert_eq!(acme.admin.storage_passes().unwrap().stage, PassStage::Off);

    acme.admin.start_using_passes(&two_keys(&acme.r2)).await.unwrap();
    for device in [&bob, &phone] {
        device.sync().await;
        device.check().await;
    }
    acme.admin.sync().await;

    assert_eq!(acme.admin.storage_passes().unwrap().stage, PassStage::MovingOver);
    let moves = acme.admin.storage_moves().await.unwrap();
    assert!(has_moved(&moves, &bob) && has_moved(&moves, &phone));
    assert!(!has_moved(&moves, &carol));
    let phones = moves
        .iter()
        .find(|moving| moving.device == member_id(&phone.me()));
    assert_eq!(
        phones.unwrap().member,
        acme.admin.my_id(),
        "a device is its person's"
    );
    assert_eq!(
        key_in_settings(&acme.admin),
        SHARED,
        "Carol's device still writes with it"
    );
    assert!(reaches_through_the_bucket(&bob, &carol, "on the way").await);

    carol.check().await;
    acme.admin.sync().await;
    assert_eq!(acme.admin.storage_passes().unwrap().stage, PassStage::On);
    sync_all(&[&acme.admin, &phone, &bob, &carol]).await;

    assert_eq!(key_in_settings(&carol), READING);
    let rotation = acme.admin.storage_rotation().unwrap().unwrap();
    assert_eq!(
        (rotation.key, rotation.has_new_key),
        (StorageKeyKind::Shared, true)
    );
    acme.r2.delete_key(SHARED);
    assert_eq!(
        acme.admin.check_old_key_deleted().await.unwrap(),
        OldKeyCheck::Dead
    );
    assert!(acme.admin.storage_rotation().unwrap().is_none());
    assert!(reaches_through_the_bucket(&carol, &bob, "all over").await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_finished_without_a_device_takes_it_along_when_it_returns() {
    let acme = Acme::sharing_a_key().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;
    acme.admin.start_using_passes(&two_keys(&acme.r2)).await.unwrap();
    bob.sync().await;

    acme.admin.finish_moving_to_passes().await.unwrap();

    assert_eq!(acme.admin.storage_passes().unwrap().stage, PassStage::On);
    assert!(reaches_through_the_bucket(&carol, &bob, "back from a trip").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_the_move_goes_back_to_the_shared_key() {
    let acme = Acme::sharing_a_key().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;
    acme.admin.start_using_passes(&two_keys(&acme.r2)).await.unwrap();
    bob.sync().await;
    assert_eq!(bob.bucket().reach(), Reach::OwnPlaces(bob.me()));

    acme.admin.stop_moving_to_passes().await.unwrap();
    acme.r2.delete_key(MAIN);
    acme.r2.delete_key(READING);
    bob.sync().await;
    bob.sync().await;

    assert_eq!(bob.bucket().reach(), Reach::Everywhere);
    assert_eq!(bob.status().error, None);
    let passes = acme.admin.storage_passes().unwrap();
    assert_eq!((passes.stage, passes.main_key_id), (PassStage::Off, None));
    assert!(reaches_through_the_bucket(&bob, &acme.admin, "as before").await);
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_that_cant_do_their_part_are_refused_and_change_nothing() {
    let acme = Acme::sharing_a_key().await;
    let r2 = &acme.r2;
    let good = two_keys(r2);
    let shared = r2.make_key(SHARED, true);
    let also_writes = r2.make_key("writes too", true);
    let not_made = StorageKey {
        access_key_id: "typo".into(),
        ..good.main.clone()
    };
    let keys = |main: &StorageKey, reading: &StorageKey| TwoKeys {
        main: main.clone(),
        reading: reading.clone(),
    };
    let cases = [
        (keys(&good.main, &good.main), "the same one"),
        (keys(&good.main, &also_writes), "can also write"),
        (keys(&good.reading, &good.main), "the wrong way round, swap them"),
        (keys(&not_made, &good.reading), "let the main key write"),
        (keys(&good.main, &not_made), "let the members' key read"),
        (keys(&shared, &good.reading), "every member has"),
        (keys(&good.main, &shared), "every member has"),
    ];
    for (keys, expected) in cases {
        let error = acme.admin.start_using_passes(&keys).await.unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains(expected), "{expected}: {error}");
        assert_eq!(acme.admin.storage_passes().unwrap().stage, PassStage::Off);
    }
}

/// The change is made by then, so an error would say it isn't, and the
/// admin would never be shown the kit that goes with the new keys.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_keys_that_cant_be_handed_out_yet_still_counts_as_made() {
    let acme = Acme::sharing_a_key().await;
    let bob = acme.join("Bob").await;
    acme.admin.recovery_kit().await.unwrap();

    acme.r2.cut_off_writes_in(&["passes", "recovery"]);
    acme.admin.start_using_passes(&two_keys(&acme.r2)).await.unwrap();
    acme.admin.stop_moving_to_passes().await.unwrap();
    acme.admin.start_using_passes(&two_keys(&acme.r2)).await.unwrap();
    let new_main = acme.r2.make_key("new main", true);
    acme.admin.replace_main_key(&new_main).await.unwrap();

    acme.r2.cut_off_writes_in(&[]);
    acme.admin.look_at_passes_again().await;
    acme.admin.sync().await;
    bob.sync().await;
    assert_eq!(bob.bucket().reach(), Reach::OwnPlaces(bob.me()));
}

/// A stolen phone of the admin's had the main key, which still writes
/// everywhere until it is deleted, whatever the workspace uses.
#[tokio::test(flavor = "multi_thread")]
async fn going_back_to_one_key_still_asks_to_delete_a_main_key_someone_has() {
    let acme = Acme::sharing_a_key().await;
    let bob = acme.join("Bob").await;
    let phone = acme.link(&acme.admin, "Ada's phone").await;
    sync_all(&[&acme.admin, &phone, &bob]).await;
    acme.admin.start_using_passes(&two_keys(&acme.r2)).await.unwrap();
    phone.sync().await;
    acme.admin
        .remove_devices(&[member_id(&phone.me())])
        .await
        .unwrap();

    acme.admin.stop_moving_to_passes().await.unwrap();

    let old_keys = || acme.admin.storage_rotation().unwrap().unwrap().old_keys;
    assert_eq!(old_keys(), [old_key(StorageKeyKind::Main, MAIN)]);
    acme.r2.delete_key(MAIN);
    acme.admin.check_old_key_deleted().await.unwrap();
    assert_eq!(old_keys(), []);
    let left = acme.admin.storage_rotation().unwrap().unwrap();
    assert_eq!((left.key, left.has_new_key), (StorageKeyKind::Shared, false));
}

/// It looked removed for a while. Reading its admin's commits says it isn't,
/// though it can't write until the next pass.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_hidden_by_mistake_is_back_even_while_it_waits_for_a_pass() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;
    bob.send_message(&channel_id(&bob, "general"), "held back", None)
        .unwrap();
    bob.mark_likely_removed();
    drop(bob);
    let bob_id = acme
        .admin
        .members()
        .unwrap()
        .into_iter()
        .find(|member| member.name == "Bob");
    let bob_id = crate::views::parse_member_id(&bob_id.unwrap().id).unwrap();
    acme.r2.bucket().delete_storage_grant(&bob_id).await.unwrap();

    let bob = acme.reopen("Bob").await;
    assert!(bob.status().locked);
    bob.sync().await;

    assert!(is_waiting(&bob), "{:?}", bob.status());
    assert!(!bob.status().locked);
}

/// Three keys are at Cloudflare by then, and the wrong one is easy to
/// delete.
#[tokio::test(flavor = "multi_thread")]
async fn every_replaced_key_is_named_until_its_gone() {
    let acme = Acme::sharing_a_key().await;
    let bob = acme.join("Bob").await;
    let phone = acme.link(&acme.admin, "Ada's phone").await;
    sync_all(&[&acme.admin, &phone, &bob]).await;
    acme.admin.start_using_passes(&two_keys(&acme.r2)).await.unwrap();
    phone.sync().await;
    acme.admin
        .remove_devices(&[member_id(&phone.me())])
        .await
        .unwrap();
    let new_main = acme.r2.make_key("new main", true);
    acme.admin.replace_main_key(&new_main).await.unwrap();

    let moving = acme.admin.storage_rotation().unwrap().unwrap();
    assert_eq!(moving.old_keys, [old_key(StorageKeyKind::Main, MAIN)]);
    assert!(!moving.has_new_key, "everyone still shares a key the phone had");

    acme.admin.finish_moving_to_passes().await.unwrap();

    let moved = acme.admin.storage_rotation().unwrap().unwrap();
    assert_eq!(
        moved.old_keys,
        [
            old_key(StorageKeyKind::Main, MAIN),
            old_key(StorageKeyKind::Shared, SHARED)
        ]
    );
    acme.r2.delete_key(MAIN);
    assert_eq!(
        acme.admin.check_old_key_deleted().await.unwrap(),
        OldKeyCheck::StillWorks
    );
    let left = acme.admin.storage_rotation().unwrap().unwrap();
    assert_eq!(left.old_keys, [old_key(StorageKeyKind::Shared, SHARED)]);
}

/// A device with a pass can't check whether the bucket is protected, and
/// what it found before would never be checked again.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_with_a_pass_says_nothing_about_the_buckets_protection() {
    let acme = Acme::sharing_a_key().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;
    bob.check_storage_protection().await.unwrap();
    let state = |member: &Workspace| member.storage_protection().unwrap().state;
    assert_eq!(state(&bob), StorageProtection::Unprotected);

    acme.admin.start_using_passes(&two_keys(&acme.r2)).await.unwrap();
    bob.sync().await;

    assert_eq!(state(&bob), StorageProtection::Unknown);
    acme.admin.check_storage_protection().await.unwrap();
    assert_eq!(state(&acme.admin), StorageProtection::Unprotected);
}

#[tokio::test(flavor = "multi_thread")]
async fn elsewhere_than_r2_there_are_no_passes() {
    let (_root, _bucket, admin, _bob) = super::support::admin_and_bob().await;

    assert!(!admin.storage_passes().unwrap().is_possible);
    let refused = admin.start_using_passes(&two_keys(&R2::new())).await;

    assert!(format!("{:#}", refused.unwrap_err()).contains("Cloudflare R2 only"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_file_leaves_the_bucket_whoever_shared_it() {
    let acme = Acme::with_passes().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    let phone = acme.link(&bob, "Bob's phone").await;
    let everyone = [&acme.admin, &bob, &carol, &phone];
    sync_all(&everyone).await;
    let general = channel_id(&bob, "general");
    let share = async |device: &Workspace| {
        let file = NewFile {
            name: "plan.txt".into(),
            media_type: "text/plain".into(),
            source: FileSource::Bytes(b"plan".to_vec()),
        };
        device.send_files(&general, "", None, vec![file]).await.unwrap()
    };
    let (from_bob, from_phone) = (share(&bob).await, share(&phone).await);
    sync_all(&everyone).await;
    let pieces = async |device: &Workspace| acme.r2.bucket().blob_ids(&device.me()).await.unwrap().len();
    assert_eq!((pieces(&bob).await, pieces(&phone).await), (1, 1));

    // Bob deletes one his other device sent, and the admin one of Bob's.
    bob.delete_message(&from_phone).unwrap();
    acme.admin.delete_message(&from_bob).unwrap();
    sync_all(&everyone).await;

    assert_eq!((pieces(&bob).await, pieces(&phone).await), (0, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn more_link_codes_than_places_ask_to_try_again_later() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;

    for _ in 0..8 {
        bob.create_link_code().await.unwrap();
    }
    let refused = format!("{:#}", bob.create_link_code().await.unwrap_err());

    assert!(refused.contains("Try again in an hour"), "{refused}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_whose_pass_ran_out_says_why_it_cant_link_another() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;
    acme.let_time_pass(&[], 8 * DAY_MS).await;

    let refused = format!("{:#}", bob.create_link_code().await.unwrap_err());

    assert!(
        refused.contains("once the workspace admin opens shyspace"),
        "{refused}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn codes_say_when_an_app_from_before_passes_cant_use_them() {
    let sharing = Acme::sharing_a_key().await;
    let with_passes = Acme::with_passes().await;
    let codes = async |acme: &Acme| {
        let invite = acme.admin.create_invite("Bob").await.unwrap();
        (invite, acme.admin.create_link_code().await.unwrap())
    };

    let (invite, link) = codes(&sharing).await;
    assert!(invite.starts_with("shy5_") && link.starts_with("shyl3_"));
    let (invite, link) = codes(&with_passes).await;
    assert!(invite.starts_with("shy6_") && link.starts_with("shyl4_"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_restored_from_the_kit_goes_on_renewing() {
    let acme = Acme::with_passes().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;
    let kit = acme.admin.recovery_kit().await.unwrap();
    acme.admin.shutdown().await.unwrap();

    let restored = acme.restore(&kit).await;
    acme.let_time_pass(&[&restored], 8 * DAY_MS).await;
    restored.sync().await;
    bob.sync().await;
    bob.sync().await;

    assert_eq!(restored.storage_passes().unwrap().stage, PassStage::On);
    assert!(reaches_through_the_bucket(&bob, &restored, "nothing was lost").await);
}

/// The move finishes by itself, maybe days after the admin saved the kit
/// the app gave them when it started.
#[tokio::test(flavor = "multi_thread")]
async fn the_kit_made_when_a_move_starts_works_once_the_old_key_is_gone() {
    let acme = Acme::sharing_a_key().await;
    let bob = acme.join("Bob").await;
    sync_all(&[&acme.admin, &bob]).await;
    let before = acme.admin.recovery_kit().await.unwrap();

    acme.admin.start_using_passes(&two_keys(&acme.r2)).await.unwrap();
    let kit = acme.admin.recovery_kit().await.unwrap();
    assert_ne!(*kit, *before);
    bob.sync().await;
    bob.check().await;
    acme.admin.sync().await;
    assert_eq!(acme.admin.storage_passes().unwrap().stage, PassStage::On);
    assert_eq!(
        *acme.admin.recovery_kit().await.unwrap(),
        *kit,
        "still the same one"
    );
    sync_all(&[&acme.admin, &bob]).await;
    acme.r2.delete_key(SHARED);
    acme.admin.shutdown().await.unwrap();

    let restored = acme.restore(&kit).await;
    assert!(reaches_through_the_bucket(&restored, &bob, "from the new laptop").await);
}

/// The admin's device dies right after sending something live. Members keep
/// it where they can, and the admin's restored device takes it from there:
/// it goes on after it instead of writing another op with its number.
#[tokio::test(flavor = "multi_thread")]
async fn ops_only_sent_live_survive_their_device_with_passes_too() {
    let acme = Acme::with_passes().await;
    let (bob, carol) = (acme.join("Bob").await, acme.join("Carol").await);
    sync_all(&[&acme.admin, &bob, &carol]).await;
    let kit = acme.admin.recovery_kit().await.unwrap();
    let admin_id = acme.admin.me();
    let general = channel_id(&acme.admin, "general");
    let live_only = acme
        .lose_the_admins_device("only sent live", &[&bob, &carol])
        .await;

    see_each_other_online(&[&bob, &carol]);
    let_relays_happen(&[&bob, &carol]).await;
    let restored = acme.restore(&kit).await;

    assert_eq!(restored.state().store.last_seq(&admin_id).unwrap(), live_only.seq);
    restored
        .send_message(&general, "after the restore", None)
        .unwrap();
    sync_all(&[&restored, &bob, &carol]).await;
    assert!(!is_forked(&bob, &admin_id, live_only.seq + 1));
    let dave = join_connected(
        &restored,
        &acme.dir("Dave"),
        &acme.r2.bucket(),
        acme.r2.connector(),
        "Dave",
    )
    .await;
    dave.sync().await;
    let texts = texts_in(&dave, &general);
    assert!(texts.contains(&"only sent live".to_owned()) && texts.contains(&"after the restore".to_owned()));
    assert!(acme.r2.relayed_keys().await.is_empty());
}
