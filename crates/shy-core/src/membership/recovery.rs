//! Admin recovery. If the admin's device is lost, membership could never change
//! again. So the admin keeps a recovery kit (a code to store in a password
//! manager), and after every membership change their app uploads an encrypted
//! snapshot of its admin state to the bucket. Restoring on a new device needs
//! only the kit; messages and pages come back from the bucket as usual.
//!
//! Only restore when the old device is truly gone: two live copies of the
//! admin would make conflicting membership changes.

use std::ops::RangeInclusive;

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, Generate, KeyInit, Payload},
};
use iroh::PublicKey;
use serde::{Deserialize, Serialize};
use tracing::warn;
use zeroize::Zeroizing;

use super::{code_version::CodeKind, commit};
use crate::{
    config::{CONFIG_FILE, write_private_file},
    crypto,
    keys::DeviceKey,
    signing::{Scheme, SignerId},
    storage::{snapshot_database, snapshot_store_without_content},
    transport::bucket::{
        Bucket, BucketConfig, Connector, MAX_RECOVERY_SNAPSHOT_BYTES, login::Login, s3_connector,
    },
    workspace::{DataDir, MLS_FILE, STORE_FILE, Workspace, WorkspaceOptions, passes::settings_for_the_kit},
};

const RECOVERY_KIT: CodeKind = CodeKind {
    tag: "shyrec",
    version: 3,
    oldest_accepted: 3,
    name: "recovery kit",
    if_older: "This version can't restore it.",
    unrecognised: "not a shyspace recovery kit",
};
const RECOVERY_KEY_META: &str = "recovery_key";
/// Bumped on every membership change; the snapshot is current when the
/// uploaded generation matches.
const CHANGE_GENERATION_META: &str = "recovery_change_generation";
const UPLOADED_GENERATION_META: &str = "recovery_uploaded_generation";
/// The latest generation whose snapshot was too large to upload.
const OVERSIZED_GENERATION_META: &str = "recovery_oversized_generation";
/// How large the last snapshot was, uploaded or not.
const SNAPSHOT_BYTES_META: &str = "recovery_snapshot_bytes";
/// The epoch of the last snapshot uploaded, or of the note saying it
/// outgrew the kit: commits leaving earlier epochs may be in the bucket.
const SNAPSHOT_EPOCH_META: &str = "recovery_snapshot_epoch";

const SNAPSHOT_KEY_CONTEXT: &str = "shyspace recovery snapshot v2";
const OUTGROWN_KEY_CONTEXT: &str = "shyspace recovery outgrown v1";
/// The layouts of the snapshot and the outgrown note, written in clear in
/// front of each and bound into its encryption, so a later layout reads as
/// newer. Unsealed, the number is only a hint: anyone with the bucket keys
/// can write one.
const SNAPSHOT_FORMAT: u8 = 1;
const OUTGROWN_FORMAT: u8 = 1;
/// The oldest layouts this version reads: 0.1.8's, for good, as a kit and
/// its snapshot are kept for years.
const OLDEST_SNAPSHOT_FORMAT: u8 = 1;
const OLDEST_OUTGROWN_FORMAT: u8 = 1;
const NEWER_SNAPSHOT: &str = "this recovery snapshot may have been saved by a newer version of shyspace; update shyspace, then restore";
const OLDER_SNAPSHOT: &str = "this recovery snapshot may have been saved by an older version of shyspace, which this version can't restore";

/// Everything needed to restore the admin on a new device. A secret: it
/// unlocks the admin role and contains the bucket credentials.
#[derive(Serialize, Deserialize)]
struct RecoveryKit {
    workspace_id: String,
    admin: PublicKey,
    /// The hash of the admin's ML-DSA key, to check the admin's commits
    /// before restoring.
    admin_key_hash: [u8; 32],
    bucket: BucketConfig,
    recovery_key: [u8; 32],
}

/// The workspace a recovery kit restores, read without restoring anything.
pub(crate) fn kit_workspace_id(recovery_kit: &str) -> Result<String> {
    Ok(RecoveryKit::decode(recovery_kit)?.workspace_id)
}

impl RecoveryKit {
    fn admin_signer(&self) -> SignerId {
        SignerId {
            ed25519: self.admin,
            scheme: Scheme::Ed25519MlDsa65,
            key_hash: self.admin_key_hash,
        }
    }

    fn encode(&self) -> Result<Zeroizing<String>> {
        let bytes = Zeroizing::new(postcard::to_stdvec(self)?);
        Ok(Zeroizing::new(format!(
            "{}{}",
            RECOVERY_KIT.prefix(),
            URL_SAFE_NO_PAD.encode(bytes.as_slice())
        )))
    }

