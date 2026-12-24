//! Shared helpers: members on one in-memory bucket, driven without networking.

use std::{path::Path, sync::Arc, time::Duration};

use anyhow::Result;
use object_store::memory::InMemory;
use tokio::task::JoinHandle;

use crate::{
    BucketConfig, DataDir, DeviceEnrollment, DeviceLink, DeviceRequest, JoinCancel, KeyStorage, Networking,
    Profile, Workspace, WorkspaceOptions, crypto,
    membership::{
        commit::{self, FrozenAuthor},
        device::{self, CarriedCertificate, DeviceCertificate},
        invite::{Invite, JoinMailbox},
        mls::{Mls, binding_by},
    },
    ops::{Envelope, Op, OpBody, SignatureKind, now_ms},
    pages::{self, CLIENT_ID_NONCE_BYTES, Edit},
    private::{
        self,
        crypto::Slot,
        ops::{PrivateBody, PrivateOp},
    },
    signing::SigningKeys,
    storage::{ProofKind, StoredKey, TEST_DB_KEY},
    transport::bucket::{Bucket, Connector, Login},
    views::InviteState,
};

/// The id tests' workspaces get, shaped like a real one (see `links`).
pub const TEST_WORKSPACE_ID: &str = "0123456789abcdef";
pub const TEST_WORKSPACE_NAME: &str = "Acme";

pub fn test_bucket_config() -> BucketConfig {
    BucketConfig {
        endpoint: "http://unused".into(),
        region: "us-east-1".into(),
        bucket: "unused".into(),
        access_key_id: "unused".into(),
        secret_access_key: "test-bucket-secret".into(),
    }
}

/// A member's data directory, with its key file beside it (never inside).
pub fn data_dir(dir: &Path) -> DataDir {
    DataDir::new(dir, KeyStorage::File(dir.with_extension("key")))
}

pub async fn create_admin(dir: &Path, bucket: &Bucket) -> Workspace {
    create_admin_with(dir, bucket, Networking::Offline.into()).await
}

pub async fn create_admin_with(dir: &Path, bucket: &Bucket, options: WorkspaceOptions) -> Workspace {
    create_admin_using(dir, connector(bucket), options).await
}

/// Like `create_admin`, reaching the bucket through `connect`.
pub async fn create_admin_connected(dir: &Path, connect: Connector) -> Workspace {
    create_admin_using(dir, connect, Networking::Offline.into()).await
}

async fn create_admin_using(dir: &Path, connect: Connector, options: WorkspaceOptions) -> Workspace {
    Workspace::create_with(
        &data_dir(dir),
        TEST_WORKSPACE_ID.into(),
        TEST_WORKSPACE_NAME,
        Profile {
            name: "Ada",
            is_bot: false,
        },
        test_bucket_config(),
        connect,
        options,
    )
    .await
    .unwrap()
}

/// An invitee's mailbox that talks to the in-memory bucket directly, where
/// production uses presigned links.
pub struct BucketMailbox {
    pub bucket: Bucket,
    pub token: String,
}

impl JoinMailbox for BucketMailbox {
    async fn post_request(&self, request: Vec<u8>) -> Result<()> {
        self.bucket.put_invite_request(&self.token, request).await
    }

    async fn fetch_answer(&self) -> Result<Option<Vec<u8>>> {
        Ok(self
            .bucket
            .invite_answer(&self.token)
            .await?
            .map(|bytes| bytes.to_vec()))
    }
}

/// A new device's mailbox for a link code, talking to the in-memory bucket
/// directly where production uses the code's presigned links.
pub struct BucketLinkMailbox {
    pub bucket: Bucket,
    pub token: crate::membership::link::Token,
}

impl JoinMailbox for BucketLinkMailbox {
    async fn post_request(&self, request: Vec<u8>) -> Result<()> {
        self.bucket.put_link_slot(&self.token, "request", request).await
    }

    async fn fetch_answer(&self) -> Result<Option<Vec<u8>>> {
        Ok(self
            .bucket
            .link_slot(&self.token, "answer")
            .await?
            .map(|bytes| bytes.to_vec()))
    }
}

/// A link mailbox on the in-memory bucket whose first posts and answer
/// fetches fail, as storage out of reach does.
pub struct FlakyLinkMailbox {
    inner: BucketLinkMailbox,
    post_failures_left: std::sync::atomic::AtomicUsize,
    fetch_failures_left: std::sync::atomic::AtomicUsize,
}

impl FlakyLinkMailbox {
    pub fn new(
        bucket: Bucket,
        token: crate::membership::link::Token,
        post_failures: usize,
        fetch_failures: usize,
    ) -> Self {
        Self {
            inner: BucketLinkMailbox { bucket, token },
            post_failures_left: std::sync::atomic::AtomicUsize::new(post_failures),
            fetch_failures_left: std::sync::atomic::AtomicUsize::new(fetch_failures),
        }
    }
}

/// Spends one of `left`, if any: whether this call fails.
fn spends_failure(left: &std::sync::atomic::AtomicUsize) -> bool {
    left.try_update(
        std::sync::atomic::Ordering::SeqCst,
        std::sync::atomic::Ordering::SeqCst,
        |left| left.checked_sub(1),
    )
    .is_ok()
}

