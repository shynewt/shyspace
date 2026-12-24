//! The admin's duties: inviting people, deciding on join requests, removing
//! members, and keeping the bucket's copy of every commit intact.

use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use super::{
    commit::{self, FrozenAuthor},
    device::{CarriedCertificate, DEVICE_RULES},
    invite::{Answer, Grant, GrantWithDevices, Invite, JoinRequest, accepted_bytes, declined_bytes},
    keyring::KeyHistory,
    request_seal::{NotForThisInvite, RequestSlot, open_request, request_key_pair},
};
use crate::{
    config,
    ops::{new_random_id, now_ms},
    signing::{Purpose, SignerId},
    storage::{OwedWelcome, Store},
    transport::bucket::InviteLinks,
    views::{self, Change, InviteState, PassStage, parse_member_id, safety_code, shown_safety_code},
    workspace::{State, Workspace, passes},
};

/// Presigned S3 links can't outlive seven days.
const INVITE_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX_REQUESTER_NAME: usize = 80;
/// Refused join requests remembered so each is logged once; one per open
/// invite is the most anyone but an attacker leaves.
const MAX_REMEMBERED_REFUSALS: usize = 1024;
/// At most this many devices linked to one person within `LINK_WINDOW_MS`,
/// by this device's clock.
pub(crate) const MAX_LINKS_PER_DAY: usize = 5;
pub(crate) const LINK_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// How often a pending join answer is put up again, in case someone removed it.
pub(super) const ANSWER_REFRESH: Duration = Duration::from_secs(10 * 60);

/// What the admin still owes a joiner. Saved before the commit is applied and
/// kept until the joiner posts, so neither a crash nor a failed upload strands
/// them; re-uploading also repairs an answer someone overwrote.
#[derive(Serialize, Deserialize)]
pub(crate) struct Delivery {
    pub welcome: Vec<u8>,
    /// Sealed once the add's epoch is settled; empty until then.
    pub sealed_grant: Option<Vec<u8>>,
    /// The device map's digest the add was committed with.
    pub map_digest: [u8; 32],
    /// The epoch the add moved to, the only one its grant can be sealed in.
    pub epoch: u64,
}

impl Delivery {
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        Ok(postcard::from_bytes(bytes)?)
    }
}

/// What a newly linked device needs to finish joining (see
/// [`DeviceEnrollment::finish`](crate::DeviceEnrollment::finish)). Who the
/// admin is comes from the person's device instead, in the
/// [`DeviceLink`](crate::DeviceLink).
#[derive(Debug, Clone)]
pub struct DeviceWelcome {
    pub welcome: Vec<u8>,
    pub sealed_grant: Vec<u8>,
    /// The device map's digest the commit was made with, which the Welcome
    /// needs and the grant must match.
    pub map_digest: [u8; 32],
}

/// What it takes to hand an added device its welcome later: the Welcome
/// MLS made with the commit, and the map the grant must carry.
pub(crate) struct AddedDevice {
    pub welcome: Vec<u8>,
    pub map_digest: [u8; 32],
    /// The epoch the add moved to, the only one its grant can be sealed in.
    pub epoch: u64,
    pub devices_before: Vec<super::device::DeviceRecord>,
    pub bound_frozen_before: Vec<super::device::BoundFreeze>,
}

impl From<&OwedWelcome> for AddedDevice {
    fn from(welcome: &OwedWelcome) -> Self {
        Self {
            welcome: welcome.welcome.clone(),
            map_digest: welcome.map_digest,
            epoch: welcome.epoch,
            devices_before: welcome.devices_before.clone(),
            bound_frozen_before: welcome.bound_frozen_before.clone(),
        }
    }
}

/// What [`Workspace::seal_owed_grants`] sealed.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct SealedGrants {
    /// A grant sealed late: its commit may not be in the bucket yet.
    pub has_sealed: bool,
    /// An invite accepted, which names its joiner in the member list.
    pub has_accepted: bool,
}

/// The device was added, but its commit isn't in the bucket yet; the next
/// sync pass puts it there. The welcome is still the device's: hand it over
/// once a pass has published the commit (the device waits for it either way).
#[derive(Debug)]
pub struct UnpublishedDevice {
    pub welcome: DeviceWelcome,
    pub error: anyhow::Error,
}

impl std::fmt::Display for UnpublishedDevice {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the device was added, but the change isn't uploaded yet; hand the device its welcome once a sync has \
             uploaded it: {:#}",
            self.error
        )
    }
}

impl std::error::Error for UnpublishedDevice {}

/// A device the admin's app won't add: it breaks a rule every member
/// checks, so the link is refused. Anything else that stops an add passes,
/// and the link waits for the next pass.
/// It says which rule, in its own words.
#[derive(Debug)]
pub(crate) struct LinkBreaksARule(String);

