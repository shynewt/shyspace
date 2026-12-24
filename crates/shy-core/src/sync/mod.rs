//! Keeps this member in step with the others: a background loop that follows
//! membership changes, pulls and pushes ops through the bucket, and applies
//! ops arriving live over gossip.

pub(crate) mod alerts;
mod check;
mod check_now;
mod failure_line;
mod forks;
mod gaps;
mod heads;
pub(crate) mod key_handoff;
pub(crate) mod key_rations;
mod pacing;
pub use pacing::Cadence;
mod packing;
pub(crate) mod page_mentions;
mod peers;
mod receive;
pub(crate) mod relay;
mod relayed;
mod replicate;

pub(crate) use check_now::TakingWakes;
pub use heads::Hint;
pub use relay::RelayState;

use std::{sync::atomic::Ordering, time::Duration};

/// How often huddle participants whose refreshes stopped are dropped.
const HUDDLE_EXPIRY_CHECK: Duration = Duration::from_secs(5);

use serde::Serialize;
use tokio::sync::mpsc;
use tracing::warn;

pub use forks::SIGNED_AS_THIS_DEVICE;
#[cfg(test)]
pub(crate) use forks::encode_fork_proof;
use key_handoff::KeyState;
pub(crate) use pacing::has_slept;
use pacing::{Pacing, SHORT_WAIT};

use crate::{
    membership::{
        commit::{NewerCommit, NewerFormatHint},
        follow::ANOTHER_ADMIN_DEVICE,
    },
    ops::now_ms,
    transport::{
        direct::DirectMessage,
        gossip::{Incoming, Wire},
        heads::is_refused,
    },
    views::Change,
    views::{PresenceState, member_id},
    workspace::{NextBeat, Via, Workspace, passes::Taking},
};

/// Well under the presence timeout, so one lost heartbeat doesn't count.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(25);
/// How often commit slots, fork proofs and peers are looked at between sweeps.
const SLOW_DUTIES_EVERY_MS: i64 = 10 * 60 * 1000;
/// When the slow duties last ran, by this device's clock, kept so a device
/// that only ever runs short checks still gets to them.
const SLOW_DUTIES_META: &str = "slow_duties_ms";
const KEY_REFUSED: &str = "The storage key on this device no longer works. It gets the new one from another member once one is online.";
const KEY_REFUSED_BY_ADMIN: &str =
    "The workspace admin's device no longer accepts this device. Most likely it was removed.";
const KEY_TOO_FAR_BEHIND: &str = "This device has been away too long to get the new storage key from another member. Ask the admin for a new invite.";
/// Batches bursts of writes (like typing) into one bucket upload.
const PUSH_DEBOUNCE: Duration = Duration::from_millis(600);

pub(crate) enum NextCheck {
    Due,
    /// Something happened: check now, and start from the short wait again.
    Woken,
    /// The computer slept: sweep now.
    Slept,
    Stopped,
}

#[derive(Clone, Copy)]
enum PassKind {
    Sweep,
    Check,
    /// A check with a deadline, whose slow duties must be done by `duties_by`.
    BackgroundCheck {
        duties_by: tokio::time::Instant,
    },
}

