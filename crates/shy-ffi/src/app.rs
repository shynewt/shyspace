//! Every workspace on the device: listing, opening, creating.

use std::sync::Arc;

use shy_core::{
    BucketConfig, Networking, Profile,
    membership::link::Platform,
    views::{RemovalNote, WorkspaceItem},
    workspace::{CheckAfterRestart, CheckOnNewDevice},
    workspaces::{DeviceKeys, LinkStop, Opened, ResumedLinkStep, Workspaces},
};

use crate::{
    DeviceKeyStore, ShyError, ShyWorkspace,
    keys::AppKeyStore,
    runtime::{run, run_blocking},
};

/// The workspaces kept in the app's data folder.
#[derive(uniffi::Object)]
pub struct ShyApp {
    workspaces: Arc<Workspaces>,
    networking: Networking,
    /// One opening at a time: the core's would open a workspace twice if
    /// two ran together, as when screens restore at once.
    opening: Arc<tokio::sync::Mutex<()>>,
}

/// A link a restart interrupted: still waiting for the hand-over, or reading.
#[derive(uniffi::Enum)]
pub enum ResumedLink {
    /// Still waiting for the hand-over, with where its check stands.
    Waiting {
        check: CheckAfterRestart,
    },
    Reading {
        workspace: Arc<ShyWorkspace>,
    },
}

/// How stopping a link ended.
#[derive(uniffi::Enum)]
pub enum LinkStopped {
    /// Stopped, and what it held wiped.
    Stopped,
    /// The workspace had added this device just before: it stays, joined.
    AlreadyJoined { workspace: Arc<ShyWorkspace> },
    /// The app was closing: the link is kept, to pick up at the next start.
    PutAside,
}

/// Bucket settings, opaque so the secret key can't end up in a log line.
#[derive(uniffi::Object)]
pub struct BucketSettings(BucketConfig);

#[derive(Debug, uniffi::Record)]
pub struct OpenFailure {
    pub workspace_id: String,
    pub reason: String,
}

fn failures(opened: Opened) -> Vec<OpenFailure> {
    opened
        .failed
        .into_iter()
        .map(|(workspace_id, error)| OpenFailure {
            workspace_id,
            reason: format!("{error:#}"),
        })
        .collect()
}

#[uniffi::export]
impl BucketSettings {
    #[uniffi::constructor]
    pub fn new(
        endpoint: String,
        region: String,
        bucket: String,
        access_key_id: String,
        secret_access_key: String,
    ) -> Arc<Self> {
        Arc::new(Self(BucketConfig {
            endpoint,
            region,
            bucket,
            access_key_id,
            secret_access_key,
        }))
    }
}

#[uniffi::export]
impl ShyApp {
    /// The workspaces in `data_dir`, with their device keys in `key_store`.
    #[uniffi::constructor]
    pub fn new(data_dir: String, key_store: Arc<dyn DeviceKeyStore>, networking: Networking) -> Arc<Self> {
        let keys = DeviceKeys::Host(Arc::new(AppKeyStore(key_store)));
        Arc::new(Self {
            workspaces: Arc::new(Workspaces::new(data_dir, keys)),
            networking,
            opening: Arc::default(),
        })
    }

    /// Opens every workspace not open yet. One that fails doesn't stop the
    /// others; the failures are returned. Safe to call from several places
    /// at once: they take turns.
    pub async fn open_all(&self) -> Result<Vec<OpenFailure>, ShyError> {
        let (workspaces, networking, opening) =
            (self.workspaces.clone(), self.networking, self.opening.clone());
        run(async move {
            let _turn = opening.lock().await;
            Ok(failures(workspaces.open_all(|| networking.into()).await?))
        })
        .await
    }

    /// Closes an open workspace and opens it again, since one that looks
    /// removed (`ShyWorkspace::is_likely_removed`) tries again only when it
    /// opens. Close every handle on it first: this fails while one is held,
    /// and `open_all` opens it once it's let go. Returns what failed to
    /// open, as `open_all` does.
    pub async fn reopen(&self, workspace_id: String) -> Result<Vec<OpenFailure>, ShyError> {
        let (workspaces, networking, opening) =
            (self.workspaces.clone(), self.networking, self.opening.clone());
        run(async move {
            let _turn = opening.lock().await;
            Ok(failures(
                workspaces.reopen(&workspace_id, || networking.into()).await?,
            ))
        })
        .await
    }

