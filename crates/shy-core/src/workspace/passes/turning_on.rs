//! Giving a workspace write passes, or a new one from its first day. The
//! admin makes two keys at Cloudflare: the main key and one that only
//! reads. A workspace that already shares a key moves over first: passes go
//! out, each device starts writing with its own as it updates, and once
//! they all do, the settings switch to the key that only reads and the old
//! one is ready to delete. So nobody is cut off on the way.

use anyhow::{Context, Result, bail, ensure};

use super::{MAIN_KEY_META, NEXT_SETTINGS_META, keep_main_key, load, main_key, stage};
use crate::{
    storage::Store,
    transport::{
        bucket::{
            BucketConfig, Connector,
            login::{Login, WriteKey},
            s3_connector,
        },
        heads::is_refused,
        passes::{Places, StorageKey, can_have_passes, sign_write_pass},
    },
    views::{Change, PassStage, StoragePasses},
    workspace::{Workspace, storage_moves::have_all_moved},
};

/// The two keys of a bucket whose workspace uses write passes.
#[derive(Clone, PartialEq, Eq)]
pub struct TwoKeys {
    /// Reads and writes, and signs everyone's passes.
    pub main: StorageKey,
    /// Only reads; every member gets it.
    pub reading: StorageKey,
}

/// Where a new workspace's data goes.
#[derive(Clone)]
pub struct NewStorage {
    /// What every member gets.
    pub settings: BucketConfig,
    /// With one, the key in the settings only reads, and members write
    /// with passes; without, everyone shares that key for both.
    pub main_key: Option<StorageKey>,
}

impl From<BucketConfig> for NewStorage {
    fn from(settings: BucketConfig) -> Self {
        Self {
            settings,
            main_key: None,
        }
    }
}

impl NewStorage {
    /// The bucket as the admin entered it: `settings` with the key they
    /// made, and a second key that only reads if they made one, which makes
    /// the first the main key.
    pub fn entered(settings: BucketConfig, reading: Option<StorageKey>) -> Result<Self> {
        let Some(reading) = reading else {
            return Ok(settings.into());
        };
        let main = key_in(&settings);
        let keys = TwoKeys { main, reading }.checked()?;
        Ok(Self {
            settings: with_key(&settings, &keys.reading),
            main_key: Some(keys.main),
        })
    }

    /// Checks the bucket takes the keys for what they are for, leaving
    /// nothing in it.
    pub async fn check(&self) -> Result<()> {
        match &self.main_key {
            Some(_) => self.check_for(&s3_connector(), "").await,
            None => self.settings.check().await,
        }
    }

    pub(crate) async fn check_for(&self, connect: &Connector, workspace_id: &str) -> Result<()> {
        self.settings.check_limits()?;
        match &self.main_key {
            Some(main) => {
                let keys = TwoKeys {
                    main: main.clone(),
                    reading: key_in(&self.settings),
                };
                check_two_keys(connect, &self.settings, &keys.checked()?).await
            }
            None => connect(workspace_id, &Login::shared(self.settings.clone()))?
                .check_access()
                .await
                .context("checking the bucket settings"),
        }
    }
}

/// The settings a recovery kit made now holds: those the workspace is
/// moving to, if it is. Their key reads already, and a kit with the old one
/// would stop working once that is deleted.
pub(crate) fn settings_for_the_kit(store: &Store) -> Result<BucketConfig> {
    match load(store, NEXT_SETTINGS_META)? {
        Some(next) => Ok(next),
        None => crate::config::current_bucket(store),
    }
}

/// The key in `settings`.
pub(crate) fn key_in(settings: &BucketConfig) -> StorageKey {
    StorageKey {
        access_key_id: settings.access_key_id.clone(),
        secret_access_key: settings.secret_access_key.clone(),
    }
}

fn trimmed(key: &StorageKey) -> StorageKey {
    StorageKey {
        access_key_id: key.access_key_id.trim().to_owned(),
        secret_access_key: key.secret_access_key.trim().to_owned(),
    }
}

impl TwoKeys {
    /// The keys as pasted, checked as far as they can be without the bucket.
    pub(crate) fn checked(&self) -> Result<Self> {
        let keys = Self {
            main: trimmed(&self.main),
            reading: trimmed(&self.reading),
        };
        for key in [&keys.main, &keys.reading] {
            ensure!(
                !key.access_key_id.is_empty() && !key.secret_access_key.is_empty(),
                "both keys need their access key id and secret"
            );
        }
        ensure!(
            keys.main.access_key_id != keys.reading.access_key_id,
            "both keys are the same one: make a second key that can only read"
        );
        Ok(keys)
    }
}

