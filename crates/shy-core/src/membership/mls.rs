//! Workspace membership and key agreement, delegated to OpenMLS.
//!
//! MLS is used only to agree on one secret per epoch; content is encrypted
//! with keys exported from it (see `crypto`). Only the workspace admin commits,
//! so there is a single linear chain of epochs and no forks to resolve.

use std::{collections::HashSet, path::Path};

use anyhow::{Context, Result, bail, ensure};
use iroh::{PublicKey, SecretKey};
use openmls::prelude::{
    tls_codec::{Deserialize as _, Serialize as _},
    *,
};
use openmls::schedule::{PreSharedKeyId, Psk};
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::RustCrypto;
use openmls_sqlite_storage::{Codec, SqliteStorageProvider};
use openmls_traits::{OpenMlsProvider, random::OpenMlsRand, types::SignatureScheme};
use rusqlite::Connection;

use crate::{
    crypto::{EPOCH_KEY_LEN, EpochKey},
    private::crypto::SealingKeyPair,
    signing::{HybridSignature, Purpose, SignerId, SigningKeys},
    storage::open_encrypted,
};

/// X-Wing (ML-KEM-768 with X25519) for keys, so a recording of today's
/// traffic stays sealed against a future quantum computer. MLS signatures
/// are Ed25519 alone, so each credential names its member's hybrid key
/// (see [`identity_binding`]).
const CIPHERSUITE: Ciphersuite = Ciphersuite::MLS_128_MLKEM768X25519_AES256GCM_SHA384_Ed25519;
const SIGNATURE_SCHEME: SignatureScheme = SignatureScheme::ED25519;
const CONTENT_KEY_LABEL: &str = "shyspace content key v1";

/// A member's hybrid signature over their whole key package as sent,
/// proving they own its MLS signature key and the key its credential pins.
/// Without it, anyone could claim another member's identity, or pin a key
/// of their own under it. Covering the init and encryption keys too means
/// a binding someone saw can't be put on a key package of their own, even
/// by someone who can forge Ed25519 signatures.
pub fn identity_binding(keys: &SigningKeys, key_package: &[u8]) -> Result<Vec<u8>> {
    keys.sign(Purpose::MlsKeyBinding, key_package)?.to_bytes()
}

#[derive(Default)]
pub struct JsonCodec;

impl Codec for JsonCodec {
    type Error = serde_json::Error;

    fn to_vec<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(value)
    }

    fn from_slice<T: serde::de::DeserializeOwned>(slice: &[u8]) -> Result<T, Self::Error> {
        serde_json::from_slice(slice)
    }
}

/// What openmls works through: our crypto, and storage on a connection
/// lent for one call, so a merge can run inside a transaction on it.
struct Provider<'a> {
    crypto: &'a RustCrypto,
    storage: SqliteStorageProvider<JsonCodec, &'a Connection>,
}

impl<'a> OpenMlsProvider for Provider<'a> {
    type CryptoProvider = RustCrypto;
    type RandProvider = RustCrypto;
    type StorageProvider = SqliteStorageProvider<JsonCodec, &'a Connection>;

    fn storage(&self) -> &Self::StorageProvider {
        &self.storage
    }

    fn crypto(&self) -> &Self::CryptoProvider {
        self.crypto
    }

    fn rand(&self) -> &Self::RandProvider {
        self.crypto
    }
}

fn provider_over<'a>(crypto: &'a RustCrypto, connection: &'a Connection) -> Provider<'a> {
    Provider {
        crypto,
        storage: SqliteStorageProvider::new(connection),
    }
}

pub struct Mls {
    crypto: RustCrypto,
    connection: Connection,
    signer: SignatureKeyPair,
    identity: SignerId,
    group: Option<MlsGroup>,
    /// A failed change left the group in memory unlike the one stored, and
    /// it couldn't be read back: the group is dropped and every call that
    /// needs it refuses, until the app opens the store again.
    is_damaged: bool,
}

const DAMAGED: &str = "the MLS group couldn't be read back after a failed change; restart the app";

pub struct CommitOutcome {
    pub removed_self: bool,
}

/// The id of the device map's pre-shared key; its value changes each commit.
const MAP_KEY_ID: &[u8] = b"shyspace device map";

/// MLS refused a commit because this device's key for the device map isn't
/// the one the admin committed with.
#[derive(Debug)]
pub struct MapKeyMismatch;

impl std::fmt::Display for MapKeyMismatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("this device's members and devices don't match the workspace's")
    }
}

impl std::error::Error for MapKeyMismatch {}

/// Whether the commit's only pre-shared key is the device map's, as every
/// commit of the admin's carries.
fn carries_only_the_map_key(staged: &StagedCommit) -> Result<bool> {
    let ids = staged
        .psk_proposals()
        .map(|queued| {
            let bytes = queued.psk_proposal().tls_serialize_detached()?;
            Ok(PreSharedKeyId::tls_deserialize_exact(bytes)?)
        })
        .collect::<Result<Vec<_>>>()?;
    match ids.as_slice() {
        [] => Ok(false),
        [id] if matches!(id.psk(), Psk::External(external) if external.psk_id() == MAP_KEY_ID) => Ok(true),
        _ => bail!("the commit carries pre-shared keys shyspace doesn't use"),
    }
}

fn group_config() -> MlsGroupJoinConfig {
    MlsGroupJoinConfig::builder()
        .wire_format_policy(PURE_CIPHERTEXT_WIRE_FORMAT_POLICY)
        .use_ratchet_tree_extension(true)
        .build()
}

fn signer_of(credential: &Credential) -> Result<SignerId> {
    let basic = BasicCredential::try_from(credential.clone()).context("not a basic credential")?;
    SignerId::from_bytes(basic.identity()).context("a credential that names no signer")
}

fn identity_of(credential: &Credential) -> Result<PublicKey> {
    Ok(signer_of(credential)?.ed25519)
}

