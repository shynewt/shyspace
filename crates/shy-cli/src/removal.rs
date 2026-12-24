//! A member the admin removed: its copy of the workspace is deleted, and
//! the command says so instead of running. One that only looks removed
//! keeps its copy, and shows nothing of it until it proves to be in.

use anyhow::{Result, bail};
use shy_core::{DataDir, Networking, Workspace, views::Change};
use tokio::sync::broadcast::{Receiver, error::RecvError};

/// Opens the workspace in `data`, unless this member is out of it.
pub async fn open(data: &DataDir, networking: Networking) -> Result<Workspace> {
    let workspace = Workspace::open(data, networking).await?;
    if workspace.status().locked {
        // The admin may have let it back in since, or removed it for sure.
        workspace.sync().await;
    }
    match is_shut_out(&workspace)? {
        true => turn_away(data, workspace).await,
        false => Ok(workspace),
    }
}

/// Ends once the admin removes this member, or it looks removed.
pub async fn until_removed(workspace: &Workspace, mut changes: Receiver<Change>) {
    let is_in = || {
        let status = workspace.status();
        !status.removed && !status.locked
    };
    while is_in() {
        if let Err(RecvError::Closed) = changes.recv().await {
            return;
        }
    }
}

/// What to say once serving an agent `ended`. That this member is out goes
/// first: the last upload fails then too, as a rule. `workspace` is the last
/// handle on it.
pub async fn after_serving(data: &DataDir, workspace: Workspace, ended: Result<()>) -> Result<()> {
    ensure_still_in(data, workspace).await?;
    ended
}

async fn ensure_still_in(data: &DataDir, workspace: Workspace) -> Result<()> {
    match is_shut_out(&workspace)? {
        true => turn_away(data, workspace).await,
        false => Ok(()),
    }
}

fn is_shut_out(workspace: &Workspace) -> Result<bool> {
    Ok(workspace.is_to_be_erased()? || workspace.status().locked)
}

async fn turn_away<T>(data: &DataDir, workspace: Workspace) -> Result<T> {
    let name = workspace.name().to_owned();
    if !workspace.is_to_be_erased()? {
        bail!(
            "this member may have been removed from \"{name}\": its storage and the admin's device refuse it. \
             Nothing was deleted. If it's a mistake, or the storage key just changed, ask the admin, then try again"
        );
    }
    workspace.stop_background();
    drop(workspace);
    data.delete().await?;
    bail!("the admin removed this member from \"{name}\", so its data and key were deleted here");
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use shy_core::{
        BucketConfig, KeyStorage, Profile,
        transport::bucket::memory::MemoryBucket,
        workspaces::{DeviceKeys, Workspaces},
    };

    use super::*;

    struct Member {
        _root: tempfile::TempDir,
        data: DataDir,
        workspace: Workspace,
    }

    impl Member {
        async fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let keys = root.path().join("keys");
            std::fs::create_dir(&keys).unwrap();
            let app = Workspaces::with_memory_bucket(
                root.path(),
                DeviceKeys::Files(keys.clone()),
                &MemoryBucket::default(),
            );
            let profile = Profile {
                name: "Ada",
                is_bot: true,
            };
            let settings = BucketConfig {
                endpoint: "https://s3.example.com".into(),
                bucket: "acme".into(),
                region: "auto".into(),
                access_key_id: "key".into(),
                secret_access_key: "secret".into(),
            };
            let workspace = app
                .create("Acme", profile, settings, Networking::Offline)
                .await
                .unwrap();
            let id = workspace.workspace_id();
            let key = KeyStorage::File(keys.join(format!("{id}.key")));
            let data = DataDir::new(root.path().join("workspaces").join(id), key);
            Self {
                _root: root,
                data,
                workspace,
            }
        }

        async fn refusal_and_whether_data_stays(self) -> (String, bool) {
            let ended = Err(anyhow::anyhow!("uploading unsent changes failed"));
            let refused = after_serving(&self.data, self.workspace, ended)
                .await
                .unwrap_err();
            (format!("{refused:#}"), self.data.path.exists())
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_member_that_is_in_goes_on() {
        let member = Member::new().await;

        after_serving(&member.data, member.workspace, Ok(()))
            .await
            .unwrap();

        assert!(member.data.path.exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_removed_members_copy_is_deleted() {
        let member = Member::new().await;
        member.workspace.rehearse_removal();

        let (reason, is_kept) = member.refusal_and_whether_data_stays().await;

        assert!(
            reason.contains("the admin removed this member from \"Acme\""),
            "{reason}"
        );
        assert!(!is_kept);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_member_that_only_looks_removed_is_refused_and_keeps_its_copy() {
        let member = Member::new().await;
        member.workspace.rehearse_likely_removal();

        let (reason, is_kept) = member.refusal_and_whether_data_stays().await;

        assert!(reason.contains("may have been removed from \"Acme\""), "{reason}");
        assert!(is_kept);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn serving_ends_once_a_member_looks_removed() {
        let member = Member::new().await;
        let changes = member.workspace.subscribe();
        let ended = until_removed(&member.workspace, changes);
        tokio::pin!(ended);
        let has_ended = tokio::time::timeout(Duration::from_millis(50), &mut ended).await;
        assert!(has_ended.is_err(), "it is in");

        member.workspace.rehearse_likely_removal();

        tokio::time::timeout(Duration::from_secs(10), ended)
            .await
            .unwrap();
    }
}