    fn decode(code: &str) -> Result<Self> {
        let (_, payload) = RECOVERY_KIT.payload(code.trim())?;
        let bytes = Zeroizing::new(
            URL_SAFE_NO_PAD
                .decode(payload)
                .context("the recovery kit is damaged")?,
        );
        postcard::from_bytes(&bytes).context("the recovery kit is damaged")
    }
}

/// The admin's local state, minus what the bucket can give back.
#[derive(Serialize, Deserialize)]
struct Snapshot {
    /// The MLS epoch this snapshot is at. Restore refuses it if the bucket
    /// holds an admin commit from this epoch onward, i.e. it's stale.
    epoch: u64,
    device_key: [u8; 32],
    workspace_json: Vec<u8>,
    store_db: Vec<u8>,
    mls_db: Vec<u8>,
}

/// What the admin's app leaves beside the last snapshot that fit, once a
/// later one outgrew what restore reads.
#[derive(Serialize, Deserialize)]
struct Outgrown {
    /// The epoch the snapshot that didn't fit was taken at.
    epoch: u64,
    snapshot_bytes: u64,
}

fn kit_cipher(context: &str, recovery_key: &[u8; 32]) -> XChaCha20Poly1305 {
    let key = Zeroizing::new(blake3::derive_key(context, recovery_key));
    XChaCha20Poly1305::new((&*key).into())
}

/// What a kit opens: the plaintext, or why not.
enum Opened {
    Plaintext(Zeroizing<Vec<u8>>),
    /// Claims a newer format than ours; only a hint, as it is unsealed.
    Newer,
    /// Claims a format older than any we read; also only a hint.
    Older,
    /// Not sealed with this kit for this workspace in the format it claims.
    Unopened,
}

/// The format goes first, so it can't collide with the workspace id.
fn kit_aad(format: u8, workspace_id: &str) -> Vec<u8> {
    [&[format], workspace_id.as_bytes()].concat()
}

fn seal_for_kit(
    cipher: &XChaCha20Poly1305,
    format: u8,
    workspace_id: &str,
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let nonce = XNonce::generate();
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad: &kit_aad(format, workspace_id),
            },
        )
        .map_err(|_| anyhow!("encrypting for the recovery kit failed"))?;
    Ok([&[format], nonce.as_slice(), &ciphertext].concat())
}

/// Opens what was sealed in any of `formats`, under the format it claims.
fn open_from_kit(
    cipher: &XChaCha20Poly1305,
    formats: RangeInclusive<u8>,
    workspace_id: &str,
    sealed: &[u8],
) -> Opened {
    let Some((&found, rest)) = sealed.split_first() else {
        return Opened::Unopened;
    };
    if found > *formats.end() {
        return Opened::Newer;
    }
    if found < *formats.start() {
        return Opened::Older;
    }
    let Some((nonce, ciphertext)) = rest.split_at_checked(24) else {
        return Opened::Unopened;
    };
    let Ok(nonce) = <[u8; 24]>::try_from(nonce) else {
        return Opened::Unopened;
    };
    match cipher.decrypt(
        &nonce.into(),
        Payload {
            msg: ciphertext,
            aad: &kit_aad(found, workspace_id),
        },
    ) {
        Ok(plaintext) => Opened::Plaintext(Zeroizing::new(plaintext)),
        Err(_) => Opened::Unopened,
    }
}

fn seal_snapshot(recovery_key: &[u8; 32], workspace_id: &str, snapshot: &Snapshot) -> Result<Vec<u8>> {
    let plaintext = Zeroizing::new(postcard::to_stdvec(snapshot)?);
    seal_for_kit(
        &kit_cipher(SNAPSHOT_KEY_CONTEXT, recovery_key),
        SNAPSHOT_FORMAT,
        workspace_id,
        &plaintext,
    )
}

fn open_snapshot(recovery_key: &[u8; 32], workspace_id: &str, sealed: &[u8]) -> Result<Snapshot> {
    ensure!(sealed.len() > 25, "the recovery snapshot is damaged");
    let cipher = kit_cipher(SNAPSHOT_KEY_CONTEXT, recovery_key);
    match open_from_kit(
        &cipher,
        OLDEST_SNAPSHOT_FORMAT..=SNAPSHOT_FORMAT,
        workspace_id,
        sealed,
    ) {
        Opened::Plaintext(plaintext) => Ok(postcard::from_bytes(&plaintext)?),
        Opened::Newer => bail!(NEWER_SNAPSHOT),
        Opened::Older => bail!(OLDER_SNAPSHOT),
        Opened::Unopened => bail!("the recovery snapshot doesn't match this kit"),
    }
}

