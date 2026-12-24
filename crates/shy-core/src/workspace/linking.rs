//! Linking a new device, as the device the person already uses sees it: it
//! makes a link code, opens the new device's request, shows the check code,
//! and, once the person confirms, vouches, asks the admin's app to add the
//! device, and hands the new device what it needs to read at once.
//!
//! One code is open at a time, and its secrets live only in memory, so a
//! restart ends it. Once confirmed, a link is saved, and what is left of it
//! (the request op, the hand-over) resumes after a restart. Each code is
//! noted in the store before this device puts anything in its slots, and
//! link tending clears them once its answer link has run out.

use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use tracing::warn;

use super::{Workspace, passes::Taking};
use crate::{
    config,
    membership::{
        device::DeviceCertificate,
        device_change::DeviceChange,
        handover::{Answer, Handover, SignedStop, seal_handover},
        keyring::KeyHistory,
        link::{
            ANSWER_LIFETIME_MS, LINK_CODE_LIFETIME_MS, LinkCode, LinkRequest, LinkSecrets, Platform, Token,
            check_choices, make_check, open_link_request, request_key_hash,
        },
    },
    ops::{Op, now_ms},
    storage::{MAX_DEVICES_PER_PERSON, MAX_SHOWN_LINK_CODES, PendingLink},
    transport::{
        bucket::{InviteLinks, links::LinkFolder},
        heads::is_refused,
    },
};

const NO_PASS_TO_LINK_WITH: &str =
    "This device can't add another one right now. It can once the workspace admin opens shyspace.";

/// How long a confirmed link waits for the admin's app.
const PENDING_LINK_LIFETIME_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// The code this device shows, with what it keeps in memory for it.
pub(crate) struct OpenLink {
    code: LinkCode,
    /// Taken by the check: once the nonce is revealed, the code is spent.
    secrets: Option<LinkSecrets>,
    opened: Option<OpenedCheck>,
    /// A device that asked and can't be linked, until its stop is up.
    refused_device: Option<iroh::PublicKey>,
}

/// The request a code opened, with what the person picks from.
struct OpenedCheck {
    request: LinkRequest,
    /// What the new device shows.
    check_code: String,
    /// Made once, so they stay put while the person looks.
    choices: [String; 3],
    /// The check, until it is up in the answer slot.
    check_to_put: Option<Vec<u8>>,
}

/// The codes this device shows: the current one, and the one it replaced,
/// which still works until it runs out (unless the current one opened).
#[derive(Default)]
pub(crate) struct OpenLinks {
    current: Option<OpenLink>,
    previous: Option<OpenLink>,
    /// The code the person last closed with a request opened, so a check
    /// landing after its stop puts the stop back.
    cancelled: Option<Token>,
    /// A refused device's stop still owed after a new code replaced its
    /// code: put up on the next poll or cancel.
    owed_stop: Option<(LinkCode, iroh::PublicKey)>,
}

/// A check to put up, with what's needed to stop the link instead.
struct CheckToPut {
    code: LinkCode,
    device: iroh::PublicKey,
    check: Vec<u8>,
}

/// Where the open codes stand: waiting for a request (on these codes), or
/// opened, with the check still to put up if its upload failed.
enum CheckStep {
    Waiting(Vec<Token>),
    Opened(LinkCheckShown, Option<Box<CheckToPut>>),
    /// The device that asked was refused; its stop may still be owed.
    Refused(Box<LinkCode>, iroh::PublicKey),
}

/// What opening a request decided, under the lock; the uploads follow it.
enum OpenedRequest {
    /// Its safety code starts like a member's: the link stops.
    Refused(LinkCode, iroh::PublicKey),
    Checked(CheckToPut, LinkCheckShown),
}

/// What the person picks from before confirming: the code the new device
/// shows, among two decoys.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct LinkCheckShown {
    pub choices: [String; 3],
    pub platform: Platform,
}