/// `settings` with `key` in place of its own.
fn with_key(settings: &BucketConfig, key: &StorageKey) -> BucketConfig {
    BucketConfig {
        access_key_id: key.access_key_id.clone(),
        secret_access_key: key.secret_access_key.clone(),
        ..settings.clone()
    }
}

/// Keeps the main key, and the settings to switch to once every device
/// writes with its pass.
pub(crate) fn start_moving(store: &Store, main: &StorageKey, next: &BucketConfig) -> Result<()> {
    keep_main_key(store, main)?;
    store.set_meta(NEXT_SETTINGS_META, &serde_json::to_vec(next)?)
}

const MAIN_KEY_REFUSED: &str = "Cloudflare doesn't let the main key write to this bucket. Check that you copied its access key ID and its secret, and that it has “Object Read & Write” for this bucket. If you pasted the two keys the wrong way round, swap them";
const MEMBERS_KEY_REFUSED: &str = "Cloudflare doesn't let the members' key read this bucket. Check that you copied its access key ID and its secret, and that it has “Object Read only” for this bucket";

/// Proves with the bucket itself that `keys` do what passes rest on: the
/// main key writes, the other one reads but doesn't write, and a pass is
/// held to its folder. Leaves nothing behind.
pub(crate) async fn check_two_keys(
    connect: &Connector,
    settings: &BucketConfig,
    keys: &TwoKeys,
) -> Result<()> {
    ensure!(
        can_have_passes(settings),
        "separate keys for reading and writing work with Cloudflare R2 only"
    );
    let reading = with_key(settings, &keys.reading);
    reading.check_limits()?;
    let scratch = format!("access-check-{}", hex::encode(rand::random::<[u8; 8]>()));
    let login = |writing| Login {
        settings: reading.clone(),
        writing,
    };
    let main = connect(&scratch, &login(WriteKey::Main(keys.main.clone())))?;
    main.try_writing_in("main")
        .await
        .map_err(|error| match is_refused(&error) {
            true => error.context(MAIN_KEY_REFUSED),
            false => error.context("checking the main key"),
        })?;
    main.check_access()
        .await
        .map_err(|error| match is_refused(&error) {
            true => error.context(MEMBERS_KEY_REFUSED),
            false => error.context("checking the two keys"),
        })?;

    let reading_only = connect(&scratch, &login(WriteKey::Shared))?;
    match reading_only.try_writing_in("reading").await {
        Ok(()) => bail!("the members' key can also write; make one with “Object Read only” permission"),
        Err(error) if is_refused(&error) => {}
        Err(error) => return Err(error.context("checking that the members' key can't write")),
    }

    let places = Places {
        folders: vec![format!("{scratch}/own/")],
        objects: Vec::new(),
    };
    let pass = sign_write_pass(settings, &keys.main, &places, crate::ops::now_ms()?)?;
    let limited = connect(
        &scratch,
        &login(WriteKey::Pass {
            pass,
            owner: iroh::SecretKey::generate().public(),
        }),
    )?;
    limited
        .try_writing_in("own")
        .await
        .context("Cloudflare refuses a write pass made with the main key; check that the key can read and write this bucket")?;
    match limited.try_writing_in("elsewhere").await {
        Err(error) if is_refused(&error) => Ok(()),
        Ok(()) => {
            bail!("Cloudflare doesn't hold write passes to their folder, so they would protect nothing")
        }
        Err(error) => Err(error.context("checking that a write pass is held to its folder")),
    }
}

impl Workspace {
    /// Where the workspace is with write passes, for the admin.
    pub fn storage_passes(&self) -> Result<StoragePasses> {
        let state = self.state();
        if !self.is_admin() {
            return Ok(StoragePasses {
                stage: PassStage::Off,
                is_possible: false,
                main_key_id: None,
            });
        }
        Ok(StoragePasses {
            stage: stage(&state.store)?,
            is_possible: can_have_passes(&crate::config::current_bucket(&state.store)?),
            main_key_id: main_key(&state.store)?.map(|key| key.access_key_id),
        })
    }

    /// Checks `keys` with the bucket and hands every device its pass. The
    /// shared key stays in use until every device writes with its pass.
    pub async fn start_using_passes(&self, keys: &TwoKeys) -> Result<()> {
        self.ensure_admin()?;
        let _no_other_change = self.inner.storage_change.lock().await;
        ensure!(
            stage(&self.state().store)? == PassStage::Off,
            "this workspace already has separate keys for reading and writing"
        );
        let keys = keys.checked()?;
        let settings = self.bucket_config()?;
        for key in [&keys.main, &keys.reading] {
            ensure!(
                key.access_key_id != settings.access_key_id,
                "every member has the key {} already; make two new ones",
                key.access_key_id
            );
            self.ensure_nobody_had(&key.access_key_id)?;
        }
        check_two_keys(&self.inner.connect, &settings, &keys).await?;
        self.state().store.atomically(|store| {
            start_moving(store, &keys.main, &with_key(&settings, &keys.reading))?;
            Workspace::mark_recovery_snapshot_stale(store)
        })?;
        self.reconnect_bucket();
        self.emit(Change::KeyRotation);
        self.try_to_renew_write_passes().await;
        self.try_to_refresh_recovery_snapshot().await;
        Ok(())
    }