/// Whether every leaf `staged` changes, through an update proposal or the
/// committer's update path, keeps its member's Ed25519 key. A leaf moved to
/// a fresh key would be a member nobody pinned; on the admin's leaf, every
/// later commit would be refused.
fn does_each_changed_leaf_keep_its_key(
    group: &MlsGroup,
    staged: &StagedCommit,
    committer: LeafNodeIndex,
) -> Result<bool> {
    let mut changed = Vec::new();
    for queued in staged.update_proposals() {
        let Sender::Member(index) = *queued.sender() else {
            bail!("an update proposal not sent by a member");
        };
        changed.push((
            index,
            identity_of(queued.update_proposal().leaf_node().credential())?,
        ));
    }
    if let Some(leaf) = staged.update_path_leaf_node() {
        changed.push((committer, identity_of(leaf.credential())?));
    }
    for (index, key) in changed {
        let member = group
            .member_at(index)
            .context("a changed leaf that isn't in the group")?;
        if identity_of(&member.credential)? != key {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether each Ed25519 key is in one leaf at most, once `staged` is
/// merged: members are pinned, and looked up, by that key alone. Changed
/// leaves keep their keys (see [`does_each_changed_leaf_keep_its_key`]).
fn is_each_key_in_one_leaf(group: &MlsGroup, staged: &StagedCommit) -> Result<bool> {
    let removed: HashSet<LeafNodeIndex> = staged
        .remove_proposals()
        .map(|queued| queued.remove_proposal().removed())
        .collect();
    let mut keys = Vec::new();
    for member in group.members().filter(|member| !removed.contains(&member.index)) {
        keys.push(identity_of(&member.credential)?);
    }
    for queued in staged.add_proposals() {
        keys.push(identity_of(
            queued.add_proposal().key_package().leaf_node().credential(),
        )?);
    }
    let count = keys.len();
    keys.sort_unstable();
    keys.dedup();
    Ok(keys.len() == count)
}

fn decode_protocol_message(bytes: &[u8]) -> Result<ProtocolMessage> {
    Ok(MlsMessageIn::tls_deserialize_exact(bytes)?.try_into_protocol_message()?)
}

impl Mls {
    /// Opens the MLS state in `db_path`. `signer_public` is the MLS signing
    /// key remembered from an earlier session; `None` creates a new one.
    pub fn open(
        db_path: &Path,
        db_key: &str,
        identity: &SecretKey,
        signer_public: Option<&[u8]>,
        group_id: Option<&[u8]>,
    ) -> Result<Self> {
        let mut connection = open_encrypted(db_path, db_key)?;
        SqliteStorageProvider::<JsonCodec, &mut Connection>::new(&mut connection)
            .run_migrations()
            .context("MLS storage migrations")?;
        let crypto = RustCrypto::default();
        let provider = provider_over(&crypto, &connection);
        let signer = match signer_public {
            Some(public) => SignatureKeyPair::read(provider.storage(), public, SIGNATURE_SCHEME)
                .context("MLS signing key missing from storage")?,
            None => {
                let signer = SignatureKeyPair::new(SIGNATURE_SCHEME)?;
                signer.store(provider.storage())?;
                signer
            }
        };
        let group = match group_id {
            Some(id) => Some(
                MlsGroup::load(provider.storage(), &GroupId::from_slice(id))?
                    .context("MLS group missing from storage")?,
            ),
            None => None,
        };
        Ok(Self {
            crypto,
            connection,
            signer,
            identity: SigningKeys::derive(identity)?.signer_id(),
            group,
            is_damaged: false,
        })
    }

    pub fn signer_public(&self) -> &[u8] {
        self.signer.public()
    }

    /// This device's own signer, as its credential names it.
    pub fn signer(&self) -> SignerId {
        self.identity
    }

    fn credential(&self) -> CredentialWithKey {
        CredentialWithKey {
            credential: BasicCredential::new(self.identity.to_bytes().to_vec()).into(),
            signature_key: self.signer.public().into(),
        }
    }

    fn group(&self) -> Result<&MlsGroup> {
        ensure!(!self.is_damaged, DAMAGED);
        self.group.as_ref().context("not a member of the workspace group")
    }

    pub fn create_group(&mut self, group_id: &[u8]) -> Result<()> {
        let provider = provider_over(&self.crypto, &self.connection);
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(CIPHERSUITE)
            .wire_format_policy(PURE_CIPHERTEXT_WIRE_FORMAT_POLICY)
            .use_ratchet_tree_extension(true)
            .build();
        let group = MlsGroup::new_with_group_id(
            &provider,
            &self.signer,
            &config,
            GroupId::from_slice(group_id),
            self.credential(),
        )?;
        self.group = Some(group);
        Ok(())
    }

    /// A fresh key package the admin uses to add us. Its private part stays
    /// in our storage until the matching Welcome arrives. Also returns its
    /// key pair, to open what the admin seals to it.
    pub fn new_key_package(&self) -> Result<(Vec<u8>, SealingKeyPair)> {
        let provider = provider_over(&self.crypto, &self.connection);
        let bundle = KeyPackage::builder().build(CIPHERSUITE, &provider, &self.signer, self.credential())?;
        let pair = SealingKeyPair {
            secret: bundle.init_private_key().to_vec().into(),
            public: bundle.key_package().hpke_init_key().as_slice().to_vec(),
        };
        Ok((
            MlsMessageOut::from(bundle.key_package().clone()).to_bytes()?,
            pair,
        ))
    }

    #[cfg(test)]
    pub fn key_package(&self) -> Result<Vec<u8>> {
        Ok(self.new_key_package()?.0)
    }

    /// [`Self::key_package`] with a credential naming any signer, as an
    /// attacker would send.
    #[cfg(test)]
    pub fn key_package_naming(&self, signer: &SignerId) -> Result<Vec<u8>> {
        let provider = provider_over(&self.crypto, &self.connection);
        let credential = CredentialWithKey {
            credential: BasicCredential::new(signer.to_bytes().to_vec()).into(),
            signature_key: self.signer.public().into(),
        };
        let bundle = KeyPackage::builder().build(CIPHERSUITE, &provider, &self.signer, credential)?;
        Ok(MlsMessageOut::from(bundle.key_package().clone()).to_bytes()?)
    }

    /// [`Self::key_package`] in another suite, as an attacker would send.
    #[cfg(test)]
    pub fn key_package_in(&self, ciphersuite: Ciphersuite) -> Result<Vec<u8>> {
        let provider = provider_over(&self.crypto, &self.connection);
        let bundle = KeyPackage::builder().build(ciphersuite, &provider, &self.signer, self.credential())?;
        Ok(MlsMessageOut::from(bundle.key_package().clone()).to_bytes()?)
    }

    /// Joins from a Welcome, but only if it is for the expected workspace and
    /// the admin in it uses the MLS key and the signer the invite pins. That
    /// stops a forged Welcome from luring us into someone else's group, and
    /// the admin's pin taken from the tree is always the invite's.
    pub fn join(
        &mut self,
        welcome_bytes: &[u8],
        group_id: &[u8],
        admin: &SignerId,
        admin_mls_key: &[u8],
    ) -> Result<()> {
        let provider = provider_over(&self.crypto, &self.connection);
        let MlsMessageBodyIn::Welcome(welcome) =
            MlsMessageIn::tls_deserialize_exact(welcome_bytes)?.extract()
        else {
            bail!("expected a Welcome message");
        };
        ensure!(
            welcome.ciphersuite() == CIPHERSUITE,
            "the Welcome uses another cipher suite"
        );
        let staged = StagedWelcome::new_from_welcome(&provider, &group_config(), welcome, None)?;
        ensure!(
            staged.group_context().group_id().as_slice() == group_id,
            "Welcome is for a different workspace"
        );
        let mut identities = staged
            .members()
            .map(|member| identity_of(&member.credential))
            .collect::<Result<Vec<_>>>()?;
        identities.sort_unstable();
        ensure!(
            identities.windows(2).all(|pair| pair[0] != pair[1]),
            "the Welcome names a member twice"
        );
        let admin_is_genuine = staged.members().any(|member| {
            signer_of(&member.credential).is_ok_and(|signer| signer == *admin)
                && member.signature_key == admin_mls_key
        });
        ensure!(admin_is_genuine, "Welcome does not come from the invite's admin");
        self.group = Some(staged.into_group(&provider)?);
        Ok(())
    }

    /// Whether this device is still in the group. A damaged group counts as
    /// active, so callers go on to a call that refuses rather than take it
    /// for a removal.
    pub fn is_active(&self) -> bool {
        self.is_damaged || self.group.as_ref().is_some_and(MlsGroup::is_active)
    }

    pub fn epoch(&self) -> Result<u64> {
        Ok(self.group()?.epoch().as_u64())
    }

    pub fn epoch_key(&self) -> Result<EpochKey> {
        let provider = provider_over(&self.crypto, &self.connection);
        let secret = self
            .group()?
            .export_secret(provider.crypto(), CONTENT_KEY_LABEL, &[], EPOCH_KEY_LEN)?;
        Ok(secret.try_into().expect("exported key has the requested length"))
    }

    /// Every member's signer, as their credential in the tree names it.
    pub fn signers(&self) -> Result<Vec<SignerId>> {
        self.group()?
            .members()
            .map(|member| signer_of(&member.credential))
            .collect()
    }

    pub fn members(&self) -> Result<Vec<PublicKey>> {
        self.group()?
            .members()
            .map(|member| identity_of(&member.credential))
            .collect()
    }

    /// A member's MLS signature key, from the group's tree.
    pub fn signature_key_of(&self, member: &PublicKey) -> Result<Vec<u8>> {
        self.group()?
            .members()
            .find(|candidate| identity_of(&candidate.credential).is_ok_and(|id| id == *member))
            .map(|found| found.signature_key)
            .context("not a member")
    }

    /// Checks who a key package claims to be, without changing anything.
    /// `binding` must be the claimed signer's [`identity_binding`], made
    /// with the key its credential pins.
    pub fn verify_key_package(
        &self,
        key_package_bytes: &[u8],
        binding: &[u8],
    ) -> Result<(SignerId, KeyPackage)> {
        let provider = provider_over(&self.crypto, &self.connection);
        let MlsMessageBodyIn::KeyPackage(key_package) =
            MlsMessageIn::tls_deserialize_exact(key_package_bytes)?.extract()
        else {
            bail!("expected a key package");
        };
        let key_package = key_package.validate(provider.crypto(), ProtocolVersion::Mls10)?;
        ensure!(
            key_package.ciphersuite() == CIPHERSUITE,
            "the key package uses another cipher suite"
        );
        let joiner = signer_of(key_package.leaf_node().credential())?;
        let binding = HybridSignature::from_bytes(binding).context("malformed identity binding")?;
        joiner
            .verify(Purpose::MlsKeyBinding, key_package_bytes, &binding)
            .context("key package is not signed by the identity and key it claims")?;
        Ok((joiner, key_package))
    }

    /// Stages adding a verified joiner. Returns `(commit, welcome)`; the
    /// caller saves the commit durably, then calls `merge_pending_commit`.
    /// `binding` goes in the commit's authenticated data (see
    /// [`super::commit::lists_hash`]); `map_key` is the device map's digest,
    /// as a pre-shared key.
    pub fn add_member(
        &mut self,
        key_package: KeyPackage,
        binding: &[u8],
        map_key: &[u8; 32],
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        let (commit, welcome) = self.commit_with_map_key(vec![key_package], Vec::new(), binding, map_key)?;
        Ok((commit, welcome.context("an add without a Welcome")?))
    }

    /// What a dishonest admin's app could stage: an add without the device
    /// map's key.
    #[cfg(test)]
    pub(crate) fn add_member_without_map_key(
        &mut self,
        key_package: KeyPackage,
        binding: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        let provider = provider_over(&self.crypto, &self.connection);
        let group = self.group.as_mut().context("no group")?;
        group.set_aad(binding.to_vec());
        let added = group.add_members(&provider, &self.signer, &[key_package]);
        group.set_aad(Vec::new());
        let (commit, welcome, _) = added?;
        Ok((commit.to_bytes()?, welcome.to_bytes()?))
    }

    /// Stages a commit as `add_members` and `remove_members` do, plus the
    /// device map's pre-shared key. Returns the commit and any Welcome.
    fn commit_with_map_key(
        &mut self,
        adds: Vec<KeyPackage>,
        removals: Vec<LeafNodeIndex>,
        binding: &[u8],
        map_key: &[u8; 32],
    ) -> Result<(Vec<u8>, Option<Vec<u8>>)> {
        let provider = provider_over(&self.crypto, &self.connection);
        self.store_map_key(map_key)?;
        let nonce = provider.rand().random_vec(CIPHERSUITE.hash_length())?;
        let psk = PreSharedKeyId::external(MAP_KEY_ID.to_vec(), nonce);
        // A commit with no adds or removals exists only to change the keys,
        // which takes the admin's own leaf changing. Adds leave it alone: under
        // X-Wing that change costs about 1.2 KB per member (see decisions.md).
        let is_forcing_update = adds.is_empty() && removals.is_empty();
        let group = self.group.as_mut().context("no group")?;
        group.set_aad(binding.to_vec());
        let staged = group
            .commit_builder()
            .propose_adds(adds)
            .propose_removals(removals)
            .force_self_update(is_forcing_update)
            .add_proposal(Proposal::PreSharedKey(Box::new(PreSharedKeyProposal::new(psk))))
            .load_psks(provider.storage())
            .map_err(anyhow::Error::from)
            .and_then(|builder| {
                Ok(builder.build(provider.rand(), provider.crypto(), &self.signer, |_| true)?)
            })
            .and_then(|built| Ok(built.stage_commit(&provider)?));
        group.set_aad(Vec::new());
        let bundle = staged?;
        let welcome = bundle
            .to_welcome_msg()
            .map(|welcome| welcome.to_bytes())
            .transpose()?;
        Ok((bundle.into_commit().to_bytes()?, welcome))
    }

    /// Hands MLS the device map's digest this device computed, before it
    /// processes a commit: a commit made with another value is refused,
    /// using nothing up.
    pub fn store_map_key(&self, map_key: &[u8; 32]) -> Result<()> {
        let provider = provider_over(&self.crypto, &self.connection);
        // The nonce is chosen per commit and isn't stored; the id is.
        PreSharedKeyId::external(MAP_KEY_ID.to_vec(), Vec::new()).store(&provider, map_key)?;
        Ok(())
    }

    pub fn has_pending_commit(&self) -> bool {
        self.group
            .as_ref()
            .is_some_and(|group| group.pending_commit().is_some())
    }

    pub fn discard_pending_commit(&mut self) -> Result<()> {
        let provider = provider_over(&self.crypto, &self.connection);
        let group = self.group.as_mut().context("no group")?;
        group.clear_pending_commit(provider.storage())?;
        Ok(())
    }

    pub fn merge_pending_commit(&mut self) -> Result<bool> {
        if self.group()?.pending_commit().is_none() {
            return Ok(false);
        }
        self.change_atomically(|group, provider| Ok(group.merge_pending_commit(provider)?))?;
        Ok(true)
    }

    /// Runs `change` on the group in one transaction of the MLS store. On
    /// any error nothing it wrote is kept and the group is read back:
    /// openmls updates the group in memory before and between its writes,
    /// so this keeps memory and storage in step, and the change can be
    /// tried again. A group that can't be read back is damaged.
    fn change_atomically<T>(
        &mut self,
        change: impl FnOnce(&mut MlsGroup, &Provider<'_>) -> Result<T>,
    ) -> Result<T> {
        let group = self.group.as_mut().context("no group")?;
        let group_id = group.group_id().clone();
        let transaction = self.connection.transaction()?;
        let changed = change(group, &provider_over(&self.crypto, &transaction));
        let committed = changed.and_then(|value| {
            transaction.commit()?;
            Ok(value)
        });
        if let Err(error) = &committed
            && let Err(reload_error) = self.reload_group(&group_id)
        {
            self.group = None;
            self.is_damaged = true;
            return Err(reload_error.context(format!("{DAMAGED}: {error:#}")));
        }
        committed
    }

    fn reload_group(&mut self, group_id: &GroupId) -> Result<()> {
        let provider = provider_over(&self.crypto, &self.connection);
        let group = MlsGroup::load(provider.storage(), group_id)?
            .context("the MLS group is missing from its store")?;
        self.group = Some(group);
        Ok(())
    }

    pub fn is_member(&self, identity: &PublicKey) -> Result<bool> {
        Ok(self.members()?.contains(identity))
    }

    /// Whether this device is in the group as it follows it: false once it
    /// followed its own removal, and while it only reads.
    pub fn has_this_device(&self) -> Result<bool> {
        Ok(self.is_active() && self.is_member(&self.identity.ed25519)?)
    }

    /// What a dishonest admin's app could stage: adds and removals in one
    /// commit, which an honest one never makes for devices.
    #[cfg(test)]
    pub(crate) fn commit_adds_and_removals(
        &mut self,
        adds: Vec<KeyPackage>,
        removals: &[PublicKey],
        binding: &[u8],
        map_key: &[u8; 32],
    ) -> Result<Vec<u8>> {
        let group = self.group.as_ref().context("no group")?;
        let leaves = removals
            .iter()
            .map(|member| {
                Ok(group
                    .members()
                    .find(|candidate| identity_of(&candidate.credential).is_ok_and(|id| id == *member))
                    .context("not a member")?
                    .index)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(self.commit_with_map_key(adds, leaves, binding, map_key)?.0)
    }

    /// A Welcome into a group of nobody but this device and `joiner`, made
    /// apart from the real one under its id: what someone who can forge this
    /// device's signatures could hand a newcomer.
    #[cfg(test)]
    pub(crate) fn welcome_into_a_fake_group(&self, group_id: &[u8], joiner: KeyPackage) -> Result<Vec<u8>> {
        let mut connection = Connection::open_in_memory()?;
        SqliteStorageProvider::<JsonCodec, &mut Connection>::new(&mut connection).run_migrations()?;
        let provider = provider_over(&self.crypto, &connection);
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(CIPHERSUITE)
            .wire_format_policy(PURE_CIPHERTEXT_WIRE_FORMAT_POLICY)
            .use_ratchet_tree_extension(true)
            .build();
        let mut group = MlsGroup::new_with_group_id(
            &provider,
            &self.signer,
            &config,
            GroupId::from_slice(group_id),
            self.credential(),
        )?;
        let (_, welcome, _) = group.add_members(&provider, &self.signer, &[joiner])?;
        Ok(welcome.to_bytes()?)
    }

    /// What a dishonest admin's app could stage: a key-only commit whose
    /// update path gives the admin's own leaf a credential naming `signer`.
    #[cfg(test)]
    pub(crate) fn update_own_credential(
        &mut self,
        signer: &SignerId,
        binding: &[u8],
        map_key: &[u8; 32],
    ) -> Result<Vec<u8>> {
        let provider = provider_over(&self.crypto, &self.connection);
        self.store_map_key(map_key)?;
        let nonce = provider.rand().random_vec(CIPHERSUITE.hash_length())?;
        let psk = PreSharedKeyId::external(MAP_KEY_ID.to_vec(), nonce);
        let credential = CredentialWithKey {
            credential: BasicCredential::new(signer.to_bytes().to_vec()).into(),
            signature_key: self.signer.public().into(),
        };
        let group = self.group.as_mut().context("no group")?;
        group.set_aad(binding.to_vec());
        let staged = group
            .commit_builder()
            .force_self_update(true)
            .leaf_node_parameters(
                LeafNodeParameters::builder()
                    .with_credential_with_key(credential)
                    .build(),
            )
            .add_proposal(Proposal::PreSharedKey(Box::new(PreSharedKeyProposal::new(psk))))
            .load_psks(provider.storage())
            .map_err(anyhow::Error::from)
            .and_then(|builder| {
                Ok(builder.build(provider.rand(), provider.crypto(), &self.signer, |_| true)?)
            })
            .and_then(|built| Ok(built.stage_commit(&provider)?));
        group.set_aad(Vec::new());
        Ok(staged?.into_commit().to_bytes()?)
    }

    /// What a member's app could send: an update proposal giving its own
    /// leaf a credential naming `signer`.
    #[cfg(test)]
    pub(crate) fn propose_own_credential(&mut self, signer: &SignerId) -> Result<Vec<u8>> {
        let provider = provider_over(&self.crypto, &self.connection);
        let credential = CredentialWithKey {
            credential: BasicCredential::new(signer.to_bytes().to_vec()).into(),
            signature_key: self.signer.public().into(),
        };
        let group = self.group.as_mut().context("no group")?;
        let (message, _) = group.propose_self_update(
            &provider,
            &self.signer,
            LeafNodeParameters::builder()
                .with_credential_with_key(credential)
                .build(),
        )?;
        Ok(message.to_bytes()?)
    }

    /// Takes in a member's proposal, so the next commit can cover it.
    #[cfg(test)]
    pub(crate) fn queue_proposal(&mut self, bytes: &[u8]) -> Result<()> {
        let provider = provider_over(&self.crypto, &self.connection);
        let message = decode_protocol_message(bytes)?;
        let group = self.group.as_mut().context("no group")?;
        let ProcessedMessageContent::ProposalMessage(proposal) =
            group.process_message(&provider, message)?.into_content()
        else {
            bail!("expected a proposal");
        };
        group.store_pending_proposal(provider.storage(), *proposal)?;
        Ok(())
    }

    /// The admin's own leaf's encryption key, which a key-only commit changes.
    #[cfg(test)]
    pub(crate) fn own_leaf_encryption_key(&self) -> Result<Vec<u8>> {
        Ok(postcard::to_stdvec(
            self.group()?
                .own_leaf_node()
                .context("no own leaf")?
                .encryption_key(),
        )?)
    }

    /// Stages a commit that changes nothing but the group's keys, by
    /// refreshing the admin's own leaf: keys handed to a device that was
    /// then refused stop opening what comes next. `binding` and `map_key`
    /// as for [`Self::add_member`].
    pub fn update_keys(&mut self, binding: &[u8], map_key: &[u8; 32]) -> Result<Vec<u8>> {
        Ok(self
            .commit_with_map_key(Vec::new(), Vec::new(), binding, map_key)?
            .0)
    }

    /// `binding` and `map_key` as for [`Self::add_member`].
    /// Stages one commit removing every leaf in `members`.
    pub fn remove_members(
        &mut self,
        members: &[PublicKey],
        binding: &[u8],
        map_key: &[u8; 32],
    ) -> Result<Vec<u8>> {
        let group = self.group.as_ref().context("no group")?;
        let leaves = members
            .iter()
            .map(|member| {
                Ok(group
                    .members()
                    .find(|candidate| identity_of(&candidate.credential).is_ok_and(|id| id == *member))
                    .context("not a member")?
                    .index)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(self.commit_with_map_key(Vec::new(), leaves, binding, map_key)?.0)
    }

    /// A commit's authenticated data, read without decrypting or staging it,
    /// so it is checked before MLS does anything with the commit. It is in
    /// clear on the encrypted commit, and MLS refuses the commit if it was
    /// changed.
    pub fn commit_binding(commit_bytes: &[u8]) -> Result<Vec<u8>> {
        let ProtocolMessage::PrivateMessage(message) = decode_protocol_message(commit_bytes)? else {
            bail!("commits are always encrypted");
        };
        Ok(message.aad().to_vec())
    }

    /// Applies a commit published by the admin, with the device map's key
    /// stored first (see [`Self::store_map_key`]). Commits from anyone else
    /// are rejected, which keeps the epoch chain linear, and so is one that
    /// doesn't carry exactly the device map's key, or that brings in a
    /// credential `check_signer` refuses (a member pinned to another key),
    /// changes the key in a member's leaf, or would put one member's key in
    /// two leaves.
    pub fn process_commit(
        &mut self,
        commit_bytes: &[u8],
        admin: &PublicKey,
        check_signer: impl Fn(&SignerId) -> Result<()>,
    ) -> Result<CommitOutcome> {
        let message = decode_protocol_message(commit_bytes)?;
        self.change_atomically(|group, provider| {
            let processed = match group.process_message(provider, message) {
                Err(ProcessMessageError::InvalidCommit(
                    StageCommitError::ConfirmationTagMismatch | StageCommitError::PskError(_),
                )) => bail!(MapKeyMismatch),
                processed => processed?,
            };
            ensure!(
                identity_of(processed.credential())? == *admin,
                "commit not signed by the workspace admin"
            );
            let Sender::Member(committer) = *processed.sender() else {
                bail!("commit not sent by a member");
            };
            let ProcessedMessageContent::StagedCommitMessage(staged) = processed.into_content() else {
                bail!("expected a commit");
            };
            ensure!(
                carries_only_the_map_key(&staged)?,
                "the commit's pre-shared keys don't match its wrapper"
            );
            for credential in staged.credentials_to_verify() {
                check_signer(&signer_of(credential)?).context("the commit brings in a credential")?;
            }
            ensure!(
                does_each_changed_leaf_keep_its_key(group, &staged, committer)?,
                "the commit changes a member's key in their leaf"
            );
            ensure!(
                is_each_key_in_one_leaf(group, &staged)?,
                "the commit puts one member's key in two leaves"
            );
            let removed_self = staged.self_removed();
            group.merge_staged_commit(provider, *staged)?;
            Ok(CommitOutcome { removed_self })
        })
    }

    /// Encrypts `payload` for the members of the current epoch.
    pub fn seal_for_members(&mut self, payload: &[u8]) -> Result<Vec<u8>> {
        let provider = provider_over(&self.crypto, &self.connection);
        let group = self.group.as_mut().context("no group")?;
        let message = group.create_message(&provider, &self.signer, payload)?;
        Ok(message.to_bytes()?)
    }

    pub fn open_from_admin(&mut self, bytes: &[u8], admin: &PublicKey) -> Result<Vec<u8>> {
        let provider = provider_over(&self.crypto, &self.connection);
        let message = decode_protocol_message(bytes)?;
        let group = self.group.as_mut().context("no group")?;
        let processed = group.process_message(&provider, message)?;
        ensure!(
            identity_of(processed.credential())? == *admin,
            "message not sent by the workspace admin"
        );
        let ProcessedMessageContent::ApplicationMessage(application) = processed.into_content() else {
            bail!("expected an application message");
        };
        Ok(application.into_bytes())
    }
}

/// [`identity_binding`] by `identity`'s own keys.
#[cfg(test)]
pub(crate) fn binding_by(identity: &SecretKey, key_package: &[u8]) -> Vec<u8> {
    let keys = SigningKeys::derive(identity).expect("a test key derives");
    identity_binding(&keys, key_package).expect("a test binding signs")
}

#[cfg(test)]
impl Mls {
    /// Runs raw SQL on the MLS store, to set up states a test needs.
    pub(crate) fn execute_for_test(&self, sql: &str) {
        self.connection.execute_batch(sql).expect("test SQL");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::TEST_DB_KEY;

    struct TestMember {
        identity: SecretKey,
        mls: Mls,
    }

    impl TestMember {
        fn new(dir: &Path, name: &str) -> Self {
            let identity = SecretKey::generate();
            let mls = Mls::open(
                &dir.join(format!("{name}.db")),
                TEST_DB_KEY,
                &identity,
                None,
                None,
            )
            .unwrap();
            Self { identity, mls }
        }

        fn id(&self) -> PublicKey {
            self.identity.public()
        }

        fn signer(&self) -> SignerId {
            SigningKeys::derive(&self.identity).unwrap().signer_id()
        }

        fn join_request(&self) -> (Vec<u8>, Vec<u8>) {
            let key_package = self.mls.key_package().unwrap();
            let binding = binding_by(&self.identity, &key_package);
            (key_package, binding)
        }

        fn follow(&mut self, commit: &[u8], admin: &PublicKey) -> Result<CommitOutcome> {
            self.mls.store_map_key(&MAP_KEY)?;
            self.mls.process_commit(commit, admin, |_| Ok(()))
        }

        fn join_request_in(&self, ciphersuite: Ciphersuite) -> (Vec<u8>, Vec<u8>) {
            let key_package = self.mls.key_package_in(ciphersuite).unwrap();
            let binding = binding_by(&self.identity, &key_package);
            (key_package, binding)
        }
    }

    /// The suite this version replaced, protected by X25519 alone.
    const CLASSICAL: Ciphersuite = Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;

    const GROUP: &[u8] = b"workspace-1";
    const MAP_KEY: [u8; 32] = [4; 32];

    fn add(admin: &mut TestMember, joiner: &mut TestMember) -> Vec<u8> {
        let (key_package, binding) = joiner.join_request();
        let (claimed, key_package) = admin.mls.verify_key_package(&key_package, &binding).unwrap();
        assert_eq!(claimed, joiner.signer());
        let (commit, welcome) = admin.mls.add_member(key_package, &[], &MAP_KEY).unwrap();
        admin.mls.merge_pending_commit().unwrap();
        let admin_key = admin.mls.signer_public().to_vec();
        joiner.mls.store_map_key(&MAP_KEY).unwrap();
        joiner
            .mls
            .join(&welcome, GROUP, &admin.signer(), &admin_key)
            .unwrap();
        commit
    }

    #[test]
    fn admin_adds_and_removes_a_member() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        let mut bob = TestMember::new(dir.path(), "bob");
        admin.mls.create_group(GROUP).unwrap();
        add(&mut admin, &mut bob);
        assert_eq!(bob.mls.epoch().unwrap(), 1);
        assert_eq!(bob.mls.epoch_key().unwrap(), admin.mls.epoch_key().unwrap());

        let sealed = admin.mls.seal_for_members(b"history").unwrap();
        assert_eq!(bob.mls.open_from_admin(&sealed, &admin.id()).unwrap(), b"history");

        let removal = admin.mls.remove_members(&[bob.id()], &[], &MAP_KEY).unwrap();
        admin.mls.merge_pending_commit().unwrap();
        let outcome = bob.follow(&removal, &admin.id()).unwrap();
        assert!(outcome.removed_self);
        assert!(!bob.mls.is_active());
        assert_eq!(admin.mls.members().unwrap(), vec![admin.id()]);
    }

    #[test]
    fn a_group_that_cant_be_read_back_after_a_failed_merge_refuses_every_call() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        let mut bob = TestMember::new(dir.path(), "bob");
        admin.mls.create_group(GROUP).unwrap();
        add(&mut admin, &mut bob);
        admin.mls.update_keys(&[], &MAP_KEY).unwrap();
        // The stored tree no longer reads, and the merge fails partway.
        admin.mls.execute_for_test(
            "UPDATE openmls_group_data SET group_data = x'00' WHERE data_type = 'tree';
             CREATE TRIGGER failing_merge BEFORE INSERT ON openmls_group_data
             WHEN NEW.data_type = 'group_epoch_secrets'
             BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;",
        );

        let failed = admin.mls.merge_pending_commit().unwrap_err();

        assert!(
            format!("{failed:#}").contains("couldn't be read back"),
            "{failed:#}"
        );
        assert!(admin.mls.is_active(), "not taken for a removal");
        for refused in [
            admin.mls.epoch().err(),
            admin.mls.members().err(),
            admin.mls.merge_pending_commit().err(),
        ] {
            let refused = format!("{:#}", refused.expect("refused"));
            assert!(refused.contains("restart the app"), "{refused}");
        }
        assert!(admin.mls.update_keys(&[], &MAP_KEY).is_err());
    }

    #[test]
    fn a_commits_binding_reads_back_without_using_the_commit_up() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        let mut bob = TestMember::new(dir.path(), "bob");
        let carol = TestMember::new(dir.path(), "carol");
        admin.mls.create_group(GROUP).unwrap();
        add(&mut admin, &mut bob);
        let (key_package, binding) = carol.join_request();
        let (_, key_package) = admin.mls.verify_key_package(&key_package, &binding).unwrap();
        let (commit, _) = admin.mls.add_member(key_package, b"the lists", &MAP_KEY).unwrap();
        admin.mls.merge_pending_commit().unwrap();

        assert_eq!(Mls::commit_binding(&commit).unwrap(), b"the lists");
        bob.follow(&commit, &admin.id()).unwrap();
        assert_eq!(bob.mls.epoch().unwrap(), 2);
        assert!(Mls::commit_binding(b"junk").is_err());
    }

    #[test]
    fn state_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let identity = SecretKey::generate();
        let path = dir.path().join("mls.db");
        let mut mls = Mls::open(&path, TEST_DB_KEY, &identity, None, None).unwrap();
        mls.create_group(GROUP).unwrap();
        let key = mls.epoch_key().unwrap();
        let signer_public = mls.signer_public().to_vec();
        drop(mls);

        let reopened = Mls::open(&path, TEST_DB_KEY, &identity, Some(&signer_public), Some(GROUP)).unwrap();
        assert_eq!(reopened.epoch_key().unwrap(), key);
    }

    /// A group gone from storage is damage, and taking it for a removal would
    /// show the device as removed and keep it offline for good.
    #[test]
    fn a_group_missing_from_storage_fails_to_open() {
        let dir = tempfile::tempdir().unwrap();
        let identity = SecretKey::generate();
        let path = dir.path().join("mls.db");
        let mls = Mls::open(&path, TEST_DB_KEY, &identity, None, None).unwrap();
        let signer_public = mls.signer_public().to_vec();
        drop(mls);

        let opened = Mls::open(&path, TEST_DB_KEY, &identity, Some(&signer_public), Some(GROUP));
        let error = opened.err().expect("a missing group must not open");
        assert_eq!(error.to_string(), "MLS group missing from storage");
    }

    #[test]
    fn members_reject_commits_not_signed_by_admin() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        let mut bob = TestMember::new(dir.path(), "bob");
        let mut dave = TestMember::new(dir.path(), "dave");
        let carol = TestMember::new(dir.path(), "carol");
        admin.mls.create_group(GROUP).unwrap();
        add(&mut admin, &mut bob);
        let dave_commit = add(&mut admin, &mut dave);
        bob.follow(&dave_commit, &admin.id()).unwrap();

        let (key_package, binding) = carol.join_request();
        let (_, key_package) = bob.mls.verify_key_package(&key_package, &binding).unwrap();
        let (rogue_commit, _) = bob.mls.add_member(key_package, &[], &MAP_KEY).unwrap();
        let error = dave.follow(&rogue_commit, &admin.id()).err().unwrap();
        assert!(error.to_string().contains("admin"), "{error}");
    }

    /// A binding someone saw can't vouch for a key package with other init
    /// and encryption keys under the same MLS signature key.
    #[test]
    fn a_binding_covers_the_whole_key_package() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        let joiner = TestMember::new(dir.path(), "joiner");
        admin.mls.create_group(GROUP).unwrap();
        let (_, seen_binding) = joiner.join_request();
        let other_keys = joiner.mls.key_package().unwrap();

        let refused = admin
            .mls
            .verify_key_package(&other_keys, &seen_binding)
            .unwrap_err();

        assert!(
            format!("{refused:#}").contains("signed by the identity"),
            "{refused:#}"
        );
    }

    #[test]
    fn rejects_key_package_whose_credential_pins_another_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        let joiner = TestMember::new(dir.path(), "joiner");
        let other = TestMember::new(dir.path(), "other");
        admin.mls.create_group(GROUP).unwrap();
        let pinning_another_key = SignerId {
            key_hash: other.signer().key_hash,
            ..joiner.signer()
        };
        let key_package = joiner.mls.key_package_naming(&pinning_another_key).unwrap();
        let binding = binding_by(&joiner.identity, &key_package);
        let refused = admin.mls.verify_key_package(&key_package, &binding).unwrap_err();
        assert!(
            format!("{refused:#}").contains("signed by the identity"),
            "{refused:#}"
        );
    }

    #[test]
    fn a_credential_names_the_members_hybrid_signer() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        let mut joiner = TestMember::new(dir.path(), "joiner");
        admin.mls.create_group(GROUP).unwrap();
        add(&mut admin, &mut joiner);
        let mut signers = joiner.mls.signers().unwrap();
        signers.sort_unstable_by_key(|signer| *signer.ed25519.as_bytes());
        let mut expected = vec![admin.signer(), joiner.signer()];
        expected.sort_unstable_by_key(|signer| *signer.ed25519.as_bytes());
        assert_eq!(signers, expected);
    }

    #[test]
    fn a_commit_bringing_in_a_refused_credential_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        let mut bob = TestMember::new(dir.path(), "bob");
        let carol = TestMember::new(dir.path(), "carol");
        admin.mls.create_group(GROUP).unwrap();
        add(&mut admin, &mut bob);
        let (key_package, binding) = carol.join_request();
        let (_, key_package) = admin.mls.verify_key_package(&key_package, &binding).unwrap();
        let (commit, _) = admin.mls.add_member(key_package, &[], &MAP_KEY).unwrap();
        admin.mls.merge_pending_commit().unwrap();
        let epoch = bob.mls.epoch().unwrap();
        bob.mls.store_map_key(&MAP_KEY).unwrap();

        let carols_key = carol.id();
        let refused = bob
            .mls
            .process_commit(&commit, &admin.id(), |signer| {
                ensure!(signer.ed25519 != carols_key, "pinned to another key");
                Ok(())
            })
            .err()
            .unwrap();

        assert!(
            format!("{refused:#}").contains("pinned to another key"),
            "{refused:#}"
        );
        assert_eq!(bob.mls.epoch().unwrap(), epoch);
        bob.follow(&commit, &admin.id()).unwrap();
        assert_eq!(bob.mls.epoch().unwrap(), epoch + 1);
    }

    /// A member's app proposes moving its leaf to a fresh key nobody
    /// pinned, and the admin commits it: the other members refuse the commit.
    #[test]
    fn a_commit_changing_a_members_key_in_their_leaf_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        let mut bob = TestMember::new(dir.path(), "bob");
        let mut carol = TestMember::new(dir.path(), "carol");
        admin.mls.create_group(GROUP).unwrap();
        add(&mut admin, &mut bob);
        let carols_add = add(&mut admin, &mut carol);
        bob.follow(&carols_add, &admin.id()).unwrap();
        let fresh = TestMember::new(dir.path(), "fresh").signer();
        let proposal = bob.mls.propose_own_credential(&fresh).unwrap();
        admin.mls.queue_proposal(&proposal).unwrap();
        carol.mls.queue_proposal(&proposal).unwrap();
        let commit = admin.mls.update_keys(&[], &MAP_KEY).unwrap();
        admin.mls.merge_pending_commit().unwrap();
        let epoch = carol.mls.epoch().unwrap();

        let refused = carol.follow(&commit, &admin.id()).err().unwrap();

        assert!(
            format!("{refused:#}").contains("changes a member's key in their leaf"),
            "{refused:#}"
        );
        assert_eq!(carol.mls.epoch().unwrap(), epoch);
    }

    #[test]
    fn a_welcome_naming_a_member_twice_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        let carol = TestMember::new(dir.path(), "carol");
        let mut carol_again = TestMember {
            identity: carol.identity.clone(),
            mls: Mls::open(
                &dir.path().join("carol-again.db"),
                TEST_DB_KEY,
                &carol.identity,
                None,
                None,
            )
            .unwrap(),
        };
        admin.mls.create_group(GROUP).unwrap();
        let adds = [carol.join_request(), carol_again.join_request()]
            .iter()
            .map(|(key_package, binding)| admin.mls.verify_key_package(key_package, binding).unwrap().1)
            .collect();
        let (_, welcome) = admin
            .mls
            .commit_with_map_key(adds, Vec::new(), &[], &MAP_KEY)
            .unwrap();
        let welcome = welcome.unwrap();
        admin.mls.merge_pending_commit().unwrap();
        let admin_key = admin.mls.signer_public().to_vec();
        carol_again.mls.store_map_key(&MAP_KEY).unwrap();

        let refused = carol_again
            .mls
            .join(&welcome, GROUP, &admin.signer(), &admin_key)
            .unwrap_err();

        assert!(
            format!("{refused:#}").contains("names a member twice"),
            "{refused:#}"
        );
        assert!(!carol_again.mls.is_active());
    }

    #[test]
    fn rejects_key_package_claiming_someone_elses_identity() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        let victim = TestMember::new(dir.path(), "victim");
        let attacker = TestMember::new(dir.path(), "attacker");
        admin.mls.create_group(GROUP).unwrap();
        // The attacker builds a key package claiming the victim's identity.
        let forged = Mls {
            identity: victim.signer(),
            ..Mls::open(
                &dir.path().join("forged.db"),
                TEST_DB_KEY,
                &attacker.identity,
                None,
                None,
            )
            .unwrap()
        };
        let key_package = forged.key_package().unwrap();
        let binding = binding_by(&attacker.identity, &key_package);
        let result = admin.mls.verify_key_package(&key_package, &binding);
        assert!(result.is_err());
    }

    #[test]
    fn rejects_welcome_from_an_impostor_admin() {
        let dir = tempfile::tempdir().unwrap();
        let real_admin = TestMember::new(dir.path(), "admin");
        let mut impostor = TestMember::new(dir.path(), "impostor");
        let mut joiner = TestMember::new(dir.path(), "joiner");
        impostor.mls.create_group(GROUP).unwrap();
        let (key_package, binding) = joiner.join_request();
        let (_, key_package) = impostor.mls.verify_key_package(&key_package, &binding).unwrap();
        let (_, welcome) = impostor.mls.add_member(key_package, &[], &MAP_KEY).unwrap();
        impostor.mls.merge_pending_commit().unwrap();
        let pinned_key = real_admin.mls.signer_public().to_vec();
        assert!(
            joiner
                .mls
                .join(&welcome, GROUP, &real_admin.signer(), &pinned_key)
                .is_err()
        );
    }

    /// The admin in the Welcome must pin the ML-DSA key the invite or link
    /// names, before the joiner pins anything from the tree.
    #[test]
    fn rejects_welcome_whose_admin_pins_another_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        let mut joiner = TestMember::new(dir.path(), "joiner");
        let other = TestMember::new(dir.path(), "other");
        admin.mls.create_group(GROUP).unwrap();
        let (key_package, binding) = joiner.join_request();
        let (_, key_package) = admin.mls.verify_key_package(&key_package, &binding).unwrap();
        let (_, welcome) = admin.mls.add_member(key_package, &[], &MAP_KEY).unwrap();
        admin.mls.merge_pending_commit().unwrap();
        let named_elsewhere = SignerId {
            key_hash: other.signer().key_hash,
            ..admin.signer()
        };
        let admin_key = admin.mls.signer_public().to_vec();
        joiner.mls.store_map_key(&MAP_KEY).unwrap();

        let refused = joiner
            .mls
            .join(&welcome, GROUP, &named_elsewhere, &admin_key)
            .unwrap_err();

        assert!(format!("{refused:#}").contains("invite's admin"), "{refused:#}");
    }

    #[test]
    fn refuses_a_key_package_in_another_suite() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        admin.mls.create_group(GROUP).unwrap();
        let joiner = TestMember::new(dir.path(), "joiner");
        let (key_package, binding) = joiner.join_request_in(CLASSICAL);

        let refused = admin.mls.verify_key_package(&key_package, &binding).unwrap_err();
        assert!(
            format!("{refused:#}").contains("another cipher suite"),
            "{refused:#}"
        );
    }

    /// Even a Welcome for a key package this device holds is refused in
    /// another suite, so a dishonest admin can't move a newcomer into a group
    /// that X25519 alone protects.
    #[test]
    fn refuses_a_welcome_in_another_suite() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        let mut joiner = TestMember::new(dir.path(), "joiner");
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(CLASSICAL)
            .wire_format_policy(PURE_CIPHERTEXT_WIRE_FORMAT_POLICY)
            .use_ratchet_tree_extension(true)
            .build();
        let provider = provider_over(&admin.mls.crypto, &admin.mls.connection);
        let classical_group = MlsGroup::new_with_group_id(
            &provider,
            &admin.mls.signer,
            &config,
            GroupId::from_slice(GROUP),
            admin.mls.credential(),
        )
        .unwrap();
        admin.mls.group = Some(classical_group);
        let (key_package, _) = joiner.join_request_in(CLASSICAL);
        let MlsMessageBodyIn::KeyPackage(key_package) = MlsMessageIn::tls_deserialize_exact(&key_package)
            .unwrap()
            .extract()
        else {
            panic!("expected a key package");
        };
        let key_package = key_package
            .validate(provider.crypto(), ProtocolVersion::Mls10)
            .unwrap();
        let (_, welcome) = admin.mls.add_member_without_map_key(key_package, &[]).unwrap();

        let admin_key = admin.mls.signer_public().to_vec();
        let refused = joiner
            .mls
            .join(&welcome, GROUP, &admin.signer(), &admin_key)
            .unwrap_err();
        assert!(
            format!("{refused:#}").contains("another cipher suite"),
            "{refused:#}"
        );
        assert!(!joiner.mls.is_active());
    }

    /// The suite's code point is still a draft's, so it is pinned here: an
    /// openmls that renumbered it would break this, not the wire format.
    #[test]
    fn key_packages_name_the_hybrid_suite_on_the_wire() {
        let dir = tempfile::tempdir().unwrap();
        let member = TestMember::new(dir.path(), "member");
        let key_package = member.mls.key_package().unwrap();
        // MLS 1.0, a key package, MLS 1.0 again, then suite 0x004E.
        assert_eq!(key_package[..8], [0x00, 0x01, 0x00, 0x05, 0x00, 0x01, 0x00, 0x4E]);
    }

    /// Adds leave the admin's own keys alone, so their commits don't grow
    /// with the group, and the members already in it still follow them.
    #[test]
    fn add_commits_stay_the_same_size_as_the_group_grows() {
        let dir = tempfile::tempdir().unwrap();
        let mut admin = TestMember::new(dir.path(), "admin");
        admin.mls.create_group(GROUP).unwrap();
        let admin_id = admin.id();
        let mut joined: Vec<TestMember> = Vec::new();
        let mut add_sizes = Vec::new();
        for index in 0..10 {
            let mut joiner = TestMember::new(dir.path(), &format!("member{index}"));
            let commit = add(&mut admin, &mut joiner);
            for member in &mut joined {
                member.follow(&commit, &admin_id).unwrap();
            }
            add_sizes.push(commit.len());
            joined.push(joiner);
        }

        let smallest = add_sizes.iter().min().unwrap();
        let largest = add_sizes.iter().max().unwrap();
        assert!(largest - smallest < 256, "{add_sizes:?}");
        for member in &joined {
            assert_eq!(member.mls.epoch_key().unwrap(), admin.mls.epoch_key().unwrap());
        }
    }

    /// The X-Wing build our provider uses gives the draft's answers, from the
    /// draft's own test vectors (draft-connolly-cfrg-xwing-kem-06, appendix C).
    #[test]
    fn x_wing_matches_the_draft_test_vectors() {
        use x_wing::{Decapsulate, Encapsulate, Kem, KeyExport, XWingKem};

        #[derive(serde::Deserialize)]
        struct Vector {
            seed: String,
            sk: String,
            pk: String,
            eseed: String,
            ct: String,
            ss: String,
        }
        let vectors: Vec<Vector> = serde_json::from_str(include_str!("x_wing_draft06_vectors.json")).unwrap();
        assert_eq!(vectors.len(), 3);
        let bytes = |text: &str| hex::decode(text).unwrap();
        for vector in vectors {
            let (secret, public) = XWingKem::generate_keypair_from_rng(&mut FixedBytes(bytes(&vector.seed)));
            assert_eq!(secret.as_bytes().to_vec(), bytes(&vector.sk));
            assert_eq!(public.to_bytes().to_vec(), bytes(&vector.pk));
            let (ciphertext, shared) = public.encapsulate_with_rng(&mut FixedBytes(bytes(&vector.eseed)));
            assert_eq!(ciphertext.to_vec(), bytes(&vector.ct));
            assert_eq!(shared.to_vec(), bytes(&vector.ss));
            assert_eq!(secret.decapsulate(&ciphertext).to_vec(), bytes(&vector.ss));
        }
    }

    /// Hands out the given bytes in order, as the draft's vectors expect of
    /// the randomness.
    struct FixedBytes(Vec<u8>);

    impl rand::TryRng for FixedBytes {
        type Error = std::convert::Infallible;

        fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
            rand::rand_core::utils::next_word_via_fill(self)
        }

        fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
            rand::rand_core::utils::next_word_via_fill(self)
        }

        fn try_fill_bytes(&mut self, destination: &mut [u8]) -> Result<(), Self::Error> {
            let taken: Vec<u8> = self.0.drain(..destination.len()).collect();
            destination.copy_from_slice(&taken);
            Ok(())
        }
    }

    impl rand::TryCryptoRng for FixedBytes {}
}