impl JoinMailbox for FlakyLinkMailbox {
    async fn post_request(&self, request: Vec<u8>) -> Result<()> {
        anyhow::ensure!(
            !spends_failure(&self.post_failures_left),
            "can't reach the workspace's storage"
        );
        self.inner.post_request(request).await
    }

    async fn fetch_answer(&self) -> Result<Option<Vec<u8>>> {
        anyhow::ensure!(
            !spends_failure(&self.fetch_failures_left),
            "can't reach the workspace's storage"
        );
        self.inner.fetch_answer().await
    }
}

/// Starts joining with `invite` in the background.
pub fn start_join(
    invite: Invite,
    dir: &Path,
    bucket: &Bucket,
    name: &str,
    is_bot: bool,
) -> JoinHandle<Result<Workspace>> {
    start_cancellable_join(invite, dir, bucket, name, is_bot, JoinCancel::new())
}

/// Like `start_join`, stopped while it waits by `cancel`.
pub fn start_cancellable_join(
    invite: Invite,
    dir: &Path,
    bucket: &Bucket,
    name: &str,
    is_bot: bool,
    cancel: JoinCancel,
) -> JoinHandle<Result<Workspace>> {
    start_join_with(
        invite,
        dir,
        bucket,
        name,
        is_bot,
        cancel,
        Networking::Offline.into(),
    )
}

pub fn start_join_with(
    invite: Invite,
    dir: &Path,
    bucket: &Bucket,
    name: &str,
    is_bot: bool,
    cancel: JoinCancel,
    options: WorkspaceOptions,
) -> JoinHandle<Result<Workspace>> {
    let setup = JoinSetup {
        connect: connector(bucket),
        options,
        cancel,
    };
    spawn_join(invite, dir, bucket, name, is_bot, setup)
}

/// How a test member joins: how it reaches the bucket once in, with what
/// options, and what can stop it while it waits.
struct JoinSetup {
    connect: Connector,
    options: WorkspaceOptions,
    cancel: JoinCancel,
}

/// Joins in the background, posting the request to `bucket`.
fn spawn_join(
    invite: Invite,
    dir: &Path,
    bucket: &Bucket,
    name: &str,
    is_bot: bool,
    setup: JoinSetup,
) -> JoinHandle<Result<Workspace>> {
    let dir = dir.to_path_buf();
    let bucket = bucket.clone();
    let name = name.to_owned();
    tokio::spawn(async move {
        let mailbox = BucketMailbox {
            bucket: bucket.clone(),
            token: invite.token.clone(),
        };
        let profile = Profile { name: &name, is_bot };
        Workspace::join_with(
            &data_dir(&dir),
            invite,
            profile,
            &mailbox,
            setup.connect,
            setup.options,
            &setup.cancel,
        )
        .await
    })
}

/// Like `join`, the new member reaching the bucket through `connect`.
pub async fn join_connected(
    admin: &Workspace,
    dir: &Path,
    bucket: &Bucket,
    connect: Connector,
    name: &str,
) -> Workspace {
    let invite = admin.create_test_invite(name, Duration::from_secs(600)).unwrap();
    let token = invite.token.clone();
    let setup = JoinSetup {
        connect,
        options: Networking::Offline.into(),
        cancel: JoinCancel::new(),
    };
    let joining = spawn_join(invite, dir, bucket, name, false, setup);
    wait_for_request(admin, &token).await;
    admin.approve_invite(&token).await.unwrap();
    joining.await.unwrap().unwrap()
}

