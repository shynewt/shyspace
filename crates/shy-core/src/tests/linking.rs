//! Linking a new device from the device the person already uses: the code,
//! the check code both screens show, the confirmation, and the admin's app
//! adding the device. The new device's side is played here with the same
//! parts its app uses.

use super::support::*;
use crate::{
    DeviceEnrollment, Networking, Workspace,
    membership::invite::JoinMailbox,
    membership::{
        device_change::DeviceChange,
        handover::{Answer, open_handover},
        keyring::KeyringEntry,
        link::{CheckReading, LinkCode, LinkRequest, Platform, read_check, seal_link_request},
        link_answers::{Outcome, Reason, SignedOutcome, SignedWelcome},
    },
    ops::Op,
    private::crypto::SealingKeyPair,
    transport::bucket::{Bucket, read_only::ReadingConnector},
    workspace::{
        CheckAfterRestart, CheckOnNewDevice, DeviceLink, DeviceLinking, FileSource, JoinCancel, LinkRefused,
        NewFile, ResumedLink,
        device_linking::{STOPS_BEFORE_FORGETTING_READING, STOPS_BEFORE_JOINING},
        linking_store::{LINKING_LIFETIME_MS, backdate_link},
    },
};

struct NewDevice {
    enrollment: DeviceEnrollment,
    request: LinkRequest,
    handover: SealingKeyPair,
}

/// A new device in `dir` asking to be linked through `code`.
async fn ask_through(code: &LinkCode, dir: &std::path::Path, bucket: &Bucket) -> NewDevice {
    let posted_key = posted_key(bucket, code).await;
    ask_with(code, &posted_key, dir, bucket).await
}

/// The code's one-time key, as a new device reads it before the code is used.
async fn posted_key(bucket: &Bucket, code: &LinkCode) -> Vec<u8> {
    let Answer::RequestKey(key) = answer(bucket, code).await else {
        panic!("the code's key is up until a request opens");
    };
    key
}

/// A new device asking through `code`, sealing to a key it read earlier.
async fn ask_with(code: &LinkCode, posted_key: &[u8], dir: &std::path::Path, bucket: &Bucket) -> NewDevice {
    let link = DeviceLink {
        workspace_id: code.workspace_id.clone(),
        admin: code.admin,
        admin_key_hash: code.admin_key_hash,
        admin_mls_key: code.admin_mls_key.clone(),
        person: code.person,
    };
    let (enrollment, device_request) = DeviceEnrollment::begin(data_dir(dir), link).await.unwrap();
    let (request, handover) = enrollment
        .link_request(code, &device_request, Platform::Linux)
        .unwrap();
    bucket
        .put_link_slot(
            &code.token,
            "request",
            seal_link_request(code, posted_key, &request).unwrap(),
        )
        .await
        .unwrap();
    NewDevice {
        enrollment,
        request,
        handover,
    }
}

async fn answer(bucket: &Bucket, code: &LinkCode) -> Answer {
    Answer::decode(&bucket.link_slot(&code.token, "answer").await.unwrap().unwrap()).unwrap()
}