fn seal_outgrown(recovery_key: &[u8; 32], workspace_id: &str, outgrown: &Outgrown) -> Result<Vec<u8>> {
    let plaintext = postcard::to_stdvec(outgrown)?;
    seal_for_kit(
        &kit_cipher(OUTGROWN_KEY_CONTEXT, recovery_key),
        OUTGROWN_FORMAT,
        workspace_id,
        &plaintext,
    )
}

/// `None` for a note this kit didn't seal: only the kit's holder can write
/// one, and anyone with the bucket keys can put junk there, including a
/// claim of a newer format.
fn open_outgrown(recovery_key: &[u8; 32], workspace_id: &str, sealed: &[u8]) -> Option<Outgrown> {
    let cipher = kit_cipher(OUTGROWN_KEY_CONTEXT, recovery_key);
    match open_from_kit(
        &cipher,
        OLDEST_OUTGROWN_FORMAT..=OUTGROWN_FORMAT,
        workspace_id,
        sealed,
    ) {
        Opened::Plaintext(plaintext) => postcard::from_bytes(&plaintext).ok(),
        Opened::Newer => {
            warn!("passing over a recovery note that claims a newer format");
            None
        }
        Opened::Older => {
            warn!("passing over a recovery note that claims a format older than any this version reads");
            None
        }
        Opened::Unopened => None,
    }
}

fn generation(store: &crate::storage::Store, key: &str) -> Result<u64> {
    match store.meta(key)? {
        None => Ok(0),
        Some(bytes) => Ok(u64::from_be_bytes(
            bytes
                .try_into()
                .map_err(|_| anyhow!("stored recovery generation is corrupt"))?,
        )),
    }
}

impl Workspace {
    pub fn has_recovery_kit(&self) -> Result<bool> {
        Ok(self.state().store.meta(RECOVERY_KEY_META)?.is_some())
    }

    /// The admin's recovery kit, created the first time. Uploads a fresh
    /// snapshot so the kit works right away.
    pub async fn recovery_kit(&self) -> Result<Zeroizing<String>> {
        ensure!(self.is_admin(), "only the workspace admin has a recovery kit");
        let recovery_key = {
            let store = &self.state().store;
            match store.meta(RECOVERY_KEY_META)? {
                Some(bytes) => {
                    let bytes = Zeroizing::new(bytes);
                    bytes
                        .as_slice()
                        .try_into()
                        .map_err(|_| anyhow!("the stored recovery key is corrupt"))?
                }
                None => {
                    let key: [u8; 32] = rand::random();
                    store.set_meta(RECOVERY_KEY_META, &key)?;
                    key
                }
            }
        };
        let recovery_key = Zeroizing::new(recovery_key);
        {
            let store = &self.state().store;
            store.delete_meta(UPLOADED_GENERATION_META)?;
            store.delete_meta(OVERSIZED_GENERATION_META)?;
        }
        self.refresh_recovery_snapshot().await?;
        ensure!(
            self.state().store.meta(OVERSIZED_GENERATION_META)?.is_none(),
            "the recovery snapshot is too large for restore to read ({} MB at most), so a recovery kit can't restore this workspace",
            MAX_RECOVERY_SNAPSHOT_BYTES / (1024 * 1024)
        );
        let config = &self.inner.config;
        RecoveryKit {
            workspace_id: config.workspace_id.clone(),
            admin: config.admin,
            admin_key_hash: self.inner.signing_keys.signer_id().key_hash,
            bucket: settings_for_the_kit(&self.state().store)?,
            recovery_key: *recovery_key,
        }
        .encode()
    }

    /// How large the last recovery snapshot was, if this device took one.
    pub(crate) fn recovery_snapshot_bytes(store: &crate::storage::Store) -> Result<Option<u64>> {
        let Some(bytes) = store.meta(SNAPSHOT_BYTES_META)? else {
            return Ok(None);
        };
        let bytes: [u8; 8] = bytes
            .try_into()
            .map_err(|_| anyhow!("the stored recovery snapshot size is corrupt"))?;
        Ok(Some(u64::from_be_bytes(bytes)))
    }

    /// Records that admin state changed and needs a new snapshot.
    pub(crate) fn mark_recovery_snapshot_stale(store: &crate::storage::Store) -> Result<()> {
        let next = generation(store, CHANGE_GENERATION_META)? + 1;
        store.set_meta(CHANGE_GENERATION_META, &next.to_be_bytes())
    }

    /// Refreshes it after a change that is made already, which a failure
    /// here must not hide: the next sync pass tries again.
    pub(crate) async fn try_to_refresh_recovery_snapshot(&self) {
        if let Err(error) = self.refresh_recovery_snapshot().await {
            warn!("couldn't refresh the recovery snapshot yet: {error:#}");
        }
    }