/// The open code ran out before a new device asked through it; a screen
/// shows a new one.
#[derive(Debug)]
pub struct LinkCodeRanOut;

impl std::fmt::Display for LinkCodeRanOut {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("this code has run out")
    }
}

impl std::error::Error for LinkCodeRanOut {}

/// The new device that asked can't be linked: its safety code starts like
/// a member's, so it could pass for them. The link stopped.
#[derive(Debug)]
pub struct NewDeviceRefused;

impl std::fmt::Display for NewDeviceRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            "This new device can't be linked: its safety code starts like a member's. Start again with a new code.",
        )
    }
}

impl std::error::Error for NewDeviceRefused {}

/// The person confirmed and the link is kept, but sending it on failed;
/// the next sync pass finishes it, so it isn't a stop.
#[derive(Debug)]
pub struct LinkKeptUnfinished;

impl std::fmt::Display for LinkKeptUnfinished {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Linked. It finishes as soon as your workspace can be reached")
    }
}

impl std::error::Error for LinkKeptUnfinished {}

impl Workspace {
    /// Makes the code to show for linking a new device, replacing any open
    /// one. Refuses, with the reason, when linking can't work right now.
    pub async fn create_link_code(&self) -> Result<String> {
        self.ensure_may_link()?;
        // One may have come since the last pass, or never been taken yet.
        self.take_storage_grant(Taking::NewerOnly).await?;
        let secrets = LinkSecrets::new()?;
        let links = self.presigned_link(&secrets.token()).await?;
        let code = self.link_code(&secrets, links.request_url, links.answer_url)?;
        self.post_request_key(&code, &secrets).await?;
        let encoded = match self.login()?.is_shared() {
            true => code.encode()?,
            false => code.encode_where_passes_are_on()?,
        };
        self.open_link(code, secrets)?;
        Ok(encoded)
    }

    /// The two links for the code named `token`: signed here, or, on a
    /// device with a write pass, those of a place the pass came with.
    async fn presigned_link(&self, token: &Token) -> Result<InviteLinks> {
        let slots = super::passes::link_slots(&self.state().store)?;
        let Some(slots) = slots else {
            return self
                .bucket()
                .presign_link(
                    token,
                    Duration::from_millis(LINK_CODE_LIFETIME_MS as u64),
                    Duration::from_millis(ANSWER_LIFETIME_MS as u64),
                )
                .await;
        };
        let state = self.state();
        let in_use = state.store.link_folders_in_use()?;
        let slot = slots
            .into_iter()
            .find(|slot| !in_use.contains(&slot.folder))
            .context("You've made many link codes recently. Try again in an hour.")?;
        // Noted with the code, or the place would count as free again.
        state.store.atomically(|store| {
            store.note_shown_link_code(token, now_ms()? + ANSWER_LIFETIME_MS)?;
            store.put_link_folder(token, &slot.folder)
        })?;
        Ok(InviteLinks {
            request_url: slot.request_url,
            answer_url: slot.answer_url,
        })
    }

    /// Where the slots of the code named `token` are.
    pub(super) fn link_folder(&self, token: &Token) -> Result<LinkFolder> {
        let folder = self.state().store.link_folder(token)?;
        Ok(folder.unwrap_or_else(|| LinkFolder::from(token)))
    }

    /// A link code without presigned links, since in-memory buckets can't sign.
    #[cfg(test)]
    pub(crate) async fn create_test_link_code(&self) -> Result<LinkCode> {
        self.ensure_may_link()?;
        let secrets = LinkSecrets::new()?;
        let code = self.link_code(&secrets, String::new(), String::new())?;
        self.post_request_key(&code, &secrets).await?;
        self.open_link(code.clone(), secrets)?;
        Ok(code)
    }

