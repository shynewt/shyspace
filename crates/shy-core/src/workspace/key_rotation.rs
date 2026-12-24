//! Changing a bucket key someone removed could still use: they keep it
//! until the admin deletes it at the provider. With one key for everyone,
//! any removal starts a rotation on the admin's device; with write passes,
//! only that of a device that held the main key does, as the key that only
//! reads shows a removed member nothing new. The admin saves a new key
//! (one for everyone goes to current members only, under the epoch key the
//! removal replaced), sees who has moved to it, deletes the old key at the
//! provider, and the app proves it dead. The old secrets are kept, in the
//! encrypted store on the admin's device only, just until each is proved
//! dead or the rotation is stopped.

use anyhow::{Result, ensure};
use iroh::PublicKey;
use serde::{Deserialize, Serialize};

use super::{
    Workspace,
    passes::{self, NEXT_SETTINGS_META},
};
use crate::{
    config,
    ops::Op,
    storage::Store,
    transport::{
        bucket::{BucketConfig, login::Login},
        heads::is_refused,
        passes::StorageKey,
    },
    views::{
        Change, OldKeyCheck, OldKeyState, OldStorageKey, PassStage, StorageKeyKind, StorageProvider,
        StorageRotation,
    },
};

const ROTATION_META: &str = "storage_rotation";

#[derive(Default, Serialize, Deserialize)]
struct Rotation {
    /// Access key ids a removed member had: never to be used again.
    compromised: Vec<String>,
    /// Keys replaced since the rotation began, until each is proved dead.
    old_keys: Vec<OldKey>,
    old_key: OldKeyState,
}

impl Rotation {
    /// Over once every replaced key is dead and no key in use is one a
    /// removed member had.
    fn is_over(&self, in_use: &KeysInUse) -> bool {
        self.old_keys.is_empty() && !self.has_compromised(in_use)
    }

    fn has_compromised(&self, in_use: &KeysInUse) -> bool {
        self.is_compromised(&in_use.settings) || self.is_main_compromised(in_use)
    }

    fn is_main_compromised(&self, in_use: &KeysInUse) -> bool {
        in_use.main.as_ref().is_some_and(|main| self.is_compromised(main))
    }

    /// The key this rotation is about: the one still to change, else the
    /// last one that was and is still to delete.
    fn key_to_change(&self, in_use: &KeysInUse, stage: PassStage) -> StorageKeyKind {
        if self.is_main_compromised(in_use) {
            return StorageKeyKind::Main;
        }
        match self.old_keys.last() {
            Some(old) if !self.has_compromised(in_use) => old.kind,
            _ => kind_in_settings(stage),
        }
    }

    fn is_compromised(&self, key_id: &str) -> bool {
        self.compromised.iter().any(|id| id == key_id)
    }

    /// Whether it is a replaced key that every member had.
    fn was_everyones(&self, key_id: &str) -> bool {
        self.old_keys
            .iter()
            .any(|old| old.access_key_id == key_id && old.kind != StorageKeyKind::Main)
    }

    /// `key_id` is in use from now on, so it isn't one to delete.
    fn use_key(&mut self, key_id: &str) {
        self.old_keys.retain(|kept| kept.access_key_id != key_id);
    }

    fn compromise(&mut self, key_id: String) {
        if !self.is_compromised(&key_id) {
            self.compromised.push(key_id);
        }
        self.old_key = OldKeyState::NotChecked;
    }