    /// Deletes every open workspace the admin removed this device from
    /// (`ShyWorkspace::is_to_be_erased`): its folder, then its device key,
    /// leaving a note. Says whether there was one. Call it at each
    /// `Change::Removed`, once the screens let go of the workspace;
    /// `open_all` finishes one cut short.
    pub async fn erase_removed(&self) -> Result<bool, ShyError> {
        let (workspaces, opening) = (self.workspaces.clone(), self.opening.clone());
        run(async move {
            let _turn = opening.lock().await;
            workspaces.erase_removed().await
        })
        .await
    }

    /// The workspaces deleted here after a removal, to say so until each
    /// note is dismissed.
    pub async fn removal_notes(&self) -> Result<Vec<RemovalNote>, ShyError> {
        let workspaces = self.workspaces.clone();
        run_blocking(move || workspaces.removal_notes()).await
    }

    pub async fn dismiss_removal_note(&self, workspace_id: String) -> Result<(), ShyError> {
        let workspaces = self.workspaces.clone();
        run_blocking(move || workspaces.dismiss_removal_note(&workspace_id)).await
    }

    /// Brings every open workspace online, and each one opened from now
    /// on: for an app made with `Networking::Offline` so pushes and
    /// background checks open them without network, once its screens show.
    pub async fn go_online(&self) -> Result<(), ShyError> {
        let workspaces = self.workspaces.clone();
        run(async move { workspaces.go_online().await }).await
    }

    /// Whether `text` is a whole link code that hasn't run out, so a screen
    /// can take it at once; the core's words for the person if not.
    pub fn read_link_code(&self, text: String) -> Result<(), ShyError> {
        Ok(Workspaces::read_link_code(&text)?)
    }

    /// Starts linking this device with the code from the person's other
    /// device, and waits until that device opens the request. Like every
    /// link step, it runs on in the core if the caller stops waiting, and
    /// calling it again waits for that same run.
    pub async fn begin_link(&self, code: String, platform: Platform) -> Result<CheckOnNewDevice, ShyError> {
        let workspaces = self.workspaces.clone();
        run(async move { workspaces.begin_link(&code, platform).await }).await
    }

    /// Waits until the person's device hands this one what it needs; the
    /// workspace then opens for reading.
    pub async fn wait_for_link_handover(&self) -> Result<Arc<ShyWorkspace>, ShyError> {
        let workspaces = self.workspaces.clone();
        run(async move { Ok(ShyWorkspace::new(workspaces.wait_for_link_handover().await?)) }).await
    }

    /// Waits until the admin's app adds this device; the joined workspace
    /// then takes the reading one's place (`Change::ReadingClosed`).
    pub async fn wait_until_linked(&self) -> Result<Arc<ShyWorkspace>, ShyError> {
        let (workspaces, networking) = (self.workspaces.clone(), self.networking);
        run(async move { Ok(ShyWorkspace::new(workspaces.wait_until_linked(networking).await?)) }).await
    }

    /// Stops linking this device for good, a running step too. Not for
    /// closing the app: a link survives that and resumes.
    pub async fn cancel_link(&self) -> Result<LinkStopped, ShyError> {
        let workspaces = self.workspaces.clone();
        run(async move {
            Ok(match workspaces.cancel_link().await? {
                LinkStop::Stopped => LinkStopped::Stopped,
                LinkStop::AlreadyJoined(workspace) => LinkStopped::AlreadyJoined {
                    workspace: ShyWorkspace::new(workspace),
                },
                LinkStop::PutAside => LinkStopped::PutAside,
            })
        })
        .await
    }

    /// Asks again where a resumed link stands before its hand-over, until it
    /// has a number to show or is confirmed.
    pub async fn recheck_link(&self) -> Result<CheckAfterRestart, ShyError> {
        let workspaces = self.workspaces.clone();
        run(async move { workspaces.recheck_link().await }).await
    }

    /// Picks up a link a restart interrupted, after `open_all`.
    pub async fn resume_link(&self) -> Result<Option<ResumedLink>, ShyError> {
        let workspaces = self.workspaces.clone();
        run(async move {
            Ok(workspaces.resume_link().await?.map(|step| match step {
                ResumedLinkStep::Waiting { check } => ResumedLink::Waiting { check },
                ResumedLinkStep::Reading(workspace) => ResumedLink::Reading {
                    workspace: ShyWorkspace::new(workspace),
                },
            }))
        })
        .await
    }