    /// Puts the code's one-time key in its answer slot, for the new device:
    /// the code holds only its hash.
    async fn post_request_key(&self, code: &LinkCode, secrets: &LinkSecrets) -> Result<()> {
        let key = Answer::RequestKey(secrets.request_public_key().to_vec()).encode()?;
        let put = self.put_answer(code, key).await;
        if let Err(error) = &put
            && is_refused(error)
            && self.can_use_a_pass()
        {
            warn!("the storage refused a link code: {error:#}");
            bail!(NO_PASS_TO_LINK_WITH);
        }
        put.context("can't put the link code's key in the workspace's storage")
    }

    /// Puts `answer` in the code's answer slot, noting the code first, so
    /// its slots are cleared once its answer link runs out even if this
    /// device stops right after the put, or puts after an earlier clearing.
    async fn put_answer(&self, code: &LinkCode, answer: Vec<u8>) -> Result<()> {
        let _no_clearing = self.inner.shown_link_codes_lock.lock().await;
        self.state()
            .store
            .note_shown_link_code(&code.token, code.answer_until_ms())?;
        let folder = self.link_folder(&code.token)?;
        self.bucket().put_link_slot(&folder, "answer", answer).await
    }

    /// Shows `code` from now on; the one it replaces still works until it
    /// runs out, unless a request already opened it.
    fn open_link(&self, code: LinkCode, secrets: LinkSecrets) -> Result<()> {
        let now = now_ms()?;
        let mut links = self.open_link_slot();
        if let Some((code, device)) = links
            .current
            .as_ref()
            .and_then(|open| Some((open.code.clone(), open.refused_device?)))
        {
            links.owed_stop = Some((code, device));
        }
        links.previous = links.current.take().filter(|previous| {
            previous.opened.is_none() && previous.refused_device.is_none() && !previous.code.is_expired(now)
        });
        links.current = Some(OpenLink {
            code,
            secrets: Some(secrets),
            opened: None,
            refused_device: None,
        });
        Ok(())
    }

    /// Makes the open codes look `age_ms` older.
    #[cfg(test)]
    pub(crate) fn age_open_link(&self, age_ms: i64) {
        let mut links = self.open_link_slot();
        let OpenLinks {
            current, previous, ..
        } = &mut *links;
        for open in [current, previous].into_iter().flatten() {
            open.code.expires_ms -= age_ms;
        }
    }