    /// Keeps `old` to prove it dead later, now that it is out of use.
    fn retire(&mut self, old: OldKey) {
        self.old_keys.push(old);
        self.old_key = OldKeyState::NotChecked;
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct OldKey {
    access_key_id: String,
    secret_access_key: String,
    /// Every key was shared before write passes.
    #[serde(default)]
    kind: StorageKeyKind,
}

/// What the key in the settings is.
fn kind_in_settings(stage: PassStage) -> StorageKeyKind {
    match stage {
        PassStage::On => StorageKeyKind::Reading,
        PassStage::Off | PassStage::MovingOver => StorageKeyKind::Shared,
    }
}

/// The access key ids in use now.
struct KeysInUse {
    settings: String,
    main: Option<String>,
}

fn keys_in_use(store: &Store) -> Result<KeysInUse> {
    Ok(KeysInUse {
        settings: config::current_bucket(store)?.access_key_id,
        main: passes::main_key(store)?.map(|key| key.access_key_id),
    })
}

fn load(store: &Store) -> Result<Option<Rotation>> {
    let Some(bytes) = store.meta(ROTATION_META)? else {
        return Ok(None);
    };
    // The error is left out: it could quote a secret.
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| anyhow::anyhow!("the saved bucket key rotation is unreadable"))
}

/// Whether a removed member had a key the workspace still uses.
pub(super) fn is_key_in_use_compromised(store: &Store) -> Result<bool> {
    let rotation = load(store)?;
    let in_use = keys_in_use(store)?;
    Ok(rotation.is_some_and(|rotation| rotation.has_compromised(&in_use)))
}

/// Saves `rotation`, or ends it if it is over. The recovery snapshot holds
/// this too (the old secrets, encrypted), so it is refreshed either way.
fn save(store: &Store, rotation: &Rotation, in_use: &KeysInUse) -> Result<()> {
    match rotation.is_over(in_use) {
        true => store.delete_meta(ROTATION_META)?,
        false => store.set_meta(ROTATION_META, &serde_json::to_vec(rotation)?)?,
    }
    Workspace::mark_recovery_snapshot_stale(store)
}

fn provider_of(endpoint: &str) -> StorageProvider {
    let host = endpoint.to_ascii_lowercase();
    if host.contains("scw.cloud") {
        StorageProvider::Scaleway
    } else if host.contains("r2.cloudflarestorage.com") {
        StorageProvider::R2
    } else if host.contains("backblazeb2.com") {
        StorageProvider::B2
    } else if host.contains("amazonaws.com") {
        StorageProvider::S3
    } else {
        StorageProvider::Other
    }
}

impl Workspace {
    /// `removed` were removed, or a device that was handed the settings
    /// never got in: a rotation is due for every key they could still write
    /// with, until new ones are in use and the old ones are dead. Marks the
    /// recovery snapshot stale either way.
    pub(crate) fn note_keys_left_behind(
        store: &Store,
        removed: &[PublicKey],
        admin: &PublicKey,
    ) -> Result<()> {
        let in_use = keys_in_use(store)?;
        let mut rotation = load(store)?.unwrap_or_default();
        if passes::stage(store)? != PassStage::On {
            rotation.compromise(in_use.settings.clone());
        }
        if let Some(main) = &in_use.main {
            for device in removed {
                if store.person_of(device)? == *admin {
                    rotation.compromise(main.clone());
                }
            }
        }
        save(store, &rotation, &in_use)
    }

    /// Refuses a key a removed member had.
    pub(super) fn ensure_not_compromised(&self, key_id: &str) -> Result<()> {
        let rotation = load(&self.state().store)?;
        let is_compromised = rotation.is_some_and(|rotation| rotation.is_compromised(key_id));
        ensure!(
            !is_compromised,
            "a removed member had this key; make a new one at your storage provider"
        );
        Ok(())
    }

    /// Refuses a key someone but the admin's own devices has or had, as a
    /// main key or beside one.
    pub(super) fn ensure_nobody_had(&self, key_id: &str) -> Result<()> {
        self.ensure_not_compromised(key_id)?;
        let rotation = load(&self.state().store)?;
        ensure!(
            !rotation.is_some_and(|rotation| rotation.was_everyones(key_id)),
            "every member had the key {key_id}; make a new one at your storage provider"
        );
        Ok(())
    }