    /// The workspaces here, in the order the person arranged them.
    pub async fn workspaces(&self) -> Result<Vec<WorkspaceItem>, ShyError> {
        let workspaces = self.workspaces.clone();
        run_blocking(move || workspaces.rail()).await
    }

    /// Creates a workspace with this device's person as its admin.
    pub async fn create_workspace(
        &self,
        workspace_name: String,
        member_name: String,
        bucket: Arc<BucketSettings>,
    ) -> Result<Arc<ShyWorkspace>, ShyError> {
        let (workspaces, networking) = (self.workspaces.clone(), self.networking);
        run(async move {
            let profile = Profile {
                name: &member_name,
                is_bot: false,
            };
            let workspace = workspaces
                .create(&workspace_name, profile, bucket.0.clone(), networking)
                .await?;
            Ok(ShyWorkspace::new(workspace))
        })
        .await
    }

    /// Deletes a workspace from this device for good, closing it first if
    /// it's open: its folder, then its device key. Everyone else keeps it.
    /// Works on one that failed to open too. Waits for an open under way,
    /// which could otherwise reopen the folder being deleted.
    pub async fn leave(&self, workspace_id: String) -> Result<(), ShyError> {
        let (workspaces, opening) = (self.workspaces.clone(), self.opening.clone());
        run(async move {
            let _turn = opening.lock().await;
            workspaces.leave(&workspace_id).await
        })
        .await
    }

    /// An open workspace.
    pub fn workspace(&self, workspace_id: String) -> Option<Arc<ShyWorkspace>> {
        self.workspaces.find(&workspace_id).map(ShyWorkspace::new)
    }

    /// Closes every open workspace, after uploading what it can. One that fails
    /// doesn't stop the others; the failures are reported together.
    pub async fn close_all(&self) -> Result<(), ShyError> {
        let workspaces = self.workspaces.clone();
        run(async move {
            let mut failures = Vec::new();
            for workspace in workspaces.close_all().await {
                let workspace_id = workspace.workspace_id().to_owned();
                if let Err(error) = workspace.shutdown().await {
                    failures.push(format!("{workspace_id}: {error:#}"));
                }
            }
            anyhow::ensure!(
                failures.is_empty(),
                "couldn't close every workspace: {}",
                failures.join("; ")
            );
            Ok(())
        })
        .await
    }
}

#[cfg(any(test, feature = "memory-bucket"))]
#[uniffi::export]
impl ShyApp {
    /// Like `new`, but every workspace uses one bucket kept in memory, gone
    /// when the app quits. For tests and demos.
    #[uniffi::constructor]
    pub fn with_memory_bucket(
        data_dir: String,
        key_store: Arc<dyn DeviceKeyStore>,
        networking: Networking,
    ) -> Arc<Self> {
        Self::on_memory_bucket(data_dir, key_store, networking, MemoryBucket::new())
    }

    /// Like `with_memory_bucket`, on `bucket`, which a test can take down.
    #[uniffi::constructor]
    pub fn on_memory_bucket(
        data_dir: String,
        key_store: Arc<dyn DeviceKeyStore>,
        networking: Networking,
        bucket: Arc<MemoryBucket>,
    ) -> Arc<Self> {
        let keys = DeviceKeys::Host(Arc::new(AppKeyStore(key_store)));
        Arc::new(Self {
            workspaces: Arc::new(Workspaces::with_memory_bucket(data_dir, keys, &bucket.0)),
            networking,
            opening: Arc::default(),
        })
    }
}

/// A bucket kept in memory, for tests and demos. Taken down, it refuses
/// every request, as a bucket that can't be reached does.
#[cfg(any(test, feature = "memory-bucket"))]
#[derive(uniffi::Object)]
pub struct MemoryBucket(shy_core::transport::bucket::memory::MemoryBucket);

#[cfg(any(test, feature = "memory-bucket"))]
#[uniffi::export]
impl MemoryBucket {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self(Default::default()))
    }

    pub fn take_down(&self) {
        self.0.take_down();
    }

    /// Brings the bucket back with what it held.
    pub fn bring_back(&self) {
        self.0.bring_back();
    }
}