    fn open_link_slot(&self) -> std::sync::MutexGuard<'_, OpenLinks> {
        self.inner
            .open_link
            .lock()
            .expect("open link lock poisoned by an earlier panic")
    }

    /// Checks what can be known before any code exists, so a link that
    /// would be refused never hands anything over.
    fn ensure_may_link(&self) -> Result<()> {
        let person = self.my_person();
        let day_ago = now_ms()? - crate::membership::admin::LINK_WINDOW_MS;
        // From the person's link requests, whichever of their devices made
        // them: those still waiting count as devices, and every one asked
        // today, added, refused or cancelled, as a try.
        let mut waiting = 0;
        for (device, _) in self.my_linking_devices()? {
            waiting += usize::from(!self.has_asked_to_remove(&device)?);
        }
        let tried_today = self.links_tried_since(day_ago)?;
        let state = self.state();
        ensure!(state.mls.is_active(), "this device isn't in the workspace");
        let mut devices = 0;
        for device in state.store.devices_of(&person)? {
            if state.mls.is_member(&device)? {
                devices += 1;
            }
        }
        ensure!(
            devices + waiting < MAX_DEVICES_PER_PERSON,
            "you already have {MAX_DEVICES_PER_PERSON} devices; remove one to link another"
        );
        ensure!(
            tried_today < crate::membership::admin::MAX_LINKS_PER_DAY,
            "you've linked several devices today; try again tomorrow"
        );
        ensure!(
            state.store.shown_link_code_count()? < MAX_SHOWN_LINK_CODES,
            "You've made many link codes recently. Try again in an hour."
        );
        Ok(())
    }

    fn link_code(&self, secrets: &LinkSecrets, request_url: String, answer_url: String) -> Result<LinkCode> {
        let config = &self.inner.config;
        let admin_mls_key = self.state().mls.signature_key_of(&config.admin)?;
        let admin_key_hash = self.state().store.credential_signer(&config.admin)?.key_hash;
        Ok(LinkCode {
            workspace_id: config.workspace_id.clone(),
            admin: config.admin,
            admin_key_hash,
            admin_mls_key,
            person: self.my_person(),
            voucher: self.me(),
            voucher_key_hash: self.inner.signing_keys.signer_id().key_hash,
            token: secrets.token(),
            expires_ms: now_ms()? + LINK_CODE_LIFETIME_MS,
            request_url,
            answer_url,
            request_key_hash: request_key_hash(secrets.request_public_key()),
            request_secret: rand::random(),
        })
    }

    /// The check code to compare, once a new device has asked through an
    /// open code. The first request that opens gets the check, once; junk
    /// in the slot is ignored.
    pub async fn pending_link(&self) -> Result<Option<LinkCheckShown>> {
        self.put_owed_stop().await;
        let step = {
            let links = self.open_link_slot();
            let Some(current) = links.current.as_ref() else {
                return Ok(None);
            };
            match (&current.opened, current.refused_device) {
                (_, Some(device)) => CheckStep::Refused(Box::new(current.code.clone()), device),
                (Some(opened), None) => CheckStep::Opened(
                    LinkCheckShown {
                        choices: opened.choices.clone(),
                        platform: opened.request.platform,
                    },
                    opened.check_to_put.clone().map(|check| {
                        Box::new(CheckToPut {
                            code: current.code.clone(),
                            device: opened.request.device,
                            check,
                        })
                    }),
                ),
                (None, None) => {
                    let now = now_ms()?;
                    let tokens: Vec<Token> = [links.current.as_ref(), links.previous.as_ref()]
                        .into_iter()
                        .flatten()
                        .filter(|open| !open.code.is_expired(now))
                        .map(|open| open.code.token)
                        .collect();
                    if tokens.is_empty() {
                        return Err(LinkCodeRanOut.into());
                    }
                    CheckStep::Waiting(tokens)
                }
            }
        };
        let tokens = match step {
            CheckStep::Waiting(tokens) => tokens,
            CheckStep::Refused(code, device) => return self.finish_refusal(*code, device).await,
            CheckStep::Opened(shown, to_put) => {
                if let Some(to_put) = to_put {
                    let CheckToPut { code, device, check } = *to_put;
                    self.put_check(&code, &device, check).await?;
                }
                return Ok(Some(shown));
            }
        };
        // Every open code's slot: junk in one leaves the other working.
        for token in tokens {
            let folder = self.link_folder(&token)?;
            if let Some(bytes) = self.bucket().link_slot(&folder, "request").await?
                && let Some(shown) = self.open_request(&token, &bytes).await?
            {
                return Ok(Some(shown));
            }
        }
        Ok(None)
    }

    /// Opens the request in `token`'s slot and puts up its check. A request
    /// through the previous code makes that code the current one.
    async fn open_request(&self, token: &Token, bytes: &[u8]) -> Result<Option<LinkCheckShown>> {
        let Some(opened) = self.open_request_locked(token, bytes)? else {
            return Ok(None);
        };
        match opened {
            OpenedRequest::Refused(code, device) => self.finish_refusal(code, device).await,
            OpenedRequest::Checked(to_put, shown) => {
                self.put_check(&to_put.code, &to_put.device, to_put.check).await?;
                Ok(Some(shown))
            }
        }
    }

    /// Under the lock: opens the request and makes its check, or refuses
    /// a device whose safety code starts like a member's (dropping the
    /// code). `None` for junk or a code no longer open.
    fn open_request_locked(&self, token: &Token, bytes: &[u8]) -> Result<Option<OpenedRequest>> {
        let mut links = self.open_link_slot();
        let is_previous = links
            .previous
            .as_ref()
            .is_some_and(|open| open.code.token == *token);
        let slot = match is_previous {
            true => &mut links.previous,
            false => &mut links.current,
        };
        let Some(open) = slot
            .as_mut()
            .filter(|open| open.code.token == *token && open.opened.is_none())
        else {
            return Ok(None);
        };
        let Some(secrets) = open.secrets.take() else {
            return Ok(None);
        };
        let request = match open_link_request(&open.code, &secrets, bytes) {
            Ok(request) => request,
            // Junk in the slot: the code stays open for the real request.
            Err(_) => {
                open.secrets = Some(secrets);
                return Ok(None);
            }
        };
        let signer = match self
            .state()
            .mls
            .verify_key_package(&request.linked.key_package, &request.linked.binding)
        {
            Ok((signer, _))
                if signer.ed25519 == request.device
                    && request.acceptance_key_hash() == Some(signer.key_hash) =>
            {
                signer
            }
            // Not the device's own key package, or an acceptance by another
            // ML-DSA key than its credential pins: junk, and the code stays
            // open.
            _ => {
                open.secrets = Some(secrets);
                return Ok(None);
            }
        };
        let is_distinct = match crate::membership::admin::has_a_distinct_safety_code(&self.state(), &signer) {
            Ok(is_distinct) => is_distinct,
            // The code stays usable: a passing error spends nothing.
            Err(error) => {
                open.secrets = Some(secrets);
                return Err(error);
            }
        };
        // The request opened: its code is the one shown from now on.
        if is_previous {
            links.current = links.previous.take();
        }
        links.previous = None;
        let Some(open) = links.current.as_mut() else {
            return Ok(None);
        };
        if !is_distinct {
            open.refused_device = Some(request.device);
            return Ok(Some(OpenedRequest::Refused(open.code.clone(), request.device)));
        }
        let (check, check_code) = make_check(&self.inner.signing_keys, &open.code, secrets, &request)?;
        let choices = check_choices(&check_code);
        let shown = LinkCheckShown {
            choices: choices.clone(),
            platform: request.platform,
        };
        let check = Answer::Check(check).encode()?;
        let to_put = CheckToPut {
            code: open.code.clone(),
            device: request.device,
            check: check.clone(),
        };
        open.opened = Some(OpenedCheck {
            request,
            check_code,
            choices,
            check_to_put: Some(check),
        });
        Ok(Some(OpenedRequest::Checked(to_put, shown)))
    }

    /// Tells a refused new device the link stopped, then drops its code. A
    /// stop that can't go up yet keeps the code, refused, for the next try;
    /// either way the refusal is the answer.
    async fn finish_refusal<T>(&self, code: LinkCode, device: iroh::PublicKey) -> Result<T> {
        match self.put_stop(&code, &device).await {
            Ok(()) => {
                let mut links = self.open_link_slot();
                if links
                    .current
                    .as_ref()
                    .is_some_and(|open| open.code.token == code.token)
                {
                    links.current = None;
                }
            }
            Err(error) => warn!("a refused new device isn't told yet that the link stopped: {error:#}"),
        }
        Err(NewDeviceRefused.into())
    }

    /// Puts the check up, and notes it is there; one that fails is put up
    /// again the next time the check is asked for. If the person closed the
    /// code meanwhile, its stop goes back over the check.
    pub(crate) async fn put_check(
        &self,
        code: &LinkCode,
        device: &iroh::PublicKey,
        check: Vec<u8>,
    ) -> Result<()> {
        self.put_answer(code, check).await?;
        let was_cancelled = {
            let mut links = self.open_link_slot();
            if let Some(opened) = links
                .current
                .as_mut()
                .filter(|open| open.code.token == code.token)
                .and_then(|open| open.opened.as_mut())
            {
                opened.check_to_put = None;
            }
            links.cancelled == Some(code.token)
        };
        if was_cancelled {
            self.put_stop(code, device).await?;
        }
        Ok(())
    }

    /// Drops the open codes: the person chose "None of these", or closed
    /// the dialog. A new device that already asked is told the link
    /// stopped, so it wipes what it holds.
    pub async fn cancel_link(&self) -> Result<()> {
        self.put_owed_stop().await;
        let open = {
            let mut links = self.open_link_slot();
            links.previous = None;
            let open = links.current.take();
            if let Some(OpenLink {
                code,
                opened: Some(_),
                ..
            }) = &open
            {
                links.cancelled = Some(code.token);
            }
            open
        };
        match open {
            Some(OpenLink {
                code,
                opened: Some(opened),
                ..
            }) => self.put_stop(&code, &opened.request.device).await,
            Some(OpenLink {
                code,
                refused_device: Some(device),
                ..
            }) => self.put_stop(&code, &device).await,
            _ => Ok(()),
        }
    }

    /// Puts up a refused device's stop that a new code left owed; one that
    /// fails stays owed for the next try.
    async fn put_owed_stop(&self) {
        let Some((code, device)) = self.open_link_slot().owed_stop.clone() else {
            return;
        };
        match self.put_stop(&code, &device).await {
            Ok(()) => {
                let mut links = self.open_link_slot();
                if links
                    .owed_stop
                    .as_ref()
                    .is_some_and(|(owed, _)| owed.token == code.token)
                {
                    links.owed_stop = None;
                }
            }
            Err(error) => warn!("a refused new device isn't told yet that the link stopped: {error:#}"),
        }
    }

    async fn put_stop(&self, code: &LinkCode, device: &iroh::PublicKey) -> Result<()> {
        let stop = SignedStop::sign(&self.inner.signing_keys, code, device)?;
        self.put_answer(code, Answer::Stopped(stop).encode()?)
            .await
            .context("telling the new device the link stopped")
    }

    /// Links the device whose code the person picked: vouches for it
    /// (after catching up, so the certificate is fresh), asks the admin's
    /// app to add it, and hands it what it needs to read at once. Returns
    /// the new device's id. Any other pick ends the link and spends the code.
    /// Once the link is kept, what's left (the request op, the hand-over)
    /// can fail and is finished by a later pass: the error then carries
    /// [`LinkKeptUnfinished`].
    pub async fn confirm_link(&self, picked: &str) -> Result<String> {
        let taken = {
            let mut links = self.open_link_slot();
            links.previous = None;
            links.current.take()
        };
        let Some(OpenLink {
            code,
            opened: Some(opened),
            ..
        }) = taken
        else {
            bail!("there's no new device waiting to be confirmed");
        };
        if picked != opened.check_code {
            if let Err(error) = self.put_stop(&code, &opened.request.device).await {
                warn!("the new device isn't told yet that the link stopped: {error:#}");
            }
            bail!("That wasn't the number. Start again with a new code.");
        }
        let device = opened.request.device;
        // The code is spent now: if the link isn't kept, the new device is
        // told it stopped instead of waiting an hour.
        let pending = match self.vouch_for_confirmed(code.clone(), opened.request).await {
            Ok(pending) => pending,
            Err(error) => {
                self.tell_link_stopped(&code, &device).await;
                return Err(error);
            }
        };
        let _one_at_a_time = self.inner.pending_links_lock.lock().await;
        if let Err(error) = self.keep_pending_link(&pending) {
            self.tell_link_stopped(&code, &device).await;
            return Err(error);
        }
        match self.finish_pending_link(pending).await {
            Ok(()) => Ok(crate::views::member_id(&device)),
            // Kept, and finished by a later pass, while this device is in.
            Err(error) if self.state().mls.is_active() => Err(error.context(LinkKeptUnfinished)),
            Err(error) => {
                self.tell_link_stopped(&code, &device).await;
                Err(error)
            }
        }
    }

    /// Vouches for the confirmed device, after catching up, so the
    /// certificate is fresh.
    async fn vouch_for_confirmed(&self, code: LinkCode, request: LinkRequest) -> Result<PendingLink> {
        let answer_until_ms = code.answer_until_ms();
        self.sync().await;
        // The new device can't read a hand-over after this, so no device is
        // asked for that could never join.
        ensure!(now_ms()? < answer_until_ms, "This code ran out. Make a new one.");
        let certificate = {
            let state = self.state();
            DeviceCertificate::vouch_as(
                &self.inner.signing_keys,
                &self.inner.config.workspace_id,
                self.my_person(),
                request.device,
                state.mls.epoch()?,
                request.linked.acceptance.clone(),
            )?
        };
        let pending = PendingLink {
            answer_until_ms,
            code,
            request,
            certificate,
            is_handed_over: false,
            is_refused: false,
            are_slots_deleted: false,
            until_ms: now_ms()? + PENDING_LINK_LIFETIME_MS,
            handover: None,
        };
        Ok(pending)
    }

    fn keep_pending_link(&self, pending: &PendingLink) -> Result<()> {
        let store = &self.state().store;
        store.put_device_platform(&pending.request.device, pending.request.platform)?;
        store.put_pending_link(pending)
    }

    async fn tell_link_stopped(&self, code: &LinkCode, device: &iroh::PublicKey) {
        if let Err(error) = self.put_stop(code, device).await {
            warn!("the new device isn't told yet that the link stopped: {error:#}");
        }
    }

    /// Whether the admin's app has added the device `id` this device linked.
    pub fn is_device_added(&self, id: &str) -> Result<bool> {
        let device = crate::views::parse_member_id(id)?;
        self.state().mls.is_member(&device)
    }

    /// Does what is left of a confirmed link: the request op, then the
    /// hand-over while the new device can still read it.
    pub(super) async fn finish_pending_link(&self, mut pending: PendingLink) -> Result<()> {
        if !self.has_asked_to_link(&pending)? {
            self.write(Op::DeviceChange {
                change: DeviceChange::Link {
                    token: pending.code.token,
                    linked: pending.request.linked.clone(),
                    certificate: Box::new(pending.certificate.clone()),
                },
            })?;
        }
        if pending.is_handed_over || now_ms()? >= pending.answer_until_ms {
            return Ok(());
        }
        // Sealed once and kept: one put back later must not carry keys or
        // settings from after the first.
        let answer = match &pending.handover {
            Some(answer) => answer.clone(),
            None => {
                let handover = self.handover_for(&pending)?;
                let sealed = seal_handover(
                    &self.inner.signing_keys,
                    &pending.code,
                    &pending.request,
                    &handover,
                )?;
                let answer = Answer::Handover(sealed).encode()?;
                pending.handover = Some(answer.clone());
                self.state().store.put_pending_link(&pending)?;
                answer
            }
        };
        self.put_answer(&pending.code, answer)
            .await
            .context("handing the new device what it needs")?;
        pending.is_handed_over = true;
        self.state().store.put_pending_link(&pending)
    }

    pub(super) fn has_asked_to_link(&self, pending: &PendingLink) -> Result<bool> {
        let me = self.me();
        Ok(self.state().store.device_changes()?.iter().any(|change| {
            change.author == me
                && matches!(&change.change, DeviceChange::Link { token, certificate, .. }
                    if *token == pending.code.token && **certificate == pending.certificate)
        }))
    }

    /// What a newcomer's grant holds, up to the certificate's epoch and no
    /// further.
    fn handover_for(&self, pending: &PendingLink) -> Result<Handover> {
        let epoch = pending.certificate.certificate.epoch;
        let state = self.state();
        let mut history = KeyHistory::collect(&state.store)?;
        history.epochs.retain(|entry| entry.epoch <= epoch);
        Ok(Handover {
            voucher: self.me(),
            device: pending.request.device,
            token: pending.code.token,
            workspace_name: self.inner.config.name.clone(),
            epoch,
            history,
            devices: state.store.device_records()?,
            bound_frozen: state.store.bound_freezes()?,
            signing_keys: state.store.signing_keys()?,
            bucket: config::current_bucket(&state.store)?,
            bucket_lamport: config::bucket_lamport(&state.store)?,
        })
    }
}