/// The code the new device shows, from its own keys.
async fn code_on(new: &NewDevice, bucket: &Bucket, code: &LinkCode) -> String {
    let Answer::Check(check) = answer(bucket, code).await else {
        panic!("the check comes first");
    };
    match read_check(code, &new.request, &check).unwrap() {
        CheckReading::Code(shown) => shown,
        CheckReading::SomeoneElse => panic!("the check answers this device"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_linked_with_a_code_reads_at_once_and_is_added_by_the_admins_app() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let new = ask_through(&code, &root.path().join("phone"), &bucket).await;

    let shown = bob.pending_link().await.unwrap().unwrap();
    let on_new_device = code_on(&new, &bucket, &code).await;
    assert!(shown.choices.contains(&on_new_device));
    assert_eq!(shown.platform, Platform::Linux);

    bob.confirm_link(&on_new_device).await.unwrap();

    let Answer::Handover(sealed) = answer(&bucket, &code).await else {
        panic!("the hand-over replaces the check");
    };
    let handover = open_handover(&code, &new.request.device, &new.handover.secret, &sealed).unwrap();
    assert!(
        handover
            .history
            .epochs
            .iter()
            .all(|entry| entry.epoch <= handover.epoch)
    );
    bob.sync().await;
    admin.sync().await;
    let welcome_bytes = bucket
        .link_reply(&code.token, &new.request.device, "welcome")
        .await
        .unwrap()
        .unwrap();
    let welcome = SignedWelcome::decode(&welcome_bytes)
        .unwrap()
        .read(
            &code.admin_signer(),
            &code.workspace_id,
            &code.token,
            &new.request.device,
        )
        .unwrap();
    let phone = new
        .enrollment
        .finish_with(
            welcome,
            TEST_WORKSPACE_NAME.into(),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();
    sync_all(&[&admin, &bob, &phone]).await;
    for member in [&admin, &bob, &phone] {
        assert_eq!(member.state().store.person_of(&phone.me()).unwrap(), bob.me());
    }
}

/// The desktop app draws a link code with lean-qr's defaults: error
/// correction L, up to version 40, which holds 2,953 characters in the byte
/// mode a code's alphabet needs. The longest code has the length
/// `docs/security.md` gives.
#[tokio::test(flavor = "multi_thread")]
async fn the_longest_link_code_the_settings_allow_fits_a_qr_code() {
    use crate::{
        membership::link::{ANSWER_LIFETIME_MS, LINK_CODE_LIFETIME_MS},
        transport::bucket::{
            BucketConfig, MAX_ACCESS_KEY_ID_CHARS, MAX_BUCKET_CHARS, MAX_ENDPOINT_CHARS, MAX_REGION_CHARS,
        },
    };
    const QR_CHARACTERS_AT_VERSION_40_L: usize = 2953;
    let (_root, _bucket, _admin, bob) = admin_and_bob().await;
    let (start, end) = ("https://", ":65535/x");
    let host: String = (0..MAX_ENDPOINT_CHARS - start.len() - end.len())
        .map(|index| if index % 64 == 63 { '.' } else { 'a' })
        .collect();
    let longest = BucketConfig {
        endpoint: format!("{start}{host}{end}"),
        bucket: "b".repeat(MAX_BUCKET_CHARS),
        region: "r".repeat(MAX_REGION_CHARS),
        access_key_id: "K".repeat(MAX_ACCESS_KEY_ID_CHARS),
        ..test_bucket_config()
    };
    longest.check_limits().unwrap();
    assert_eq!(longest.endpoint_url().unwrap().len(), MAX_ENDPOINT_CHARS);

    let mut code = bob.create_test_link_code().await.unwrap();
    let links = longest
        .connect(TEST_WORKSPACE_ID)
        .unwrap()
        .presign_link(
            &code.token,
            std::time::Duration::from_millis(LINK_CODE_LIFETIME_MS as u64),
            std::time::Duration::from_millis(ANSWER_LIFETIME_MS as u64),
        )
        .await
        .unwrap();
    code.request_url = links.request_url;
    code.answer_url = links.answer_url;

    let encoded = code.encode().unwrap();
    assert!(
        encoded.len() <= QR_CHARACTERS_AT_VERSION_40_L,
        "{} characters",
        encoded.len()
    );
    assert_eq!(encoded.len(), 2505);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_code_answers_one_request_only() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let read_early = posted_key(&bucket, &code).await;
    let first = ask_through(&code, &root.path().join("phone"), &bucket).await;
    let shown = bob.pending_link().await.unwrap().unwrap();

    // Another device, which read the key early, puts its request in the
    // slot afterwards.
    let _second = ask_with(&code, &read_early, &root.path().join("intruder"), &bucket).await;

    assert_eq!(bob.pending_link().await.unwrap().unwrap(), shown);
    assert!(shown.choices.contains(&code_on(&first, &bucket, &code).await));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_choices_stay_the_same_while_the_check_is_open() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let new = ask_through(&code, &root.path().join("phone"), &bucket).await;

    let shown = bob.pending_link().await.unwrap().unwrap();

    for _ in 0..3 {
        assert_eq!(bob.pending_link().await.unwrap().unwrap(), shown);
    }
    let real = code_on(&new, &bucket, &code).await;
    assert_eq!(shown.choices.iter().filter(|choice| **choice == real).count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_pick_ends_the_link_and_spends_the_code() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let new = ask_through(&code, &root.path().join("phone"), &bucket).await;
    let shown = bob.pending_link().await.unwrap().unwrap();
    let real = code_on(&new, &bucket, &code).await;
    let decoy = shown.choices.iter().find(|choice| **choice != real).unwrap();

    let refused = format!("{:#}", bob.confirm_link(decoy).await.unwrap_err());

    assert!(refused.contains("wasn't the number"), "{refused}");
    assert!(bob.confirm_link(&real).await.is_err(), "the code is spent");
    assert!(bob.pending_link().await.unwrap().is_none());
    assert!(
        matches!(answer(&bucket, &code).await, Answer::Stopped(_)),
        "the new device is told"
    );
    assert!(bob.state().store.pending_links().unwrap().is_empty());
    assert!(bob.state().store.device_changes().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn junk_in_the_request_slot_is_ignored_and_the_real_request_still_works() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    bucket
        .put_link_slot(&code.token, "request", b"junk".to_vec())
        .await
        .unwrap();

    assert_eq!(bob.pending_link().await.unwrap(), None);
    ask_through(&code, &root.path().join("phone"), &bucket).await;
    assert!(bob.pending_link().await.unwrap().is_some());
}

/// A request carrying another device's key package (and binding) is
/// treated as junk: no safety code or check is made from a key the device
/// doesn't hold, and the code stays open for the real request.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_with_another_devices_key_package_is_ignored() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let posted_key = posted_key(&bucket, &code).await;
    let link = device_link(&bob);
    let (enrollment, mut device_request) =
        DeviceEnrollment::begin(data_dir(&root.path().join("phone")), link.clone())
            .await
            .unwrap();
    let (_other, other_request) = DeviceEnrollment::begin(data_dir(&root.path().join("other")), link)
        .await
        .unwrap();
    device_request.key_package = other_request.key_package;
    device_request.binding = other_request.binding;
    let (request, _) = enrollment
        .link_request(&code, &device_request, Platform::Linux)
        .unwrap();
    bucket
        .put_link_slot(
            &code.token,
            "request",
            seal_link_request(&code, &posted_key, &request).unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(bob.pending_link().await.unwrap(), None);
    ask_through(&code, &root.path().join("real-phone"), &bucket).await;
    assert!(bob.pending_link().await.unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn none_of_these_ends_the_link_and_spends_the_code() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let new = ask_through(&code, &root.path().join("phone"), &bucket).await;
    bob.pending_link().await.unwrap().unwrap();
    let real = code_on(&new, &bucket, &code).await;

    bob.cancel_link().await.unwrap();

    assert!(bob.confirm_link(&real).await.is_err());
    assert!(bob.pending_link().await.unwrap().is_none());
    assert!(
        matches!(answer(&bucket, &code).await, Answer::Stopped(_)),
        "the new device is told"
    );
    assert!(bob.state().store.pending_links().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn linking_is_refused_before_any_code_when_the_person_has_five_devices() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    for index in 0..4 {
        link_device(
            &admin,
            &bob,
            &root.path().join(format!("device-{index}")),
            &bucket,
        )
        .await;
    }
    sync_all(&[&admin, &bob]).await;

    let refused = format!("{:#}", bob.create_test_link_code().await.unwrap_err());

    assert!(refused.contains("already have 5 devices"), "{refused}");
    assert!(bob.pending_link().await.unwrap().is_none());
}

/// `voucher`'s person links a new device in `dir`, which opens its
/// reading store from the hand-over.
pub(super) async fn reading_device(
    voucher: &Workspace,
    dir: &std::path::Path,
    bucket: &Bucket,
) -> (LinkCode, DeviceLinking<BucketLinkMailbox>, Workspace) {
    let (code, mut linking) = handed_over(voucher, dir, bucket).await;
    let reading = linking
        .wait_for_handover_with(&JoinCancel::new(), ReadingConnector::over(connector(bucket)))
        .await
        .unwrap();
    (code, linking, reading)
}

/// `voucher`'s person confirms a new device in `dir`, which has its
/// hand-over waiting.
pub(super) async fn handed_over(
    voucher: &Workspace,
    dir: &std::path::Path,
    bucket: &Bucket,
) -> (LinkCode, DeviceLinking<BucketLinkMailbox>) {
    let code = voucher.create_test_link_code().await.unwrap();
    let linking = begin_linking(&code, dir, bucket).await;
    voucher.pending_link().await.unwrap().unwrap();
    let Some(CheckOnNewDevice::Code(shown)) = linking.check_now().await.unwrap() else {
        panic!("the check answers this device");
    };
    voucher.confirm_link(&shown).await.unwrap();
    (code, linking)
}

fn has_message(member: &Workspace, channel: &str, text: &str) -> bool {
    member
        .messages(channel, None, 50)
        .unwrap()
        .iter()
        .any(|message| message.text == text)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_still_linking_stays_offline_when_asked_to_go_online() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let (_code, _linking, reading) = reading_device(&bob, &root.path().join("phone"), &bucket).await;

    reading.go_online().await.unwrap();

    assert!(reading.net().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_reads_what_was_handed_over_at_once_and_writes_nothing() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    admin.send_message(&general, "before the link", None).unwrap();
    sync_all(&[&admin, &bob]).await;

    let dir = root.path().join("phone");
    let (_code, _linking, reading) = reading_device(&bob, &dir, &bucket).await;
    reading.sync().await;

    assert_eq!(reading.status().error, None);
    assert!(has_message(&reading, &general, "before the link"));
    assert_ne!(reading.me(), bob.me());
    assert_eq!(reading.my_person(), bob.me());
    assert_eq!(
        reading.state().store.signing_keys().unwrap(),
        bob.state().store.signing_keys().unwrap(),
        "every pin comes with the hand-over"
    );
    let refused = format!("{:#}", reading.send_message(&general, "hello", None).unwrap_err());
    assert!(refused.contains("can read now"), "{refused}");
    let file = NewFile {
        name: "note.txt".into(),
        media_type: "text/plain".into(),
        source: FileSource::Bytes(b"hi".to_vec()),
    };
    let refused = format!(
        "{:#}",
        reading
            .send_files(&general, "", None, vec![file])
            .await
            .unwrap_err()
    );
    assert!(refused.contains("can read now"), "{refused}");
    assert_eq!(reading.state().store.last_seq(&reading.me()).unwrap(), 0);
}

/// Even past the app's own checks, the bucket a reading device holds
/// writes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_reading_devices_bucket_refuses_every_write() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let (code, _linking, reading) = reading_device(&bob, &root.path().join("phone"), &bucket).await;

    let reading_bucket = reading.bucket();
    assert!(
        reading_bucket
            .put_link_slot(&code.token, "request", b"x".to_vec())
            .await
            .is_err()
    );
    assert!(
        reading_bucket
            .delete_link_slot(&code.token, "answer")
            .await
            .is_err()
    );
    assert!(bucket.link_slot(&code.token, "answer").await.unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_with_keys_past_its_epoch_opens_nothing() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let (_code, mut linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    let mut handover = linking.handover_now().await.unwrap().unwrap();
    handover.history.epochs.push(KeyringEntry {
        epoch: handover.epoch + 1,
        key: [7; 32],
        members: Vec::new(),
    });

    let opened = linking
        .open_reading_from(handover, ReadingConnector::over(connector(&bucket)))
        .await;

    assert!(opened.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_missing_an_epoch_opens_nothing() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    admin.commit_keys_only().await.unwrap();
    bob.sync().await;
    let (_code, mut linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    let mut handover = linking.handover_now().await.unwrap().unwrap();
    let epochs = &mut handover.history.epochs;
    assert!(epochs.len() >= 3, "an epoch in between to leave out");
    epochs.remove(epochs.len() - 2);

    let opened = linking
        .open_reading_from(handover, ReadingConnector::over(connector(&bucket)))
        .await;

    let Err(error) = opened else {
        panic!("a hand-over missing an epoch opened");
    };
    let error = format!("{error:#}");
    assert!(error.contains("one entry per epoch"), "{error}");
}

/// The workspace's name comes with the hand-over, held to the limit a new
/// workspace's is.
#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_with_a_name_past_the_limit_opens_nothing() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let (_code, mut linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    let mut handover = linking.handover_now().await.unwrap().unwrap();
    assert_eq!(handover.workspace_name, TEST_WORKSPACE_NAME);
    handover.workspace_name = "w".repeat(crate::config::MAX_WORKSPACE_NAME_CHARS + 1);

    let opened = linking
        .open_reading_from(handover, ReadingConnector::over(connector(&bucket)))
        .await;

    let Err(error) = opened else {
        panic!("a hand-over with a name past the limit opened");
    };
    let error = format!("{error:#}");
    assert!(error.contains("name is too long"), "{error}");
}

/// What is written after the epoch handed over waits, unread and without an
/// error, until the device is added.
#[tokio::test(flavor = "multi_thread")]
async fn ops_past_the_handed_over_epoch_wait_unread() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    let (_code, _linking, reading) = reading_device(&bob, &root.path().join("phone"), &bucket).await;
    admin.commit_keys_only().await.unwrap();
    admin.send_message(&general, "after the hand-over", None).unwrap();
    admin.sync().await;

    reading.sync().await;

    assert_eq!(reading.status().error, None);
    assert!(!has_message(&reading, &general, "after the hand-over"));
}

/// The new device's side, as its app drives it.
async fn begin_linking(
    code: &LinkCode,
    dir: &std::path::Path,
    bucket: &Bucket,
) -> DeviceLinking<BucketLinkMailbox> {
    let mailbox = BucketLinkMailbox {
        bucket: bucket.clone(),
        token: code.token,
    };
    DeviceLinking::begin_with(data_dir(dir), code.clone(), Platform::Linux, mailbox)
        .await
        .unwrap()
}

/// The new device's enrollment, its store, MLS database and key, is gone.
fn assert_enrollment_gone(dir: &std::path::Path) {
    assert!(
        !dir.join(crate::workspace::STORE_FILE).exists(),
        "the enrollment's store is gone"
    );
    assert!(
        !dir.join(crate::workspace::MLS_FILE).exists(),
        "its MLS database is gone"
    );
    assert!(!dir.with_extension("key").exists(), "its key is gone");
}

fn linking_store_of(dir: &std::path::Path) -> std::path::PathBuf {
    let mut path = dir.as_os_str().to_owned();
    path.push(".linking");
    path.into()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_links_from_its_own_side_and_keeps_what_it_typed_while_reading() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    admin.send_message(&general, "before the link", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    let dir = root.path().join("phone");
    let code = bob.create_test_link_code().await.unwrap();
    let mut linking = begin_linking(&code, &dir, &bucket).await;
    let cancel = JoinCancel::new();

    let choices = bob.pending_link().await.unwrap().unwrap().choices;
    let CheckOnNewDevice::Code(shown) = linking.wait_for_check(&cancel).await.unwrap() else {
        panic!("the check answers this device");
    };
    assert!(choices.contains(&shown));
    bob.confirm_link(&shown).await.unwrap();
    let reading = linking
        .wait_for_handover_with(&cancel, ReadingConnector::over(connector(&bucket)))
        .await
        .unwrap();
    reading.sync().await;
    let before = reading
        .messages(&general, None, 50)
        .unwrap()
        .into_iter()
        .find(|message| message.text == "before the link")
        .unwrap();
    reading.mark_read(&general, &before.id).unwrap();
    reading.set_draft(&general, "typed while reading").unwrap();
    bob.sync().await;
    admin.sync().await;

    let phone = linking
        .wait_until_added_with(reading, &cancel, connector(&bucket), Networking::Offline)
        .await
        .unwrap();

    sync_all(&[&admin, &bob, &phone]).await;
    assert!(
        phone
            .drafts()
            .unwrap()
            .iter()
            .any(|draft| draft.text == "typed while reading")
    );
    let channel = phone
        .channels()
        .unwrap()
        .into_iter()
        .find(|channel| channel.id == general)
        .unwrap();
    let read = channel.last_read.unwrap();
    assert_eq!((read.lamport, read.device), (before.lamport, before.device));
    assert_eq!(phone.state().store.person_of(&phone.me()).unwrap(), bob.me());
    phone.send_message(&general, "sent once added", None).unwrap();
    assert!(!linking_store_of(&dir).exists(), "the reading store is gone");
    let me = phone.me();
    drop(phone);
    let reopened = Workspace::open_with(&data_dir(&dir), connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    assert_eq!(
        reopened.me(),
        me,
        "deleting the reading store kept this device's key"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_refusal_wipes_both_stores_on_the_new_device() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let code = bob.create_test_link_code().await.unwrap();
    let mut linking = begin_linking(&code, &dir, &bucket).await;
    let cancel = JoinCancel::new();
    bob.pending_link().await.unwrap().unwrap();
    let CheckOnNewDevice::Code(shown) = linking.wait_for_check(&cancel).await.unwrap() else {
        panic!("the check answers this device");
    };
    bob.confirm_link(&shown).await.unwrap();
    let reading = linking
        .wait_for_handover_with(&cancel, ReadingConnector::over(connector(&bucket)))
        .await
        .unwrap();
    // The person stops the link from their other device before it is added.
    bob.write(Op::DeviceChange {
        change: DeviceChange::Remove {
            devices: vec![reading.me()],
        },
    })
    .unwrap();
    bob.sync().await;
    admin.sync().await;

    let Err(refused) = linking
        .wait_until_added_with(reading, &cancel, connector(&bucket), Networking::Offline)
        .await
    else {
        panic!("the link was cancelled");
    };

    assert!(matches!(
        refused.downcast_ref::<LinkRefused>(),
        Some(LinkRefused(Reason::Cancelled))
    ));
    assert!(!linking_store_of(&dir).exists());
    assert!(!Workspace::exists(&dir));
    assert_enrollment_gone(&dir);
}

/// Someone with the bucket keys, even one who can forge the admin's Ed25519
/// signatures, can't make the new device give up, nor hand MLS a welcome.
#[tokio::test(flavor = "multi_thread")]
async fn an_outcome_or_welcome_the_admin_did_not_sign_is_ignored() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let code = bob.create_test_link_code().await.unwrap();
    let mut linking = begin_linking(&code, &dir, &bucket).await;
    let cancel = JoinCancel::new();
    bob.pending_link().await.unwrap().unwrap();
    let CheckOnNewDevice::Code(shown) = linking.wait_for_check(&cancel).await.unwrap() else {
        panic!("the check answers this device");
    };
    bob.confirm_link(&shown).await.unwrap();
    let reading = linking
        .wait_for_handover_with(&cancel, ReadingConnector::over(connector(&bucket)))
        .await
        .unwrap();
    let forgers = [
        crate::signing::SigningKeys::derive(&bob.inner.identity).unwrap(),
        crate::signing::SigningKeys::forged(&admin.inner.identity, &iroh::SecretKey::generate()),
    ];
    for forger in &forgers {
        let welcome = crate::membership::admin::DeviceWelcome {
            welcome: vec![1; 64],
            sealed_grant: vec![2; 64],
            map_digest: [3; 32],
        };
        let forged = SignedWelcome::sign(forger, &code.workspace_id, &code.token, &reading.me(), &welcome)
            .unwrap()
            .encode()
            .unwrap();
        bucket
            .put_link_reply(&code.token, &reading.me(), "welcome", forged)
            .await
            .unwrap();
        let outcome = Outcome {
            token: code.token,
            device: reading.me(),
            certificate_hash: [0; 32],
            reason: Reason::Cancelled,
        };
        let forged = SignedOutcome::sign(forger, &code.workspace_id, outcome)
            .unwrap()
            .encode()
            .unwrap();
        bucket
            .put_link_reply(&code.token, &reading.me(), "outcome", forged)
            .await
            .unwrap();

        assert!(linking.added_now(&reading).await.unwrap().is_none());
        assert!(linking_store_of(&dir).exists());
    }
}

/// Nor can they make the voucher end the link and write a removal for the
/// device: the admin's app still adds it.
#[tokio::test(flavor = "multi_thread")]
async fn the_voucher_ignores_an_outcome_the_admin_did_not_sign() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let mut linking = begin_linking(&code, &root.path().join("phone"), &bucket).await;
    let cancel = JoinCancel::new();
    bob.pending_link().await.unwrap().unwrap();
    let CheckOnNewDevice::Code(shown) = linking.wait_for_check(&cancel).await.unwrap() else {
        panic!("the check answers this device");
    };
    bob.confirm_link(&shown).await.unwrap();
    let device = linking.request_device();
    let link = bob.state().store.pending_links().unwrap().remove(0);
    let certificate_hash = link.certificate.certificate.hash().unwrap();
    let forgers = [
        crate::signing::SigningKeys::derive(&bob.inner.identity).unwrap(),
        crate::signing::SigningKeys::forged(&admin.inner.identity, &iroh::SecretKey::generate()),
    ];
    for forger in &forgers {
        let outcome = Outcome {
            token: code.token,
            device,
            certificate_hash,
            reason: Reason::Cancelled,
        };
        let forged = SignedOutcome::sign(forger, &code.workspace_id, outcome)
            .unwrap()
            .encode()
            .unwrap();
        bucket
            .put_link_reply(&code.token, &device, "outcome", forged)
            .await
            .unwrap();

        bob.sync().await;

        assert!(!bob.has_asked_to_remove(&device).unwrap());
        assert!(!bob.state().store.pending_links().unwrap()[0].is_refused);
    }
    admin.sync().await;
    assert!(admin.state().store.was_ever_member(&device).unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_whose_code_someone_else_used_is_told_so() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let linking = begin_linking(&code, &root.path().join("phone"), &bucket).await;
    // The intruder's request came after this device's, so it is the one in
    // the slot when the person's device opens it.
    let _intruder = ask_through(&code, &root.path().join("intruder"), &bucket).await;
    bob.pending_link().await.unwrap().unwrap();

    assert_eq!(
        linking.check_now().await.unwrap(),
        Some(CheckOnNewDevice::SomeoneElse)
    );
}

/// A device that starts only once the code was used finds its key gone,
/// and is told who used it before it keeps anything.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_starting_after_someone_else_used_its_code_is_told_so() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let code = bob.create_test_link_code().await.unwrap();
    let _intruder = ask_through(&code, &root.path().join("intruder"), &bucket).await;
    bob.pending_link().await.unwrap().unwrap();
    let mailbox = BucketLinkMailbox {
        bucket: bucket.clone(),
        token: code.token,
    };

    let refused = DeviceLinking::begin_with(data_dir(&dir), code.clone(), Platform::Linux, mailbox).await;

    let refused = format!("{:#}", refused.err().expect("refused"));
    assert!(refused.contains("Someone else used this code"), "{refused}");
    assert!(!linking_store_of(&dir).exists());
    assert_enrollment_gone(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn junk_in_the_answer_slot_does_not_end_the_link() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let linking = begin_linking(&code, &root.path().join("phone"), &bucket).await;
    bucket
        .put_link_slot(&code.token, "answer", b"junk".to_vec())
        .await
        .unwrap();

    assert_eq!(linking.check_now().await.unwrap(), None);
    bob.pending_link().await.unwrap().unwrap();
    assert!(matches!(
        linking.check_now().await.unwrap(),
        Some(CheckOnNewDevice::Code(_))
    ));
}

async fn resume(
    dir: &std::path::Path,
    bucket: &Bucket,
) -> anyhow::Result<Option<ResumedLink<BucketLinkMailbox>>> {
    let mailbox_bucket = bucket.clone();
    DeviceLinking::resume_with(
        data_dir(dir),
        move |code| BucketLinkMailbox {
            bucket: mailbox_bucket,
            token: code.token,
        },
        ReadingConnector::over(connector(bucket)),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_restarted_before_the_hand_over_picks_its_link_up() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (_code, linking) = handed_over(&bob, &dir, &bucket).await;
    drop(linking);

    let Some(ResumedLink::Waiting(mut linking)) = resume(&dir, &bucket).await.unwrap() else {
        panic!("the link waits for its hand-over");
    };

    assert_eq!(
        linking.check_now().await.unwrap(),
        Some(CheckOnNewDevice::Confirmed)
    );
    let cancel = JoinCancel::new();
    let reading = linking
        .wait_for_handover_with(&cancel, ReadingConnector::over(connector(&bucket)))
        .await
        .unwrap();
    bob.sync().await;
    admin.sync().await;
    let phone = linking
        .wait_until_added_with(reading, &cancel, connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    assert_eq!(phone.state().store.person_of(&phone.me()).unwrap(), bob.me());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_device_restarted_while_reading_reads_again_and_finishes() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    admin.send_message(&general, "before the link", None).unwrap();
    sync_all(&[&admin, &bob]).await;
    let dir = root.path().join("phone");
    let (_code, linking, reading) = reading_device(&bob, &dir, &bucket).await;
    reading.sync().await;
    reading.set_draft(&general, "typed before the restart").unwrap();
    drop(reading);
    drop(linking);

    let Some(ResumedLink::Reading(linking, reading)) = resume(&dir, &bucket).await.unwrap() else {
        panic!("the link reads again");
    };
    reading.sync().await;

    assert!(has_message(&reading, &general, "before the link"));
    assert!(!reading.status().removed, "not yet added isn't removed");
    bob.sync().await;
    admin.sync().await;
    let phone = linking
        .wait_until_added_with(
            reading,
            &JoinCancel::new(),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();
    sync_all(&[&admin, &bob, &phone]).await;
    assert!(
        phone
            .drafts()
            .unwrap()
            .iter()
            .any(|draft| draft.text == "typed before the restart")
    );
}

/// MLS spends the device's key as it reads the welcome, so a join that
/// stopped partway can't run again: both stores go, and it says so (R4).
#[tokio::test(flavor = "multi_thread")]
async fn a_join_that_stopped_partway_wipes_both_stores_and_says_link_again() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (_code, linking, reading) = reading_device(&bob, &dir, &bucket).await;
    bob.sync().await;
    admin.sync().await;
    STOPS_BEFORE_JOINING
        .lock()
        .unwrap()
        .push(data_dir(&dir).linking().path);
    let stopped = linking
        .wait_until_added_with(
            reading,
            &JoinCancel::new(),
            connector(&bucket),
            Networking::Offline,
        )
        .await;
    assert!(stopped.is_err(), "stopped as the app would, just before joining");

    let Err(error) = resume(&dir, &bucket).await else {
        panic!("a join that began can't be picked up");
    };

    assert!(format!("{error:#}").contains("Link again"), "{error:#}");
    assert!(!linking_store_of(&dir).exists());
    assert_enrollment_gone(&dir);
    assert!(resume(&dir, &bucket).await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_not_added_within_a_week_is_wiped_on_restart() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (_code, linking, reading) = reading_device(&bob, &dir, &bucket).await;
    drop(reading);
    drop(linking);
    backdate_link(&data_dir(&dir).linking(), LINKING_LIFETIME_MS)
        .await
        .unwrap();

    let Err(error) = resume(&dir, &bucket).await else {
        panic!("a week-old link isn't picked up");
    };

    assert!(format!("{error:#}").contains("within a week"), "{error:#}");
    assert!(!linking_store_of(&dir).exists());
    assert_enrollment_gone(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_with_no_link_resumes_nothing() {
    let root = tempfile::tempdir().unwrap();

    assert!(
        resume(&root.path().join("phone"), &memory_bucket())
            .await
            .unwrap()
            .is_none()
    );
}

/// The one-time secret goes once the hand-over opens: a hand-over put up
/// again later opens nothing.
#[tokio::test(flavor = "multi_thread")]
async fn the_one_time_secret_is_gone_once_the_hand_over_opens() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (_code, linking, reading) = reading_device(&bob, &dir, &bucket).await;

    assert!(linking.handover_now().await.is_err());
    drop(reading);
    drop(linking);
    let Some(ResumedLink::Reading(linking, _reading)) = resume(&dir, &bucket).await.unwrap() else {
        panic!("the link reads again");
    };
    assert!(linking.handover_now().await.is_err());
}

/// The app stopped after the join, before the reading store was deleted:
/// the next start deletes it and its key, and the workspace opens with its
/// own key and the drafts it carried.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_after_the_join_deletes_only_the_reading_store() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let general = channel_id(&admin, "general");
    sync_all(&[&admin, &bob]).await;
    let dir = root.path().join("phone");
    let (_code, linking, reading) = reading_device(&bob, &dir, &bucket).await;
    reading.sync().await;
    reading.set_draft(&general, "typed while reading").unwrap();
    bob.sync().await;
    admin.sync().await;
    let linking_dir = data_dir(&dir).linking();
    STOPS_BEFORE_FORGETTING_READING
        .lock()
        .unwrap()
        .push(linking_dir.path.clone());
    let phone = linking
        .wait_until_added_with(
            reading,
            &JoinCancel::new(),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();
    let me = phone.me();
    drop(phone);
    assert!(linking_store_of(&dir).exists(), "the stop left the reading store");
    let linking_key = dir.with_extension("key.linking");
    assert!(linking_key.exists());

    assert!(resume(&dir, &bucket).await.unwrap().is_none());

    assert!(!linking_store_of(&dir).exists());
    assert!(!linking_key.exists(), "the reading store's key is gone");
    assert!(dir.with_extension("key").exists(), "the real key is untouched");
    let reopened = Workspace::open_with(&data_dir(&dir), connector(&bucket), Networking::Offline)
        .await
        .unwrap();
    assert_eq!(reopened.me(), me);
    reopened.sync().await;
    assert!(
        reopened
            .drafts()
            .unwrap()
            .iter()
            .any(|draft| draft.text == "typed while reading")
    );
}

fn edit_pending_link(voucher: &Workspace, change: impl FnOnce(&mut crate::storage::PendingLink)) {
    let store = &voucher.state().store;
    let mut link = store.pending_links().unwrap().remove(0);
    change(&mut link);
    store.put_pending_link(&link).unwrap();
}

fn links_asked_by(member: &Workspace, voucher: &Workspace) -> usize {
    member
        .state()
        .store
        .device_changes()
        .unwrap()
        .iter()
        .filter(|change| change.author == voucher.me() && matches!(change.change, DeviceChange::Link { .. }))
        .count()
}

/// A restart between saving the confirmed link and putting the hand-over
/// up leaves the hand-over to the next pass.
#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_left_undone_is_put_up_by_the_next_pass() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let (code, linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    let handover = bucket.link_slot(&code.token, "answer").await.unwrap().unwrap();
    bucket
        .put_link_slot(&code.token, "answer", b"lost".to_vec())
        .await
        .unwrap();
    edit_pending_link(&bob, |link| link.is_handed_over = false);

    bob.sync().await;

    assert_ne!(
        bucket.link_slot(&code.token, "answer").await.unwrap().unwrap(),
        b"lost".as_slice()
    );
    assert!(linking.handover_now().await.unwrap().is_some());
    assert!(bob.state().store.pending_links().unwrap()[0].is_handed_over);
    assert_eq!(links_asked_by(&bob, &bob), 1, "the link is asked for once");
    drop(handover);
}

/// The admin's app saw the certificate only after it went stale: the
/// voucher vouches again for the same device, and it is added.
#[tokio::test(flavor = "multi_thread")]
async fn a_stale_certificate_is_vouched_for_again_and_the_device_added() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let (_code, linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    for _ in 0..5 {
        admin.commit_keys_only().await.unwrap();
    }
    bob.sync().await;
    admin.sync().await;
    let device = bob.state().store.pending_links().unwrap()[0].request.device;
    assert!(
        !admin.state().mls.is_member(&device).unwrap(),
        "refused as stale first"
    );

    bob.sync().await;
    // The new link goes out with the next push.
    bob.sync().await;
    admin.sync().await;

    assert!(admin.state().mls.is_member(&device).unwrap());
    assert_eq!(links_asked_by(&admin, &bob), 2);
    drop(linking);
}

/// Not after the person removed it: a stale link for a device they took
/// back is never asked for again.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_the_person_removed_is_not_vouched_for_again() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let (_code, _linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    let device = bob.state().store.pending_links().unwrap()[0].request.device;
    for _ in 0..5 {
        admin.commit_keys_only().await.unwrap();
    }
    bob.sync().await;
    admin.sync().await;
    bob.write(Op::DeviceChange {
        change: DeviceChange::Remove {
            devices: vec![device],
        },
    })
    .unwrap();

    bob.sync().await;
    admin.sync().await;

    assert!(!admin.state().mls.is_member(&device).unwrap());
    assert_eq!(links_asked_by(&admin, &bob), 1);
    assert!(bob.state().store.pending_links().unwrap()[0].is_refused);
}

/// Once the device is added and the answer link has run out, the link's
/// slots go and the record ends.
#[tokio::test(flavor = "multi_thread")]
async fn once_the_device_is_added_its_link_slots_go_and_the_record_ends() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let (code, linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    bob.sync().await;
    admin.sync().await;

    bob.sync().await;

    // The new device may not have fetched its hand-over yet: it stays while
    // the answer link works.
    assert!(linking.handover_now().await.unwrap().is_some());
    edit_pending_link(&bob, |link| link.answer_until_ms = 0);
    bob.sync().await;
    assert!(bob.state().store.pending_links().unwrap().is_empty());
    assert!(bucket.link_slot(&code.token, "request").await.unwrap().is_none());
    assert!(bucket.link_slot(&code.token, "answer").await.unwrap().is_none());
}

/// A hand-over that never went up while the new device could read it:
/// the voucher cancels the link, so no device that can't join is added.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_whose_hand_over_never_went_up_in_time_is_cancelled() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let (code, _linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    let device = bob.state().store.pending_links().unwrap()[0].request.device;
    edit_pending_link(&bob, |link| {
        link.is_handed_over = false;
        link.answer_until_ms = 0;
    });

    bob.sync().await;
    // The cancellation goes out with the next push, before the admin's app
    // has seen the link.
    bob.sync().await;
    admin.sync().await;

    assert!(!admin.state().mls.is_member(&device).unwrap());
    let outcome = bucket
        .link_reply(&code.token, &device, "outcome")
        .await
        .unwrap()
        .unwrap();
    let signed = SignedOutcome::decode(&outcome).unwrap();
    let read = signed
        .read(&code.admin_signer(), &code.workspace_id, &code.token, &device)
        .unwrap();
    assert_eq!(read.reason, Reason::Cancelled);
}

/// A refused link's outcome stays for the new device to read until the
/// voucher's record ends; then it and the slots go.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_links_outcome_stays_until_the_record_ends() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let (code, _linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    let device = bob.state().store.pending_links().unwrap()[0].request.device;
    bob.write(Op::DeviceChange {
        change: DeviceChange::Remove {
            devices: vec![device],
        },
    })
    .unwrap();
    bob.sync().await;
    admin.sync().await;

    bob.sync().await;

    assert!(bob.state().store.pending_links().unwrap()[0].is_refused);
    assert!(
        bucket
            .link_reply(&code.token, &device, "outcome")
            .await
            .unwrap()
            .is_some()
    );
    edit_pending_link(&bob, |link| link.until_ms = 0);
    bob.sync().await;
    assert!(bob.state().store.pending_links().unwrap().is_empty());
    assert!(
        bucket
            .link_reply(&code.token, &device, "outcome")
            .await
            .unwrap()
            .is_none()
    );
    assert!(bucket.link_slot(&code.token, "answer").await.unwrap().is_none());
}

/// Once the answer link has run out, nobody can read the slots: they go,
/// once, while the record waits for the admin's app.
#[tokio::test(flavor = "multi_thread")]
async fn the_link_slots_go_once_the_answer_link_runs_out() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let (code, _linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    edit_pending_link(&bob, |link| link.answer_until_ms = 0);

    bob.sync().await;

    assert!(bucket.link_slot(&code.token, "request").await.unwrap().is_none());
    assert!(bucket.link_slot(&code.token, "answer").await.unwrap().is_none());
    let link = &bob.state().store.pending_links().unwrap()[0];
    assert!(link.are_slots_deleted && !link.is_refused);
}

/// Makes every code `voucher` showed look as if its answer link ran out.
fn run_out_shown_codes(voucher: &Workspace) {
    voucher
        .state()
        .store
        .execute_for_test("UPDATE shown_link_codes SET answer_until_ms = 0");
}

/// A code nobody confirmed leaves nothing in the bucket: its key, the
/// request a new device posted and the stop go once its answer link has
/// run out, and not before.
#[tokio::test(flavor = "multi_thread")]
async fn an_unconfirmed_codes_slots_go_once_its_answer_link_runs_out() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let _new = ask_through(&code, &root.path().join("phone"), &bucket).await;
    bob.pending_link().await.unwrap().unwrap();
    bob.cancel_link().await.unwrap();

    bob.sync().await;
    assert!(bucket.link_slot(&code.token, "request").await.unwrap().is_some());
    assert!(matches!(answer(&bucket, &code).await, Answer::Stopped(_)));
    run_out_shown_codes(&bob);
    bob.sync().await;

    assert!(bucket.link_slot(&code.token, "request").await.unwrap().is_none());
    assert!(bucket.link_slot(&code.token, "answer").await.unwrap().is_none());
    assert_eq!(bob.state().store.shown_link_code_count().unwrap(), 0);
}

/// A restart ends a code, but not the clearing of its slots.
#[tokio::test(flavor = "multi_thread")]
async fn a_codes_slots_go_even_after_a_restart() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    drop(bob);
    let bob = Workspace::open_with(
        &data_dir(&root.path().join("bob")),
        connector(&bucket),
        Networking::Offline,
    )
    .await
    .unwrap();

    bob.sync().await;
    assert!(bucket.link_slot(&code.token, "answer").await.unwrap().is_some());
    run_out_shown_codes(&bob);
    bob.sync().await;

    assert!(bucket.link_slot(&code.token, "answer").await.unwrap().is_none());
}

/// A code is noted before its key goes up, so a device that stops right
/// after the put still clears it.
#[tokio::test(flavor = "multi_thread")]
async fn a_code_is_noted_before_its_key_goes_up() {
    let (_root, _bucket, _admin, bob) = admin_and_bob().await;
    let writable = bob.bucket();
    *bob.inner.bucket.write().unwrap() =
        crate::transport::bucket::read_only::ReadingBucket::over(writable).into_bucket();

    assert!(bob.create_test_link_code().await.is_err());

    assert_eq!(bob.state().store.shown_link_code_count().unwrap(), 1);
}

/// A stop the person puts up after the code's slots were cleared (the
/// dialog stayed open past the answer link) is cleared too.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_put_up_after_the_clearing_is_cleared_too() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let _new = ask_through(&code, &root.path().join("phone"), &bucket).await;
    bob.pending_link().await.unwrap().unwrap();
    run_out_shown_codes(&bob);
    bob.sync().await;
    assert!(bucket.link_slot(&code.token, "answer").await.unwrap().is_none());

    bob.cancel_link().await.unwrap();
    assert!(matches!(answer(&bucket, &code).await, Answer::Stopped(_)));
    run_out_shown_codes(&bob);
    bob.sync().await;

    assert!(bucket.link_slot(&code.token, "answer").await.unwrap().is_none());
}

/// Clearing run-out codes holds up no confirmed link: it runs after the
/// pass over them, not inside it, and holds the codes one at a time.
#[tokio::test(flavor = "multi_thread")]
async fn clearing_link_codes_doesnt_hold_up_confirmed_links() {
    let (_root, _bucket, _admin, bob) = admin_and_bob().await;
    bob.create_test_link_code().await.unwrap();
    bob.create_test_link_code().await.unwrap();
    run_out_shown_codes(&bob);
    let (paused, wait_paused) = std::sync::mpsc::channel();
    let (resume, wait_resume) = std::sync::mpsc::channel();
    *bob.inner.code_clearing_pause.lock().unwrap() = Some((paused, wait_resume));
    let clearing = {
        let bob = bob.clone();
        tokio::spawn(async move { bob.sync().await })
    };
    tokio::task::spawn_blocking(move || wait_paused.recv().unwrap())
        .await
        .unwrap();

    let is_links_lock_free = bob.inner.pending_links_lock.try_lock().is_ok();
    resume.send(()).unwrap();
    clearing.await.unwrap();

    assert!(is_links_lock_free);
    assert_eq!(bob.state().store.shown_link_code_count().unwrap(), 0);
}

/// A stop put up while the clearing of its code is under way, between
/// deleting the slots and forgetting the code, is cleared too: it waits for
/// the clearing to finish, and notes the code again.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_put_up_during_the_clearing_is_cleared_too() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let _new = ask_through(&code, &root.path().join("phone"), &bucket).await;
    bob.pending_link().await.unwrap().unwrap();
    run_out_shown_codes(&bob);
    let (paused, wait_paused) = std::sync::mpsc::channel();
    let (resume, wait_resume) = std::sync::mpsc::channel();
    *bob.inner.code_clearing_pause.lock().unwrap() = Some((paused, wait_resume));
    let clearing = {
        let bob = bob.clone();
        tokio::spawn(async move { bob.sync().await })
    };
    tokio::task::spawn_blocking(move || wait_paused.recv().unwrap())
        .await
        .unwrap();
    assert!(bucket.link_slot(&code.token, "answer").await.unwrap().is_none());

    let mut cancelling = {
        let bob = bob.clone();
        tokio::spawn(async move { bob.cancel_link().await })
    };
    // Unless it waits for the clearing, the stop goes up now.
    let early = tokio::time::timeout(std::time::Duration::from_secs(2), &mut cancelling).await;
    resume.send(()).unwrap();
    clearing.await.unwrap();
    match early {
        Ok(cancelled) => cancelled.unwrap().unwrap(),
        Err(_) => cancelling.await.unwrap().unwrap(),
    }
    assert!(matches!(answer(&bucket, &code).await, Answer::Stopped(_)));
    run_out_shown_codes(&bob);
    bob.sync().await;

    assert!(bucket.link_slot(&code.token, "answer").await.unwrap().is_none());
}

/// Passes while the answer link works leave a code's slots alone: a new
/// device still reads the key, asks, reads its check and its hand-over.
#[tokio::test(flavor = "multi_thread")]
async fn clearing_never_cuts_off_a_link_in_progress() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    bob.sync().await;
    let linking = begin_linking(&code, &root.path().join("phone"), &bucket).await;
    bob.sync().await;
    bob.pending_link().await.unwrap().unwrap();
    bob.sync().await;
    let Some(CheckOnNewDevice::Code(shown)) = linking.check_now().await.unwrap() else {
        panic!("the check answers this device");
    };

    bob.confirm_link(&shown).await.unwrap();
    bob.sync().await;

    assert!(linking.handover_now().await.unwrap().is_some());
}

/// A device notes only so many codes at once: a new one is refused, with
/// the reason, until older ones are cleared.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_code_is_refused_while_too_many_wait_to_be_cleared() {
    let (_root, _bucket, _admin, bob) = admin_and_bob().await;
    for _ in 0..crate::storage::MAX_SHOWN_LINK_CODES {
        bob.create_test_link_code().await.unwrap();
    }

    let refused = format!("{:#}", bob.create_test_link_code().await.unwrap_err());

    assert!(
        refused.contains("You've made many link codes recently. Try again in an hour."),
        "{refused}"
    );
    run_out_shown_codes(&bob);
    bob.sync().await;
    bob.create_test_link_code().await.unwrap();
}

/// The admin's app added the device before the cancellation arrived: it
/// never got its hand-over, so it can never join, and it is removed.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_added_without_its_hand_over_is_removed() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let (_code, _linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    let device = bob.state().store.pending_links().unwrap()[0].request.device;
    bob.sync().await;
    admin.sync().await;
    assert!(admin.state().mls.is_member(&device).unwrap());
    edit_pending_link(&bob, |link| {
        link.is_handed_over = false;
        link.answer_until_ms = 0;
    });

    bob.sync().await;
    bob.sync().await;
    admin.sync().await;

    assert!(!admin.state().mls.is_member(&device).unwrap());
    bob.sync().await;
    assert!(bob.state().store.pending_links().unwrap().is_empty());
}

/// The device that linked another knows what it runs on.
#[tokio::test(flavor = "multi_thread")]
async fn the_voucher_shows_the_platform_of_the_device_it_linked() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let (_code, _linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    bob.sync().await;
    admin.sync().await;
    bob.sync().await;

    let devices = bob.my_devices().unwrap();

    assert_eq!(devices[1].platform, Some(Platform::Linux));
    assert_eq!(admin.my_devices().unwrap()[0].platform, None);
}

/// A link one of your devices asked for shows on your other devices, and
/// to nobody else.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_from_one_of_your_devices_shows_a_notice_on_the_others_only() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &phone]).await;
    let (_code, _linking) = handed_over(&bob, &root.path().join("tablet"), &bucket).await;
    let tablet = bob.state().store.pending_links().unwrap()[0].request.device;

    sync_all(&[&bob, &phone, &admin]).await;

    let notices = phone.device_notices().unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].device, crate::views::member_id(&tablet));
    assert_eq!(notices[0].kind, crate::views::DeviceNoticeKind::Linked);
    assert!(!notices[0].is_seen);
    assert!(
        bob.device_notices().unwrap().is_empty(),
        "not on the device that linked it"
    );
    assert!(admin.device_notices().unwrap().is_empty());

    phone.mark_device_notices_seen().unwrap();
    phone.state().store.rebuild_views(phone.apply_context()).unwrap();
    let notices = phone.device_notices().unwrap();
    assert_eq!(notices.len(), 1, "a rebuild notes it once");
    assert!(notices[0].is_seen, "and keeps it seen");
}

/// A device still waiting a week after it began wipes what it holds, even
/// while its app stays open.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_not_added_within_a_week_is_wiped_while_waiting() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (_code, mut linking, reading) = reading_device(&bob, &dir, &bucket).await;
    linking.backdate(LINKING_LIFETIME_MS);

    let Err(error) = linking
        .wait_until_added_with(
            reading,
            &JoinCancel::new(),
            connector(&bucket),
            Networking::Offline,
        )
        .await
    else {
        panic!("a week-old link isn't waited on");
    };

    assert!(format!("{error:#}").contains("within a week"), "{error:#}");
    assert!(!linking_store_of(&dir).exists());
    assert_enrollment_gone(&dir);
}