/// Syncs the admin until the invite's request arrives.
pub async fn wait_for_request(admin: &Workspace, token: &str) {
    for _ in 0..200 {
        admin.sync().await;
        let invite = admin
            .invites()
            .unwrap()
            .into_iter()
            .find(|invite| invite.token == token)
            .unwrap();
        if invite.state == InviteState::Requested {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the join request never arrived");
}

/// A new member joins with a fresh invite, which the admin approves.
pub async fn join(admin: &Workspace, dir: &Path, bucket: &Bucket, name: &str, is_bot: bool) -> Workspace {
    join_as(admin, dir, bucket, name, is_bot, Networking::Offline.into()).await
}

/// Like `join`, for a person, opening the workspace with `options`.
pub async fn join_with(
    admin: &Workspace,
    dir: &Path,
    bucket: &Bucket,
    name: &str,
    options: WorkspaceOptions,
) -> Workspace {
    join_as(admin, dir, bucket, name, false, options).await
}

async fn join_as(
    admin: &Workspace,
    dir: &Path,
    bucket: &Bucket,
    name: &str,
    is_bot: bool,
    options: WorkspaceOptions,
) -> Workspace {
    let invite = admin.create_test_invite(name, Duration::from_secs(600)).unwrap();
    let token = invite.token.clone();
    let joining = start_join_with(invite, dir, bucket, name, is_bot, JoinCancel::new(), options);
    wait_for_request(admin, &token).await;
    admin.approve_invite(&token).await.unwrap();
    joining.await.unwrap().unwrap()
}

/// Syncs everyone until a round writes nothing new: syncing can make a
/// device write (its key announced, secrets handed to a sibling), which the
/// others then need. Two rounds at least, as before devices did that.
pub async fn sync_all(members: &[&Workspace]) {
    let heads = || -> Vec<u64> {
        members
            .iter()
            .map(|member| member.state().store.last_seq(&member.me()).unwrap())
            .collect()
    };
    let mut before = heads();
    let mut still_writing = Vec::new();
    for round in 0..5 {
        for member in members {
            member.sync().await;
            assert_eq!(member.status().error, None);
        }
        let after = heads();
        if round >= 1 && after == before {
            return;
        }
        still_writing = members
            .iter()
            .zip(before.iter().zip(&after))
            .filter(|(_, (was, is))| was != is)
            .map(|(member, _)| member.my_device_id())
            .collect();
        before = after;
    }
    panic!("devices were still writing after five rounds of syncing: {still_writing:?}");
}

/// Syncs everyone, `signed_as` on its own: someone signed as its device,
/// which it is warned of.
pub async fn sync_all_with_one_warned(others: &[&Workspace], signed_as: &Workspace) {
    for _ in 0..2 {
        sync_all(others).await;
        signed_as.sync().await;
    }
    assert_warned_signed_as_this_device(signed_as);
}

/// The warning stands on its own: it fails no sync.
pub fn assert_warned_signed_as_this_device(workspace: &Workspace) {
    let status = workspace.status();
    assert!(status.signed_as_this_device);
    assert_eq!(status.error, None);
}

pub fn channel_id(workspace: &Workspace, name: &str) -> String {
    workspace
        .channels()
        .unwrap()
        .into_iter()
        .find(|channel| channel.name == name)
        .unwrap()
        .id
}

pub fn memory_bucket() -> Bucket {
    Bucket::without_signing(Arc::new(InMemory::new()))
}

/// Connects every workspace to the same in-memory bucket, whatever the settings.
pub fn connector(bucket: &Bucket) -> Connector {
    let bucket = bucket.clone();
    Arc::new(move |_: &str, _: &Login| Ok(bucket.clone()))
}

/// The texts of the latest messages in `channel`, as `member` sees them.
pub fn texts_in(member: &Workspace, channel: &str) -> Vec<String> {
    member
        .messages(channel, None, 50)
        .unwrap()
        .into_iter()
        .map(|message| message.text)
        .collect()
}

/// A workspace with an admin (Ada) and one member (Bob), in sync.
pub async fn admin_and_bob() -> (tempfile::TempDir, Bucket, Workspace, Workspace) {
    let root = tempfile::tempdir().unwrap();
    let bucket = memory_bucket();
    let admin = create_admin(&root.path().join("ada"), &bucket).await;
    let bob = join(&admin, &root.path().join("bob"), &bucket, "Bob", false).await;
    sync_all(&[&admin, &bob]).await;
    (root, bucket, admin, bob)
}

pub fn current_key(workspace: &Workspace) -> (u64, crypto::EpochKey) {
    let state = workspace.state();
    let epoch = state.mls.epoch().unwrap();
    (epoch, state.store.epoch_key(epoch).unwrap().unwrap())
}

/// Seals ops as a member's next ones, in order, without them going through
/// their log.
pub struct Forger<'a> {
    author: &'a Workspace,
    pub next_seq: u64,
    next_hybrid_number: u64,
    /// Seals in this epoch, with this key, instead of the current one.
    epoch: Option<(u64, crypto::EpochKey)>,
    /// Signs every op with this kind, instead of the one its kind needs.
    signature_kind: Option<SignatureKind>,
}

impl<'a> Forger<'a> {
    pub fn new(author: &'a Workspace) -> Self {
        let state = author.state();
        Forger {
            author,
            next_seq: state.store.next_seq(&author.me()).unwrap(),
            next_hybrid_number: state.store.next_hybrid_number(&author.me()).unwrap(),
            epoch: None,
            signature_kind: None,
        }
    }

    /// Seals from now on in `epoch`, as a backdated op would be.
    pub fn in_epoch(self, epoch: u64) -> Self {
        let key = self.author.state().store.epoch_key(epoch).unwrap().unwrap();
        self.in_epoch_with(epoch, key)
    }

    /// Seals from now on in `epoch` with `key`, as any member holding that
    /// epoch's key could, even before their own device has caught up.
    pub fn in_epoch_with(mut self, epoch: u64, key: crypto::EpochKey) -> Self {
        self.epoch = Some((epoch, key));
        self
    }

    /// Numbers the next hybrid op `number`, as one written back into the
    /// log or out of order would be.
    pub fn numbered(mut self, number: u64) -> Self {
        self.next_hybrid_number = number;
        self
    }

    /// Signs from now on with `kind`, whatever each op's kind needs: with
    /// Ed25519 alone, what someone who can forge Ed25519 makes.
    pub fn signing_as(mut self, kind: SignatureKind) -> Self {
        self.signature_kind = Some(kind);
        self
    }

    pub fn seal(&mut self, op: Op) -> Envelope {
        self.seal_at(9_000 + self.next_seq, op)
    }

    /// Seals `op` at the next slot with a lamport clock of the forger's choosing.
    pub fn seal_at(&mut self, lamport: u64, op: Op) -> Envelope {
        let (epoch, _) = self.epoch_and_key();
        let required = self
            .author
            .state()
            .store
            .required_signature(&op, &self.author.me(), epoch)
            .unwrap();
        let needed = required.or(self.signature_kind).expect(
            "a sealed op is signed as the op inside needs: use seal_private, or say how with signing_as",
        );
        self.seal_signed(lamport, op, needed)
    }

    fn epoch_and_key(&self) -> (u64, crypto::EpochKey) {
        match &self.epoch {
            Some((epoch, key)) => (*epoch, *key),
            None => current_key(self.author),
        }
    }

    fn seal_signed(&mut self, lamport: u64, op: Op, needed: SignatureKind) -> Envelope {
        let (epoch, key) = self.epoch_and_key();
        let seq = self.next_seq;
        self.next_seq += 1;
        let hybrid_number = match self.signature_kind.unwrap_or(needed) {
            SignatureKind::Ed25519 => None,
            SignatureKind::Hybrid => {
                self.next_hybrid_number += 1;
                Some(self.next_hybrid_number - 1)
            }
        };
        let body = OpBody {
            lamport,
            timestamp_ms: now_ms().unwrap(),
            op,
        };
        crypto::seal(
            &self.author.inner.signing_keys,
            &key,
            epoch,
            seq,
            hybrid_number,
            &body,
        )
        .unwrap()
    }
}

impl Forger<'_> {
    /// Seals `op` into a private channel with `key`, bound to the next slot.
    pub fn seal_private(&mut self, key: &StoredKey, op: PrivateOp) -> Envelope {
        let needed = op.signature_kind();
        let body = PrivateBody {
            channel: key.channel.clone(),
            generation: key.generation,
            op,
        };
        let slot = Slot {
            workspace_id: &self.author.inner.config.workspace_id,
            author: &self.author.me(),
            seq: self.next_seq,
        };
        let payload =
            private::crypto::seal(key.labeled(), slot, &postcard::to_stdvec(&body).unwrap()).unwrap();
        self.seal_signed(9_000 + self.next_seq, Op::Sealed { payload }, needed)
    }
}