struct PassOutcome {
    has_found_new: bool,
    /// The pass ran and read the bucket, short of objects that couldn't be
    /// downloaded: one member could plant those for good, and a check that
    /// starts afresh never gives them up.
    has_caught_up: bool,
    /// The admin's commits were followed as far as the bucket has them, so
    /// this device knows who is in.
    has_followed_commits: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SyncStatus {
    pub peers: usize,
    pub last_sync_ms: Option<i64>,
    pub error: Option<String>,
    /// When the current run of failed passes began: set by the first, kept
    /// by the ones after, cleared by a pass that succeeds.
    pub failing_since_ms: Option<i64>,
    /// When the latest pass of that run failed, cleared with it. How long
    /// the run spans tells a lasting problem from a blip: a single failure
    /// spans none, however long the device has been idle since.
    pub last_failed_ms: Option<i64>,
    pub removed: bool,
    /// The bucket refuses this device's key, and the admin's device refused
    /// it as not a member: most likely it was removed while away.
    /// It stopped syncing until the workspace opens again.
    pub likely_removed: bool,
    /// The workspace is hidden here since this device was `likely_removed`,
    /// also after a restart, until a pass works again.
    pub locked: bool,
    /// What this device writes reaches only who is online: the bucket takes
    /// its uploads again once one of the admin's devices renews its write
    /// pass.
    pub waiting_for_pass: bool,
    /// A teammate's newer version sent a change this one can't read, and
    /// their later changes wait for it until this app is updated; or the
    /// admin's newer version made a commit this one can't follow.
    pub needs_update: bool,
    /// Whose apps sent those changes (member ids), so a false alarm (junk
    /// signed on purpose) points at its source.
    pub needs_update_from: Vec<String>,
    /// Someone signed a change as this device that it never made
    /// ([`SIGNED_AS_THIS_DEVICE`] says what that means). It stays for good,
    /// beside whatever else the status says: syncing goes on.
    pub signed_as_this_device: bool,
}

impl SyncStatus {
    pub(crate) fn has_stopped(&self) -> bool {
        self.removed || self.likely_removed
    }
}

impl Workspace {
    pub(crate) fn spawn_background(&self, mut incoming: mpsc::Receiver<Incoming>) {
        let receiver = self.clone();
        let mut stopped = self.inner.stopped.subscribe();
        tokio::spawn(async move {
            loop {
                let wire = tokio::select! {
                    wire = incoming.recv() => wire,
                    _ = stopped.changed() => None,
                };
                let Some(wire) = wire else { break };
                match wire {
                    Incoming::NeighborUp => {
                        receiver.inner.wake.notify_one();
                        receiver.inner.heartbeat_now.notify_one();
                    }
                    Incoming::Lagged => receiver.inner.wake.notify_one(),
                    Incoming::Message(Wire::Envelope(envelope)) => {
                        if let Err(error) = receiver.receive(envelope) {
                            warn!("couldn't take a live op: {error:#}");
                        }
                    }
                    Incoming::Message(Wire::Nudge(_)) => receiver.inner.wake.notify_one(),
                    Incoming::Message(Wire::Hint(hint)) => match receiver.receive_hint(&hint) {
                        Ok(true) => receiver.inner.wake.notify_one(),
                        Ok(false) => {}
                        Err(error) => warn!("ignoring a hint: {error:#}"),
                    },
                    Incoming::Message(Wire::Huddle(beacon)) => {
                        if let Err(error) = receiver.receive_beacon(&beacon, Via::Gossip) {
                            warn!("ignoring a huddle beacon: {error:#}");
                        }
                    }
                    Incoming::Direct {
                        from,
                        message: DirectMessage::Huddle(beacon),
                    } => {
                        if let Err(error) = receiver.receive_beacon(&beacon, Via::Direct(from)) {
                            warn!("ignoring a direct huddle beacon: {error:#}");
                        }
                    }
                    Incoming::Direct {
                        from,
                        message: DirectMessage::Declined(decline),
                    } => {
                        if let Err(error) = receiver.receive_decline(&decline, from) {
                            warn!("ignoring a call decline: {error:#}");
                        }
                    }
                    Incoming::KeyRequest(asked) => receiver.answer_key_request(asked),
                    Incoming::Message(Wire::Presence(heartbeat)) => {
                        match receiver.receive_heartbeat(&heartbeat) {
                            Ok(true) => receiver.emit(Change::Members),
                            Ok(false) => {}
                            Err(error) => warn!("ignoring a heartbeat: {error:#}"),
                        }
                    }
                }
            }
        });

        let expirer = self.clone();
        let mut stopped = self.inner.stopped.subscribe();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(HUDDLE_EXPIRY_CHECK);
            loop {
                tokio::select! {
                    _ = tick.tick() => {}
                    _ = stopped.changed() => break,
                }
                if let Err(error) = expirer.expire_huddle_participants() {
                    warn!("couldn't expire huddle participants: {error:#}");
                }
            }
        });