/// "Not you? Remove it": a stolen phone links a stranger's tablet; the
/// person's first device sees it as linking, removes it, and the link is
/// refused, never added.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_still_linking_can_be_removed_from_another_of_your_devices() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &phone]).await;
    let (code, _linking) = handed_over(&phone, &root.path().join("tablet"), &bucket).await;
    let tablet = phone.state().store.pending_links().unwrap()[0].request.device;
    phone.sync().await;
    bob.sync().await;

    assert_eq!(
        bob.device_notices().unwrap()[0].device,
        crate::views::member_id(&tablet)
    );
    let linking = bob
        .my_devices()
        .unwrap()
        .into_iter()
        .find(|device| device.id == crate::views::member_id(&tablet))
        .unwrap();
    assert!(linking.is_linking);
    bob.remove_my_device(&linking.id).await.unwrap();
    bob.sync().await;
    admin.sync().await;

    assert!(!admin.state().mls.is_member(&tablet).unwrap());
    let outcome = bucket
        .link_reply(&code.token, &tablet, "outcome")
        .await
        .unwrap()
        .unwrap();
    let signed = SignedOutcome::decode(&outcome).unwrap();
    let read = signed
        .read(&code.admin_signer(), &code.workspace_id, &code.token, &tablet)
        .unwrap();
    assert_eq!(read.reason, Reason::Cancelled);
}

