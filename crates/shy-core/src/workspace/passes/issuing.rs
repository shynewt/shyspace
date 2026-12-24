//! Handing out what each device writes with. Every device that holds the
//! main key does it: it lists what is out (`passes/`), and signs a new
//! grant for each device whose own is a day old, missing, or not what the
//! device should have any more (its key, its person's devices or the main
//! key changed). Two of them doing it at once costs a request, no more.

use std::collections::HashMap;

use anyhow::{Context, Result};
use iroh::PublicKey;
use serde::Serialize;
use tracing::warn;

use super::{Taking, main_key};
use crate::{
    membership::storage_grant::{self, Addressee, LinkSlot, PassGrant, StorageGrant, Terms},
    ops::now_ms,
    transport::{
        bucket::{BucketConfig, links::LinkFolder, places::places_of},
        passes::{PASS_LIFETIME, Places, StorageKey, can_have_passes, sign_write_pass},
    },
    views::member_id,
    workspace::{State, Workspace},
};

/// How old a pass gets before a new one goes out: daily, so a device that
/// wakes up now and then holds one with most of its week left.
const RENEW_AFTER_MS: i64 = 20 * 60 * 60 * 1000;
const LIST_EVERY: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// How many link codes a device can show at a time (each takes an hour to
/// clear).
const LINK_SLOTS_PER_PASS: usize = 8;
const TERMS_CONTEXT: &str = "shyspace storage grant terms v1";

/// What this device knows is out for each device; in memory only.
#[derive(Default)]
pub(crate) struct Issued {
    grants: HashMap<PublicKey, KnownGrant>,
    listed_at: Option<tokio::time::Instant>,
    /// When the devices still moving over were last looked at.
    moves_checked_at: Option<tokio::time::Instant>,
    /// How far a test moved this device's clock on.
    #[cfg(test)]
    ahead_ms: i64,
}

impl Issued {
    /// Looks at the bucket and at who has moved at the next pass, rather
    /// than when that is due.
    pub(super) fn look_again_soon(&mut self) {
        self.listed_at = None;
        self.moves_checked_at = None;
    }

    fn now_ms(&self) -> Result<i64> {
        let now = now_ms()?;
        #[cfg(test)]
        let now = now + self.ahead_ms;
        Ok(now)
    }
}

struct KnownGrant {
    version: String,
    dated_ms: i64,
    terms: Terms,
}

/// What a device should have to write with.
struct Due {
    device: PublicKey,
    /// The device's key the grant is sealed to.
    recipient_key: Vec<u8>,
    kind: Kind,
}

#[derive(Serialize)]
enum Kind {
    Pass(Places),
    MainKey,
}

impl Due {
    fn terms(&self, main_key: &StorageKey) -> Result<Terms> {
        let content = zeroize::Zeroizing::new(postcard::to_stdvec(&(
            &self.kind,
            &self.recipient_key,
            &main_key.access_key_id,
            &main_key.secret_access_key,
        ))?);
        Ok(Terms(blake3::derive_key(TERMS_CONTEXT, &content)))
    }

    fn is_met_by(&self, known: &KnownGrant, terms: Terms, now_ms: i64) -> bool {
        let is_fresh = match self.kind {
            Kind::Pass(_) => (0..RENEW_AFTER_MS).contains(&(now_ms - known.dated_ms)),
            Kind::MainKey => true,
        };
        is_fresh && known.terms == terms
    }
}

impl State {
    /// Whether `issuer` is one of the admin's devices, and still a member.
    pub(super) fn may_hand_out_storage(&self, issuer: &PublicKey, admin: &PublicKey) -> Result<bool> {
        Ok(self.mls.is_member(issuer)? && self.store.person_of(issuer)? == *admin)
    }

    /// A key only `device` can open: its own, else its person's while that
    /// person has no other device, else the one it joined with.
    fn key_to_seal_storage_to(&self, device: &PublicKey) -> Result<Option<Vec<u8>>> {
        if let Some(key) = self.store.device_key_of(device)? {
            return Ok(Some(key));
        }
        if let Some(key) = self.store.sealing_key_of(device)? {
            return Ok(Some(key));
        }
        self.store.join_key_of(device)
    }
}