        let beater = self.clone();
        let mut stopped = self.inner.stopped.subscribe();
        tokio::spawn(async move {
            let mut reachable = Vec::new();
            // Closed while going online, it never says it's around.
            while !*stopped.borrow() {
                let wait = match beater.send_heartbeat().await {
                    Ok(held_back) => held_back.unwrap_or(HEARTBEAT_INTERVAL),
                    Err(error) => {
                        warn!("could not send a heartbeat: {error:#}");
                        HEARTBEAT_INTERVAL
                    }
                };
                tokio::select! {
                    _ = beater.inner.heartbeat_now.notified() => {}
                    _ = tokio::time::sleep(wait) => {}
                    _ = stopped.changed() => break,
                }
                if beater.status().has_stopped() {
                    break;
                }
                // Someone whose heartbeats stopped is now unreachable, or
                // our own presence changed.
                match beater.reachable_members() {
                    Ok(now_reachable) if now_reachable != reachable => {
                        reachable = now_reachable;
                        beater.emit(Change::Members);
                    }
                    Ok(_) => {}
                    Err(error) => warn!("could not check who is reachable: {error:#}"),
                }
            }
            #[cfg(test)]
            beater.note_loop_ended("heartbeat");
        });

        // What we write goes up on its own, not behind a long pull.
        let pusher = self.clone();
        let mut push_stopped = self.inner.stopped.subscribe();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = pusher.inner.push_now.notified() => {}
                    _ = push_stopped.changed() => break,
                }
                tokio::select! {
                    _ = tokio::time::sleep(PUSH_DEBOUNCE) => {}
                    _ = push_stopped.changed() => break,
                }
                if let Err(error) = pusher.push().await {
                    warn!("couldn't upload our changes yet; the next check tries again: {error:#}")
                }
            }
        });

        let syncer = self.clone();
        let mut stopped = self.inner.stopped.subscribe();
        let taking_wakes = TakingWakes::new(self);
        tokio::spawn(async move {
            let _taking_wakes = taking_wakes;
            let mut last_announced: Option<tokio::time::Instant> = None;
            let mut pacing = Pacing::default();
            // A sweep at start: things may have moved while we were away.
            let mut is_sweep_due = true;
            // Closed while going online, it never announces itself.
            while !*stopped.borrow() {
                // Staying announced keeps others dialing us while we're online.
                if last_announced.is_none_or(|announced| {
                    announced.elapsed() >= Duration::from_millis(peers::ANNOUNCE_EVERY_MS.unsigned_abs())
                }) {
                    syncer.announce_self().await;
                    last_announced = Some(tokio::time::Instant::now());
                }
                let is_hour_up = syncer.is_sweep_due().unwrap_or_else(|error| {
                    warn!("couldn't tell when we last swept: {error:#}");
                    true
                });
                let kind = match is_sweep_due || is_hour_up {
                    true => PassKind::Sweep,
                    false => PassKind::Check,
                };
                let has_found_new = syncer.pass(kind).await;
                if syncer.status().has_stopped() {
                    break;
                }
                let wait = syncer.cadence().stretch(pacing.after_check(has_found_new));
                is_sweep_due = false;
                match syncer.wait_for_next_check(wait, &mut stopped).await {
                    NextCheck::Due => {}
                    NextCheck::Woken => pacing.wake(),
                    NextCheck::Slept => {
                        pacing.wake();
                        is_sweep_due = true;
                        syncer.start_new_failure_run();
                    }
                    NextCheck::Stopped => break,
                }
            }
            #[cfg(test)]
            syncer.note_loop_ended("sync");
        });
    }

    #[cfg(test)]
    fn note_loop_ended(&self, name: &'static str) {
        self.inner
            .ended_loops
            .lock()
            .expect("ended loops lock")
            .push(name);
    }

    #[cfg(test)]
    pub(crate) fn has_loop_ended(&self, name: &str) -> bool {
        self.inner
            .ended_loops
            .lock()
            .expect("ended loops lock")
            .contains(&name)
    }

    /// Waits `wait`, looking every `SHORT_WAIT` for reasons to check sooner:
    /// a wake (a nudge, a hint naming ops we lack), the computer having slept
    /// (its neighbours may be gone and the bucket moved on), or a join request
    /// (joiners aren't members, so they can't nudge us).
    pub(crate) async fn wait_for_next_check(
        &self,
        wait: Duration,
        stopped: &mut tokio::sync::watch::Receiver<bool>,
    ) -> NextCheck {
        let started = tokio::time::Instant::now();
        let started_wall = std::time::SystemTime::now();
        loop {
            let remaining = wait.saturating_sub(started.elapsed());
            tokio::select! {
                _ = self.inner.wake.notified() => {
                    tokio::time::sleep(PUSH_DEBOUNCE).await;
                    // After a resume, a neighbour coming back often wakes us
                    // first; it still counts as having slept.
                    if self.has_slept_since(started, started_wall) {
                        return NextCheck::Slept;
                    }
                    return NextCheck::Woken;
                }
                _ = tokio::time::sleep(remaining.min(SHORT_WAIT)) => {}
                _ = stopped.changed() => return NextCheck::Stopped,
            }
            if started.elapsed() >= wait {
                return NextCheck::Due;
            }
            if self.has_slept_since(started, started_wall) {
                return NextCheck::Slept;
            }
            if self.found_join_request().await {
                return NextCheck::Woken;
            }
        }
    }

    fn has_slept_since(&self, started: tokio::time::Instant, started_wall: std::time::SystemTime) -> bool {
        #[cfg(test)]
        if self
            .inner
            .pretend_slept
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return true;
        }
        let wall_elapsed = started_wall.elapsed().unwrap_or_default();
        has_slept(wall_elapsed, started.elapsed())
    }

    /// Reads only the open invites' request slots, so a joiner isn't kept
    /// waiting for the admin's next check.
    async fn found_join_request(&self) -> bool {
        if !self.is_admin() {
            return false;
        }
        let _guard = self.inner.sync_lock.lock().await;
        self.collect_join_requests().await.unwrap_or_else(|error| {
            warn!("couldn't look for join requests: {error:#}");
            false
        })
    }

    pub fn status(&self) -> SyncStatus {
        let mut status = self.status_lock().clone();
        status.peers = self.net().map_or(0, |net| net.neighbors());
        status
    }

    pub(crate) fn status_lock(&self) -> std::sync::MutexGuard<'_, SyncStatus> {
        self.inner
            .status
            .lock()
            .expect("sync status lock poisoned by an earlier panic")
    }

    /// Whether commits, fork proofs and peers are due (every 10 minutes).
    /// A clock that went back, or a time that can't be read, counts as due.
    fn are_slow_duties_due(&self) -> bool {
        let last = self.state().store.meta(SLOW_DUTIES_META);
        let last = match last {
            Ok(Some(bytes)) => bytes.try_into().ok().map(i64::from_be_bytes),
            Ok(None) => None,
            Err(error) => {
                warn!("couldn't read when the slow duties last ran: {error:#}");
                None
            }
        };
        match (last, now_ms()) {
            (Some(last), Ok(now)) => !(last..last.saturating_add(SLOW_DUTIES_EVERY_MS)).contains(&now),
            _ => true,
        }
    }

    fn note_slow_duties_started(&self) {
        let noted =
            now_ms().and_then(|now| self.state().store.set_meta(SLOW_DUTIES_META, &now.to_be_bytes()));
        if let Err(error) = noted {
            warn!("couldn't note that the slow duties started: {error:#}");
        }
    }

    /// Commit repair only once the admin's recovery snapshot is up (a
    /// commit must never be in the bucket before the snapshot that covers
    /// it), and fork proofs before reading, so ops proved forked never
    /// apply. Returns what failed.
    async fn slow_duties(&self, has_snapshot: bool) -> Vec<anyhow::Error> {
        let mut failures = Vec::new();
        // First, as everything this device writes needs it.
        if let Err(error) = self.take_storage_grant(Taking::NewerOnly).await {
            failures.push(error);
        }
        if self.is_admin()
            && let Err(error) = self.recheck_old_key_if_unknown().await
        {
            failures.push(error);
        }
        if has_snapshot && let Err(error) = self.republish_commits().await {
            failures.push(error);
        }
        if let Err(error) = self.share_forks().await {
            failures.push(error);
        }
        if let Err(error) = self.file_relayed_ops().await {
            failures.push(error);
        }
        failures
    }

    #[cfg(test)]
    pub(crate) fn make_slow_duties_due(&self) {
        self.state()
            .store
            .delete_meta(SLOW_DUTIES_META)
            .expect("test stores accept writes");
    }

    /// Runs this workspace live or in the background. Going live checks at once.
    pub fn set_cadence(&self, cadence: Cadence) {
        let previous = std::mem::replace(&mut *self.cadence_lock(), cadence);
        if previous != cadence && cadence == Cadence::Live {
            self.inner.wake.notify_one();
        }
    }

    pub fn cadence(&self) -> Cadence {
        *self.cadence_lock()
    }

    fn cadence_lock(&self) -> std::sync::MutexGuard<'_, Cadence> {
        self.inner
            .cadence
            .lock()
            .expect("cadence lock poisoned by an earlier panic")
    }

    /// Also closes the network, so a removed device is offline at once, as
    /// it is when it opens again.
    pub(crate) fn mark_removed(&self) {
        self.status_lock().removed = true;
        self.close_net();
    }

    /// Stops syncing as a removal does, but only until the workspace opens
    /// again: the device couldn't read its removal, so this is a guess.
    pub(crate) fn mark_likely_removed(&self) {
        {
            let mut status = self.status_lock();
            status.likely_removed = true;
            status.error = Some(KEY_REFUSED_BY_ADMIN.to_owned());
        }
        if let Err(error) = self.lock_as_likely_removed() {
            warn!("the workspace won't stay hidden after a restart: {error:#}");
        }
        self.stop_ring();
        if let Err(error) = self.leave_huddle() {
            warn!("left the huddle of a hidden workspace without telling the others: {error:#}");
        }
        self.close_net();
    }

    pub(crate) fn close_net(&self) {
        if let Some(net) = self.take_net() {
            self.inner.runtime.spawn(async move { net.shutdown().await });
        }
    }

    /// One full pass (a sweep): every author's segments past what we have
    /// checked against the bucket. Each step runs even if an earlier one
    /// failed, so one bad object can't stop the others; the first error is
    /// shown in the UI.
    pub async fn sync(&self) {
        self.pass(PassKind::Sweep).await;
    }

    /// A light pass: reads only the logs whose head moved in a way gossip
    /// didn't already explain. Returns whether it brought ops gossip missed.
    #[cfg(test)]
    pub(crate) async fn check(&self) -> bool {
        self.pass(PassKind::Check).await
    }

    /// A sync pass, then, on the admin's device, acting on device changes:
    /// that makes commits, each taking the sync lock the pass holds.
    async fn pass(&self, kind: PassKind) -> bool {
        let is_sweep = matches!(kind, PassKind::Sweep);
        let outcome = self.locked_pass(kind).await;
        if self.is_admin()
            && !self.status().has_stopped()
            && let Err(error) = self.act_on_device_changes().await
        {
            warn!("couldn't act on device changes yet: {error:#}");
        }
        if outcome.has_followed_commits && !self.status().has_stopped() {
            if is_sweep {
                self.look_at_passes_again().await;
            }
            self.tend_write_passes().await;
        }
        if !self.is_reading_only()
            && !self.status().has_stopped()
            && let Err(error) = self.tend_pending_links().await
        {
            warn!("couldn't tend this device's links and link codes yet: {error:#}");
        }
        outcome.has_found_new
    }

    async fn locked_pass(&self, kind: PassKind) -> PassOutcome {
        let _guard = self.inner.sync_lock.lock().await;
        let started_ms = now_ms();
        let outcome = self.pass_under_lock(kind).await;
        if outcome.has_caught_up
            && let Ok(started_ms) = started_ms
        {
            *self.caught_up_pass_started_ms_lock() = Some(started_ms);
        }
        outcome
    }

    /// When the latest pass that caught up started, by this device's clock.
    pub(crate) fn caught_up_pass_started_ms(&self) -> Option<i64> {
        *self.caught_up_pass_started_ms_lock()
    }

    fn caught_up_pass_started_ms_lock(&self) -> std::sync::MutexGuard<'_, Option<i64>> {
        self.inner
            .caught_up_pass_started_ms
            .lock()
            .expect("the caught-up pass lock poisoned by an earlier panic")
    }

    async fn pass_under_lock(&self, kind: PassKind) -> PassOutcome {
        // A pass that waited for the lock while the workspace was closing
        // has nothing left to do.
        if *self.inner.stopped.borrow() {
            return PassOutcome {
                has_found_new: false,
                has_caught_up: false,
                has_followed_commits: false,
            };
        }
        // Nothing to learn until the workspace opens again, and the status
        // keeps saying why.
        if self.status().likely_removed {
            return PassOutcome {
                has_found_new: false,
                has_caught_up: false,
                has_followed_commits: false,
            };
        }
        if self.is_reading_only() {
            return self.reading_pass().await;
        }
        let mut errors = Vec::new();
        let mut has_found_new = false;
        let mut has_caught_up = false;
        let mut is_admin_newer = false;
        let followed = self.follow_admin_commits().await;
        let has_followed_commits = followed.is_ok();
        if let Err(error) = followed {
            is_admin_newer = error.downcast_ref::<NewerCommit>().is_some()
                || error.downcast_ref::<NewerFormatHint>().is_some();
            errors.push(error);
        }
        if let Err(error) = self.finish_view_work() {
            errors.push(error);
        }
        if let Err(error) = self.finish_catching_up().await {
            errors.push(error);
        }
        match self.apply_pending() {
            Ok(pending) => {
                let mut status = self.status_lock();
                status.needs_update = !pending.waiting_for_update.is_empty() || is_admin_newer;
                status.needs_update_from = pending.waiting_for_update.iter().map(member_id).collect();
                if is_admin_newer {
                    status.needs_update_from.push(member_id(&self.inner.config.admin));
                }
                drop(status);
                errors.extend(pending.local_failure);
            }
            Err(error) => errors.push(error),
        }
        if !self.status().has_stopped() {
            let is_slow_due = match kind {
                PassKind::Sweep => true,
                PassKind::Check | PassKind::BackgroundCheck { .. } => self.are_slow_duties_due(),
            };
            // Noted as they start, so a check cut off while they run still
            // reaches the pull next time.
            if is_slow_due {
                self.note_slow_duties_started();
            }
            let mut has_snapshot = true;
            if self.is_admin() {
                if let Err(error) = self.refresh_recovery_snapshot().await {
                    errors.push(error);
                    has_snapshot = false;
                }
                if let Err(error) = self.answer_join_requests().await {
                    errors.push(error);
                }
            }
            if is_slow_due {
                let duties = self.slow_duties(has_snapshot);
                match kind {
                    PassKind::BackgroundCheck { duties_by } => {
                        match tokio::time::timeout_at(duties_by, duties).await {
                            Ok(failures) => errors.extend(failures),
                            Err(_) => errors.push(anyhow::anyhow!("the slow duties ran out of time")),
                        }
                    }
                    PassKind::Sweep | PassKind::Check => errors.extend(duties.await),
                }
            } else if has_snapshot && let Err(error) = self.publish_late_commits().await {
                errors.push(error);
            }
            // Found only by the slow duties, so kept up in between.
            if self
                .inner
                .has_commit_from_another_admin_device
                .load(Ordering::SeqCst)
            {
                errors.push(anyhow::anyhow!(ANOTHER_ADMIN_DEVICE));
            }
            match self.state().store.is_signed_as_this_device() {
                Ok(is_signed_as) => self.status_lock().signed_as_this_device = is_signed_as,
                Err(error) => errors.push(error),
            }
            let pulled = match kind {
                PassKind::Sweep => self.pull().await,
                PassKind::Check | PassKind::BackgroundCheck { .. } => self.check_heads().await,
            }
            .map(|found| has_found_new = found);
            has_caught_up = pulled.as_ref().map_or_else(replicate::is_unfetched, |_| true);
            // What the pull owed the views, done now so private writes wait
            // for this pass only.
            if let Err(error) = self.finish_view_work() {
                errors.push(error);
            }
            // Not while private state may still hold a removed member's late
            // ops.
            let is_rebuild_pending = self.state().store.has_view_rebuild_pending();
            let (tended, handed) = match is_rebuild_pending {
                Ok(true) => (Ok(()), Ok(())),
                Ok(false) => (self.tend_private_channels(), self.tend_person_secrets()),
                Err(error) => (Err(error), Ok(())),
            };
            for result in [
                pulled,
                tended,
                handed,
                self.push().await,
                self.relay_live_only_ops().await,
                // After the push, so a delete is out before its file goes.
                self.remove_unused_blobs().await,
                self.refresh_gossip_members(),
                match is_slow_due {
                    true => self.join_peers().await,
                    false => Ok(()),
                },
            ] {
                if let Err(error) = result {
                    errors.push(error);
                }
            }
            // Not a sync error: syncing works either way, and the app shows
            // the result on its own.
            if let Err(error) = self.check_storage_protection_when_due().await {
                warn!("couldn't check whether the bucket keeps deleted data: {error:#}");
            }
        }
        // A refused key is checked for only after a pass that failed.
        if !errors.is_empty()
            && let Some(net) = self.net()
        {
            match self.recover_storage_key(net.as_ref()).await {
                Ok(KeyState::Working) => {}
                Ok(KeyState::Recovered) => self.inner.wake.notify_one(),
                Ok(KeyState::Refused) => errors.insert(0, anyhow::anyhow!(KEY_REFUSED)),
                Ok(KeyState::TooFarBehind) => errors.insert(0, anyhow::anyhow!(KEY_TOO_FAR_BEHIND)),
                Ok(KeyState::LikelyRemoved) => errors.insert(0, anyhow::anyhow!(KEY_REFUSED_BY_ADMIN)),
                Err(error) => errors.push(error),
            }
        }
        self.check_write_pass(&mut errors).await;
        // The admin's commits say this device is in, whatever else failed.
        let is_known_to_be_in = has_followed_commits && has_caught_up && !self.status().has_stopped();
        if is_known_to_be_in && let Err(error) = self.unlock() {
            errors.push(error);
        }
        if errors.is_empty() {
            match now_ms() {
                Ok(now) => {
                    let mut status = self.status_lock();
                    status.last_sync_ms = Some(now);
                    status.error = None;
                    status.failing_since_ms = None;
                    status.last_failed_ms = None;
                }
                Err(error) => errors.push(error),
            }
        }
        if !errors.is_empty() {
            self.report_failure(&errors);
        }
        self.emit(Change::Sync);
        PassOutcome {
            has_found_new,
            has_caught_up,
            has_followed_commits,
        }
    }

    /// Whether what failed is that the bucket refuses this device's writes
    /// but not its reads. Then another pass may be waiting; if not, that
    /// is no error: the refusals leave `errors`, and the status says what
    /// this device waits for.
    async fn check_write_pass(&self, errors: &mut Vec<anyhow::Error>) {
        let needs_a_pass = errors.iter().any(is_refused) && self.can_use_a_pass();
        let is_waiting = needs_a_pass
            && match self.take_storage_grant(Taking::AnyOther).await {
                Ok(true) => {
                    self.inner.wake.notify_one();
                    false
                }
                Ok(false) => true,
                Err(error) => {
                    errors.push(error);
                    false
                }
            };
        if is_waiting {
            for refused in errors.extract_if(.., |error| is_refused(error)) {
                warn!("the bucket refused a write that waits for a new pass: {refused:#}");
            }
        }
        self.status_lock().waiting_for_pass = is_waiting;
    }

    /// What a device that only reads does: pulls what it can and applies
    /// what its keys open, writing nothing anywhere.
    async fn reading_pass(&self) -> PassOutcome {
        let pulled = self.pull().await;
        let applied = self.apply_pending();
        let error = match (&pulled, &applied) {
            (Err(error), _) | (Ok(_), Err(error)) => Some(error),
            (Ok(_), Ok(pending)) => pending.local_failure.as_ref(),
        };
        match error {
            Some(error) => self.report_failure(std::slice::from_ref(error)),
            None => {
                let mut status = self.status_lock();
                status.last_sync_ms = now_ms().ok();
                status.error = None;
                status.failing_since_ms = None;
                status.last_failed_ms = None;
            }
        }
        self.emit(Change::Sync);
        PassOutcome {
            has_caught_up: pulled.is_ok(),
            has_found_new: pulled.unwrap_or(false),
            has_followed_commits: false,
        }
    }

    /// Returns how soon to try again when the beat was held back.
    async fn send_heartbeat(&self) -> anyhow::Result<Option<Duration>> {
        let Some(net) = self.net() else {
            return Ok(None);
        };
        match self.next_heartbeat()? {
            NextBeat::Now(heartbeat) => net.broadcast_presence(heartbeat).await.map(|()| None),
            NextBeat::After(wait) => Ok(Some(wait)),
            NextBeat::Silent => Ok(None),
        }
    }

    fn reachable_members(&self) -> anyhow::Result<Vec<(iroh::PublicKey, PresenceState)>> {
        let now = now_ms()?;
        Ok(self
            .current_members()?
            .into_iter()
            .map(|member| (member, self.presence_of(&member, now)))
            .collect())
    }
}