/// A wrong pick tells the new device the link stopped: it wipes what it
/// holds and says so, rather than waiting an hour.
#[tokio::test(flavor = "multi_thread")]
async fn the_new_device_is_told_when_the_person_picks_another_number() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let code = bob.create_test_link_code().await.unwrap();
    let mut linking = begin_linking(&code, &dir, &bucket).await;
    let choices = bob.pending_link().await.unwrap().unwrap().choices;
    let Some(CheckOnNewDevice::Code(shown)) = linking.check_now().await.unwrap() else {
        panic!("the check answers this device");
    };
    let decoy = choices.iter().find(|choice| **choice != shown).unwrap();
    assert!(bob.confirm_link(decoy).await.is_err());

    let Err(error) = linking.wait_for_check(&JoinCancel::new()).await else {
        panic!("the link stopped");
    };

    assert!(matches!(
        error.downcast_ref::<LinkRefused>(),
        Some(LinkRefused(Reason::Cancelled))
    ));
    assert!(!linking_store_of(&dir).exists());
    assert_enrollment_gone(&dir);
}

/// A stop the voucher didn't sign for this device is junk.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_for_another_device_is_ignored() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let linking = begin_linking(&code, &root.path().join("phone"), &bucket).await;
    let stranger = iroh::SecretKey::generate().public();
    let stop =
        crate::membership::handover::SignedStop::sign(&bob.inner.signing_keys, &code, &stranger).unwrap();
    bucket
        .put_link_slot(&code.token, "answer", Answer::Stopped(stop).encode().unwrap())
        .await
        .unwrap();

    assert_eq!(linking.check_now().await.unwrap(), None);
}

// Rules the review asked to pin down.

/// Two links the admin's app added count as members, not also as links
/// waiting: a third code is still allowed.
#[tokio::test(flavor = "multi_thread")]
async fn links_already_added_do_not_count_twice_before_a_new_code() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    for name in ["phone", "tablet"] {
        let (_code, _linking) = handed_over(&bob, &root.path().join(name), &bucket).await;
        bob.sync().await;
        admin.sync().await;
        bob.sync().await;
    }
    assert_eq!(
        bob.state().store.pending_links().unwrap().len(),
        2,
        "kept while the answer link works"
    );
    let other = link_device(&admin, &bob, &root.path().join("watch"), &bucket).await;
    sync_all(&[&admin, &bob, &other]).await;

    assert!(
        bob.create_test_link_code().await.is_ok(),
        "four devices and nothing waiting"
    );
}

/// A refused link is a try for the day, not a device.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_link_counts_as_a_try_but_not_as_a_device() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    for index in 0..3 {
        link_device(
            &admin,
            &bob,
            &root.path().join(format!("linked-{index}")),
            &bucket,
        )
        .await;
    }
    sync_all(&[&admin, &bob]).await;
    let (_code, _linking) = handed_over(&bob, &root.path().join("refused"), &bucket).await;
    let device = bob.state().store.pending_links().unwrap()[0].request.device;
    bob.write(Op::DeviceChange {
        change: DeviceChange::Remove {
            devices: vec![device],
        },
    })
    .unwrap();
    bob.sync().await;
    admin.sync().await;
    bob.sync().await;
    assert!(bob.state().store.pending_links().unwrap()[0].is_refused);

    assert!(
        bob.create_test_link_code().await.is_ok(),
        "four devices, the refused link not one"
    );
}

/// A link confirmed but not yet added counts as a device.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_waiting_for_the_admins_app_counts_as_a_device() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    for index in 0..3 {
        link_device(
            &admin,
            &bob,
            &root.path().join(format!("linked-{index}")),
            &bucket,
        )
        .await;
    }
    sync_all(&[&admin, &bob]).await;
    let (_code, _linking) = handed_over(&bob, &root.path().join("waiting"), &bucket).await;

    let refused = format!("{:#}", bob.create_test_link_code().await.unwrap_err());

    assert!(refused.contains("already have 5 devices"), "{refused}");
}

/// Five links today, even of devices removed since, use up the day.
#[tokio::test(flavor = "multi_thread")]
async fn five_links_today_refuse_a_sixth_code() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    for index in 0..5 {
        let device = link_device(
            &admin,
            &bob,
            &root.path().join(format!("linked-{index}")),
            &bucket,
        )
        .await;
        sync_all(&[&admin, &bob, &device]).await;
        admin
            .remove_devices(&[crate::views::member_id(&device.me())])
            .await
            .unwrap();
        bob.sync().await;
    }

    let refused = format!("{:#}", bob.create_test_link_code().await.unwrap_err());

    assert!(refused.contains("linked several devices today"), "{refused}");
}

/// A hand-over put up after the epoch moved holds no key past the
/// certificate's epoch.
#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_holds_no_key_past_its_certificates_epoch() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let (code, linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    let certificate_epoch = bob.state().store.pending_links().unwrap()[0]
        .certificate
        .certificate
        .epoch;
    bucket.delete_link_slot(&code.token, "answer").await.unwrap();
    edit_pending_link(&bob, |link| link.is_handed_over = false);
    admin.commit_keys_only().await.unwrap();

    bob.sync().await;

    assert!(epoch_of(&bob) > certificate_epoch);
    let handover = linking.handover_now().await.unwrap().unwrap();
    assert_eq!(handover.epoch, certificate_epoch);
    assert!(
        handover
            .history
            .epochs
            .iter()
            .all(|entry| entry.epoch <= certificate_epoch)
    );
    assert!(
        handover
            .history
            .epochs
            .iter()
            .any(|entry| entry.epoch == certificate_epoch)
    );
}

/// A stale outcome makes the new device wait, never wipe.
#[tokio::test(flavor = "multi_thread")]
async fn a_stale_outcome_wipes_nothing_on_the_new_device() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (code, linking, reading) = reading_device(&bob, &dir, &bucket).await;
    let stale = SignedOutcome::sign(
        &admin.inner.signing_keys,
        &code.workspace_id,
        Outcome {
            token: code.token,
            device: reading.me(),
            certificate_hash: [0; 32],
            reason: Reason::Stale,
        },
    )
    .unwrap()
    .encode()
    .unwrap();
    bucket
        .put_link_reply(&code.token, &reading.me(), "outcome", stale)
        .await
        .unwrap();

    assert!(linking.added_now(&reading).await.unwrap().is_none());
    assert!(linking_store_of(&dir).exists());
}

/// An outcome the admin signed for an earlier certificate doesn't end the
/// voucher's current link.
#[tokio::test(flavor = "multi_thread")]
async fn an_outcome_for_an_earlier_certificate_is_passed_over() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let (code, _linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    let device = bob.state().store.pending_links().unwrap()[0].request.device;
    let earlier = SignedOutcome::sign(
        &admin.inner.signing_keys,
        &code.workspace_id,
        Outcome {
            token: code.token,
            device,
            certificate_hash: [0; 32],
            reason: Reason::Cancelled,
        },
    )
    .unwrap()
    .encode()
    .unwrap();
    bucket
        .put_link_reply(&code.token, &device, "outcome", earlier)
        .await
        .unwrap();

    bob.sync().await;

    assert!(!bob.state().store.pending_links().unwrap()[0].is_refused);
}

/// A cancel written by a device removed since counts for nothing: the
/// stale link is vouched for again and added.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_devices_cancel_does_not_stop_a_new_vouch() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &phone]).await;
    let (_code, _linking) = handed_over(&bob, &root.path().join("tablet"), &bucket).await;
    let tablet = bob.state().store.pending_links().unwrap()[0].request.device;
    phone
        .write(Op::DeviceChange {
            change: DeviceChange::Remove {
                devices: vec![tablet],
            },
        })
        .unwrap();
    phone.sync().await;
    admin
        .remove_devices(&[crate::views::member_id(&phone.me())])
        .await
        .unwrap();
    for _ in 0..5 {
        admin.commit_keys_only().await.unwrap();
    }
    bob.sync().await;
    admin.sync().await;
    assert!(!admin.state().mls.is_member(&tablet).unwrap(), "stale first");

    bob.sync().await;
    bob.sync().await;
    admin.sync().await;

    assert!(admin.state().mls.is_member(&tablet).unwrap());
}

/// A finished link's reading store goes once the last handle the app kept
/// to it closes.
#[tokio::test(flavor = "multi_thread")]
async fn finishing_with_another_handle_open_lets_the_store_go_once_it_closes() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (_code, linking, reading) = reading_device(&bob, &dir, &bucket).await;
    let kept_by_the_app = reading.clone();
    bob.sync().await;
    admin.sync().await;

    let phone = linking
        .wait_until_added_with(
            reading,
            &JoinCancel::new(),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();

    assert_eq!(phone.state().store.person_of(&phone.me()).unwrap(), bob.me());
    drop(kept_by_the_app);
    wait_until_deleted(&linking_store_of(&dir)).await;
    assert!(!dir.with_extension("key.linking").exists());
}

/// The guarantee belongs to the folder: a linking store doesn't open as a
/// member's workspace.
#[tokio::test(flavor = "multi_thread")]
async fn a_linking_store_does_not_open_as_a_members_workspace() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (_code, linking, reading) = reading_device(&bob, &dir, &bucket).await;
    drop(reading);
    drop(linking);

    let opened =
        Workspace::open_with(&data_dir(&dir).linking(), connector(&bucket), Networking::Offline).await;

    let refused = format!("{:#}", opened.err().unwrap());
    assert!(refused.contains("opens only for reading"), "{refused}");
}

/// Past the answer link, a confirmation asks for nothing.
#[tokio::test(flavor = "multi_thread")]
async fn confirming_after_the_answer_link_ran_out_asks_for_nothing() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let linking = begin_linking(&code, &root.path().join("phone"), &bucket).await;
    bob.pending_link().await.unwrap().unwrap();
    let Some(CheckOnNewDevice::Code(shown)) = linking.check_now().await.unwrap() else {
        panic!("the check answers this device");
    };
    bob.age_open_link(crate::membership::link::ANSWER_LIFETIME_MS);

    let refused = format!("{:#}", bob.confirm_link(&shown).await.unwrap_err());

    assert!(refused.contains("This code ran out"), "{refused}");
    assert_eq!(links_asked_by(&bob, &bob), 0);
    assert!(bob.state().store.pending_links().unwrap().is_empty());
}

/// A check whose upload failed goes up the next time it is asked for.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_that_failed_to_go_up_is_put_up_again() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let linking = begin_linking(&code, &root.path().join("phone"), &bucket).await;
    let writable = bob.bucket();
    *bob.inner.bucket.write().unwrap() =
        crate::transport::bucket::read_only::ReadingBucket::over(writable.clone()).into_bucket();
    assert!(bob.pending_link().await.is_err());
    *bob.inner.bucket.write().unwrap() = writable;

    let shown = bob.pending_link().await.unwrap().unwrap();

    let Some(CheckOnNewDevice::Code(code_on_device)) = linking.check_now().await.unwrap() else {
        panic!("the check went up");
    };
    assert!(shown.choices.contains(&code_on_device));
}

/// A hand-over someone took away while the new device can still read it
/// goes up again.
#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_taken_away_goes_up_again() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let (code, linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    bucket.delete_link_slot(&code.token, "answer").await.unwrap();

    bob.sync().await;

    assert!(linking.handover_now().await.unwrap().is_some());
}

/// Once the device is added and the answer link ran out, its outcome goes
/// with the slots.
#[tokio::test(flavor = "multi_thread")]
async fn an_added_devices_outcome_goes_with_its_slots() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let (code, _linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    let device = bob.state().store.pending_links().unwrap()[0].request.device;
    bob.sync().await;
    admin.sync().await;
    bucket
        .put_link_reply(&code.token, &device, "outcome", b"left behind".to_vec())
        .await
        .unwrap();
    edit_pending_link(&bob, |link| link.answer_until_ms = 0);

    bob.sync().await;

    assert!(
        bucket
            .link_reply(&code.token, &device, "outcome")
            .await
            .unwrap()
            .is_none()
    );
}

/// A stop after the reading store was complete, before its secret was
/// deleted, picks the link up as reading, and the secret goes.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_before_the_secret_was_deleted_resumes_as_reading() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (_code, linking, reading) = reading_device(&bob, &dir, &bucket).await;
    reading
        .state()
        .store
        .set_meta(crate::workspace::linking_store::HANDOVER_SECRET_META, &[1; 32])
        .unwrap();
    drop(reading);
    drop(linking);

    let Some(ResumedLink::Reading(linking, reading)) = resume(&dir, &bucket).await.unwrap() else {
        panic!("the link reads again");
    };

    assert!(
        reading
            .state()
            .store
            .meta(crate::workspace::linking_store::HANDOVER_SECRET_META)
            .unwrap()
            .is_none()
    );
    assert!(linking.handover_now().await.is_err(), "nothing to open it with");
}

/// Stopping on the new device wipes both stores at once.
#[tokio::test(flavor = "multi_thread")]
async fn cancelling_on_the_new_device_wipes_both_stores() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (_code, linking, reading) = reading_device(&bob, &dir, &bucket).await;

    linking.cancel(Some(reading)).await.unwrap();

    assert!(!linking_store_of(&dir).exists());
    assert_enrollment_gone(&dir);
    assert!(resume(&dir, &bucket).await.unwrap().is_none());
}

/// The probe: a store still held open by the app is never deleted under a
/// newer link. A new link waits until the last handle closes, then works.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_link_waits_for_the_last_ones_store_to_close() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (_code, linking, reading) = reading_device(&bob, &dir, &bucket).await;
    let kept_by_the_app = reading.clone();
    linking.cancel(Some(reading)).await.unwrap();
    let code = bob.create_test_link_code().await.unwrap();
    let mailbox = BucketLinkMailbox {
        bucket: bucket.clone(),
        token: code.token,
    };

    let refused = DeviceLinking::begin_with(data_dir(&dir), code.clone(), Platform::Linux, mailbox).await;

    let refused = format!("{:#}", refused.err().unwrap());
    assert!(refused.contains("Finishing the last link"), "{refused}");
    drop(kept_by_the_app);
    for _ in 0..50 {
        if !linking_store_of(&dir).exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let mut linking = begin_linking(&code, &dir, &bucket).await;
    bob.pending_link().await.unwrap().unwrap();
    let Some(CheckOnNewDevice::Code(shown)) = linking.check_now().await.unwrap() else {
        panic!("the check answers the new link");
    };
    bob.confirm_link(&shown).await.unwrap();
    let reading = linking
        .wait_for_handover_with(&JoinCancel::new(), ReadingConnector::over(connector(&bucket)))
        .await
        .unwrap();
    bob.sync().await;
    admin.sync().await;
    let phone = linking
        .wait_until_added_with(
            reading,
            &JoinCancel::new(),
            connector(&bucket),
            Networking::Offline,
        )
        .await
        .unwrap();
    assert_eq!(phone.state().store.person_of(&phone.me()).unwrap(), bob.me());
}