impl Workspace {
    /// Brings every device's grant up to date, on a device with the main
    /// key. One failure doesn't hold up the others; the first is returned.
    /// Only for a device that has followed the admin's commits: one that is
    /// behind would hand a removed device a new pass.
    pub(crate) async fn tend_storage_grants(&self) -> Result<()> {
        if main_key(&self.state().store)?.is_none() {
            return self.clear_grants_left_over().await;
        }
        // The admin may have changed the main key or taken it back: handing
        // out passes of an old one would undo that.
        if !self.is_admin() {
            self.take_storage_grant(Taking::NewerOnly).await?;
        }
        let Some(main_key) = main_key(&self.state().store)? else {
            return Ok(());
        };
        let mut issued = self.inner.issued_grants.lock().await;
        let devices = self.storage_grants_due()?;
        if is_due(issued.listed_at) {
            self.look_at_what_is_out(&mut issued).await?;
            issued.listed_at = Some(tokio::time::Instant::now());
        }
        let now = issued.now_ms()?;
        let mut unmet = Vec::new();
        for due in devices {
            let terms = due.terms(&main_key)?;
            let known = issued.grants.get(&due.device);
            if !known.is_some_and(|known| due.is_met_by(known, terms, now)) {
                unmet.push((due, terms));
            }
        }
        if !unmet.is_empty() {
            self.ensure_this_is_the_admins_latest_device().await?;
        }
        let mut first_error = None;
        for (due, terms) in unmet {
            match self.issue_storage_grant(&due, terms, &main_key, now).await {
                Ok(known) => {
                    issued.grants.insert(due.device, known);
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        let members = self.current_members()?;
        let mut removed: Vec<PublicKey> = issued.grants.keys().copied().collect();
        removed.retain(|device| !members.contains(device));
        for device in removed {
            self.bucket().delete_storage_grant(&device).await?;
            issued.grants.remove(&device);
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Deletes grants in a workspace without passes: another of the admin's
    /// devices may have put one up just as a move to them was stopped. Its
    /// device would hold on to a pass nobody renews.
    async fn clear_grants_left_over(&self) -> Result<()> {
        if !self.is_admin() || !can_have_passes(&self.bucket_config()?) {
            return Ok(());
        }
        let mut issued = self.inner.issued_grants.lock().await;
        if !is_due(issued.listed_at) {
            return Ok(());
        }
        self.ensure_this_is_the_admins_latest_device().await?;
        for grant in self.bucket().storage_grants().await? {
            self.bucket().delete_storage_grant(&grant.device).await?;
        }
        issued.listed_at = Some(tokio::time::Instant::now());
        Ok(())
    }

    /// After a restore, the laptop it replaced may still run, with the
    /// members as they were: it would hand someone removed since a new pass.
    async fn ensure_this_is_the_admins_latest_device(&self) -> Result<()> {
        match self.is_admin() {
            true => self.ensure_no_commit_from_another_admin_device().await,
            false => Ok(()),
        }
    }

    /// Hands out passes and finishes a move to them, on a device that can.
    /// Not a sync error: this device's own syncing works either way, and
    /// passes last days longer than a try that fails.
    pub(crate) async fn tend_write_passes(&self) {
        self.try_to_renew_write_passes().await;
        if let Err(error) = self.finish_moving_to_passes_when_all_have().await {
            warn!("couldn't finish the move to write passes yet: {error:#}");
        }
    }

    /// What doesn't work is tried again at the next pass.
    pub(crate) async fn try_to_renew_write_passes(&self) {
        if let Err(error) = self.tend_storage_grants().await {
            warn!("couldn't renew everyone's write passes yet: {error:#}");
        }
    }

    /// Has the next look at what is out, and at who has moved, happen now.
    pub(crate) async fn look_at_passes_again(&self) {
        self.inner.issued_grants.lock().await.look_again_soon();
    }

    /// Whether to look again at who has moved, which reads a head for each
    /// device; from now on it isn't, for a while.
    pub(super) async fn take_moves_check_due(&self) -> bool {
        let mut issued = self.inner.issued_grants.lock().await;
        let is_due = is_due(issued.moves_checked_at);
        if is_due {
            issued.moves_checked_at = Some(tokio::time::Instant::now());
        }
        is_due
    }

    /// Every device but the admin's own and this one, with what it should
    /// have.
    fn storage_grants_due(&self) -> Result<Vec<Due>> {
        let me = self.me();
        let config = &self.inner.config;
        let state = self.state();
        let members = state.mls.members()?;
        let mut due = Vec::new();
        for device in &members {
            if *device == me || *device == config.admin {
                continue;
            }
            let Some(recipient_key) = state.key_to_seal_storage_to(device)? else {
                warn!("no key to seal {}'s write pass to yet", member_id(device));
                continue;
            };
            let person = state.store.person_of(device)?;
            let kind = match person == config.admin {
                true => Kind::MainKey,
                false => Kind::Pass(places_of(&config.workspace_id, device)),
            };
            due.push(Due {
                device: *device,
                recipient_key,
                kind,
            });
        }
        Ok(due)
    }

    /// Lists the grants in the bucket: forgets those that changed, reads
    /// the ones it doesn't know, and deletes those of removed devices.
    async fn look_at_what_is_out(&self, issued: &mut Issued) -> Result<()> {
        let listed = self.bucket().storage_grants().await?;
        let versions: HashMap<PublicKey, &str> = listed
            .iter()
            .map(|grant| (grant.device, grant.version.as_str()))
            .collect();
        issued
            .grants
            .retain(|device, known| versions.get(device) == Some(&known.version.as_str()));
        let members = self.current_members()?;
        let everyone = self.state().store.everyone_ever()?;
        for grant in &listed {
            let device = grant.device;
            if !members.contains(&device) {
                // One this device doesn't know yet was let in just now.
                if everyone.contains(&device) {
                    self.bucket().delete_storage_grant(&device).await?;
                }
                continue;
            }
            if issued.grants.contains_key(&device) {
                continue;
            }
            match self.read_grant_out_for(&device).await {
                Ok(known) => issued.grants.extend(known.map(|known| (device, known))),
                Err(error) => warn!(
                    "writing {}'s write pass again: the one in the bucket is no good: {error:#}",
                    member_id(&device)
                ),
            }
        }
        Ok(())
    }

    async fn read_grant_out_for(&self, device: &PublicKey) -> Result<Option<KnownGrant>> {
        let Some((bytes, version)) = self.bucket().storage_grant_versioned(device).await? else {
            return Ok(None);
        };
        let to = Addressee {
            workspace_id: &self.inner.config.workspace_id,
            device,
        };
        let state = self.state();
        let record = storage_grant::verify(&bytes, to, |signer, scheme| {
            state.store.signing_key_hash(signer, scheme)
        })?;
        anyhow::ensure!(
            state.may_hand_out_storage(&record.issuer, &self.inner.config.admin)?,
            "it isn't from one of the admin's devices"
        );
        Ok(Some(KnownGrant {
            version,
            dated_ms: record.dated_ms,
            terms: record.terms,
        }))
    }

    async fn issue_storage_grant(
        &self,
        due: &Due,
        terms: Terms,
        main_key: &StorageKey,
        dated_ms: i64,
    ) -> Result<KnownGrant> {
        let settings = self.bucket_config()?;
        let grant = match &due.kind {
            Kind::MainKey => StorageGrant::MainKey(main_key.clone()),
            Kind::Pass(places) => StorageGrant::Pass(
                self.new_pass(&due.device, places, main_key, &settings, dated_ms)
                    .await?,
            ),
        };
        let to = Addressee {
            workspace_id: &self.inner.config.workspace_id,
            device: &due.device,
        };
        let bytes = storage_grant::seal(
            &self.inner.signing_keys,
            to,
            &due.recipient_key,
            &grant,
            terms,
            dated_ms,
        )?;
        let version = self
            .bucket()
            .put_storage_grant(&due.device, bytes)
            .await
            .with_context(|| format!("putting {}'s write pass in the bucket", member_id(&due.device)))?;
        Ok(KnownGrant {
            version,
            dated_ms,
            terms,
        })
    }

    async fn new_pass(
        &self,
        device: &PublicKey,
        places: &Places,
        main_key: &StorageKey,
        settings: &BucketConfig,
        now_ms: i64,
    ) -> Result<PassGrant> {
        let mut link_slots = Vec::new();
        for _ in 0..LINK_SLOTS_PER_PASS {
            let folder = LinkFolder::new_of(device);
            let links = self
                .bucket()
                .presign_link(&folder, PASS_LIFETIME, PASS_LIFETIME)
                .await?;
            link_slots.push(LinkSlot {
                folder,
                request_url: links.request_url,
                answer_url: links.answer_url,
            });
        }
        Ok(PassGrant {
            pass: sign_write_pass(settings, main_key, places, now_ms)?,
            link_slots,
        })
    }

    /// Moves this device's clock on by `ms`, as far as passes go.
    #[cfg(test)]
    pub(crate) async fn let_time_pass_for_passes(&self, ms: i64) {
        let mut issued = self.inner.issued_grants.lock().await;
        issued.ahead_ms += ms;
        issued.look_again_soon();
    }
}

fn is_due(last: Option<tokio::time::Instant>) -> bool {
    last.is_none_or(|at| at.elapsed() >= LIST_EVERY)
}