impl std::fmt::Display for LinkBreaksARule {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for LinkBreaksARule {}

/// The rules a device must meet to be added, checked before anything is
/// written: its key package, its certificate, its safety code, and the
/// person's daily limit. The inner result is the rules' verdict, with its
/// key package and the epoch it adds at; the outer one is a passing error
/// (reading the store or the clock), which refuses nothing.
fn check_device_to_add(
    state: &State,
    workspace_id: &str,
    key_package: &[u8],
    binding: &[u8],
    carried: &CarriedCertificate,
    #[cfg(test)] fails_a_read: bool,
) -> Result<std::result::Result<(openmls::prelude::KeyPackage, u64), LinkBreaksARule>> {
    let broken = |reason: String| Ok(Err(LinkBreaksARule(reason)));
    let certificate = &carried.certificate;
    let (device, key_package) = match state.verify_key_package(key_package, binding) {
        Ok(verified) => verified,
        Err(error) => return broken(format!("{error:#}")),
    };
    #[cfg(test)]
    if fails_a_read {
        bail!("a simulated store read error while checking a device");
    }
    if device.ed25519 != certificate.device {
        return broken("the device's request doesn't match its certificate".to_owned());
    }
    if state.mls.is_member(&device.ed25519)? {
        return broken("this device is already a member".to_owned());
    }
    if !has_a_distinct_safety_code(state, &device)? {
        return broken(format!(
            "this request's safety code starts like a member's ({}), which could let them pass for that \
             member; decline it and ask them to join again: a new request gets a new code",
            shown_safety_code(&safety_code(&device))
        ));
    }
    // Each link costs every member an epoch and a longer history.
    let day_ago = now_ms()? - LINK_WINDOW_MS;
    if state.store.links_since(&certificate.person, day_ago)? >= MAX_LINKS_PER_DAY {
        return broken(format!(
            "this person has linked {MAX_LINKS_PER_DAY} devices in the last day; try again tomorrow"
        ));
    }
    let from_epoch = state.mls.epoch()?;
    let mut members_after = state.mls.signers()?;
    members_after.push(device);
    let counted = state.store.count_certificates(
        DEVICE_RULES,
        workspace_id,
        from_epoch,
        &members_after,
        std::slice::from_ref(carried),
    )?;
    if counted.len() != 1 {
        return broken(
            "this device can't be linked: its certificate doesn't meet the rules every member checks"
                .to_owned(),
        );
    }
    Ok(Ok((key_package, from_epoch)))
}

/// Refuses a joiner key that was ever a member. Every join makes a new key,
/// so an old one asking again is a removed device (or someone holding its
/// key), which members would count as its old person's device again.
fn ensure_never_in_the_workspace(state: &State, key: &iroh::PublicKey) -> Result<()> {
    ensure!(
        !state.store.was_ever_member(key)?,
        "this request comes from a device that was in this workspace before; decline it: someone \
         joining again gets a new device key"
    );
    Ok(())
}

/// Whether an answer's grant can still be sealed: its add merged, and no
/// commit has moved the epoch past the one it moved to. An add saved but
/// never merged leaves an answer for an epoch another commit may reach.
fn can_seal_answer(state: &State, joiner: &iroh::PublicKey, epoch: u64) -> Result<bool> {
    Ok(state.mls.epoch()? == epoch && state.mls.is_member(joiner)?)
}

/// Whether an unsealed answer's grant may still be sealed: once its add's
/// epoch is settled, or once a commit still staged is merged.
fn may_still_seal_answer(state: &State, joiner: &iroh::PublicKey, epoch: u64) -> Result<bool> {
    Ok(state.mls.has_pending_commit() || can_seal_answer(state, joiner, epoch)?)
}

fn devices_in_group(state: &State, person: &iroh::PublicKey) -> Result<Vec<iroh::PublicKey>> {
    let mut devices = Vec::new();
    for member in state.mls.members()? {
        if state.store.person_of(&member)? == *person {
            devices.push(member);
        }
    }
    ensure!(!devices.is_empty(), "not a member");
    Ok(devices)
}

/// Same-named people are told apart by the start of their safety code, so
/// no new key may share it with a member's device or with a person, even
/// one whose first device is gone; trying keys can make one that does.
pub(crate) fn ensure_a_distinct_safety_code(state: &State, key: &SignerId) -> Result<()> {
    ensure!(
        has_a_distinct_safety_code(state, key)?,
        "this request's safety code starts like a member's ({}), which could let them pass for that \
         member; decline it and ask them to join again: a new request gets a new code",
        shown_safety_code(&safety_code(key))
    );
    Ok(())
}

/// Whether `key`'s safety code starts unlike every member's device and
/// every person's.
pub(crate) fn has_a_distinct_safety_code(state: &State, key: &SignerId) -> Result<bool> {
    let shown = shown_safety_code(&safety_code(key));
    let people = state
        .store
        .device_records()?
        .into_iter()
        .map(|record| record.certificate.person);
    for existing in state.mls.members()?.into_iter().chain(people) {
        if shown_safety_code(&safety_code(&state.store.credential_signer(&existing)?)) == shown {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
pub(crate) type GrantTamper = Box<dyn FnOnce(&mut GrantWithDevices) + Send>;

/// What goes into the next commit besides its proposals.
struct CommitBinding {
    /// The commit's authenticated data: its lists' hash.
    lists: [u8; 32],
    /// The device map's digest.
    map_key: [u8; 32],
}

/// After a crash before a join commit was recorded, its Welcome is useless.
pub(crate) fn drop_unsealed_deliveries(store: &Store) -> Result<()> {
    for (joiner, _, payload) in store.deliveries()? {
        if Delivery::decode(&payload)?.sealed_grant.is_none() {
            store.delete_delivery(&joiner)?;
        }
    }
    Ok(())
}

impl Workspace {
    pub(crate) fn ensure_admin(&self) -> Result<()> {
        ensure!(self.is_admin(), "only the workspace admin can manage members");
        Ok(())
    }

    /// Creates a single-use invite and returns its code. `label` is a note
    /// for the admin, like who it's for.
    pub async fn create_invite(&self, label: &str) -> Result<String> {
        self.ensure_admin()?;
        let token = new_random_id();
        let links = self.bucket().presign_invite(&token, INVITE_LIFETIME).await?;
        let invite = self.record_invite(token, label, INVITE_LIFETIME, links)?;
        let stage = passes::stage(&self.state().store)?;
        match stage {
            PassStage::On => invite.encode_where_passes_are_on(),
            PassStage::Off | PassStage::MovingOver => invite.encode(),
        }
    }

    fn record_invite(
        &self,
        token: String,
        label: &str,
        lifetime: Duration,
        links: InviteLinks,
    ) -> Result<Invite> {
        let created_ms = now_ms()?;
        let expires_ms = created_ms + i64::try_from(lifetime.as_millis())?;
        let config = &self.inner.config;
        let invite = Invite {
            workspace_id: config.workspace_id.clone(),
            workspace_name: config.name.clone(),
            admin: config.admin,
            admin_key_hash: self.inner.signing_keys.signer_id().key_hash,
            admin_mls_key: self.state().mls.signer_public().to_vec(),
            token: token.clone(),
            expires_ms,
            request_url: links.request_url,
            answer_url: links.answer_url,
            request_key: request_key_pair(&self.inner.identity, &token)?.public,
        };
        self.state()
            .store
            .insert_invite(&token, label.trim(), created_ms, expires_ms)?;
        self.emit(Change::Invites);
        Ok(invite)
    }

    /// An invite without presigned links, since in-memory buckets can't sign.
    #[cfg(test)]
    pub(crate) fn create_test_invite(&self, label: &str, lifetime: Duration) -> Result<Invite> {
        self.ensure_admin()?;
        let links = InviteLinks {
            request_url: String::new(),
            answer_url: String::new(),
        };
        self.record_invite(new_random_id(), label, lifetime, links)
    }

    pub fn invites(&self) -> Result<Vec<views::Invite>> {
        self.ensure_admin()?;
        self.state().store.invites(now_ms()?)
    }

    /// Lets the requester in: adds them to the group and answers with the
    /// Welcome, the key history and the bucket credentials.
    pub async fn approve_invite(&self, token: &str) -> Result<()> {
        self.ensure_admin()?;
        // No pass may upload the commit before the snapshot below covers it.
        let _no_pass = self.lock_for_own_commit().await?;
        let (from_epoch, signed, sealed) = {
            let mut state = self.state();
            let pending = state
                .store
                .pending_request(token, now_ms()?)?
                .context("this invite has no request waiting for approval")?;
            let request = JoinRequest::decode(&pending.request)?;
            let (claimed, key_package) = state.verify_key_package(&request.key_package, &request.binding)?;
            ensure!(
                claimed.ed25519 == pending.joiner,
                "the stored request doesn't match its requester"
            );
            ensure!(
                !state.mls.is_member(&claimed.ed25519)?,
                "this person is already a member"
            );
            ensure_never_in_the_workspace(&state, &claimed.ed25519)?;
            ensure_a_distinct_safety_code(&state, &claimed)?;

            let from_epoch = state.mls.epoch()?;
            let binding = self.bind_next_commit(&state, from_epoch, &[], &[])?;
            let join_key = key_package.hpke_init_key().as_slice().to_vec();
            let (commit, welcome) = state
                .mls
                .add_member(key_package, &binding.lists, &binding.map_key)?;
            let delivery = Delivery {
                welcome,
                sealed_grant: None,
                map_digest: binding.map_key,
                epoch: from_epoch + 1,
            };
            let signed = self.sign_commit(&state, from_epoch, commit, Vec::new(), &[])?;
            state.save_commit_with(from_epoch, &signed, |store| {
                store.put_delivery(&claimed.ed25519, token, &postcard::to_stdvec(&delivery)?)?;
                store.put_join_key(&claimed.ed25519, &join_key)?;
                Workspace::mark_recovery_snapshot_stale(store)
            })?;
            state.finish_saved_commit(&self.inner.config)?;
            let sealed = self.seal_invite_grant(&mut state, &claimed.ed25519, token, delivery);
            (from_epoch, signed, sealed)
        };
        self.emit(Change::Members);
        sealed.map_err(|error| self.finish_at_the_next_sync(error))?;
        self.emit(Change::Invites);
        // Snapshot first: a commit must never be in the bucket before the
        // recovery snapshot that includes it.
        self.refresh_recovery_snapshot().await?;
        self.upload_commit(from_epoch, signed).await?;
        // Before the answer, so the newcomer finds its write pass at once.
        self.try_to_renew_write_passes().await;
        self.deliver_answers().await?;
        self.bucket().delete_invite_request(token).await
    }

    pub async fn reject_invite(&self, token: &str) -> Result<()> {
        self.ensure_admin()?;
        let requester = {
            // An approval whose settle failed is finished first: its joiner
            // is in the group, so the invite is accepted.
            let _no_commit = self.lock_for_commit().await?;
            let state = self.state();
            let requester = state.store.requester(token)?;
            let changed =
                state
                    .store
                    .change_invite_state(token, &[InviteState::Requested], InviteState::Rejected)?;
            ensure!(changed, "this invite has no request waiting for a decision");
            requester.context("this invite's request names no one")?
        };
        self.emit(Change::Invites);
        let bytes = declined_bytes(&self.inner.config.workspace_id, token, &requester)?;
        let signature = self
            .inner
            .signing_keys
            .sign(Purpose::InviteDeclined, &bytes)?
            .to_bytes()?;
        self.bucket()
            .put_invite_answer(token, postcard::to_stdvec(&Answer::Rejected { signature })?)
            .await?;
        self.bucket().delete_invite_request(token).await
    }

    /// Stops an invite from being used. Its links stay valid until they
    /// expire, but anything posted through them is ignored.
    pub async fn revoke_invite(&self, token: &str) -> Result<()> {
        self.ensure_admin()?;
        let changed = {
            // As in `reject_invite`.
            let _no_commit = self.lock_for_commit().await?;
            self.state().store.change_invite_state(
                token,
                &[InviteState::Open, InviteState::Requested],
                InviteState::Revoked,
            )?
        };
        ensure!(changed, "this invite is already used, revoked or unknown");
        self.emit(Change::Invites);
        self.bucket().delete_invite_request(token).await
    }

    /// Links a new device to the person whose device vouched for it in
    /// `certificate`: adds it to the group in a commit that carries the
    /// certificate, once the certificate meets every rule members check.
    /// The returned welcome is all the device needs to finish joining.
    pub async fn add_device(
        &self,
        key_package: &[u8],
        binding: &[u8],
        certificate: &CarriedCertificate,
    ) -> Result<DeviceWelcome> {
        self.add_device_with(key_package, binding, certificate, |_, _| Ok(()))
            .await
    }

    /// [`Self::add_device`], with `also` written in the commit's own
    /// transaction, given what it takes to deliver the welcome later.
    pub(crate) async fn add_device_with(
        &self,
        key_package: &[u8],
        binding: &[u8],
        certificate: &CarriedCertificate,
        also: impl FnOnce(&Store, &AddedDevice) -> Result<()> + Send,
    ) -> Result<DeviceWelcome> {
        self.ensure_admin()?;
        #[cfg(test)]
        if self
            .inner
            .fail_next_device_add
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            bail!("a simulated disk error before adding a device");
        }
        // No pass may upload the commit before the snapshot below covers it.
        let _no_pass = self.lock_for_own_commit().await?;
        let workspace_id = &self.inner.config.workspace_id;
        let certificates = std::slice::from_ref(certificate);
        let (from_epoch, signed, welcome) = {
            let mut state = self.state();
            let (key_package, from_epoch) = check_device_to_add(
                &state,
                workspace_id,
                key_package,
                binding,
                certificate,
                #[cfg(test)]
                self.inner
                    .fail_next_device_check_read
                    .swap(false, std::sync::atomic::Ordering::SeqCst),
            )?
            .map_err(anyhow::Error::new)?;

            let binding = self.bind_next_commit(&state, from_epoch, &[], certificates)?;
            let map_digest = binding.map_key;
            let join_key = key_package.hpke_init_key().as_slice().to_vec();
            // The group rejecting the key package is the device's fault.
            #[cfg(test)]
            let added = match self
                .inner
                .reject_next_key_package
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                true => Err(anyhow::anyhow!("a simulated rejection of the key package")),
                false => state.mls.add_member(key_package, &binding.lists, &map_digest),
            };
            #[cfg(not(test))]
            let added = state.mls.add_member(key_package, &binding.lists, &map_digest);
            let (commit, welcome) =
                added.map_err(|error| anyhow::Error::new(LinkBreaksARule(format!("{error:#}"))))?;
            // The digest covers the map before the commit.
            let added = AddedDevice {
                welcome: welcome.clone(),
                map_digest,
                epoch: from_epoch + 1,
                devices_before: state.store.device_records()?,
                bound_frozen_before: state.store.bound_freezes()?,
            };
            let signed = self.sign_commit(&state, from_epoch, commit, Vec::new(), certificates)?;
            state.save_commit_with(from_epoch, &signed, |store| {
                also(store, &added)?;
                store.put_join_key(&certificate.certificate.device, &join_key)?;
                Workspace::mark_recovery_snapshot_stale(store)
            })?;
            state.finish_saved_commit(&self.inner.config)?;
            let welcome = self
                .seal_device_grant(&mut state, &added)
                .map(|sealed_grant| DeviceWelcome {
                    welcome,
                    sealed_grant,
                    map_digest,
                });
            (from_epoch, signed, welcome)
        };
        self.emit(Change::Members);
        let welcome = welcome.map_err(|error| self.finish_at_the_next_sync(error))?;
        // Snapshot first: a commit must never be in the bucket before the
        // recovery snapshot that includes it.
        let published = async {
            self.refresh_recovery_snapshot().await?;
            self.upload_commit(from_epoch, signed).await
        }
        .await;
        self.try_to_renew_write_passes().await;
        match published {
            Ok(()) => Ok(welcome),
            Err(error) => Err(UnpublishedDevice { welcome, error }.into()),
        }
    }

    /// Picks up join requests and delivers answers owed.
    pub(crate) async fn answer_join_requests(&self) -> Result<()> {
        self.collect_join_requests().await?;
        self.deliver_answers().await
    }

    /// Picks up requests posted through open invites, for the admin to decide.
    /// Reads the request slot of every open invite (none once it is used,
    /// revoked or expired); returns whether a request was recorded.
    pub(crate) async fn collect_join_requests(&self) -> Result<bool> {
        let tokens = self.state().store.open_invite_tokens(now_ms()?)?;
        let mut has_recorded = false;
        for token in tokens {
            let Some(bytes) = self.bucket().invite_request(&token).await? else {
                continue;
            };
            // One refused stays: a joiner's upload replaces junk, and
            // deleting could delete a genuine request posted meanwhile.
            match self.record_request(&token, &bytes) {
                Ok(()) => {
                    has_recorded = true;
                    self.emit(Change::Invites);
                }
                Err(_) if !self.is_new_refused_request(&token, &bytes) => {}
                Err(error) if error.downcast_ref::<NotForThisInvite>().is_some() => {
                    debug!("ignoring a join request: {error:#}");
                }
                Err(error) => warn!("couldn't take a join request: {error:#}"),
            }
        }
        Ok(has_recorded)
    }

    /// Whether this refused request is new in its slot, so each is logged
    /// once rather than at every check while it sits there (each check
    /// still tries it again).
    fn is_new_refused_request(&self, token: &str, bytes: &[u8]) -> bool {
        let mut refused = self
            .inner
            .refused_requests
            .lock()
            .expect("refused requests lock poisoned by an earlier panic");
        if refused.len() >= MAX_REMEMBERED_REFUSALS {
            refused.clear();
        }
        let seen = blake3::Hasher::new()
            .update(&(token.len() as u64).to_le_bytes())
            .update(token.as_bytes())
            .update(bytes)
            .finalize();
        refused.insert(*seen.as_bytes())
    }

    fn record_request(&self, token: &str, bytes: &[u8]) -> Result<()> {
        let config = &self.inner.config;
        let slot = RequestSlot {
            workspace_id: &config.workspace_id,
            token,
            admin: &config.admin,
        };
        let request = open_request(&self.inner.identity, slot, bytes)?;
        let opened = postcard::to_stdvec(&request)?;
        let state = self.state();
        let (joiner, _) = state.verify_key_package(&request.key_package, &request.binding)?;
        ensure_never_in_the_workspace(&state, &joiner.ed25519)?;
        let name: String = request.name.trim().chars().take(MAX_REQUESTER_NAME).collect();
        ensure!(!name.is_empty(), "the request has no name");
        state
            .store
            .record_join_request(token, &joiner, &name, request.is_bot, &opened)
    }

    /// Uploads owed answers until each joiner posts their first op (or is
    /// removed first), then clears the invite's slots in the bucket. An
    /// answer goes up once, and again only every few minutes, in case
    /// someone with the bucket keys removed it. One failure doesn't hold
    /// back the other answers; the first is returned at the end.
    async fn deliver_answers(&self) -> Result<()> {
        let deliveries = self.state().store.deliveries()?;
        let mut first_error = None;
        for (joiner, token, payload) in deliveries {
            if let Err(error) = self.deliver_answer(joiner, &token, &payload).await {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    async fn deliver_answer(&self, joiner: iroh::PublicKey, token: &str, payload: &[u8]) -> Result<()> {
        if self.state().store.has_ops_from(&joiner)? {
            return self.end_delivery(joiner, token).await;
        }
        let delivery = Delivery::decode(payload)?;
        let Some(sealed_grant) = delivery.sealed_grant else {
            if may_still_seal_answer(&self.state(), &joiner, delivery.epoch)? {
                return Ok(());
            }
            warn!("no grant sealed for {joiner}; they need a new invite");
            self.state().store.delete_delivery(&joiner)?;
            self.answers_sent().remove(&joiner);
            return Ok(());
        };
        // A sealed grant means they were added, so not being a member now
        // means they were removed before they ever posted.
        if !self.state().mls.is_member(&joiner)? {
            return self.end_delivery(joiner, token).await;
        }
        let is_recent = self
            .answers_sent()
            .get(&joiner)
            .is_some_and(|sent| sent.elapsed() < ANSWER_REFRESH);
        if is_recent {
            return Ok(());
        }
        let bytes = accepted_bytes(
            &self.inner.config.workspace_id,
            token,
            &joiner,
            &delivery.map_digest,
            &delivery.welcome,
            &sealed_grant,
        )?;
        let answer = Answer::Accepted {
            signature: self
                .inner
                .signing_keys
                .sign(Purpose::InviteAccepted, &bytes)?
                .to_bytes()?,
            welcome: delivery.welcome,
            sealed_grant,
            map_digest: delivery.map_digest,
        };
        self.upload_answer(token, &answer).await?;
        self.answers_sent().insert(joiner, tokio::time::Instant::now());
        Ok(())
    }

    async fn end_delivery(&self, joiner: iroh::PublicKey, token: &str) -> Result<()> {
        self.bucket().delete_invite_answer(token).await?;
        self.bucket().delete_invite_request(token).await?;
        self.state().store.delete_delivery(&joiner)?;
        self.answers_sent().remove(&joiner);
        Ok(())
    }

    async fn upload_answer(&self, token: &str, answer: &Answer) -> Result<()> {
        #[cfg(test)]
        if self
            .inner
            .fail_next_answer_upload
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            bail!("a simulated failed upload");
        }
        self.bucket()
            .put_invite_answer(token, postcard::to_stdvec(answer)?)
            .await
    }

    pub(super) fn answers_sent(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<iroh::PublicKey, tokio::time::Instant>> {
        self.inner
            .answers_sent
            .lock()
            .expect("sent answers lock poisoned by an earlier panic")
    }

    /// Removes a person with every device of theirs, in one commit. Each
    /// device's log is frozen at the last op we have from it, so we first
    /// pull everything they wrote.
    pub async fn remove_member(&self, member_id: &str) -> Result<()> {
        self.ensure_admin()?;
        let member = parse_member_id(member_id)?;
        let me = self.me();
        self.remove_leaves(|state| {
            let person = state.store.person_of(&member)?;
            if person == state.store.person_of(&me)? {
                bail!(
                    "the admin cannot remove themselves; to remove one of their other devices, remove that device"
                );
            }
            devices_in_group(state, &person)
        })
        .await
    }

    /// Removes these devices in one commit, as when a stolen device and the
    /// devices it linked go together. Their persons keep any other devices.
    pub async fn remove_devices(&self, device_ids: &[String]) -> Result<()> {
        self.ensure_admin()?;
        let mut devices = device_ids
            .iter()
            .map(|id| parse_member_id(id))
            .collect::<Result<Vec<_>>>()?;
        devices.sort_unstable();
        devices.dedup();
        ensure!(!devices.is_empty(), "no devices to remove");
        ensure!(
            !devices.contains(&self.me()),
            "the admin cannot remove the device they're using"
        );
        self.remove_leaves(|state| {
            for device in &devices {
                ensure!(state.mls.is_member(device)?, "not a member");
            }
            Ok(devices)
        })
        .await
    }

    async fn remove_leaves(
        &self,
        choose: impl FnOnce(&State) -> Result<Vec<iroh::PublicKey>> + Send,
    ) -> Result<()> {
        self.remove_leaves_with(choose, |_| Ok(())).await
    }

    /// Removes the devices `choose` picks in one commit, with `also` written
    /// in its transaction. `choose` reads the state once no other commit can
    /// land and the last one is settled, so it sees every device added
    /// before; a list made earlier may name a device removed since, and then
    /// the commit fails.
    pub(crate) async fn remove_leaves_with(
        &self,
        choose: impl FnOnce(&State) -> Result<Vec<iroh::PublicKey>> + Send,
        also: impl FnOnce(&Store) -> Result<()> + Send,
    ) -> Result<()> {
        // No pass may upload the commit before the snapshot below covers it.
        let _no_pass = self.lock_for_own_commit().await?;
        let devices = choose(&self.state())?;
        for device in &devices {
            self.collect_removed_log(device)
                .await
                .context("can't collect the member's last messages")?;
        }
        #[cfg(test)]
        self.pause_removal();
        // One hold from reading the last seqs to settling the freeze, so no
        // op can land in between.
        let (from_epoch, signed) = {
            let mut state = self.state();
            let frozen = devices
                .iter()
                .map(|member| {
                    Ok(FrozenAuthor {
                        member: *member,
                        last_seq: state.store.last_seq(member)?,
                        hybrid_count: state.store.highest_hybrid_number(member)?,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            let from_epoch = state.mls.epoch()?;
            let binding = self.bind_next_commit(&state, from_epoch, &frozen, &[])?;
            let commit = state
                .mls
                .remove_members(&devices, &binding.lists, &binding.map_key)?;
            let signed = self.sign_commit(&state, from_epoch, commit, frozen, &[])?;
            // The admin follows no commit of its own, so its own devices'
            // notices are noted here.
            state.save_commit_with(from_epoch, &signed, |store| {
                also(store)?;
                self.note_removed_devices(store, &devices)?;
                // This marks the recovery snapshot stale too.
                Workspace::note_keys_left_behind(store, &devices, &self.inner.config.admin)
            })?;
            // Freezing comes after the merge, as on every member's device.
            state.finish_saved_commit(&self.inner.config)?;
            (from_epoch, signed)
        };
        self.emit(Change::Members);
        self.emit(Change::KeyRotation);
        // The removal is made; views catch up here or at the next pass.
        if let Err(error) = self.finish_view_work() {
            warn!("the views will catch up with the removal at the next pass: {error:#}");
        }
        self.refresh_recovery_snapshot().await?;
        self.upload_commit(from_epoch, signed).await
    }

    /// Takes the lock every commit holds, then finishes a half-settled epoch,
    /// so the commit decides from a settled device map whatever landed while
    /// it waited.
    async fn lock_for_commit(&self) -> Result<tokio::sync::MutexGuard<'_, ()>> {
        let no_other_commit = self.inner.sync_lock.lock().await;
        self.finish_unsettled_epoch()?;
        Ok(no_other_commit)
    }

    /// For a change whose commit settled but whose grant couldn't be sealed:
    /// the next sync pass puts the commit up once the snapshot covers it,
    /// and seals the grant.
    fn finish_at_the_next_sync(&self, error: anyhow::Error) -> anyhow::Error {
        self.inner
            .has_late_commit
            .store(true, std::sync::atomic::Ordering::SeqCst);
        error.context("the change is made and will finish at the next sync")
    }

    /// Takes the commit lock for a commit of our own, which waits while
    /// another device acts as admin.
    async fn lock_for_own_commit(&self) -> Result<tokio::sync::MutexGuard<'_, ()>> {
        let no_other_commit = self.lock_for_commit().await?;
        self.ensure_no_commit_from_another_admin_device().await?;
        Ok(no_other_commit)
    }

    /// Seals the grants owed for the current epoch, left unsealed by an add
    /// whose settle or sealing failed: once another commit moves the epoch,
    /// they can't be.
    pub(crate) fn seal_owed_grants(&self, state: &mut State) -> Result<SealedGrants> {
        let mut welcomes = state.store.owed_welcomes()?;
        welcomes.retain(|welcome| welcome.sealed_grant.is_none());
        let mut deliveries = Vec::new();
        for (joiner, token, payload) in state.store.deliveries()? {
            let delivery = Delivery::decode(&payload)?;
            if delivery.sealed_grant.is_none() {
                deliveries.push((joiner, token, delivery));
            }
        }
        let mut sealed = SealedGrants::default();
        if welcomes.is_empty() && deliveries.is_empty() {
            return Ok(sealed);
        }
        let epoch = state.mls.epoch()?;
        for welcome in welcomes.iter().filter(|welcome| welcome.epoch == epoch) {
            let sealed_grant = self.seal_device_grant(state, &AddedDevice::from(welcome))?;
            state.store.set_owed_grant(&welcome.device, &sealed_grant)?;
            sealed.has_sealed = true;
        }
        for (joiner, token, delivery) in deliveries {
            if can_seal_answer(state, &joiner, delivery.epoch)? {
                self.seal_invite_grant(state, &joiner, &token, delivery)?;
                sealed.has_sealed = true;
                sealed.has_accepted = true;
            }
        }
        Ok(sealed)
    }

    /// Seals an approved joiner's grant, in the epoch their add moved to, and
    /// accepts their invite.
    fn seal_invite_grant(
        &self,
        state: &mut State,
        joiner: &iroh::PublicKey,
        token: &str,
        delivery: Delivery,
    ) -> Result<()> {
        ensure!(
            state.mls.epoch()? == delivery.epoch,
            "the workspace moved past the epoch this person was added in"
        );
        let grant = Grant {
            history: KeyHistory::collect(&state.store)?,
            bucket: config::current_bucket(&state.store)?,
            bucket_lamport: config::bucket_lamport(&state.store)?,
        };
        let grant = postcard::to_stdvec(&self.grant_with_devices(&state.store, grant)?)?;
        let delivery = Delivery {
            sealed_grant: Some(state.mls.seal_for_members(&grant)?),
            ..delivery
        };
        state.store.atomically(|store| {
            store.put_delivery(joiner, token, &postcard::to_stdvec(&delivery)?)?;
            store.change_invite_state(token, &[InviteState::Requested], InviteState::Accepted)?;
            Ok(())
        })
    }

    /// The grant for an added device, sealed in the epoch its add moved to:
    /// the map as it stood before the add, the keys as they stand now.
    pub(crate) fn seal_device_grant(&self, state: &mut State, added: &AddedDevice) -> Result<Vec<u8>> {
        ensure!(
            state.mls.epoch()? == added.epoch,
            "the workspace moved past the epoch this device was added in"
        );
        #[cfg(test)]
        if self
            .inner
            .fail_next_device_grant_seal
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            bail!("a simulated disk error sealing a device's grant");
        }
        let grant = GrantWithDevices {
            grant: Grant {
                history: KeyHistory::collect(&state.store)?,
                bucket: config::current_bucket(&state.store)?,
                bucket_lamport: config::bucket_lamport(&state.store)?,
            },
            devices: added.devices_before.clone(),
            bound_frozen: added.bound_frozen_before.clone(),
            signing_keys: state.store.signing_keys()?,
        };
        #[cfg(test)]
        let grant = self.tampered(grant);
        state.mls.seal_for_members(&postcard::to_stdvec(&grant)?)
    }

    /// The grant with the device map and bound freezes, as they stand once
    /// the add is settled.
    fn grant_with_devices(&self, store: &Store, grant: Grant) -> Result<GrantWithDevices> {
        let with_devices = GrantWithDevices {
            grant,
            devices: store.device_records()?,
            bound_frozen: store.bound_freezes()?,
            signing_keys: store.signing_keys()?,
        };
        #[cfg(test)]
        let with_devices = self.tampered(with_devices);
        Ok(with_devices)
    }

    #[cfg(test)]
    fn tampered(&self, mut with_devices: GrantWithDevices) -> GrantWithDevices {
        let tamper = self
            .inner
            .tamper_next_grant
            .lock()
            .expect("grant tamper lock poisoned")
            .take();
        if let Some(tamper) = tamper {
            tamper(&mut with_devices);
        }
        with_devices
    }

    /// How the next commit binds its lists and the device map.
    fn bind_next_commit(
        &self,
        state: &State,
        from_epoch: u64,
        frozen: &[FrozenAuthor],
        certificates: &[CarriedCertificate],
    ) -> Result<CommitBinding> {
        let from_epoch_key = state.mls.epoch_key()?;
        Ok(CommitBinding {
            lists: commit::lists_hash(&from_epoch_key, from_epoch, frozen, certificates)?,
            map_key: state.map_key(DEVICE_RULES, &self.inner.config.workspace_id, from_epoch, frozen)?,
        })
    }

    fn sign_commit(
        &self,
        state: &State,
        from_epoch: u64,
        commit: Vec<u8>,
        frozen: Vec<FrozenAuthor>,
        certificates: &[CarriedCertificate],
    ) -> Result<Vec<u8>> {
        commit::sign(
            &self.inner.signing_keys,
            &state.mls.epoch_key()?,
            from_epoch,
            commit,
            frozen,
            certificates,
        )
    }

    #[cfg(test)]
    fn pause_removal(&self) {
        let pause = self
            .inner
            .removal_pause
            .lock()
            .expect("removal pause lock")
            .take();
        if let Some((paused, resume)) = pause {
            let _ = paused.send(());
            let _ = resume.recv();
        }
    }

    async fn upload_commit(&self, from_epoch: u64, signed: Vec<u8>) -> Result<()> {
        #[cfg(test)]
        if self
            .inner
            .fail_next_commit_upload
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            anyhow::bail!("the bucket can't be reached");
        }
        self.bucket().put_commit(from_epoch, signed).await?;
        self.nudge_peers().await;
        // Taking the lock for this commit may have finished an earlier one,
        // which the snapshot just refreshed covers too. Failing here doesn't
        // undo this change: the next pass tries again.
        if let Err(error) = self.publish_late_commits().await {
            warn!("an earlier commit finished late goes up at the next pass: {error:#}");
        }
        Ok(())
    }
}

impl Workspace {
    /// Changes the group's keys and nothing else, after a refused link: the
    /// keys the refused device was handed stop opening what comes next.
    pub(crate) async fn commit_keys_only(&self) -> Result<()> {
        self.ensure_admin()?;
        // No pass may upload the commit before the snapshot below covers it.
        let _no_pass = self.lock_for_own_commit().await?;
        let (from_epoch, signed) = {
            let mut state = self.state();
            let from_epoch = state.mls.epoch()?;
            let binding = self.bind_next_commit(&state, from_epoch, &[], &[])?;
            let commit = state.mls.update_keys(&binding.lists, &binding.map_key)?;
            let signed = self.sign_commit(&state, from_epoch, commit, Vec::new(), &[])?;
            state.save_commit_with(from_epoch, &signed, |store| {
                store.clear_key_only_commit_owed()?;
                // The refused device may have kept the bucket keys too. This
                // marks the recovery snapshot stale as well.
                Workspace::note_keys_left_behind(store, &[], &self.inner.config.admin)
            })?;
            state.finish_saved_commit(&self.inner.config)?;
            (from_epoch, signed)
        };
        self.emit(Change::Members);
        self.emit(Change::KeyRotation);
        self.refresh_recovery_snapshot().await?;
        self.upload_commit(from_epoch, signed).await
    }
}