    /// Sends everyone the key that only reads, without waiting for devices
    /// that don't write with their pass yet: until their app is updated,
    /// what they write reaches only who is online.
    pub async fn finish_moving_to_passes(&self) -> Result<()> {
        self.ensure_admin()?;
        let _no_other_change = self.inner.storage_change.lock().await;
        let next: Option<BucketConfig> = load(&self.state().store, NEXT_SETTINGS_META)?;
        let next = next.context("no change of storage keys is under way")?;
        self.tend_storage_grants().await?;
        self.replace_bucket_key(next)?;
        self.try_to_refresh_recovery_snapshot().await;
        Ok(())
    }

    /// Has the next pass, right away, look at who has moved and finish.
    /// Skipped while passes are being handed out: that ends with a look too.
    pub(crate) fn finish_moving_to_passes_soon(&self) -> Result<()> {
        if stage(&self.state().store)? == PassStage::MovingOver
            && let Ok(mut issued) = self.inner.issued_grants.try_lock()
        {
            issued.look_again_soon();
            self.inner.wake.notify_one();
        }
        Ok(())
    }

    /// Finishes once every device writes with its pass; part of the admin's
    /// passes while it is moving over, though it looks only now and then.
    pub(crate) async fn finish_moving_to_passes_when_all_have(&self) -> Result<()> {
        if !self.is_admin() || stage(&self.state().store)? != PassStage::MovingOver {
            return Ok(());
        }
        if !self.take_moves_check_due().await {
            return Ok(());
        }
        match have_all_moved(&self.read_storage_moves().await?) {
            true => self.finish_moving_to_passes().await,
            false => Ok(()),
        }
    }

    /// Signs everyone's passes with `key` from now on, which the admin made
    /// to replace the main key.
    pub async fn replace_main_key(&self, key: &StorageKey) -> Result<()> {
        self.ensure_admin()?;
        let _no_other_change = self.inner.storage_change.lock().await;
        let (old, settings) = {
            let store = &self.state().store;
            let settings: Option<BucketConfig> = load(store, NEXT_SETTINGS_META)?;
            (
                main_key(store)?.context("this workspace has no main storage key")?,
                settings.map_or_else(|| crate::config::current_bucket(store), Ok)?,
            )
        };
        let keys = TwoKeys {
            main: key.clone(),
            reading: key_in(&settings),
        }
        .checked()?;
        ensure!(keys.main != old, "this is the main key in use already");
        self.ensure_nobody_had(&keys.main.access_key_id)?;
        check_two_keys(&self.inner.connect, &settings, &keys).await?;
        self.state().store.atomically(|store| {
            keep_main_key(store, &keys.main)?;
            Workspace::retire_main_key(store, old, &keys.main)?;
            Workspace::mark_recovery_snapshot_stale(store)
        })?;
        self.reconnect_bucket();
        self.emit(Change::KeyRotation);
        self.try_to_renew_write_passes().await;
        self.try_to_refresh_recovery_snapshot().await;
        Ok(())
    }

    /// Goes back to the one shared key, while that is still the key in the
    /// settings.
    pub async fn stop_moving_to_passes(&self) -> Result<()> {
        self.ensure_admin()?;
        let _no_other_change = self.inner.storage_change.lock().await;
        // Nothing new goes out from here on, and the next pass looks for
        // what another of the admin's devices put up meanwhile.
        let mut issued = self.inner.issued_grants.lock().await;
        ensure!(
            stage(&self.state().store)? == PassStage::MovingOver,
            "no change of storage keys is under way"
        );
        // A device whose pass is gone writes with the shared key again.
        for grant in self.bucket().storage_grants().await? {
            self.bucket().delete_storage_grant(&grant.device).await?;
        }
        self.state().store.atomically(|store| {
            Workspace::retire_unused_main_key(store)?;
            store.delete_meta(MAIN_KEY_META)?;
            store.delete_meta(NEXT_SETTINGS_META)?;
            Workspace::mark_recovery_snapshot_stale(store)
        })?;
        issued.look_again_soon();
        drop(issued);
        self.reconnect_bucket();
        self.emit(Change::KeyRotation);
        self.try_to_refresh_recovery_snapshot().await;
        Ok(())
    }
}