    /// Uploads a new snapshot if membership changed since the last one. Does
    /// nothing until the admin has created a recovery kit.
    pub(crate) async fn refresh_recovery_snapshot(&self) -> Result<()> {
        // One refresh at a time, so an older snapshot can't land after a newer one.
        let _guard = self.inner.recovery_lock.lock().await;
        let (generation_taken, epoch, recovery_key, sealed) = {
            let state = self.state();
            let Some(recovery_key) = state.store.meta(RECOVERY_KEY_META)? else {
                return Ok(());
            };
            let current = generation(&state.store, CHANGE_GENERATION_META)?;
            let is_done = |meta: &str| -> Result<bool> {
                Ok(state.store.meta(meta)?.is_some() && generation(&state.store, meta)? == current)
            };
            if is_done(UPLOADED_GENERATION_META)? || is_done(OVERSIZED_GENERATION_META)? {
                return Ok(());
            }
            let recovery_key: Zeroizing<[u8; 32]> = Zeroizing::new(
                recovery_key
                    .as_slice()
                    .try_into()
                    .map_err(|_| anyhow!("the stored recovery key is corrupt"))?,
            );
            // Taken under the state lock so the store and MLS copies agree.
            let epoch = state.mls.epoch()?;
            let snapshot = self.take_snapshot(epoch)?;
            let sealed = seal_snapshot(&recovery_key, &self.inner.config.workspace_id, &snapshot)?;
            (current, epoch, recovery_key, sealed)
        };
        let size = sealed.len() as u64;
        self.state()
            .store
            .set_meta(SNAPSHOT_BYTES_META, &size.to_be_bytes())?;
        if size > MAX_RECOVERY_SNAPSHOT_BYTES {
            // Refusing here would hold back the commit that changed
            // membership. The kit keeps its older snapshot, which restore then
            // refuses as stale rather than splitting the group, and the note
            // beside it tells restore why.
            warn!(
                "the recovery snapshot ({} bytes) is too large for restore to read; the recovery kit can't restore this workspace",
                sealed.len()
            );
            let outgrown = Outgrown {
                epoch,
                snapshot_bytes: size,
            };
            let note = seal_outgrown(&recovery_key, &self.inner.config.workspace_id, &outgrown)?;
            self.bucket().put_recovery_outgrown(note).await?;
            return self.record_snapshot_taken(OVERSIZED_GENERATION_META, generation_taken, epoch);
        }
        self.bucket().put_recovery_snapshot(sealed).await?;
        self.bucket().delete_recovery_outgrown().await?;
        self.record_snapshot_taken(UPLOADED_GENERATION_META, generation_taken, epoch)
    }

    fn record_snapshot_taken(&self, generation_meta: &str, generation_taken: u64, epoch: u64) -> Result<()> {
        self.state().store.atomically(|store| {
            store.set_meta(SNAPSHOT_EPOCH_META, &epoch.to_be_bytes())?;
            store.set_meta(generation_meta, &generation_taken.to_be_bytes())
        })
    }

    /// The commits that may be in the bucket, by the epoch they leave:
    /// those before the epoch the last recovery snapshot covers (uploaded,
    /// or too large and noted as outgrown), or all of them (`None`) on a
    /// device with no recovery kit.
    pub(crate) fn commits_the_snapshot_covers(store: &crate::storage::Store) -> Result<Option<u64>> {
        if store.meta(RECOVERY_KEY_META)?.is_none() {
            return Ok(None);
        }
        let Some(bytes) = store.meta(SNAPSHOT_EPOCH_META)? else {
            return Ok(Some(0));
        };
        let bytes: [u8; 8] = bytes
            .try_into()
            .map_err(|_| anyhow!("the stored recovery snapshot epoch is corrupt"))?;
        Ok(Some(u64::from_be_bytes(bytes)))
    }

    fn take_snapshot(&self, epoch: u64) -> Result<Snapshot> {
        let data = &self.inner.data;
        let scratch = tempfile::Builder::new()
            .prefix("recovery-")
            .tempdir_in(&data.path)?;
        let device_key = &self.inner.device_key;
        let store_copy = scratch.path().join(STORE_FILE);
        let mls_copy = scratch.path().join(MLS_FILE);
        snapshot_store_without_content(
            &data.store_path(),
            &device_key.database_key(STORE_FILE),
            &store_copy,
        )?;
        snapshot_database(&data.mls_path(), &device_key.database_key(MLS_FILE), &mls_copy)?;
        Ok(Snapshot {
            epoch,
            device_key: *device_key.to_bytes(),
            workspace_json: std::fs::read(data.path.join(CONFIG_FILE))?,
            store_db: std::fs::read(&store_copy)?,
            mls_db: std::fs::read(&mls_copy)?,
        })
    }