/// The delete armed for one link leaves a newer link's store alone.
#[tokio::test(flavor = "multi_thread")]
async fn the_delete_armed_for_one_link_leaves_a_newer_one_alone() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let first = bob.create_test_link_code().await.unwrap();
    begin_linking(&first, &dir, &bucket)
        .await
        .cancel(None)
        .await
        .unwrap();
    let second = bob.create_test_link_code().await.unwrap();
    let linking = begin_linking(&second, &dir, &bucket).await;

    data_dir(&dir)
        .linking()
        .forget_reading_of(&first.token)
        .await
        .unwrap();

    assert!(linking_store_of(&dir).exists());
    drop(linking);
    assert!(matches!(
        resume(&dir, &bucket).await.unwrap(),
        Some(ResumedLink::Waiting(_))
    ));
}

/// A mailbox whose next fetches fail, as when the storage can't be reached.
struct FlakyMailbox {
    inner: BucketLinkMailbox,
    failures_left: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl JoinMailbox for FlakyMailbox {
    async fn post_request(&self, request: Vec<u8>) -> anyhow::Result<()> {
        self.inner.post_request(request).await
    }

    async fn fetch_answer(&self) -> anyhow::Result<Option<Vec<u8>>> {
        let failures_left = &self.failures_left;
        if failures_left.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            failures_left.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("can't reach the workspace's storage");
        }
        self.inner.fetch_answer().await
    }
}

/// A fetch that fails while waiting for the check is retried, not a reason
/// to wipe the link.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_fetch_while_waiting_for_the_check_is_retried() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let code = bob.create_test_link_code().await.unwrap();
    let mailbox = FlakyMailbox {
        inner: BucketLinkMailbox {
            bucket: bucket.clone(),
            token: code.token,
        },
        failures_left: std::sync::Arc::default(),
    };
    let failures_left = mailbox.failures_left.clone();
    let mut linking = DeviceLinking::begin_with(data_dir(&dir), code, Platform::Linux, mailbox)
        .await
        .unwrap();
    bob.pending_link().await.unwrap().unwrap();
    failures_left.store(1, std::sync::atomic::Ordering::SeqCst);

    let check = linking.wait_for_check(&JoinCancel::new()).await.unwrap();

    assert!(matches!(check, CheckOnNewDevice::Code(_)));
    assert!(linking_store_of(&dir).exists());
}

/// A link the admin's app refused stops showing as linking on the person's
/// other devices: its voucher names it in a removal everyone sees.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_link_stops_showing_as_linking_on_your_other_devices() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    for index in 0..2 {
        link_device(
            &admin,
            &bob,
            &root.path().join(format!("linked-{index}")),
            &bucket,
        )
        .await;
    }
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &phone]).await;
    let (_code, _linking) = handed_over(&bob, &root.path().join("tablet"), &bucket).await;
    let tablet = crate::views::member_id(&bob.state().store.pending_links().unwrap()[0].request.device);
    bob.sync().await;
    phone.sync().await;
    assert!(
        phone
            .my_devices()
            .unwrap()
            .iter()
            .any(|device| device.id == tablet && device.is_linking)
    );
    // A fifth device added meanwhile: the admin's app refuses the tablet.
    link_device(&admin, &bob, &root.path().join("watch"), &bucket).await;
    admin.sync().await;

    bob.sync().await;
    bob.sync().await;
    phone.sync().await;

    assert!(bob.state().store.pending_links().unwrap()[0].is_refused);
    assert!(
        !phone
            .my_devices()
            .unwrap()
            .iter()
            .any(|device| device.id == tablet)
    );
    assert!(!bob.my_devices().unwrap().iter().any(|device| device.id == tablet));
}

/// A wipe that left the store held open, then a stop before the last
/// handle closed: the app's other handle was told to let go, and the next
/// start deletes the store rather than picking the link up.
#[tokio::test(flavor = "multi_thread")]
async fn a_wiped_link_left_open_is_told_and_deleted_at_the_next_start() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (_code, linking, reading) = reading_device(&bob, &dir, &bucket).await;
    let kept_by_the_app = reading.clone();
    let mut told = kept_by_the_app.subscribe();
    linking.cancel(Some(reading)).await.unwrap();

    let mut was_told = false;
    while let Ok(change) = told.try_recv() {
        was_told |= change == crate::views::Change::ReadingClosed;
    }
    assert!(was_told, "the app's handle is told to let go");
    kept_by_the_app.inner.forget_on_close.disarm();
    drop(kept_by_the_app);
    assert!(linking_store_of(&dir).exists(), "as if the app stopped first");

    assert!(resume(&dir, &bucket).await.unwrap().is_none());
    assert!(!linking_store_of(&dir).exists());
}

/// Someone else's devices see nothing of a person's links in progress.
#[tokio::test(flavor = "multi_thread")]
async fn another_person_sees_none_of_your_links_in_progress() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
    sync_all(&[&admin, &bob, &carol]).await;
    let (_code, _linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
    bob.sync().await;

    carol.sync().await;

    assert_eq!(links_asked_by(&carol, &bob), 1, "Carol read the link op");
    assert!(bob.my_devices().unwrap().iter().any(|device| device.is_linking));
    assert!(!carol.my_devices().unwrap().iter().any(|device| device.is_linking));
}

/// Refused tries alone use up the day.
#[tokio::test(flavor = "multi_thread")]
async fn five_refused_tries_today_refuse_a_sixth_code() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    for index in 0..5 {
        let (_code, _linking) = handed_over(&bob, &root.path().join(format!("try-{index}")), &bucket).await;
        let device = bob.state().store.pending_links().unwrap()[index].request.device;
        bob.write(Op::DeviceChange {
            change: DeviceChange::Remove {
                devices: vec![device],
            },
        })
        .unwrap();
        bob.sync().await;
        admin.sync().await;
        bob.sync().await;
    }
    assert!(
        bob.state()
            .store
            .pending_links()
            .unwrap()
            .iter()
            .all(|link| link.is_refused)
    );

    let refused = format!("{:#}", bob.create_test_link_code().await.unwrap_err());

    assert!(refused.contains("linked several devices today"), "{refused}");
}

/// A folder holding a link in progress isn't created over as a workspace.
#[tokio::test(flavor = "multi_thread")]
async fn a_linking_store_is_not_created_over() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let code = bob.create_test_link_code().await.unwrap();
    drop(begin_linking(&code, &dir, &bucket).await);

    let created = Workspace::create_with(
        &data_dir(&dir).linking(),
        "another".into(),
        "Other",
        crate::Profile {
            name: "Mallory",
            is_bot: false,
        },
        test_bucket_config(),
        connector(&bucket),
        Networking::Offline,
    )
    .await;

    let refused = format!("{:#}", created.err().unwrap());
    assert!(refused.contains("opens only for reading"), "{refused}");
}

/// Nor joined into with an invite.
#[tokio::test(flavor = "multi_thread")]
async fn a_linking_store_is_not_joined_into() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let code = bob.create_test_link_code().await.unwrap();
    drop(begin_linking(&code, &dir, &bucket).await);
    let invite = admin
        .create_test_invite("phone", std::time::Duration::from_secs(600))
        .unwrap();
    let mailbox = BucketMailbox {
        bucket: bucket.clone(),
        token: invite.token.clone(),
    };

    let joined = Workspace::join_with(
        &data_dir(&dir).linking(),
        invite,
        crate::Profile {
            name: "Mallory",
            is_bot: false,
        },
        &mailbox,
        connector(&bucket),
        Networking::Offline,
        &JoinCancel::new(),
    )
    .await;

    let refused = format!("{:#}", joined.err().unwrap());
    assert!(refused.contains("opens only for reading"), "{refused}");
}

/// Links that end with nothing handed over leave nothing behind, so the
/// next link starts afresh.
#[tokio::test(flavor = "multi_thread")]
async fn a_code_someone_else_used_wipes_the_new_devices_stores() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let code = bob.create_test_link_code().await.unwrap();
    let mut linking = begin_linking(&code, &dir, &bucket).await;
    let _intruder = ask_through(&code, &root.path().join("intruder"), &bucket).await;
    bob.pending_link().await.unwrap().unwrap();

    let Err(error) = linking.wait_for_check(&JoinCancel::new()).await else {
        panic!("someone else used the code");
    };

    assert!(
        format!("{error:#}").contains("Someone else used this code"),
        "{error:#}"
    );
    assert!(!linking_store_of(&dir).exists());
    assert_enrollment_gone(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_code_that_ran_out_before_the_check_wipes_the_new_devices_stores() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let code = bob.create_test_link_code().await.unwrap();
    let mut linking = begin_linking(&code, &dir, &bucket).await;
    linking.age_code(crate::membership::link::LINK_CODE_LIFETIME_MS);

    let Err(error) = linking.wait_for_check(&JoinCancel::new()).await else {
        panic!("the code ran out");
    };

    assert!(format!("{error:#}").contains("run out"), "{error:#}");
    assert!(!linking_store_of(&dir).exists());
    assert_enrollment_gone(&dir);
}

/// After a restart, a link whose request was never opened stops once its
/// code has run out, instead of waiting for a check that can't come.
#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_link_whose_code_ran_out_before_the_check_is_wiped() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let code = bob.create_test_link_code().await.unwrap();
    drop(begin_linking(&code, &dir, &bucket).await);
    let Some(ResumedLink::Waiting(mut linking)) = resume(&dir, &bucket).await.unwrap() else {
        panic!("the link waits for its check");
    };
    assert_eq!(
        linking.check_after_restart().await.unwrap(),
        CheckAfterRestart::NotYet
    );
    linking.age_code(crate::membership::link::LINK_CODE_LIFETIME_MS);

    let Err(error) = linking.check_after_restart().await else {
        panic!("the code ran out");
    };

    assert!(format!("{error:#}").contains("run out"), "{error:#}");
    assert!(!linking_store_of(&dir).exists());
    assert_enrollment_gone(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_that_never_came_in_time_wipes_the_new_devices_stores() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let code = bob.create_test_link_code().await.unwrap();
    let mut linking = begin_linking(&code, &dir, &bucket).await;
    linking.age_code(crate::membership::link::ANSWER_LIFETIME_MS);

    let Err(error) = linking
        .wait_for_handover_with(&JoinCancel::new(), ReadingConnector::over(connector(&bucket)))
        .await
    else {
        panic!("the answer link ran out");
    };

    assert!(
        format!("{error:#}").contains("didn't finish the link in time"),
        "{error:#}"
    );
    assert!(!linking_store_of(&dir).exists());
    assert_enrollment_gone(&dir);
}

/// Cancelling while waiting to be added wipes both stores at once.
#[tokio::test(flavor = "multi_thread")]
async fn cancelling_a_wait_wipes_both_stores() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (_code, linking, reading) = reading_device(&bob, &dir, &bucket).await;
    let cancel = JoinCancel::new();
    cancel.cancel();

    let Err(error) = linking
        .wait_until_added_with(reading, &cancel, connector(&bucket), Networking::Offline)
        .await
    else {
        panic!("cancelled");
    };

    assert!(format!("{error:#}").contains("You stopped linking"), "{error:#}");
    assert!(!linking_store_of(&dir).exists());
    assert_enrollment_gone(&dir);
}

/// The device that linked another can ask whether the admin's app added it.
#[tokio::test(flavor = "multi_thread")]
async fn the_voucher_can_tell_when_the_device_it_linked_is_added() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let code = bob.create_test_link_code().await.unwrap();
    let linking = begin_linking(&code, &root.path().join("phone"), &bucket).await;
    bob.pending_link().await.unwrap().unwrap();
    let Some(CheckOnNewDevice::Code(shown)) = linking.check_now().await.unwrap() else {
        panic!("the check answers this device");
    };

    let device = bob.confirm_link(&shown).await.unwrap();

    assert!(!bob.is_device_added(&device).unwrap());
    bob.sync().await;
    admin.sync().await;
    bob.sync().await;
    assert!(bob.is_device_added(&device).unwrap());
}

/// The app's set of workspaces on the new device, reaching `bucket`.
pub(super) fn app_on_new_device(
    root: &std::path::Path,
    bucket: &Bucket,
) -> std::sync::Arc<crate::workspaces::Workspaces> {
    std::fs::create_dir_all(root.join("app-keys")).unwrap();
    let device = crate::workspaces::Workspaces::with_connector(
        root.join("app"),
        crate::workspaces::DeviceKeys::Files(root.join("app-keys")),
        connector(bucket),
    );
    device.set_test_link_bucket(bucket.clone());
    std::sync::Arc::new(device)
}

/// The new device's app starts the link and waits for the number while the
/// person's device opens the request.
pub(super) async fn begin_in_app(
    device: &std::sync::Arc<crate::workspaces::Workspaces>,
    voucher: &Workspace,
    code: &LinkCode,
) -> CheckOnNewDevice {
    begin_pasted_in_app(device, voucher, &code.encode().unwrap()).await
}

/// As `begin_in_app`, with the code as the person pasted it.
async fn begin_pasted_in_app(
    device: &std::sync::Arc<crate::workspaces::Workspaces>,
    voucher: &Workspace,
    pasted: &str,
) -> CheckOnNewDevice {
    let (check, ()) = tokio::join!(device.begin_link(pasted, Platform::Linux), async {
        while voucher.pending_link().await.unwrap().is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    });
    check.unwrap()
}

/// The hand-over's history and the grant the device then joins with both
/// fold to the admin's, epoch by epoch.
#[tokio::test(flavor = "multi_thread")]
async fn a_linked_device_holds_the_admins_history_fold_before_and_after_it_joins() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let _carol = join(&admin, &root.path().join("carol"), &bucket, "Carol", false).await;
        sync_all(&[&admin, &bob]).await;
        let device = app_on_new_device(root.path(), &bucket);
        let code = bob.create_test_link_code().await.unwrap();
        let CheckOnNewDevice::Code(shown) = begin_in_app(&device, &bob, &code).await else {
            panic!("the number to show");
        };
        bob.confirm_link(&shown).await.unwrap();

        let reading = device.wait_for_link_handover().await.unwrap();
        let handed_over = history_folds(&reading);
        assert_eq!(handed_over, history_folds(&admin));
        bob.sync().await;
        admin.sync().await;
        let joined = device.wait_until_linked(Networking::Offline).await.unwrap();

        let folds = history_folds(&admin);
        assert_eq!(folds.len(), handed_over.len() + 1);
        assert_eq!(history_folds(&joined), folds);
    })
    .await;
}