impl Forger<'_> {
    /// Seals `bytes` into a private channel with `key`, as a sealed op
    /// signed with `kind`: what a newer version writes for a kind of
    /// private op this one doesn't know.
    pub fn seal_private_bytes(&mut self, key: &StoredKey, bytes: &[u8], kind: SignatureKind) -> Envelope {
        let slot = Slot {
            workspace_id: &self.author.inner.config.workspace_id,
            author: &self.author.me(),
            seq: self.next_seq,
        };
        let payload = private::crypto::seal(key.labeled(), slot, bytes).unwrap();
        self.seal_signed(9_000 + self.next_seq, Op::Sealed { payload }, kind)
    }
}

/// Gives `member` an op sealed outside its author's log, as the author's
/// own modified app would have written it: the author's device takes it in
/// as one it wrote, anyone else's receives it.
pub fn take_in(member: &Workspace, envelope: &Envelope) {
    let taken = if envelope.author == member.me() {
        member.take_in_as_written(envelope.clone())
    } else {
        member.receive(envelope.clone())
    };
    taken.unwrap();
}

/// Seals `body`, of a kind signed with Ed25519 alone, as `identity`'s device
/// would.
pub fn seal_as(
    identity: &iroh::SecretKey,
    epoch_key: &crypto::EpochKey,
    epoch: u64,
    seq: u64,
    body: &OpBody,
) -> Result<Envelope> {
    let kind = body
        .op
        .signature_kind()
        .expect("seal a sealed op or a delete with crypto::seal, saying how it is signed");
    assert_eq!(
        kind,
        SignatureKind::Ed25519,
        "a hybrid op needs its number: use seal_numbered_as"
    );
    crypto::seal(&SigningKeys::derive(identity)?, epoch_key, epoch, seq, None, body)
}

/// Seals `body`, of a hybrid kind, as `identity`'s device would, as its
/// author's hybrid op number `number`.
pub fn seal_numbered_as(
    identity: &iroh::SecretKey,
    epoch_key: &crypto::EpochKey,
    epoch: u64,
    seq: u64,
    number: u64,
    body: &OpBody,
) -> Result<Envelope> {
    assert_eq!(body.op.signature_kind(), Some(SignatureKind::Hybrid));
    crypto::seal(
        &SigningKeys::derive(identity)?,
        epoch_key,
        epoch,
        seq,
        Some(number),
        body,
    )
}

/// Seals `bytes` as an op body `identity` signed with Ed25519 alone.
pub fn seal_bytes_as(
    identity: &iroh::SecretKey,
    epoch_key: &crypto::EpochKey,
    epoch: u64,
    seq: u64,
    bytes: Vec<u8>,
) -> Result<Envelope> {
    crypto::seal_bytes(
        &SigningKeys::derive(identity)?,
        epoch_key,
        epoch,
        seq,
        None,
        bytes,
    )
}

/// `envelope` with its clear header naming a newer format, as anyone
/// holding the bucket's keys could write it.
pub fn in_a_newer_format(envelope: Envelope) -> Envelope {
    Envelope {
        format: crypto::OP_FORMAT + 1,
        ..envelope
    }
}