    /// Restores the admin from a recovery kit onto this device, then catches
    /// up from the bucket. Only for when the old admin device is gone.
    pub async fn restore(
        data: &DataDir,
        recovery_kit: &str,
        options: impl Into<WorkspaceOptions>,
    ) -> Result<Self> {
        Self::restore_with(data, recovery_kit, s3_connector(), options).await
    }

    pub(crate) async fn restore_with(
        data: &DataDir,
        recovery_kit: &str,
        connect: Connector,
        options: impl Into<WorkspaceOptions>,
    ) -> Result<Self> {
        let restored = Self::restore_without_catching_up(data, recovery_kit, connect, options).await?;
        // Our own log must be read back, so our sequence numbers continue
        // where the lost device left off; what's left of others' logs is read
        // like on any other day, and one unreadable object there can't block
        // the restore.
        restored.sync().await;
        let checked = restored.state().store.is_catching_up();
        let is_catching_up = match checked {
            Ok(is_catching_up) => is_catching_up,
            Err(error) => {
                Self::undo_restore(data, restored).await;
                return Err(error.context("checking the restore caught up"));
            }
        };
        if is_catching_up {
            let reason = restored.status().error.unwrap_or_default();
            Self::undo_restore(data, restored).await;
            return Err(anyhow!(
                "restored, but couldn't catch up with this device's own changes in the bucket: {reason}"
            ));
        }
        Ok(restored)
    }

    /// Restores the snapshot into `data` and opens it, without reading the
    /// bucket yet. Undone if it fails.
    pub(crate) async fn restore_without_catching_up(
        data: &DataDir,
        recovery_kit: &str,
        connect: Connector,
        options: impl Into<WorkspaceOptions>,
    ) -> Result<Self> {
        let kit = RecoveryKit::decode(recovery_kit)?;
        let bucket = connect(&kit.workspace_id, &Login::shared(kit.bucket.clone()))?;
        ensure_new_empty_dir(&data.path)?;
        let sealed = bucket
            .recovery_snapshot()
            .await?
            .context("no recovery snapshot in the bucket; the kit was never used")?;
        let snapshot = open_snapshot(&kit.recovery_key, &kit.workspace_id, &sealed)?;
        if let Err(stale) = ensure_snapshot_is_current(&bucket, &kit, snapshot.epoch).await {
            ensure_kit_not_outgrown(&bucket, &kit, snapshot.epoch).await?;
            return Err(stale);
        }

        std::fs::create_dir_all(&data.path)?;
        if let Err(error) = data
            .keys
            .save(&data.path, &DeviceKey::from_bytes(snapshot.device_key))
            .await
        {
            // Nothing of ours is in the folder yet; the key slot was taken by
            // something else, which we must not touch.
            let _ = std::fs::remove_dir(&data.path);
            return Err(error);
        }
        let restored = Self::install_snapshot(data, &kit, snapshot, connect, options).await;
        if restored.is_err() {
            Self::forget_restored_files(data).await;
        }
        restored
    }

    async fn install_snapshot(
        data: &DataDir,
        kit: &RecoveryKit,
        snapshot: Snapshot,
        connect: Connector,
        options: impl Into<WorkspaceOptions>,
    ) -> Result<Self> {
        write_private_file(&data.store_path(), &snapshot.store_db)?;
        write_private_file(&data.mls_path(), &snapshot.mls_db)?;
        write_private_file(&data.path.join(CONFIG_FILE), &snapshot.workspace_json)?;

        let workspace = Self::open_with(data, connect, options).await?;
        ensure!(workspace.me() == kit.admin, "the snapshot is not the admin's");
        Ok(workspace)
    }

    /// Once this device's own log is read back after a restore, writes what
    /// opening held back; until then nothing is written. A restore cut short
    /// finishes here too, on the next sync.
    pub(crate) async fn finish_catching_up(&self) -> Result<()> {
        if !self.state().store.is_catching_up()? {
            return Ok(());
        }
        let me = self.me();
        self.forget_skipped_segments_of(&me);
        if let Some(error) = self.pull_author(&me).await? {
            return Err(error.context("reading this device's changes back after a restore"));
        }
        // What only reached members live, before the device this restores
        // was lost, waits where they put it.
        self.read_relayed_ops_of(&me)
            .await
            .context("reading back this device's changes that others kept after a restore")?;
        if let Some(waiting) = self.parked_own_change()? {
            bail!(waiting.reason());
        }
        self.state().store.mark_caught_up()?;
        self.finish_writes_left_over()
    }

