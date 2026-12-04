//! The admin's view of a member's devices, and removing one of them.

use super::support::*;
use crate::{Workspace, views::member_id};

fn ids_of(admin: &Workspace, member: &Workspace) -> Vec<String> {
    admin
        .member_devices(&member.my_id())
        .unwrap()
        .into_iter()
        .map(|device| device.id)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_lists_a_members_devices_and_which_may_be_removed() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &phone]).await;

    let devices = admin.member_devices(&bob.my_id()).unwrap();

    assert_eq!(
        ids_of(&admin, &bob),
        [member_id(&bob.me()), member_id(&phone.me())]
    );
    let (first, linked) = (&devices[0], &devices[1]);
    assert!(first.is_first_device && first.linked_ms.is_none());
    assert!(!linked.is_first_device && linked.linked_ms.is_some());
    assert_eq!(first.linked_devices, [member_id(&phone.me())]);
    for device in &devices {
        assert!(!device.is_this_device);
        assert!(device.may_remove, "{:?}", device.why_not_removable);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_removes_a_members_first_device_and_their_phone_carries_on() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &phone]).await;

    admin.remove_member_device(&member_id(&bob.me())).await.unwrap();
    sync_all(&[&admin, &phone]).await;

    let members = admin.current_members().unwrap();
    assert!(!members.contains(&bob.me()) && members.contains(&phone.me()));
    let general = channel_id(&admin, "general");
    phone.send_message(&general, "still here", None).unwrap();
    sync_all(&[&admin, &phone]).await;
    assert!(texts_in(&admin, &general).contains(&"still here".to_string()));
    let left = admin.member_devices(&bob.my_id()).unwrap();
    assert_eq!(left.len(), 1);
    assert!(!left[0].may_remove);
    assert_eq!(
        left[0].why_not_removable.as_deref(),
        Some("To remove their last device, remove them from the workspace.")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admin_never_removes_a_members_last_device_on_its_own() {
    let (_root, _bucket, admin, bob) = admin_and_bob().await;

    let refused = admin.remove_member_device(&member_id(&bob.me())).await;

    let error = format!("{:#}", refused.expect_err("refused"));
    assert!(error.contains("remove them from the workspace"), "{error}");
    assert!(admin.current_members().unwrap().contains(&bob.me()));
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_members_device_and_its_links_takes_what_it_linked() {
    let (root, bucket, admin, bob) = admin_and_bob().await;
    let phone = link_device(&admin, &bob, &root.path().join("phone"), &bucket).await;
    sync_all(&[&admin, &bob, &phone]).await;
    let tablet = link_device(&admin, &phone, &root.path().join("tablet"), &bucket).await;
    sync_all(&[&admin, &bob, &phone, &tablet]).await;
    let listed = admin.member_devices(&bob.my_id()).unwrap();
    let phone_listed = listed
        .iter()
        .find(|device| device.id == member_id(&phone.me()))
        .unwrap();
    assert_eq!(phone_listed.linked_devices, [member_id(&tablet.me())]);

    admin
        .remove_member_device_and_its_links(&member_id(&phone.me()))
        .await
        .unwrap();

    let members = admin.current_members().unwrap();
    assert!(members.contains(&bob.me()));
    assert!(!members.contains(&phone.me()) && !members.contains(&tablet.me()));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_admins_own_devices_are_not_listed_as_a_members() {
    let (root, bucket, admin, _bob) = admin_and_bob().await;
    let laptop = link_device(&admin, &admin, &root.path().join("laptop"), &bucket).await;
    sync_all(&[&admin, &laptop]).await;

    let refused = admin.member_devices(&admin.my_id());

    let error = format!("{:#}", refused.expect_err("refused"));
    assert!(error.contains("your own device list"), "{error}");
    assert!(
        admin
            .remove_member_device(&member_id(&laptop.me()))
            .await
            .is_err()
    );
}
