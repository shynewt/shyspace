//! The bucket settings. The admin can change the region and keys (to fix a
//! mistake or rotate credentials); members pick the change up as an op and
//! reconnect. Moving to another endpoint or bucket would leave the data
//! behind, so those stay fixed.

use anyhow::{Context, Result, bail, ensure};
use tracing::warn;

use super::{
    Workspace,
    passes::{self, TwoKeys, check_two_keys, key_in},
};
use crate::{
    config,
    transport::bucket::{BucketConfig, MAX_RECOVERY_SNAPSHOT_BYTES, login::Login},
    views::{Change, PassStage, StorageSettings},
};

/// What the admin can change.
pub struct StorageUpdate<'a> {
    pub region: &'a str,
    pub access_key_id: &'a str,
    pub secret_access_key: &'a str,
}

impl Workspace {
    pub(crate) fn bucket_config(&self) -> Result<BucketConfig> {
        config::current_bucket(&self.state().store)
    }

    pub fn storage_settings(&self) -> Result<StorageSettings> {
        let bucket = self.bucket_config()?;
        Ok(StorageSettings {
            workspace_id: self.inner.config.workspace_id.clone(),
            endpoint: bucket.endpoint,
            bucket: bucket.bucket,
            region: bucket.region,
            access_key_id: bucket.access_key_id,
            recovery_snapshot_bytes: Workspace::recovery_snapshot_bytes(&self.state().store)?,
            recovery_snapshot_limit: MAX_RECOVERY_SNAPSHOT_BYTES,
        })
    }

    /// Checks the new settings against the bucket, then sends them to every
    /// current member. Keep the old key active until members have synced.
    pub async fn update_storage(&self, update: StorageUpdate<'_>) -> Result<()> {
        ensure!(
            self.is_admin(),
            "only the workspace admin can change storage settings"
        );
        let _no_other_change = self.inner.storage_change.lock().await;
        let current = self.bucket_config()?;
        let next = BucketConfig {
            region: update.region.trim().to_owned(),
            access_key_id: update.access_key_id.trim().to_owned(),
            secret_access_key: update.secret_access_key.trim().to_owned(),
            ..current.clone()
        };
        ensure!(
            !next.region.is_empty() && !next.access_key_id.is_empty() && !next.secret_access_key.is_empty(),
            "region, access key and secret key are all needed"
        );
        next.check_limits()?;
        let (stage, main_key) = {
            let state = self.state();
            (passes::stage(&state.store)?, passes::main_key(&state.store)?)
        };
        match (stage, main_key) {
            (PassStage::MovingOver, _) => {
                bail!("the storage key is already being changed; finish that first")
            }
            (PassStage::On, Some(main)) => {
                let keys = TwoKeys {
                    main,
                    reading: key_in(&next),
                };
                check_two_keys(&self.inner.connect, &next, &keys.checked()?).await?;
            }
            _ => {
                let login = Login::shared(next.clone());
                (self.inner.connect)(&self.inner.config.workspace_id, &login)?
                    .check_access()
                    .await
                    .context("checking the new storage settings")?;
            }
        }
        self.replace_bucket_key(next)?;
        self.try_to_refresh_recovery_snapshot().await;
        Ok(())
    }

    /// Reconnects with the settings now stored, after they changed.
    pub(crate) fn reconnect_bucket(&self) {
        let reconnected = self
            .login()
            .and_then(|login| (self.inner.connect)(&self.inner.config.workspace_id, &login));
        match reconnected {
            Ok(bucket) => {
                *self
                    .inner
                    .bucket
                    .write()
                    .expect("bucket lock poisoned by an earlier panic") = bucket;
                // Rewrite our head at the next check, naming the new key.
                self.inner
                    .confirmed_head_seq
                    .store(u64::MAX, std::sync::atomic::Ordering::SeqCst);
                // New keys can have other rights; the next sync checks again.
                if let Err(error) = self.forget_storage_protection() {
                    warn!("can't forget the last storage check: {error:#}");
                }
                self.inner.wake.notify_one();
            }
            Err(error) => warn!("can't use the new storage settings: {error:#}"),
        }
    }

    /// Reconnects first, so listeners already see the new bucket in use.
    pub(crate) fn on_storage_changed(&self, change: &Change) {
        if *change == Change::Storage {
            self.reconnect_bucket();
        }
    }
}