    /// One of our own changes that came back but waits, unapplied: a write
    /// now would take the place of it or of the one it waits for. Only one we
    /// signed counts, so nobody can plant one to hold us up, except one in a
    /// newer format right after what applied, which can't be checked:
    /// writing past a real one would fork our own log.
    fn parked_own_change(&self) -> Result<Option<WaitingOwnChange>> {
        let me = self.me();
        let state = self.state();
        let applied_through = state.store.last_seq(&me)?;
        for envelope in state.store.pending()? {
            if envelope.author != me || envelope.seq <= applied_through {
                continue;
            }
            let Some(key) = state.store.epoch_key(envelope.epoch)? else {
                continue;
            };
            let is_next = envelope.seq == applied_through + 1;
            let is_unverified = match crypto::signed_content(&envelope, &key, state.store.pins()) {
                Ok(_) => false,
                Err(error) if is_next && error.downcast_ref::<crypto::NewerFormat>().is_some() => true,
                Err(_) => continue,
            };
            return Ok(Some(WaitingOwnChange {
                seq: envelope.seq,
                applied_through,
                is_unverified,
            }));
        }
        Ok(None)
    }

    /// Closes a restore that failed and removes all it did, so it can simply
    /// be tried again. Its background work stops first, and a sync pass under
    /// way is waited out, so nothing of it carries on beside the retry.
    async fn undo_restore(data: &DataDir, restored: Self) {
        if let Err(error) = restored.shutdown().await {
            warn!("closing a restore that failed: {error:#}");
        }
        drop(restored.inner.sync_lock.lock().await);
        drop(restored);
        Self::forget_restored_files(data).await;
    }

    /// The key goes first: its keychain slot is named after the folder.
    async fn forget_restored_files(data: &DataDir) {
        // A key left behind stops the next restore here at "already exists".
        if let Err(error) = data.keys.forget(&data.path).await {
            warn!("couldn't delete a failed restore's device key: {error:#}");
        }
        let _ = std::fs::remove_dir_all(&data.path);
    }
}

/// One of our own changes a restore read back but can't apply yet.
struct WaitingOwnChange {
    seq: u64,
    applied_through: u64,
    /// In a newer format, so its signature couldn't be checked.
    is_unverified: bool,
}

impl WaitingOwnChange {
    /// Right after what applied, it's one this version can't read; further
    /// on, it waits for one the bucket no longer has.
    fn reason(&self) -> String {
        let next = self.applied_through + 1;
        match (self.seq == next, self.is_unverified) {
            (true, false) => format!(
                "this device's change {next} came back from the bucket, but this version can't apply it yet; update shyspace"
            ),
            (true, true) => format!(
                "this device's change {next} came back from the bucket from a newer version of shyspace; update shyspace (if it is up to date, someone may have planted it)"
            ),
            (false, _) => format!(
                "this device's change {next} is missing from the bucket, so the ones after it can't apply; the admin's log must be complete before writing again"
            ),
        }
    }
}

/// Restore writes several files; an empty (or new) folder keeps it clean.
fn ensure_new_empty_dir(dir: &std::path::Path) -> Result<()> {
    if dir.exists() {
        let is_empty = std::fs::read_dir(dir)?.next().is_none();
        ensure!(
            is_empty,
            "restore into a new, empty folder ({} isn't empty)",
            dir.display()
        );
    }
    Ok(())
}

/// Refuses with the reason when the kit stopped working because a snapshot
/// from `snapshot_epoch` onward outgrew what restore reads.
async fn ensure_kit_not_outgrown(bucket: &Bucket, kit: &RecoveryKit, snapshot_epoch: u64) -> Result<()> {
    let Some(sealed) = bucket.recovery_outgrown().await? else {
        return Ok(());
    };
    let Some(outgrown) = open_outgrown(&kit.recovery_key, &kit.workspace_id, &sealed) else {
        return Ok(());
    };
    ensure!(
        outgrown.epoch < snapshot_epoch,
        "this recovery kit stopped working when the team outgrew what a recovery kit can hold (its snapshot reached {} MB; restore reads at most {} MB)",
        outgrown.snapshot_bytes.div_ceil(1024 * 1024),
        MAX_RECOVERY_SNAPSHOT_BYTES / (1024 * 1024)
    );
    Ok(())
}