/// `envelope` decrypted and encrypted again, with `extra` bytes after its
/// signed content, as anyone holding the epoch key could.
pub fn encrypted_again(envelope: &Envelope, epoch_key: &crypto::EpochKey, extra: usize) -> Envelope {
    use chacha20poly1305::{
        XChaCha20Poly1305, XNonce,
        aead::{Aead, Generate, KeyInit, Payload},
    };
    let header = crypto::header_bytes(envelope.format, &envelope.author, envelope.seq, envelope.epoch);
    let cipher = XChaCha20Poly1305::new(epoch_key.into());
    let mut plaintext = cipher
        .decrypt(
            &envelope.nonce.into(),
            Payload {
                msg: &envelope.ciphertext,
                aad: &header,
            },
        )
        .unwrap();
    plaintext.resize(plaintext.len() + extra, 0);
    let nonce = XNonce::generate();
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: &plaintext,
                aad: &header,
            },
        )
        .unwrap();
    Envelope {
        nonce: nonce.into(),
        ciphertext,
        ..envelope.clone()
    }
}

/// A nonce for an editor session; `page_update` uses this one.
pub const NONCE: [u8; CLIENT_ID_NONCE_BYTES] = [7; CLIENT_ID_NONCE_BYTES];

/// The bytes of `author`'s update making `edit` to `state`, written as the
/// Yjs client [`NONCE`] binds to them on `page`.
pub fn page_update_bytes(author: &Workspace, page: &str, state: Option<&[u8]>, edit: Edit) -> Vec<u8> {
    pages::edit(state, edit, pages::client_id(&author.me(), page, &NONCE)).unwrap()
}

/// `author`'s page update making `edit` to `state`, as their editor would
/// send it.
pub fn page_update(author: &Workspace, page: &str, state: Option<&[u8]>, edit: Edit) -> Op {
    Op::DocUpdate {
        page: page.to_owned(),
        nonce: NONCE,
        update: page_update_bytes(author, page, state, edit),
    }
}

/// What a dishonest admin's app could do, skipping its own checks: stage a
/// removal with any authenticated data, then sign any wrapper around it.
/// The commit carries the admin's device map key for freezing `frozen`.
/// The admin merges the staged commit, as it would after saving it, but
/// saves no wrapper, so it records no freeze of its own.
pub fn stage_removal_unchecked(
    admin: &Workspace,
    member: &iroh::PublicKey,
    binding: &[u8],
    frozen: &[FrozenAuthor],
) -> (u64, Vec<u8>) {
    let mut state = admin.state();
    let from_epoch = state.mls.epoch().unwrap();
    let map_key = state
        .map_key(
            device::DEVICE_RULES,
            &admin.inner.config.workspace_id,
            from_epoch,
            frozen,
        )
        .unwrap();
    let commit = state.mls.remove_members(&[*member], binding, &map_key).unwrap();
    state.mls.merge_pending_commit().unwrap();
    state.record_epoch(&admin.inner.config).unwrap();
    (from_epoch, commit)
}

/// The authenticated data an honest admin's app gives a commit with these lists.
pub fn lists_binding(admin: &Workspace, from_epoch: u64, frozen: &[FrozenAuthor]) -> Vec<u8> {
    let key = admin.state().store.epoch_key(from_epoch).unwrap().unwrap();
    commit::lists_hash(&key, from_epoch, frozen, &[])
        .unwrap()
        .to_vec()
}

/// The admin's signature around any MLS commit and frozen list, with no
/// device certificates.
pub fn wrap_as_admin(
    admin: &Workspace,
    from_epoch: u64,
    commit: Vec<u8>,
    frozen: Vec<FrozenAuthor>,
) -> Vec<u8> {
    let key = admin.state().store.epoch_key(from_epoch).unwrap().unwrap();
    commit::sign(&signing_keys(admin), &key, from_epoch, commit, frozen, &[]).unwrap()
}

pub fn frozen_at_last_seq(admin: &Workspace, member: &iroh::PublicKey) -> FrozenAuthor {
    let state = admin.state();
    FrozenAuthor {
        member: *member,
        last_seq: state.store.last_seq(member).unwrap(),
        hybrid_count: state.store.highest_hybrid_number(member).unwrap(),
    }
}

/// The device map key a dishonest admin commits with.
pub enum MapKeyChoice {
    /// The admin's own digest of the map.
    Admins,
    Other([u8; 32]),
    /// No pre-shared key at all.
    Missing,
}