/// The phone's screens came up while it waited to be added: the workspace
/// it joins goes online like the others.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_whose_app_went_online_while_linking_joins_online() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);
        let code = bob.create_test_link_code().await.unwrap();
        let CheckOnNewDevice::Code(shown) = begin_in_app(&device, &bob, &code).await else {
            panic!("the number to show");
        };
        bob.confirm_link(&shown).await.unwrap();
        let reading = device.wait_for_link_handover().await.unwrap();
        device.go_online().await.unwrap();
        assert!(reading.net().is_none(), "reading talks to nobody");
        bob.sync().await;
        admin.sync().await;

        let joined = device.wait_until_linked(Networking::Offline).await.unwrap();

        assert!(joined.net().is_some());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_app_shows_the_reading_workspace_then_the_real_one_in_its_place() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);
        let code = bob.create_test_link_code().await.unwrap();

        let CheckOnNewDevice::Code(shown) = begin_in_app(&device, &bob, &code).await else {
            panic!("the number to show");
        };
        bob.confirm_link(&shown).await.unwrap();
        let reading = device.wait_for_link_handover().await.unwrap();
        assert!(reading.is_reading_only());
        assert!(device.selected().unwrap().is_reading_only(), "shown at once");
        assert_eq!(reading.name(), bob.name(), "the name came with the hand-over");
        bob.sync().await;
        admin.sync().await;

        let joined = device.wait_until_linked(Networking::Offline).await.unwrap();

        assert!(!joined.is_reading_only());
        assert_eq!(joined.name(), bob.name());
        let shown = device.open_workspaces();
        assert_eq!(shown.len(), 1, "the real workspace took the reading one's place");
        assert!(!shown[0].is_reading_only());
        assert_eq!(joined.state().store.person_of(&joined.me()).unwrap(), bob.me());
        drop(reading);
        let linking_folder = root
            .path()
            .join("app/workspaces")
            .join(format!("{}.linking", code.workspace_id));
        wait_until_deleted(&linking_folder).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_link_in_the_app_closes_the_reading_workspace_and_wipes() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);
        let code = bob.create_test_link_code().await.unwrap();
        let CheckOnNewDevice::Code(shown) = begin_in_app(&device, &bob, &code).await else {
            panic!("the number to show");
        };
        bob.confirm_link(&shown).await.unwrap();
        // Stands in for background work that hasn't let go of its handle
        // yet: the linking store goes once the last one closes.
        let still_held = device.wait_for_link_handover().await.unwrap();

        device.cancel_link().await.unwrap();

        assert!(device.open_workspaces().is_empty());
        let folder = root.path().join("app/workspaces").join(&code.workspace_id);
        assert!(!folder.join(crate::workspace::STORE_FILE).exists());
        drop(still_held);
        wait_until_deleted(
            &root
                .path()
                .join("app/workspaces")
                .join(format!("{}.linking", code.workspace_id)),
        )
        .await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_app_picks_a_reading_link_up_after_a_restart() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let code = bob.create_test_link_code().await.unwrap();
        {
            let device = app_on_new_device(root.path(), &bucket);
            let CheckOnNewDevice::Code(shown) = begin_in_app(&device, &bob, &code).await else {
                panic!("the number to show");
            };
            bob.confirm_link(&shown).await.unwrap();
            drop(device.wait_for_link_handover().await.unwrap());
            drop(device.close_all().await);
        }
        let device = app_on_new_device(root.path(), &bucket);

        let Some(crate::workspaces::ResumedLinkStep::Reading(reading)) = device.resume_link().await.unwrap()
        else {
            panic!("the link reads again");
        };

        assert!(reading.is_reading_only());
        drop(reading);
        bob.sync().await;
        admin.sync().await;
        let joined = device.wait_until_linked(Networking::Offline).await.unwrap();
        assert_eq!(joined.state().store.person_of(&joined.me()).unwrap(), bob.me());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rail_lists_a_reading_workspace_as_reading_until_it_joins() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let code = bob.create_test_link_code().await.unwrap();
        let rail = |device: &crate::workspaces::Workspaces| -> Vec<(String, bool)> {
            device
                .rail()
                .unwrap()
                .into_iter()
                .map(|item| (item.workspace_id, item.is_reading))
                .collect()
        };
        let reading_here = vec![(code.workspace_id.clone(), true)];
        {
            let device = app_on_new_device(root.path(), &bucket);
            let CheckOnNewDevice::Code(shown) = begin_in_app(&device, &bob, &code).await else {
                panic!("the number to show");
            };
            bob.confirm_link(&shown).await.unwrap();
            drop(device.wait_for_link_handover().await.unwrap());
            assert_eq!(rail(&device), reading_here, "after the hand-over");
            drop(device.close_all().await);
        }
        let device = app_on_new_device(root.path(), &bucket);
        drop(device.resume_link().await.unwrap());
        assert_eq!(rail(&device), reading_here, "after a restart");

        bob.sync().await;
        admin.sync().await;
        drop(device.wait_until_linked(Networking::Offline).await.unwrap());

        assert_eq!(rail(&device), [(code.workspace_id.clone(), false)]);
    })
    .await;
}

/// Every step says so when there's no link at it, and picking up with
/// nothing to pick up is harmless.
#[tokio::test(flavor = "multi_thread")]
async fn the_apps_link_steps_refuse_clearly_out_of_turn() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);

        assert!(device.resume_link().await.unwrap().is_none());
        for refused in [
            device.wait_for_link_handover().await.err().unwrap(),
            device.wait_until_linked(Networking::Offline).await.err().unwrap(),
        ] {
            assert!(format!("{refused:#}").contains("no link waiting"), "{refused:#}");
        }
        let nothing = device.cancel_link().await.err().unwrap();
        assert!(format!("{nothing:#}").contains("no link to stop"), "{nothing:#}");

        let code = bob.create_test_link_code().await.unwrap();
        let CheckOnNewDevice::Code(shown) = begin_in_app(&device, &bob, &code).await else {
            panic!("the number to show");
        };
        let not_yet = device.wait_until_linked(Networking::Offline).await.err().unwrap();
        assert!(
            format!("{not_yet:#}").contains("isn't reading yet"),
            "{not_yet:#}"
        );
        let second = LinkCode {
            token: [9; 16],
            ..code.clone()
        }
        .encode()
        .unwrap();
        let busy = device.begin_link(&second, Platform::Linux).await.err().unwrap();
        assert!(
            format!("{busy:#}").contains("already linking to a workspace"),
            "the name comes with the hand-over: {busy:#}"
        );
        bob.confirm_link(&shown).await.unwrap();
        drop(device.wait_for_link_handover().await.unwrap());
        let busy = device.begin_link(&second, Platform::Linux).await.err().unwrap();
        assert!(
            format!("{busy:#}").contains(&format!(
                "already linking to \u{201c}{TEST_WORKSPACE_NAME}\u{201d}"
            )),
            "names the workspace: {busy:#}"
        );
        assert!(
            !format!("{busy:#}").contains(&code.workspace_id),
            "never its id: {busy:#}"
        );
        assert!(
            device.resume_link().await.unwrap().is_none(),
            "one link already runs here"
        );
        device.cancel_link().await.unwrap();
    })
    .await;
}

/// Once the hand-over opened, the early waits touch nothing, even with the
/// code long run out: the device keeps the key it joins with.
#[tokio::test(flavor = "multi_thread")]
async fn early_waits_called_again_after_the_hand_over_touch_nothing() {
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let dir = root.path().join("phone");
    let (code, mut linking, reading) = reading_device(&bob, &dir, &bucket).await;
    linking.age_code(crate::membership::link::ANSWER_LIFETIME_MS);
    // The voucher deletes the slots once the answer link has run out.
    bucket.delete_link_slot(&code.token, "answer").await.unwrap();
    let cancel = JoinCancel::new();

    assert_eq!(
        linking.wait_for_check(&cancel).await.unwrap(),
        CheckOnNewDevice::Confirmed
    );
    assert!(
        linking
            .wait_for_handover_with(&cancel, ReadingConnector::over(connector(&bucket)))
            .await
            .is_err()
    );

    assert!(
        dir.join(crate::workspace::STORE_FILE).exists(),
        "the enrollment is intact"
    );
    assert!(dir.join(crate::workspace::MLS_FILE).exists());
    assert!(linking_store_of(&dir).exists());
    reading.sync().await;
    assert_eq!(reading.status().error, None);
}

/// A pasted code is read by the core alone, so every app takes it the same
/// way: usable, or why not.
#[tokio::test(flavor = "multi_thread")]
async fn a_pasted_link_code_is_read_without_contacting_anything() {
    let (_root, _bucket, _admin, bob) = admin_and_bob().await;
    let mut code = bob.create_test_link_code().await.unwrap();
    let encoded = code.encode().unwrap();
    let wrapped = wrap_as_pasted(&encoded);

    crate::workspaces::Workspaces::read_link_code(&wrapped).unwrap();

    for junk in ["", "hello", &encoded[..encoded.len() / 2], "shy3_abc"] {
        let refused = crate::workspaces::Workspaces::read_link_code(junk).unwrap_err();
        assert!(
            format!("{refused:#}").contains("This isn't a link code"),
            "{refused:#}"
        );
    }
    code.expires_ms = 0;
    let refused = crate::workspaces::Workspaces::read_link_code(&code.encode().unwrap()).unwrap_err();
    assert!(
        format!("{refused:#}").contains("This code has run out"),
        "{refused:#}"
    );
}

/// A code pasted with spaces around it and broken across lines.
fn wrap_as_pasted(encoded: &str) -> String {
    let lines: Vec<String> = encoded
        .as_bytes()
        .chunks(40)
        .map(|chunk| String::from_utf8(chunk.to_vec()).unwrap())
        .collect();
    format!("  {}\r\n", lines.join("\n  "))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_app_takes_a_code_wrapped_across_lines() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);
        let code = bob.create_test_link_code().await.unwrap();

        let check = begin_pasted_in_app(&device, &bob, &wrap_as_pasted(&code.encode().unwrap())).await;

        assert!(matches!(check, CheckOnNewDevice::Code(_)));
        device.cancel_link().await.unwrap();
    })
    .await;
}

/// Every step of a link can run on a multi-thread runtime (the desktop's
/// commands, the phones' bindings): none holds a lock or a store across an
/// await. Each future is only built, never run: `assert_send` checks its
/// type when this compiles, so the rule can't quietly break.
#[tokio::test(flavor = "multi_thread")]
async fn every_link_step_can_run_on_any_thread() {
    fn assert_send<T: Send>(_: &T) {}
    let (root, bucket, _admin, bob) = admin_and_bob().await;
    let device = app_on_new_device(root.path(), &bucket);
    let cancel = JoinCancel::new();
    assert_send(&device.begin_link("", Platform::Linux));
    assert_send(&device.wait_for_link_handover());
    assert_send(&device.wait_until_linked(Networking::Offline));
    assert_send(&device.cancel_link());
    assert_send(&device.resume_link());
    let (_code, mut linking, reading) = reading_device(&bob, &root.path().join("phone"), &bucket).await;
    assert_send(&linking.check_now());
    assert_send(&linking.wait_for_check(&cancel));
    assert_send(&linking.wait_for_handover_with(&cancel, ReadingConnector::over(connector(&bucket))));
    assert_send(&linking.wait_until_added_with(reading, &cancel, connector(&bucket), Networking::Offline));
}

/// The joined workspace is handed over before the reading one's other
/// handles are told it closed, so a screen told to let go finds the joined
/// one in place at once.
#[tokio::test(flavor = "multi_thread")]
async fn the_joined_workspace_is_in_place_before_reading_closed_is_sent() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let (_code, linking, reading) = reading_device(&bob, &root.path().join("phone"), &bucket).await;
        let kept_by_the_app = reading.clone();
        let mut seen_while_registering = kept_by_the_app.subscribe();
        let mut seen_after = kept_by_the_app.subscribe();
        bob.sync().await;
        admin.sync().await;

        let joined = linking
            .wait_until_added_registering(
                reading,
                &JoinCancel::new(),
                connector(&bucket),
                Networking::Offline,
                move |joined| {
                    while let Ok(change) = seen_while_registering.try_recv() {
                        assert_ne!(
                            change,
                            crate::views::Change::ReadingClosed,
                            "not told before it's in place"
                        );
                    }
                    Ok(joined)
                },
                || {},
            )
            .await
            .unwrap();

        assert!(!joined.is_reading_only());
        let mut was_told = false;
        while let Ok(change) = seen_after.try_recv() {
            was_told |= change == crate::views::Change::ReadingClosed;
        }
        assert!(was_told, "told once the joined workspace is in place");
    })
    .await;
}

/// A link that ends without the device being added lets go of the reading
/// workspace before its other handles are told it closed, so a screen told
/// to let go can't pick it up again.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_links_workspace_is_let_go_before_reading_closed_is_sent() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let (_code, linking, reading) = reading_device(&bob, &root.path().join("phone"), &bucket).await;
        let kept_by_the_app = reading.clone();
        let mut seen_while_letting_go = kept_by_the_app.subscribe();
        let mut seen_after = kept_by_the_app.subscribe();
        // The person stops the link from their other device before it is added.
        bob.write(Op::DeviceChange {
            change: DeviceChange::Remove {
                devices: vec![reading.me()],
            },
        })
        .unwrap();
        bob.sync().await;
        admin.sync().await;
        let has_let_go = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let let_go = {
            let has_let_go = has_let_go.clone();
            move || {
                while let Ok(change) = seen_while_letting_go.try_recv() {
                    assert_ne!(
                        change,
                        crate::views::Change::ReadingClosed,
                        "not told before it's let go"
                    );
                }
                has_let_go.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        };

        let ended = linking
            .wait_until_added_registering(
                reading,
                &JoinCancel::new(),
                connector(&bucket),
                Networking::Offline,
                Ok,
                let_go,
            )
            .await;

        assert!(ended.is_err());
        assert!(has_let_go.load(std::sync::atomic::Ordering::SeqCst));
        let mut was_told = false;
        while let Ok(change) = seen_after.try_recv() {
            was_told |= change == crate::views::Change::ReadingClosed;
        }
        assert!(was_told, "told once it's let go");
    })
    .await;
}

/// In the app: by the time a screen hears the reading workspace closed,
/// the workspace open under that id is the joined one.
#[tokio::test(flavor = "multi_thread")]
async fn the_app_shows_the_joined_workspace_by_the_time_reading_closed_arrives() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);
        let code = bob.create_test_link_code().await.unwrap();
        let CheckOnNewDevice::Code(shown) = begin_in_app(&device, &bob, &code).await else {
            panic!("the number to show");
        };
        bob.confirm_link(&shown).await.unwrap();
        let reading = device.wait_for_link_handover().await.unwrap();
        let mut changes = reading.subscribe();
        let workspace_id = code.workspace_id.clone();
        let screen = {
            let device = device.clone();
            tokio::spawn(async move {
                loop {
                    if changes.recv().await.unwrap() == crate::views::Change::ReadingClosed {
                        return device.find(&workspace_id).map(|found| found.is_reading_only());
                    }
                }
            })
        };
        // Held, as a phone holds its handle to the workspace it shows.
        let kept_by_the_screen = reading;
        bob.sync().await;
        admin.sync().await;

        device.wait_until_linked(Networking::Offline).await.unwrap();

        assert_eq!(screen.await.unwrap(), Some(false), "the joined workspace, by id");
        drop(kept_by_the_screen);
    })
    .await;
}

/// The app on the new device, with a link reading: the code, the number
/// confirmed on `voucher`, and the hand-over opened.
async fn app_reading(
    root: &std::path::Path,
    bucket: &Bucket,
    voucher: &Workspace,
) -> (std::sync::Arc<crate::workspaces::Workspaces>, LinkCode) {
    let device = app_on_new_device(root, bucket);
    let code = read_through(&device, voucher).await;
    (device, code)
}

/// Links `device` to `voucher`'s person until it reads.
async fn read_through(
    device: &std::sync::Arc<crate::workspaces::Workspaces>,
    voucher: &Workspace,
) -> LinkCode {
    let code = voucher.create_test_link_code().await.unwrap();
    let CheckOnNewDevice::Code(shown) = begin_in_app(device, voucher, &code).await else {
        panic!("the number to show");
    };
    voucher.confirm_link(&shown).await.unwrap();
    drop(device.wait_for_link_handover().await.unwrap());
    code
}

const SLOW_STEP_END: std::time::Duration = std::time::Duration::from_millis(700);

/// Closing everything waits until the last step lets go of the reading
/// workspace, so the next start finds its folder free.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_picks_up_right_after_closing_even_when_its_step_ends_slowly() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);
        device.change_test_link_hooks(|hooks| hooks.slow_step_ends = Some(SLOW_STEP_END));
        read_through(&device, &bob).await;

        drop(device.close_all().await);
        drop(device);

        let device = app_on_new_device(root.path(), &bucket);
        assert!(matches!(
            device.resume_link().await.unwrap(),
            Some(crate::workspaces::ResumedLinkStep::Reading(_))
        ));
    })
    .await;
}

/// Closing everything waits for a step that takes too long to let go no
/// longer than its limit, and the link stays on disk.
#[tokio::test(flavor = "multi_thread")]
async fn closing_waits_for_a_slow_step_no_longer_than_its_limit() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);
        let limit = crate::workspaces::STEP_ENDS_LIMIT;
        device.change_test_link_hooks(|hooks| hooks.slow_step_ends = Some(limit * 2));
        read_through(&device, &bob).await;

        let started = std::time::Instant::now();
        drop(device.close_all().await);

        assert!(started.elapsed() < limit + limit / 2, "{:?}", started.elapsed());
        assert!(device.has_link_in_progress().unwrap(), "the link stays on disk");
    })
    .await;
}

/// Closing everything while a step runs waits until the stopped step has
/// let go of the reading workspace.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_picks_up_right_after_closing_during_a_step_that_stops_slowly() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let (device, _code) = app_reading(root.path(), &bucket, &bob).await;
        device.change_test_link_hooks(|hooks| hooks.slow_step_ends = Some(SLOW_STEP_END));
        let waited = tokio::time::timeout(
            std::time::Duration::from_millis(400),
            device.wait_until_linked(Networking::Offline),
        )
        .await;
        assert!(waited.is_err(), "the step still runs");

        drop(device.close_all().await);
        drop(device);

        let device = app_on_new_device(root.path(), &bucket);
        assert!(matches!(
            device.resume_link().await.unwrap(),
            Some(crate::workspaces::ResumedLinkStep::Reading(_))
        ));
    })
    .await;
}