/// A snapshot is stale if the admin committed after taking it: someone put
/// an old snapshot back, or the device died between commit and snapshot.
/// Restoring it would fork the group, so refuse.
async fn ensure_snapshot_is_current(bucket: &Bucket, kit: &RecoveryKit, epoch: u64) -> Result<()> {
    // Every later slot counts: deleting just the next one mustn't make a
    // stale snapshot look current.
    for later in bucket
        .commit_epochs()
        .await?
        .into_iter()
        .filter(|slot| *slot >= epoch)
    {
        let Some(bytes) = bucket.commit(later).await? else {
            continue;
        };
        match commit::verify(&bytes, later, &kit.admin_signer()) {
            Ok(_) => anyhow::bail!(
                "the workspace changed after this recovery snapshot was taken; restoring it would split the group"
            ),
            // Signed by the admin, so the workspace did change; this app
            // just can't read how.
            Err(error) if error.downcast_ref::<commit::NewerCommit>().is_some() => anyhow::bail!(
                "the workspace changed after this recovery snapshot was taken, with a newer version of shyspace; \
                 update shyspace, then restore"
            ),
            // Its signature can't be checked, but it may be the admin's: a
            // restore past it would commit into a slot members already
            // followed, and the restored admin's app clears slots it has no
            // commit for. Anyone who could plant one could as well delete the
            // snapshot.
            Err(error) if error.downcast_ref::<commit::NewerFormatHint>().is_some() => anyhow::bail!(
                "a commit after this recovery snapshot is from a newer version of shyspace; \
                 update shyspace, then restore (if it is up to date, someone may have planted that commit)"
            ),
            Err(_) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;
    use crate::signing::SigningKeys;

    #[test]
    fn snapshots_open_only_with_their_kit_and_workspace() {
        let snapshot = Snapshot {
            epoch: 0,
            device_key: [1; 32],
            workspace_json: b"{}".to_vec(),
            store_db: vec![2; 10],
            mls_db: vec![3; 10],
        };
        let sealed = seal_snapshot(&[9; 32], "ws", &snapshot).unwrap();
        assert_eq!(
            open_snapshot(&[9; 32], "ws", &sealed).unwrap().store_db,
            vec![2; 10]
        );
        assert!(open_snapshot(&[8; 32], "ws", &sealed).is_err());
        assert!(open_snapshot(&[9; 32], "other", &sealed).is_err());
    }

    fn test_snapshot() -> Snapshot {
        Snapshot {
            epoch: 0,
            device_key: [1; 32],
            workspace_json: b"{}".to_vec(),
            store_db: vec![2; 10],
            mls_db: vec![3; 10],
        }
    }

    #[test]
    fn a_snapshot_and_its_note_say_their_format_first_and_older_ones_are_refused() {
        let mut snapshot = seal_snapshot(&[9; 32], "ws", &test_snapshot()).unwrap();
        let outgrown = Outgrown {
            epoch: 3,
            snapshot_bytes: 10,
        };
        let mut note = seal_outgrown(&[9; 32], "ws", &outgrown).unwrap();
        assert_eq!(snapshot[0], SNAPSHOT_FORMAT);
        assert_eq!(note[0], OUTGROWN_FORMAT);
        assert_eq!(open_outgrown(&[9; 32], "ws", &note).unwrap().epoch, 3);

        // 0.1.7 wrote no format in front of either.
        snapshot[0] = 0;
        note[0] = 0;

        let refused = open_snapshot(&[9; 32], "ws", &snapshot).map(|_| ()).unwrap_err();
        assert_eq!(refused.to_string(), OLDER_SNAPSHOT);
        assert!(open_outgrown(&[9; 32], "ws", &note).is_none());
    }

    /// The format in front is in the clear, so it must be bound into the
    /// encryption: relabelled, the snapshot doesn't open.
    #[test]
    fn the_format_in_front_is_bound_into_the_encryption() {
        let cipher = kit_cipher(SNAPSHOT_KEY_CONTEXT, &[9; 32]);
        let mut sealed = seal_for_kit(&cipher, SNAPSHOT_FORMAT + 1, "ws", b"sealed as newer").unwrap();
        assert!(matches!(
            open_from_kit(&cipher, SNAPSHOT_FORMAT..=SNAPSHOT_FORMAT + 1, "ws", &sealed),
            Opened::Plaintext(_)
        ));

        sealed[0] = SNAPSHOT_FORMAT;

        assert!(matches!(
            open_from_kit(&cipher, SNAPSHOT_FORMAT..=SNAPSHOT_FORMAT + 1, "ws", &sealed),
            Opened::Unopened
        ));
    }

    #[test]
    fn a_snapshot_claiming_a_newer_format_asks_for_an_update() {
        let mut sealed = seal_snapshot(&[9; 32], "ws", &test_snapshot()).unwrap();
        sealed[0] = SNAPSHOT_FORMAT + 1;

        let refused = open_snapshot(&[9; 32], "ws", &sealed).map(|_| ()).unwrap_err();

        assert_eq!(refused.to_string(), NEWER_SNAPSHOT);
    }

    /// 0.1.5 sealed a workspace's snapshot under this label until a device
    /// was linked.
    #[test]
    fn a_snapshot_sealed_under_the_label_from_before_devices_doesnt_open() {
        let older = kit_cipher("shyspace recovery snapshot v1", &[9; 32]);
        let plaintext = postcard::to_stdvec(&test_snapshot()).unwrap();
        let sealed = seal_for_kit(&older, SNAPSHOT_FORMAT, "ws", &plaintext).unwrap();

        let refused = open_snapshot(&[9; 32], "ws", &sealed).map(|_| ()).unwrap_err();

        assert!(
            refused.to_string().contains("doesn't match this kit"),
            "{refused:#}"
        );
    }

    fn stored_kit_bucket() -> BucketConfig {
        BucketConfig {
            endpoint: "https://bucket.example".into(),
            region: "auto".into(),
            bucket: "workspace-bucket".into(),
            access_key_id: "access-key".into(),
            secret_access_key: "secret-key".into(),
        }
    }

    /// A kit made once and kept: people keep theirs for years, so every
    /// later version must read it the same way.
    #[test]
    fn a_stored_kit_keeps_reading() {
        let kit = RecoveryKit::decode(include_str!("recovery/kit_v3.txt")).unwrap();
        let admin = SigningKeys::derive(&SecretKey::from_bytes(&[3; 32])).unwrap();
        assert_eq!(kit.workspace_id, "workspace-1");
        assert_eq!(kit.admin_signer(), admin.signer_id());
        assert_eq!(kit.bucket, stored_kit_bucket());
        assert_eq!(kit.recovery_key, [9; 32]);
    }

    /// Writes the stored kit's file. Run by hand only, once per kit version.
    #[test]
    #[ignore = "writes the stored kit's file"]
    fn write_the_stored_kit() {
        let admin = SigningKeys::derive(&SecretKey::from_bytes(&[3; 32])).unwrap();
        let kit = RecoveryKit {
            workspace_id: "workspace-1".into(),
            admin: admin.signer_id().ed25519,
            admin_key_hash: admin.signer_id().key_hash,
            bucket: stored_kit_bucket(),
            recovery_key: [9; 32],
        };
        crate::tests::samples::write_new_sample(
            concat!(env!("CARGO_MANIFEST_DIR"), "/src/membership/recovery/kit_v3.txt"),
            kit.encode().unwrap().as_bytes(),
        );
    }

    fn stored_snapshot() -> Snapshot {
        Snapshot {
            epoch: 2,
            device_key: [4; 32],
            workspace_json: b"a stored workspace.json".to_vec(),
            store_db: b"a stored database".to_vec(),
            mls_db: b"a stored mls database".to_vec(),
        }
    }

    const STORED_NOTE: Outgrown = Outgrown {
        epoch: 3,
        snapshot_bytes: 40_000_000,
    };

    /// A snapshot and an outgrown note sealed once with the stored kit's
    /// key and kept: restore reads them from the bucket, so every later
    /// version must open them the same way.
    #[test]
    fn a_stored_snapshot_and_note_keep_opening() {
        let snapshot = open_snapshot(
            &[9; 32],
            "workspace-1",
            include_bytes!("recovery/snapshot_v1.bin"),
        )
        .unwrap();
        let note = open_outgrown(
            &[9; 32],
            "workspace-1",
            include_bytes!("recovery/outgrown_v1.bin"),
        )
        .unwrap();

        let expected = stored_snapshot();
        assert_eq!(
            (snapshot.epoch, snapshot.device_key, snapshot.workspace_json),
            (expected.epoch, expected.device_key, expected.workspace_json)
        );
        assert_eq!(
            (snapshot.store_db, snapshot.mls_db),
            (expected.store_db, expected.mls_db)
        );
        assert_eq!(
            (note.epoch, note.snapshot_bytes),
            (STORED_NOTE.epoch, STORED_NOTE.snapshot_bytes)
        );
    }

    /// Writes the stored snapshot's and note's files. Run by hand only,
    /// once per format.
    #[test]
    #[ignore = "writes the stored snapshot's and note's files"]
    fn write_the_stored_snapshot_and_note() {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/src/membership/recovery");
        crate::tests::samples::write_new_sample(
            &format!("{folder}/snapshot_v1.bin"),
            &seal_snapshot(&[9; 32], "workspace-1", &stored_snapshot()).unwrap(),
        );
        crate::tests::samples::write_new_sample(
            &format!("{folder}/outgrown_v1.bin"),
            &seal_outgrown(&[9; 32], "workspace-1", &STORED_NOTE).unwrap(),
        );
    }
}