/// A device a dishonest admin's app adds with any certificates and any
/// device-map key, skipping its own checks. The admin signs the wrapper,
/// saves it and settles, as its app would. Returns the epoch the commit
/// leaves and the wrapper, for the caller to put in the bucket.
pub fn stage_device_add_unchecked(
    admin: &Workspace,
    device: &iroh::SecretKey,
    dir: &Path,
    certificates: &[CarriedCertificate],
    map_key: MapKeyChoice,
) -> (u64, Vec<u8>) {
    std::fs::create_dir_all(dir).unwrap();
    let device_mls = Mls::open(&dir.join("device-mls.db"), TEST_DB_KEY, device, None, None).unwrap();
    let key_package = device_mls.key_package().unwrap();
    let binding = binding_by(device, &key_package);
    let mut state = admin.state();
    let (_, key_package) = state.mls.verify_key_package(&key_package, &binding).unwrap();
    let from_epoch = state.mls.epoch().unwrap();
    let from_epoch_key = state.mls.epoch_key().unwrap();
    let lists = commit::lists_hash(&from_epoch_key, from_epoch, &[], certificates).unwrap();
    let added = match map_key {
        MapKeyChoice::Admins => {
            let map_key = state
                .map_key(
                    device::DEVICE_RULES,
                    &admin.inner.config.workspace_id,
                    from_epoch,
                    &[],
                )
                .unwrap();
            state.mls.add_member(key_package, &lists, &map_key)
        }
        MapKeyChoice::Other(map_key) => state.mls.add_member(key_package, &lists, &map_key),
        MapKeyChoice::Missing => state.mls.add_member_without_map_key(key_package, &lists),
    };
    let (mls_commit, _) = added.unwrap();
    let signed = commit::sign(
        &signing_keys(admin),
        &from_epoch_key,
        from_epoch,
        mls_commit,
        Vec::new(),
        certificates,
    )
    .unwrap();
    state.save_commit(from_epoch, &signed).unwrap();
    state.mls.merge_pending_commit().unwrap();
    state.record_epoch(&admin.inner.config).unwrap();
    (from_epoch, signed)
}

/// What a dishonest admin's app could commit, skipping its own checks:
/// adding whoever `key_package` names, with no device certificate. The
/// admin signs the wrapper and merges, but its own store may refuse to
/// settle such a commit, so nothing is settled. Returns the epoch it leaves
/// and the wrapper, for the bucket.
pub fn stage_key_package_add_unchecked(
    admin: &Workspace,
    key_package: &[u8],
    binding: &[u8],
) -> (u64, Vec<u8>) {
    let mut state = admin.state();
    let (_, key_package) = state.mls.verify_key_package(key_package, binding).unwrap();
    let from_epoch = state.mls.epoch().unwrap();
    let from_epoch_key = state.mls.epoch_key().unwrap();
    let lists = commit::lists_hash(&from_epoch_key, from_epoch, &[], &[]).unwrap();
    let map_key = state
        .map_key(
            device::DEVICE_RULES,
            &admin.inner.config.workspace_id,
            from_epoch,
            &[],
        )
        .unwrap();
    let (mls_commit, _) = state.mls.add_member(key_package, &lists, &map_key).unwrap();
    let signed = commit::sign(
        &signing_keys(admin),
        &from_epoch_key,
        from_epoch,
        mls_commit,
        Vec::new(),
        &[],
    )
    .unwrap();
    state.mls.merge_pending_commit().unwrap();
    (from_epoch, signed)
}

/// The commit `stage` makes on the admin's MLS group, signed and merged on
/// the admin's side without any of the admin app's checks, as a dishonest
/// admin app would. `stage` gets the lists hash and the device map's key.
pub fn stage_commit_unchecked(
    admin: &Workspace,
    stage: impl FnOnce(&mut Mls, &[u8], &[u8; 32]) -> anyhow::Result<Vec<u8>>,
) -> (u64, Vec<u8>) {
    let mut state = admin.state();
    let from_epoch = state.mls.epoch().unwrap();
    let from_epoch_key = state.mls.epoch_key().unwrap();
    let lists = commit::lists_hash(&from_epoch_key, from_epoch, &[], &[]).unwrap();
    let map_key = state
        .map_key(
            device::DEVICE_RULES,
            &admin.inner.config.workspace_id,
            from_epoch,
            &[],
        )
        .unwrap();
    let mls_commit = stage(&mut state.mls, &lists, &map_key).unwrap();
    let signed = commit::sign(
        &signing_keys(admin),
        &from_epoch_key,
        from_epoch,
        mls_commit,
        Vec::new(),
        &[],
    )
    .unwrap();
    state.mls.merge_pending_commit().unwrap();
    (from_epoch, signed)
}

/// `device` vouched for by `voucher` as one of `person`'s, at `epoch`.
pub fn device_certificate(
    voucher: &iroh::SecretKey,
    person: &iroh::PublicKey,
    device: &iroh::SecretKey,
    epoch: u64,
) -> CarriedCertificate {
    let acceptance = device::accept(device, TEST_WORKSPACE_ID, person).unwrap();
    DeviceCertificate::vouch(
        voucher,
        TEST_WORKSPACE_ID,
        *person,
        device.public(),
        epoch,
        acceptance,
    )
    .unwrap()
}

/// Starts `member` going online and holds it once its network started,
/// before the workspace keeps it. Sending on the returned sender lets it on.
pub async fn going_online_held(member: &Workspace) -> (JoinHandle<Result<()>>, std::sync::mpsc::Sender<()>) {
    let (paused, wait_paused) = std::sync::mpsc::channel();
    let (resume, wait_resume) = std::sync::mpsc::channel();
    *member.inner.online_pause.lock().unwrap() = Some((paused, wait_resume));
    let going = {
        let member = member.clone();
        tokio::spawn(async move { member.go_online().await })
    };
    tokio::task::spawn_blocking(move || wait_paused.recv().unwrap())
        .await
        .unwrap();
    (going, resume)
}