/// A screen that stops waiting doesn't stop the step: the link can still
/// be stopped afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_wait_leaves_a_link_that_can_still_be_stopped() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let (device, code) = app_reading(root.path(), &bucket, &bob).await;
        let waited = tokio::time::timeout(
            std::time::Duration::from_millis(400),
            device.wait_until_linked(Networking::Offline),
        )
        .await;
        assert!(waited.is_err(), "still waiting for the admin's app");

        device.cancel_link().await.unwrap();

        assert!(device.open_workspaces().is_empty());
        let folder = root.path().join("app/workspaces").join(&code.workspace_id);
        assert!(!folder.join(crate::workspace::STORE_FILE).exists());
    })
    .await;
}

/// ... nor a later wait: a fresh call waits for the same step.
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_wait_leaves_a_link_a_fresh_wait_finishes() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let (device, _code) = app_reading(root.path(), &bucket, &bob).await;
        let waited = tokio::time::timeout(
            std::time::Duration::from_millis(400),
            device.wait_until_linked(Networking::Offline),
        )
        .await;
        assert!(waited.is_err());
        bob.sync().await;
        admin.sync().await;

        let joined = device.wait_until_linked(Networking::Offline).await.unwrap();

        assert_eq!(joined.state().store.person_of(&joined.me()).unwrap(), bob.me());
    })
    .await;
}

/// After a restart that didn't pick the link up, a new code is refused: the
/// confirmed link isn't lost, and it can still be picked up.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_link_is_refused_while_one_is_on_disk() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        {
            let (device, _code) = app_reading(root.path(), &bucket, &bob).await;
            drop(device.close_all().await);
            drop(device);
        }
        let device = app_on_new_device(root.path(), &bucket);
        let other = bob.create_test_link_code().await.unwrap().encode().unwrap();

        let refused = device.begin_link(&other, Platform::Linux).await.err().unwrap();

        assert!(format!("{refused:#}").contains("already linking"), "{refused:#}");
        assert!(format!("{refused:#}").contains("a workspace"), "{refused:#}");
        assert!(matches!(
            device.resume_link().await.unwrap(),
            Some(crate::workspaces::ResumedLinkStep::Reading(_))
        ));
    })
    .await;
}

/// After a restart while waiting for the hand-over, the number shows again.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_picked_up_while_waiting_shows_its_number_again() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let code = bob.create_test_link_code().await.unwrap();
        let shown = {
            let device = app_on_new_device(root.path(), &bucket);
            let CheckOnNewDevice::Code(shown) = begin_in_app(&device, &bob, &code).await else {
                panic!("the number to show");
            };
            shown
        };
        let device = app_on_new_device(root.path(), &bucket);

        let Some(crate::workspaces::ResumedLinkStep::Waiting { check }) = device.resume_link().await.unwrap()
        else {
            panic!("waiting for the hand-over");
        };

        assert_eq!(check, CheckAfterRestart::Code { code: shown });
    })
    .await;
}

/// While a step runs, another step says so, and stopping stops the step.
#[tokio::test(flavor = "multi_thread")]
async fn a_running_step_is_said_and_can_be_stopped() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);
        let code = bob.create_test_link_code().await.unwrap();
        begin_in_app(&device, &bob, &code).await;
        let waiting = {
            let device = device.clone();
            tokio::spawn(async move { device.wait_for_link_handover().await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        let busy = device.wait_until_linked(Networking::Offline).await.err().unwrap();
        assert!(format!("{busy:#}").contains("busy with another step"), "{busy:#}");
        device.cancel_link().await.unwrap();

        assert!(waiting.await.unwrap().is_err(), "the stopped step says so");
        assert!(
            device.resume_link().await.unwrap().is_none(),
            "nothing left to pick up"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_app_refuses_a_junk_code_in_plain_words() {
    within(async {
        let (root, bucket, _admin, _bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);

        let refused = device
            .begin_link("not a code", Platform::Linux)
            .await
            .err()
            .unwrap();

        assert!(
            format!("{refused:#}").contains("This isn't a link code"),
            "{refused:#}"
        );
    })
    .await;
}

/// An empty leftover linking folder isn't a link to pick up.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_leftover_linking_folder_is_passed_over() {
    within(async {
        let (root, bucket, _admin, _bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);
        std::fs::create_dir_all(root.path().join("app/workspaces/leftover.linking")).unwrap();

        assert!(device.resume_link().await.unwrap().is_none());
    })
    .await;
}

/// Fails a linking test whose step hangs, instead of hanging the run.
async fn within<T>(test: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(60), test)
        .await
        .expect("the linking test took over a minute")
}

fn app_linking_folder(root: &std::path::Path, code: &LinkCode) -> std::path::PathBuf {
    root.join("app/workspaces")
        .join(format!("{}.linking", code.workspace_id))
}

async fn until_requested(bucket: &Bucket, code: &LinkCode) {
    while bucket.link_slot(&code.token, "request").await.unwrap().is_none() {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

async fn until_opened(voucher: &Workspace) {
    while voucher.pending_link().await.unwrap().is_none() {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Holds each step, once done, until the test lets it settle.
fn hold_steps(
    device: &crate::workspaces::Workspaces,
) -> (
    std::sync::Arc<tokio::sync::Notify>,
    std::sync::Arc<tokio::sync::Semaphore>,
) {
    let reached = std::sync::Arc::new(tokio::sync::Notify::new());
    let release = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
    let gate = (reached.clone(), release.clone());
    device.change_test_link_hooks(|hooks| hooks.settle_gate = Some(gate));
    (reached, release)
}

/// Starting the app with the storage out of reach keeps a waiting link:
/// the person's device may have confirmed it already.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_picked_up_with_its_storage_out_of_reach_is_kept() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let code = bob.create_test_link_code().await.unwrap();
        let shown = {
            let device = app_on_new_device(root.path(), &bucket);
            let CheckOnNewDevice::Code(shown) = begin_in_app(&device, &bob, &code).await else {
                panic!("the number to show");
            };
            drop(device.close_all().await);
            shown
        };
        let device = app_on_new_device(root.path(), &bucket);
        device.change_test_link_hooks(|hooks| hooks.fetch_failures = 1);

        let Some(crate::workspaces::ResumedLinkStep::Waiting { check }) = device.resume_link().await.unwrap()
        else {
            panic!("still waiting for the hand-over");
        };

        assert_eq!(check, CheckAfterRestart::Unreachable);
        assert_eq!(
            device.recheck_link().await.unwrap(),
            CheckAfterRestart::Code { code: shown.clone() },
            "asked again once the storage is back"
        );
        assert!(app_linking_folder(root.path(), &code).exists());
        bob.confirm_link(&shown).await.unwrap();
        let reading = device.wait_for_link_handover().await.unwrap();
        assert!(reading.is_reading_only());
    })
    .await;
}

/// A link put aside before its check, whose code someone else then used,
/// is wiped at the next start with the same words as while waiting.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_picked_up_after_someone_else_used_its_code_is_wiped_and_says_so() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let code = bob.create_test_link_code().await.unwrap();
        {
            let device = app_on_new_device(root.path(), &bucket);
            let begun = {
                let device = device.clone();
                let pasted = code.encode().unwrap();
                tokio::spawn(async move { device.begin_link(&pasted, Platform::Linux).await })
            };
            until_requested(&bucket, &code).await;
            drop(device.close_all().await);
            assert!(begun.await.unwrap().is_err(), "the step was put aside");
        }
        let _intruder = ask_through(&code, &root.path().join("intruder"), &bucket).await;
        bob.pending_link().await.unwrap().unwrap();
        let device = app_on_new_device(root.path(), &bucket);

        let refused = device.resume_link().await.err().unwrap();

        assert!(
            format!("{refused:#}").contains("Someone else used this code"),
            "{refused:#}"
        );
        assert!(!app_linking_folder(root.path(), &code).exists());
        assert!(device.resume_link().await.unwrap().is_none());
    })
    .await;
}

/// While one code begins, the same code waits for the same step and another
/// is refused as busy, never handed the first code's number.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_same_code_joins_a_beginning_link() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);
        let code = bob.create_test_link_code().await.unwrap();
        let begin = |device: std::sync::Arc<crate::workspaces::Workspaces>| {
            let pasted = code.encode().unwrap();
            tokio::spawn(async move { device.begin_link(&pasted, Platform::Linux).await })
        };
        let first = begin(device.clone());
        until_requested(&bucket, &code).await;
        let again = begin(device.clone());

        let other = admin.create_test_link_code().await.unwrap().encode().unwrap();
        let busy = device.begin_link(&other, Platform::Linux).await.err().unwrap();

        assert!(format!("{busy:#}").contains("busy"), "{busy:#}");
        until_opened(&bob).await;
        let first = first.await.unwrap().unwrap();
        assert!(matches!(first, CheckOnNewDevice::Code(_)));
        assert_eq!(again.await.unwrap().unwrap(), first);
        device.cancel_link().await.unwrap();
    })
    .await;
}

/// A step that ends just as the link is stopped is stopped too, and nothing
/// starts in between.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_ending_as_the_link_stops_is_stopped_too() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);
        let (reached, release) = hold_steps(&device);
        let code = bob.create_test_link_code().await.unwrap();
        let begun = {
            let device = device.clone();
            let pasted = code.encode().unwrap();
            tokio::spawn(async move { device.begin_link(&pasted, Platform::Linux).await })
        };
        until_opened(&bob).await;
        reached.notified().await;

        let stopping = {
            let device = device.clone();
            tokio::spawn(async move { device.cancel_link().await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let other = admin.create_test_link_code().await.unwrap().encode().unwrap();
        let busy = device.begin_link(&other, Platform::Linux).await.err().unwrap();
        assert!(format!("{busy:#}").contains("busy"), "{busy:#}");
        release.add_permits(10);

        assert!(matches!(
            stopping.await.unwrap().unwrap(),
            crate::workspaces::LinkStop::Stopped
        ));
        assert!(matches!(begun.await.unwrap().unwrap(), CheckOnNewDevice::Code(_)));
        assert!(!app_linking_folder(root.path(), &code).exists());
        assert!(device.resume_link().await.unwrap().is_none());
    })
    .await;
}

/// A stop that comes just after the admin's app added the device says the
/// device joined, and the joined workspace stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_just_after_the_device_was_added_says_it_joined() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let (device, _code) = app_reading(root.path(), &bucket, &bob).await;
        bob.sync().await;
        admin.sync().await;
        let (reached, release) = hold_steps(&device);
        let waiting = {
            let device = device.clone();
            tokio::spawn(async move { device.wait_until_linked(Networking::Offline).await })
        };
        reached.notified().await;

        let stopping = {
            let device = device.clone();
            tokio::spawn(async move { device.cancel_link().await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        release.add_permits(10);

        let crate::workspaces::LinkStop::AlreadyJoined(joined) = stopping.await.unwrap().unwrap() else {
            panic!("the device had joined");
        };
        assert!(!joined.is_reading_only());
        assert!(waiting.await.unwrap().is_ok());
        let shown = device.open_workspaces();
        assert_eq!(shown.len(), 1);
        assert!(!shown[0].is_reading_only());
    })
    .await;
}

/// Closing the app during a wait keeps the link for the next start, and the
/// step it put aside opens nothing afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn closing_the_app_during_a_wait_keeps_the_link_for_the_next_start() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let code = bob.create_test_link_code().await.unwrap();
        let closed = app_on_new_device(root.path(), &bucket);
        let CheckOnNewDevice::Code(shown) = begin_in_app(&closed, &bob, &code).await else {
            panic!("the number to show");
        };
        let waiting = {
            let closed = closed.clone();
            tokio::spawn(async move { closed.wait_for_link_handover().await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        drop(closed.close_all().await);

        let put_aside = waiting.await.unwrap().err().unwrap();
        assert!(format!("{put_aside:#}").contains("next start"), "{put_aside:#}");
        assert!(
            put_aside
                .downcast_ref::<crate::workspaces::LinkPutAside>()
                .is_some(),
            "an app can tell it isn't an ending"
        );
        bob.confirm_link(&shown).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(
            closed.open_workspaces().is_empty(),
            "the step put aside opened nothing"
        );
        assert!(app_linking_folder(root.path(), &code).exists());
        let device = app_on_new_device(root.path(), &bucket);
        assert!(matches!(
            device.resume_link().await.unwrap(),
            Some(crate::workspaces::ResumedLinkStep::Waiting { .. })
        ));
        assert!(device.wait_for_link_handover().await.unwrap().is_reading_only());
    })
    .await;
}

/// A step that panics says so, and leaves a link that can be picked up.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_that_panics_leaves_a_link_to_pick_up() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);
        let code = bob.create_test_link_code().await.unwrap();
        let CheckOnNewDevice::Code(shown) = begin_in_app(&device, &bob, &code).await else {
            panic!("the number to show");
        };
        device.change_test_link_hooks(|hooks| hooks.panics_next_step = true);

        let failed = device.wait_for_link_handover().await.err().unwrap();

        assert!(format!("{failed:#}").contains("unexpected problem"), "{failed:#}");
        assert!(matches!(
            device.resume_link().await.unwrap(),
            Some(crate::workspaces::ResumedLinkStep::Waiting { .. })
        ));
        bob.confirm_link(&shown).await.unwrap();
        assert!(device.wait_for_link_handover().await.unwrap().is_reading_only());
    })
    .await;
}

/// A request that couldn't be posted leaves nothing behind: the person
/// retries with the same code, which is still good.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_could_not_go_up_leaves_nothing_and_the_same_code_works_again() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);
        device.change_test_link_hooks(|hooks| hooks.post_failures = 1);
        let code = bob.create_test_link_code().await.unwrap();

        let failed = device
            .begin_link(&code.encode().unwrap(), Platform::Linux)
            .await
            .err()
            .unwrap();

        assert!(format!("{failed:#}").contains("can't reach"), "{failed:#}");
        assert!(!app_linking_folder(root.path(), &code).exists());
        device.change_test_link_hooks(|hooks| hooks.post_failures = 0);
        assert!(matches!(
            begin_in_app(&device, &bob, &code).await,
            CheckOnNewDevice::Code(_)
        ));
    })
    .await;
}

/// Picking a link up after a step panicked while reading lists its
/// workspace once.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_picked_up_after_a_panic_while_reading_is_listed_once() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let (device, _code) = app_reading(root.path(), &bucket, &bob).await;
        device.change_test_link_hooks(|hooks| hooks.panics_next_step = true);
        assert!(device.wait_until_linked(Networking::Offline).await.is_err());

        assert!(matches!(
            device.resume_link().await.unwrap(),
            Some(crate::workspaces::ResumedLinkStep::Reading(_))
        ));

        assert_eq!(device.open_workspaces().len(), 1);
    })
    .await;
}

/// After a restart before the person's device opened the request, the app
/// says so, and asking again brings the number once it opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_picked_up_before_its_request_was_opened_says_so_and_asks_again() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let code = bob.create_test_link_code().await.unwrap();
        {
            let device = app_on_new_device(root.path(), &bucket);
            let begun = {
                let device = device.clone();
                let pasted = code.encode().unwrap();
                tokio::spawn(async move { device.begin_link(&pasted, Platform::Linux).await })
            };
            until_requested(&bucket, &code).await;
            drop(device.close_all().await);
            assert!(begun.await.unwrap().is_err());
        }
        let device = app_on_new_device(root.path(), &bucket);

        let Some(crate::workspaces::ResumedLinkStep::Waiting { check }) = device.resume_link().await.unwrap()
        else {
            panic!("waiting for the hand-over");
        };
        assert_eq!(check, CheckAfterRestart::NotYet);

        until_opened(&bob).await;
        let CheckAfterRestart::Code { code: shown } = device.recheck_link().await.unwrap() else {
            panic!("the number, now the request is open");
        };
        bob.confirm_link(&shown).await.unwrap();
        assert_eq!(device.recheck_link().await.unwrap(), CheckAfterRestart::Confirmed);
        assert!(device.wait_for_link_handover().await.unwrap().is_reading_only());
    })
    .await;
}