    /// Sends `next` to every current member as the bucket settings, keeping
    /// the key it replaces (read in the same transaction) to prove it dead
    /// later: never one without the other, so the key in use is never
    /// offered for deletion.
    pub(crate) fn replace_bucket_key(&self, next: BucketConfig) -> Result<()> {
        self.ensure_not_compromised(&next.access_key_id)?;
        self.write_with(|store, _| {
            let current = config::current_bucket(store)?;
            // With only a new secret, it is still the key in use: deleting it
            // at the provider would cut everyone off.
            if current.access_key_id != next.access_key_id {
                let mut rotation = load(store)?.unwrap_or_default();
                let old = OldKey {
                    access_key_id: current.access_key_id,
                    secret_access_key: current.secret_access_key,
                    kind: kind_in_settings(passes::stage(store)?),
                };
                rotation.use_key(&next.access_key_id);
                rotation.retire(old);
                let in_use = KeysInUse {
                    settings: next.access_key_id.clone(),
                    ..keys_in_use(store)?
                };
                save(store, &rotation, &in_use)?;
            }
            // With them: a move to passes ends the moment its settings go out.
            store.delete_meta(NEXT_SETTINGS_META)?;
            Workspace::mark_recovery_snapshot_stale(store)?;
            Ok(Op::StorageSettings { bucket: next }.into())
        })?;
        self.emit(Change::KeyRotation);
        Ok(())
    }

    /// Keeps the main key `next` replaces, to prove it dead later. One that
    /// only got a new secret is still in use.
    pub(super) fn retire_main_key(store: &Store, old: StorageKey, next: &StorageKey) -> Result<()> {
        if old.access_key_id == next.access_key_id {
            return Ok(());
        }
        let mut rotation = load(store)?.unwrap_or_default();
        let old = OldKey {
            access_key_id: old.access_key_id,
            secret_access_key: old.secret_access_key,
            kind: StorageKeyKind::Main,
        };
        rotation.use_key(&next.access_key_id);
        rotation.retire(old);
        save(store, &rotation, &keys_in_use(store)?)
    }

    /// The main key goes out of use with no other in its place. If a removed
    /// device had it, it still has to be deleted and proved dead.
    pub(super) fn retire_unused_main_key(store: &Store) -> Result<()> {
        let (Some(main), Some(mut rotation)) = (passes::main_key(store)?, load(store)?) else {
            return Ok(());
        };
        if !rotation.is_compromised(&main.access_key_id) {
            return Ok(());
        }
        rotation.retire(OldKey {
            access_key_id: main.access_key_id,
            secret_access_key: main.secret_access_key,
            kind: StorageKeyKind::Main,
        });
        store.set_meta(ROTATION_META, &serde_json::to_vec(&rotation)?)
    }

    /// The rotation under way, for the admin; `None` when nothing is due.
    pub fn storage_rotation(&self) -> Result<Option<StorageRotation>> {
        if !self.is_admin() {
            return Ok(None);
        }
        let state = self.state();
        let Some(rotation) = load(&state.store)? else {
            return Ok(None);
        };
        let in_use = keys_in_use(&state.store)?;
        let old_keys = rotation.old_keys.iter().map(|old| OldStorageKey {
            kind: old.kind,
            access_key_id: old.access_key_id.clone(),
        });
        Ok(Some(StorageRotation {
            provider: provider_of(&config::current_bucket(&state.store)?.endpoint),
            key: rotation.key_to_change(&in_use, passes::stage(&state.store)?),
            has_new_key: !rotation.has_compromised(&in_use),
            old_keys: old_keys.collect(),
            old_key: rotation.old_key,
        }))
    }

    /// Proves the replaced keys deleted at the provider: each is tried with
    /// one read, right after the current key does the same, so a refusal
    /// can't be a network, clock or endpoint problem. Only a refusal counts
    /// as deleted; that key's secret is erased at once, and the rotation
    /// ends once none is left and the key in use is one no removed member had.
    pub async fn check_old_key_deleted(&self) -> Result<OldKeyCheck> {
        self.ensure_admin()?;
        let old_keys = load(&self.state().store)?
            .map(|rotation| rotation.old_keys)
            .unwrap_or_default();
        ensure!(!old_keys.is_empty(), "save the new bucket key first");
        let me = self.me();
        if self.bucket().probe_access(&me).await.is_err() {
            return self.note_old_key_check(&[], OldKeyCheck::Unknown);
        }
        let config = self.bucket_config()?;
        let mut dead = Vec::new();
        let mut check = OldKeyCheck::Dead;
        for old in &old_keys {
            let old_config = BucketConfig {
                access_key_id: old.access_key_id.clone(),
                secret_access_key: old.secret_access_key.clone(),
                ..config.clone()
            };
            let bucket = (self.inner.connect)(&self.inner.config.workspace_id, &Login::shared(old_config))?;
            match bucket.probe_access(&me).await {
                Ok(()) => check = OldKeyCheck::StillWorks,
                Err(error) if is_refused(&error) => dead.push(old.access_key_id.clone()),
                Err(_) if check == OldKeyCheck::Dead => check = OldKeyCheck::Unknown,
                Err(_) => {}
            }
        }
        self.note_old_key_check(&dead, check)
    }