/// Links a new device in `dir` to `voucher`'s person: the device asks, the
/// voucher vouches, the admin adds it, and the device finishes joining.
pub async fn link_device(admin: &Workspace, voucher: &Workspace, dir: &Path, bucket: &Bucket) -> Workspace {
    link_device_with(admin, voucher, dir, bucket, Networking::Offline.into()).await
}

/// Like `link_device`, opening the device with `options`.
pub async fn link_device_with(
    admin: &Workspace,
    voucher: &Workspace,
    dir: &Path,
    bucket: &Bucket,
    options: WorkspaceOptions,
) -> Workspace {
    let (enrollment, request) = begin_link(voucher, dir).await;
    finish_link_with(admin, voucher, enrollment, &request, bucket, options).await
}

/// Links a device whose link began earlier, vouched for by `voucher`.
pub async fn finish_link(
    admin: &Workspace,
    voucher: &Workspace,
    enrollment: DeviceEnrollment,
    request: &DeviceRequest,
    bucket: &Bucket,
) -> Workspace {
    finish_link_with(
        admin,
        voucher,
        enrollment,
        request,
        bucket,
        Networking::Offline.into(),
    )
    .await
}

async fn finish_link_with(
    admin: &Workspace,
    voucher: &Workspace,
    enrollment: DeviceEnrollment,
    request: &DeviceRequest,
    bucket: &Bucket,
    options: WorkspaceOptions,
) -> Workspace {
    let certificate = vouch(voucher, request);
    let welcome = admin
        .add_device(&request.key_package, &request.binding, &certificate)
        .await
        .unwrap();
    enrollment
        .finish_with(welcome, voucher.name().to_owned(), connector(bucket), options)
        .await
        .unwrap()
}

/// A new device in `dir` asking to be `voucher`'s person's.
pub async fn begin_link(voucher: &Workspace, dir: &Path) -> (DeviceEnrollment, DeviceRequest) {
    DeviceEnrollment::begin(data_dir(dir), device_link(voucher))
        .await
        .unwrap()
}

/// Whether the screens were told to reload the member list since `changes`
/// was last read.
pub fn is_told_members_changed(changes: &mut tokio::sync::broadcast::Receiver<crate::views::Change>) -> bool {
    let mut is_told = false;
    while let Ok(change) = changes.try_recv() {
        is_told |= change == crate::views::Change::Members;
    }
    is_told
}

/// Makes `member`'s writes of epoch keys fail, as a full disk would, which
/// stops it settling an epoch.
pub fn fail_epoch_key_writes(member: &Workspace) {
    member.state().store.execute_for_test(
        "CREATE TRIGGER failing BEFORE INSERT ON epoch_keys BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
    );
}

pub fn allow_epoch_key_writes(member: &Workspace) {
    member.state().store.execute_for_test("DROP TRIGGER failing");
}

/// The first row an MLS merge writes: the group's state, back to having no
/// commit staged. Neither staging a commit nor reading one writes it.
pub const MERGES_FIRST_WRITE: &str =
    "NEW.data_type = 'group_state' AND CAST(NEW.group_data AS TEXT) = '\"Operational\"'";
/// The first row written when merging a commit that removes this device:
/// the group's state, now inactive.
pub const REMOVALS_FIRST_WRITE: &str =
    "NEW.data_type = 'group_state' AND CAST(NEW.group_data AS TEXT) = '\"Inactive\"'";
/// A row an MLS merge writes partway, after the new epoch's tree and
/// context: the epoch's secrets.
pub const A_WRITE_PARTWAY_THROUGH_A_MERGE: &str = "NEW.data_type = 'group_epoch_secrets'";

/// Makes `member`'s MLS store refuse the group rows `which` matches, as a
/// full disk would.
pub fn fail_mls_writes(member: &Workspace, which: &str) {
    member.state().mls.execute_for_test(&format!(
        "CREATE TRIGGER failing_inserts BEFORE INSERT ON openmls_group_data WHEN {which}
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;
         CREATE TRIGGER failing_updates BEFORE UPDATE ON openmls_group_data WHEN {which}
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;"
    ));
}

pub fn allow_mls_writes(member: &Workspace) {
    member
        .state()
        .mls
        .execute_for_test("DROP TRIGGER failing_inserts; DROP TRIGGER failing_updates;");
}

/// What `voucher` tells a new device of its person's about the workspace.
pub fn device_link(voucher: &Workspace) -> DeviceLink {
    let config = &voucher.inner.config;
    let admin_mls_key = voucher.state().mls.signature_key_of(&config.admin).unwrap();
    let admin_key_hash = voucher
        .state()
        .store
        .credential_signer(&config.admin)
        .unwrap()
        .key_hash;
    DeviceLink {
        workspace_id: config.workspace_id.clone(),
        admin: config.admin,
        admin_key_hash,
        admin_mls_key,
        person: voucher.my_person(),
    }
}

/// The hybrid signing keys of `workspace`'s device.
pub fn signing_keys(workspace: &Workspace) -> SigningKeys {
    SigningKeys::derive(&workspace.inner.identity).unwrap()
}