/// A stop that meets the app closing says the link was only put aside: it
/// is still on disk, not stopped.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_meeting_the_app_closing_says_the_link_was_put_aside() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let device = app_on_new_device(root.path(), &bucket);
        let code = bob.create_test_link_code().await.unwrap();
        let (reached, _release) = hold_steps(&device);
        let begun = {
            let device = device.clone();
            let pasted = code.encode().unwrap();
            tokio::spawn(async move { device.begin_link(&pasted, Platform::Linux).await })
        };
        until_opened(&bob).await;
        reached.notified().await;
        let stopping = {
            let device = device.clone();
            tokio::spawn(async move { device.cancel_link().await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        drop(device.close_all().await);

        assert!(matches!(
            stopping.await.unwrap().unwrap(),
            crate::workspaces::LinkStop::PutAside
        ));
        assert!(begun.await.unwrap().is_err());
        assert!(app_linking_folder(root.path(), &code).exists(), "still on disk");
    })
    .await;
}

/// Whether a link is in progress here: from begin, through a restart, to
/// its end.
#[tokio::test(flavor = "multi_thread")]
async fn the_app_can_tell_whether_a_link_is_in_progress() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let code = bob.create_test_link_code().await.unwrap();
        {
            let device = app_on_new_device(root.path(), &bucket);
            assert!(!device.has_link_in_progress().unwrap());
            begin_in_app(&device, &bob, &code).await;
            assert!(device.has_link_in_progress().unwrap());
            drop(device.close_all().await);
        }
        let device = app_on_new_device(root.path(), &bucket);
        assert!(
            device.has_link_in_progress().unwrap(),
            "on disk, before picking it up"
        );

        device.cancel_link().await.unwrap();

        assert!(!device.has_link_in_progress().unwrap());
    })
    .await;
}

/// A device that only reads shows its Inbox and its badge calmly: the
/// notices about the person's devices and the inbox read without error.
#[tokio::test(flavor = "multi_thread")]
async fn a_reading_device_reads_its_inbox_and_device_notices_without_error() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let (_code, _linking, reading) = reading_device(&bob, &root.path().join("phone"), &bucket).await;
        reading.sync().await;

        let notices = reading.device_notices();
        let inbox = reading.inbox();

        assert!(notices.is_ok(), "{:#}", notices.err().unwrap());
        assert!(inbox.is_ok(), "{:#}", inbox.err().unwrap());
    })
    .await;
}

/// A copy of the code whose admin keys were swapped on the way never shows
/// a number: the voucher's check doesn't verify under it.
#[tokio::test(flavor = "multi_thread")]
async fn a_code_with_swapped_admin_keys_never_shows_a_number() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let code = bob.create_test_link_code().await.unwrap();
        let swapped = LinkCode {
            admin: iroh::SecretKey::generate().public(),
            admin_mls_key: vec![7; 32],
            ..code.clone()
        };
        let linking = begin_linking(&swapped, &root.path().join("phone"), &bucket).await;

        bob.pending_link().await.unwrap().unwrap();

        assert_eq!(linking.check_now().await.unwrap(), None, "the check is ignored");
    })
    .await;
}

/// Someone who saw the code put their request in after the real device's,
/// so theirs is the one opened, and the person tapped a number without
/// looking: the voucher hands over to them. The real new device must still
/// be told someone else used the code.
async fn handed_over_to_an_intruder(
    root: &std::path::Path,
    bucket: &Bucket,
    bob: &Workspace,
) -> DeviceLinking<BucketLinkMailbox> {
    let code = bob.create_test_link_code().await.unwrap();
    let real = begin_linking(&code, &root.join("phone"), bucket).await;
    let intruder = ask_through(&code, &root.join("intruder"), bucket).await;
    bob.pending_link().await.unwrap().unwrap();
    let blind_tap = code_on(&intruder, bucket, &code).await;
    bob.confirm_link(&blind_tap).await.unwrap();
    real
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_to_someone_elses_request_reads_as_someone_else() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let real = handed_over_to_an_intruder(root.path(), &bucket, &bob).await;

        assert_eq!(
            real.check_now().await.unwrap(),
            Some(CheckOnNewDevice::SomeoneElse)
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_for_a_hand_over_that_went_to_someone_else_wipes_and_says_so() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let dir = root.path().join("phone");
        let mut real = handed_over_to_an_intruder(root.path(), &bucket, &bob).await;

        let Err(error) = real
            .wait_for_handover_with(&JoinCancel::new(), ReadingConnector::over(connector(&bucket)))
            .await
        else {
            panic!("the hand-over went to someone else");
        };

        assert!(
            format!("{error:#}").contains("Someone else used this code"),
            "{error:#}"
        );
        assert!(!linking_store_of(&dir).exists());
        assert_enrollment_gone(&dir);
    })
    .await;
}

/// A hand-over the voucher didn't sign is junk from someone with the bucket
/// keys, even if they can forge the voucher's Ed25519 signatures: it ends
/// nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_the_voucher_did_not_sign_is_ignored() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let dir = root.path().join("phone");
        let code = bob.create_test_link_code().await.unwrap();
        let linking = begin_linking(&code, &dir, &bucket).await;
        bob.pending_link().await.unwrap().unwrap();
        let forgers = [
            crate::signing::SigningKeys::derive(&iroh::SecretKey::generate()).unwrap(),
            crate::signing::SigningKeys::forged(&bob.inner.identity, &iroh::SecretKey::generate()),
        ];
        for keys in &forgers {
            let forged =
                crate::membership::handover::forged_handover_for_test(keys, &code, &linking.request_device());
            bucket
                .put_link_slot(&code.token, "answer", Answer::Handover(forged).encode().unwrap())
                .await
                .unwrap();

            assert_eq!(linking.check_now().await.unwrap(), None);
            assert!(linking_store_of(&dir).exists());
        }
    })
    .await;
}

/// Brings `voucher`'s confirmed link to a stale refusal and its re-vouch.
async fn revouched(admin: &Workspace, voucher: &Workspace) {
    for _ in 0..5 {
        admin.commit_keys_only().await.unwrap();
    }
    voucher.sync().await;
    admin.sync().await;
    voucher.sync().await;
}

/// A hand-over taken away and put back after a re-vouch is the very one
/// first put up, never one sealed again with newer keys.
#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_put_back_after_a_revouch_is_the_first_one() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let (code, _linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
        let first = bucket.link_slot(&code.token, "answer").await.unwrap().unwrap();
        revouched(&admin, &bob).await;
        bucket.delete_link_slot(&code.token, "answer").await.unwrap();

        bob.sync().await;

        let put_back = bucket.link_slot(&code.token, "answer").await.unwrap().unwrap();
        assert_eq!(put_back, first);
    })
    .await;
}

/// Emptying the answer slot every pass doesn't keep the voucher from
/// reading the admin's refusal.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_is_read_even_while_the_answer_slot_is_emptied() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let (code, linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
        bob.remove_my_device(&crate::views::member_id(&linking.request_device()))
            .await
            .unwrap();
        bob.sync().await;
        admin.sync().await;
        bucket.delete_link_slot(&code.token, "answer").await.unwrap();

        bob.sync().await;

        assert!(bob.state().store.pending_links().unwrap()[0].is_refused);
    })
    .await;
}

/// A re-vouch whose request op never got written (a passing error, or a
/// crash right after saving the new certificate) is asked for on a later
/// pass.
#[tokio::test(flavor = "multi_thread")]
async fn a_revouch_whose_op_was_not_written_is_asked_for_later() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let (_code, linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
        for _ in 0..5 {
            admin.commit_keys_only().await.unwrap();
        }
        bob.sync().await;
        admin.sync().await;
        let device = linking.request_device();
        let epoch = bob.state().mls.epoch().unwrap();
        edit_pending_link(&bob, |link| {
            link.certificate = crate::membership::device::DeviceCertificate::vouch(
                &bob.inner.identity,
                &bob.inner.config.workspace_id,
                bob.my_person(),
                device,
                epoch,
                link.request.linked.acceptance.clone(),
            )
            .unwrap();
        });

        for _ in 0..2 {
            bob.sync().await;
            admin.sync().await;
        }

        assert!(admin.state().mls.is_member(&device).unwrap());
    })
    .await;
}

/// A link whose voucher is removed in the same pass is refused with a
/// signed outcome, so the new device is told and wipes, and the person's
/// other devices stop listing it as linking.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_whose_voucher_is_removed_in_the_same_pass_is_refused() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let laptop = link_device(&admin, &bob, &root.path().join("laptop"), &bucket).await;
        sync_all(&[&admin, &bob, &laptop]).await;
        let (code, linking) = handed_over(&laptop, &root.path().join("phone"), &bucket).await;
        let phone = linking.request_device();
        laptop.sync().await;
        bob.remove_my_device(&crate::views::member_id(&laptop.me()))
            .await
            .unwrap();
        bob.sync().await;

        admin.sync().await;

        let bytes = bucket
            .link_reply(&code.token, &phone, "outcome")
            .await
            .unwrap()
            .expect("an outcome");
        let config = &admin.inner.config;
        let signed = crate::membership::link_answers::SignedOutcome::decode(&bytes).unwrap();
        let outcome = signed
            .read(&code.admin_signer(), &config.workspace_id, &code.token, &phone)
            .unwrap();
        assert_eq!(outcome.reason, crate::membership::link_answers::Reason::Cancelled);
        bob.sync().await;
        assert!(
            !bob.my_devices()
                .unwrap()
                .iter()
                .any(|device| device.id == crate::views::member_id(&phone)),
            "not listed as linking"
        );
    })
    .await;
}

/// A check whose upload lands after the person closed the dialog (which
/// put a stop) puts the stop back, so the new device is still told.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_landing_after_a_stop_puts_the_stop_back() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let code = bob.create_test_link_code().await.unwrap();
        let linking = begin_linking(&code, &root.path().join("phone"), &bucket).await;
        bob.pending_link().await.unwrap().unwrap();
        let check = bucket
            .link_slot(&code.token, "answer")
            .await
            .unwrap()
            .unwrap()
            .to_vec();
        bob.cancel_link().await.unwrap();

        bob.put_check(&code, &linking.request_device(), check)
            .await
            .unwrap();

        let told = linking.check_now().await.unwrap_err();
        assert!(told.downcast_ref::<LinkRefused>().is_some(), "{told:#}");
    })
    .await;
}

/// A confirmation that fails once the open code is taken still tells the
/// new device the link stopped, instead of leaving it waiting an hour.
#[tokio::test(flavor = "multi_thread")]
async fn a_confirmation_that_fails_tells_the_new_device_the_link_stopped() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let code = bob.create_test_link_code().await.unwrap();
        let linking = begin_linking(&code, &root.path().join("phone"), &bucket).await;
        bob.pending_link().await.unwrap().unwrap();
        let Some(CheckOnNewDevice::Code(shown)) = linking.check_now().await.unwrap() else {
            panic!("the check answers this device");
        };
        bob.age_open_link(crate::membership::link::ANSWER_LIFETIME_MS);

        assert!(bob.confirm_link(&shown).await.is_err());

        let told = linking.check_now().await.unwrap_err();
        assert!(told.downcast_ref::<LinkRefused>().is_some(), "{told:#}");
    })
    .await;
}

/// A voucher removed while it confirms says so plainly, never "linked,
/// finishing", and tells the new device the link stopped.
#[tokio::test(flavor = "multi_thread")]
async fn a_voucher_removed_while_confirming_is_not_linked_and_finishing() {
    within(async {
        let (root, bucket, admin, bob) = admin_and_bob().await;
        let laptop = link_device(&admin, &bob, &root.path().join("laptop"), &bucket).await;
        sync_all(&[&admin, &bob, &laptop]).await;
        let code = laptop.create_test_link_code().await.unwrap();
        let linking = begin_linking(&code, &root.path().join("phone"), &bucket).await;
        laptop.pending_link().await.unwrap().unwrap();
        let Some(CheckOnNewDevice::Code(shown)) = linking.check_now().await.unwrap() else {
            panic!("the check answers this device");
        };
        admin.remove_devices(&[laptop.my_device_id()]).await.unwrap();

        let refused = laptop.confirm_link(&shown).await.unwrap_err();

        assert!(
            refused
                .downcast_ref::<crate::workspace::LinkKeptUnfinished>()
                .is_none(),
            "{refused:#}"
        );
        let told = linking.check_now().await.unwrap_err();
        assert!(told.downcast_ref::<LinkRefused>().is_some(), "{told:#}");
    })
    .await;
}

/// A code replaced while the dialog stayed open still works until it runs
/// out: a paste of the old one in its last minute links.
#[tokio::test(flavor = "multi_thread")]
async fn the_code_before_a_renewal_still_links_until_it_runs_out() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let old = bob.create_test_link_code().await.unwrap();
        let _renewed = bob.create_test_link_code().await.unwrap();
        let linking = begin_linking(&old, &root.path().join("phone"), &bucket).await;

        bob.pending_link()
            .await
            .unwrap()
            .expect("the old code's request opens");

        let Some(CheckOnNewDevice::Code(shown)) = linking.check_now().await.unwrap() else {
            panic!("the check answers this device");
        };
        bob.confirm_link(&shown).await.unwrap();
    })
    .await;
}

/// A code that ran out without being renewed says so in a way an app can
/// tell from a passing error, so its screen never keeps a dead code.
#[tokio::test(flavor = "multi_thread")]
async fn a_code_that_ran_out_says_so_by_type() {
    within(async {
        let (_root, _bucket, _admin, bob) = admin_and_bob().await;
        bob.create_test_link_code().await.unwrap();
        bob.age_open_link(crate::membership::link::LINK_CODE_LIFETIME_MS + 1);

        let ran_out = bob.pending_link().await.unwrap_err();

        assert!(
            ran_out
                .downcast_ref::<crate::workspace::LinkCodeRanOut>()
                .is_some(),
            "{ran_out:#}"
        );
    })
    .await;
}

/// Junk in the old code's request slot doesn't cost the code on screen:
/// a new device asking through it still opens.
#[tokio::test(flavor = "multi_thread")]
async fn junk_in_the_old_codes_slot_leaves_the_shown_code_working() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let old = bob.create_test_link_code().await.unwrap();
        let shown = bob.create_test_link_code().await.unwrap();
        bucket
            .put_link_slot(&old.token, "request", b"junk".to_vec())
            .await
            .unwrap();
        assert!(bob.pending_link().await.unwrap().is_none());
        let linking = begin_linking(&shown, &root.path().join("phone"), &bucket).await;

        bob.pending_link()
            .await
            .unwrap()
            .expect("the shown code's request opens");

        assert!(matches!(
            linking.check_now().await.unwrap(),
            Some(CheckOnNewDevice::Code(_))
        ));
    })
    .await;
}

/// ... and junk in the shown code's slot doesn't hide a real request
/// through the old code, which still works until it runs out.
#[tokio::test(flavor = "multi_thread")]
async fn junk_in_the_shown_codes_slot_leaves_the_old_code_working() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let old = bob.create_test_link_code().await.unwrap();
        let shown = bob.create_test_link_code().await.unwrap();
        bucket
            .put_link_slot(&shown.token, "request", b"junk".to_vec())
            .await
            .unwrap();
        let linking = begin_linking(&old, &root.path().join("phone"), &bucket).await;

        bob.pending_link()
            .await
            .unwrap()
            .expect("the old code's request opens");

        assert!(matches!(
            linking.check_now().await.unwrap(),
            Some(CheckOnNewDevice::Code(_))
        ));
    })
    .await;
}

/// A hand-over someone overwrote with another one that decodes is put back
/// as the one first sealed, as a deleted one is.
#[tokio::test(flavor = "multi_thread")]
async fn an_overwritten_hand_over_is_put_back() {
    within(async {
        let (root, bucket, _admin, bob) = admin_and_bob().await;
        let (code, linking) = handed_over(&bob, &root.path().join("phone"), &bucket).await;
        let first = bucket.link_slot(&code.token, "answer").await.unwrap().unwrap();
        let someone_else = crate::signing::SigningKeys::derive(&iroh::SecretKey::generate()).unwrap();
        let forged = crate::membership::handover::forged_handover_for_test(
            &someone_else,
            &code,
            &linking.request_device(),
        );
        bucket
            .put_link_slot(&code.token, "answer", Answer::Handover(forged).encode().unwrap())
            .await
            .unwrap();

        bob.sync().await;

        assert_eq!(
            bucket.link_slot(&code.token, "answer").await.unwrap().unwrap(),
            first
        );
    })
    .await;
}

/// Waits up to five seconds for `path` to be deleted: a linking store goes
/// once the last handle to it closes, and background work lets go of its
/// handles in its own time.
async fn wait_until_deleted(path: &std::path::Path) {
    for _ in 0..50 {
        if !path.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("{} is still there", path.display());
}