    /// Erases the keys found `dead`, and ends the rotation if it is over.
    fn note_old_key_check(&self, dead: &[String], check: OldKeyCheck) -> Result<OldKeyCheck> {
        {
            let state = self.state();
            let Some(mut rotation) = load(&state.store)? else {
                return Ok(check);
            };
            rotation.old_keys.retain(|old| !dead.contains(&old.access_key_id));
            rotation.old_key = match check {
                OldKeyCheck::StillWorks => OldKeyState::StillWorks,
                OldKeyCheck::Dead if rotation.old_keys.is_empty() => OldKeyState::NotChecked,
                OldKeyCheck::Dead | OldKeyCheck::Unknown => OldKeyState::Unknown,
            };
            save(&state.store, &rotation, &keys_in_use(&state.store)?)?;
        }
        self.emit(Change::KeyRotation);
        Ok(check)
    }

    /// Ends the rotation without proving the old keys dead, erasing them.
    pub fn cancel_storage_rotation(&self) -> Result<()> {
        self.ensure_admin()?;
        {
            let state = self.state();
            state.store.delete_meta(ROTATION_META)?;
            Workspace::mark_recovery_snapshot_stale(&state.store)?;
        }
        self.emit(Change::KeyRotation);
        Ok(())
    }

    /// Checks again a check that couldn't tell; part of the 10-minute duties.
    pub(crate) async fn recheck_old_key_if_unknown(&self) -> Result<()> {
        let rotation = load(&self.state().store)?;
        let is_unknown = rotation.is_some_and(|rotation| {
            rotation.old_key == OldKeyState::Unknown && !rotation.old_keys.is_empty()
        });
        if is_unknown {
            self.check_old_key_deleted().await?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn kept_old_keys(&self) -> Result<usize> {
        Ok(load(&self.state().store)?.map_or(0, |rotation| rotation.old_keys.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_provider_is_told_from_the_endpoint() {
        let cases = [
            ("https://s3.fr-par.scw.cloud", StorageProvider::Scaleway),
            ("https://abc.r2.cloudflarestorage.com", StorageProvider::R2),
            ("https://s3.eu-central-003.backblazeb2.com", StorageProvider::B2),
            ("https://s3.eu-west-1.amazonaws.com", StorageProvider::S3),
            ("http://localhost:9000", StorageProvider::Other),
        ];
        for (endpoint, provider) in cases {
            assert_eq!(provider_of(endpoint), provider, "{endpoint}");
        }
    }

    /// A real S3 endpoint answering every request as a provider does for a
    /// deleted key: 403 InvalidAccessKeyId.
    async fn refusing_endpoint() -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 8192];
                let _ = socket.read(&mut request).await;
                let body = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>InvalidAccessKeyId</Code><Message>The access key does not exist.</Message></Error>";
                let response = format!(
                    "HTTP/1.1 403 Forbidden\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        format!("http://{address}")
    }

    #[tokio::test]
    async fn a_real_s3_bucket_refusing_a_deleted_key_counts_as_refused() {
        let config = BucketConfig {
            endpoint: refusing_endpoint().await,
            region: "us-east-1".into(),
            bucket: "shyspace".into(),
            access_key_id: "deleted-key".into(),
            secret_access_key: "deleted-secret".into(),
        };
        let error = config
            .connect("workspace-id")
            .unwrap()
            .probe_access(&iroh::SecretKey::generate().public())
            .await
            .expect_err("the provider refuses the key");
        assert!(is_refused(&error), "a 403 must count as refused: {error:#}");
    }
}