/// `voucher`'s certificate for the device behind `request`, at its epoch.
pub fn vouch(voucher: &Workspace, request: &DeviceRequest) -> CarriedCertificate {
    let epoch = voucher.state().mls.epoch().unwrap();
    DeviceCertificate::vouch(
        &voucher.inner.identity,
        &voucher.inner.config.workspace_id,
        voucher.my_person(),
        request.device,
        epoch,
        request.acceptance.clone(),
    )
    .unwrap()
}

/// A commit a dishonest admin's app could make, skipping its own checks:
/// adding each of `new_devices` and removing `removals` at once, carrying
/// `certificates`. The admin signs the wrapper, saves it and settles.
/// Returns the epoch it leaves and the wrapper, for the bucket.
pub fn stage_devices_change_unchecked(
    admin: &Workspace,
    new_devices: &[(&iroh::SecretKey, &Path)],
    removals: &[iroh::PublicKey],
    certificates: &[CarriedCertificate],
) -> (u64, Vec<u8>) {
    let frozen: Vec<FrozenAuthor> = removals
        .iter()
        .map(|member| frozen_at_last_seq(admin, member))
        .collect();
    let key_packages: Vec<_> = new_devices
        .iter()
        .map(|(device, dir)| {
            std::fs::create_dir_all(dir).unwrap();
            let device_mls = Mls::open(&dir.join("device-mls.db"), TEST_DB_KEY, device, None, None).unwrap();
            let key_package = device_mls.key_package().unwrap();
            let binding = binding_by(device, &key_package);
            (key_package, binding)
        })
        .collect();
    let mut state = admin.state();
    let adds = key_packages
        .iter()
        .map(|(key_package, binding)| state.mls.verify_key_package(key_package, binding).unwrap().1)
        .collect();
    let from_epoch = state.mls.epoch().unwrap();
    let from_epoch_key = state.mls.epoch_key().unwrap();
    let lists = commit::lists_hash(&from_epoch_key, from_epoch, &frozen, certificates).unwrap();
    let map_key = state
        .map_key(
            device::DEVICE_RULES,
            &admin.inner.config.workspace_id,
            from_epoch,
            &frozen,
        )
        .unwrap();
    let mls_commit = state
        .mls
        .commit_adds_and_removals(adds, removals, &lists, &map_key)
        .unwrap();
    let signed = commit::sign(
        &signing_keys(admin),
        &from_epoch_key,
        from_epoch,
        mls_commit,
        frozen,
        certificates,
    )
    .unwrap();
    state.save_commit(from_epoch, &signed).unwrap();
    state.mls.merge_pending_commit().unwrap();
    state.record_epoch(&admin.inner.config).unwrap();
    (from_epoch, signed)
}

/// A commit a dishonest admin's app could make, removing `device` without
/// freezing its log. The admin signs the wrapper, saves it and settles.
pub fn stage_devices_change_unchecked_unfrozen(
    admin: &Workspace,
    device: &iroh::PublicKey,
) -> (u64, Vec<u8>) {
    let mut state = admin.state();
    let from_epoch = state.mls.epoch().unwrap();
    let from_epoch_key = state.mls.epoch_key().unwrap();
    let lists = commit::lists_hash(&from_epoch_key, from_epoch, &[], &[]).unwrap();
    let map_key = state
        .map_key(
            device::DEVICE_RULES,
            &admin.inner.config.workspace_id,
            from_epoch,
            &[],
        )
        .unwrap();
    let mls_commit = state
        .mls
        .commit_adds_and_removals(Vec::new(), &[*device], &lists, &map_key)
        .unwrap();
    let signed = commit::sign(
        &signing_keys(admin),
        &from_epoch_key,
        from_epoch,
        mls_commit,
        Vec::new(),
        &[],
    )
    .unwrap();
    state.save_commit(from_epoch, &signed).unwrap();
    state.mls.merge_pending_commit().unwrap();
    state.record_epoch(&admin.inner.config).unwrap();
    (from_epoch, signed)
}

/// Whether `member` holds a proof that `author` signed two versions of one
/// kind at `seq`.
pub fn is_forked(member: &Workspace, author: &iroh::PublicKey, seq: u64) -> bool {
    let store = &member.state().store;
    [ProofKind::Ed25519, ProofKind::Hybrid]
        .into_iter()
        .any(|kind| store.has_proof(author, seq, kind).unwrap())
}

pub fn epoch_of(member: &Workspace) -> u64 {
    member.state().mls.epoch().unwrap()
}

/// The history fold through each epoch `member` holds, in order.
pub fn history_folds(member: &Workspace) -> Vec<(u64, [u8; 32])> {
    let state = member.state();
    state
        .store
        .epoch_keys()
        .unwrap()
        .into_iter()
        .map(|(epoch, _)| (epoch, state.store.history_fold(epoch).unwrap().unwrap()))
        .collect()
}

/// The signer a device's identity key makes, as members pin it.
pub fn signer_of(identity: &iroh::SecretKey) -> crate::signing::SignerId {
    crate::signing::SigningKeys::derive(identity).unwrap().signer_id()
}
