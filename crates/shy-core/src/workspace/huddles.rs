//! Huddles from the workspace's side: joining and leaving, beacons sent and
//! received, the rosters, and keeping the media layer's audience to exactly
//! the people who may hear this device. All of it is in memory; nothing about
//! a huddle reaches the op log or the bucket.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, bail, ensure};
use iroh::PublicKey;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

use super::{Workspace, huddle_ring::Ring};
use crate::{
    huddle::{
        beacon::{Beacon, BeaconBody, BeaconState, MEDIA_WIRE, Reach, SessionId, media_path_name},
        book::{EXPIRY_MS, HuddleBook, Participant, REFRESH_MS},
        media::{AudioDevice, Cue, DeviceChoice, Link, MediaCall, MediaEvent, MicState, OutputState},
        ring::{Call, CallerAlerts, CueLimit, IncomingHuddle},
        rules::{MAX_PARTICIPANTS, Visibility, hearing_set, huddle_members},
    },
    ops::now_ms,
    private::ids::{PrivateKind, private_kind},
    sync::has_slept,
    transport::direct::DirectMessage,
    views::{
        Change, Devices, Huddle, HuddleParticipant, HuddlePeer, HuddlePhase, MyHuddle, NotifyLevel, member_id,
    },
};

/// How often the session checks membership and whether the device slept.
const TICK: Duration = Duration::from_secs(5);
/// How soon after waking a device that slept leaves its huddle.
const SLEEP_CHECK: Duration = Duration::from_secs(1);
/// Where this device keeps its chosen microphone and speaker.
const DEVICES_META: &str = "huddle_devices";
/// Whether this device plays join and leave sounds.
const SOUNDS_META: &str = "huddle_sounds";
/// System device ids are short; anything longer isn't one.
const MAX_DEVICE_ID_CHARS: usize = 512;
/// A `Left` is sent this many times, since gossip may lose one.
const LEFT_REPEATS: usize = 2;

/// Where a beacon came from: gossip, or straight from a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Gossip,
    Direct(PublicKey),
}

/// Every huddle this device knows of, and its own.
pub(crate) struct HuddleState {
    book: HuddleBook,
    mine: Option<MySession>,
    /// The origin of the monotonic clock rosters expire by.
    started: Instant,
    /// Beacon and decline sends still on their way, so closing can wait for them.
    pub(super) sending: Vec<tokio::task::JoinHandle<()>>,
    /// Every beacon this device sent, for tests to carry between members.
    #[cfg(test)]
    sent: Vec<Beacon>,
    /// Every decline this device sent, with the device it went to.
    #[cfg(test)]
    pub(super) sent_declines: Vec<(PublicKey, crate::huddle::decline::Decline)>,
    pub(super) ringing: Option<Ring>,
    cue_limit: CueLimit,
    caller_alerts: CallerAlerts,
}

impl Default for HuddleState {
    fn default() -> Self {
        Self {
            book: HuddleBook::default(),
            mine: None,
            started: Instant::now(),
            sending: Vec::new(),
            #[cfg(test)]
            sent: Vec::new(),
            #[cfg(test)]
            sent_declines: Vec::new(),
            ringing: None,
            cue_limit: CueLimit::default(),
            caller_alerts: CallerAlerts::default(),
        }
    }
}

impl HuddleState {
    pub(super) fn now(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// This member takes the call in `channel`: the people calling may
    /// alert again. `persons` names each device's person.
    fn answer(&mut self, channel: &str, persons: &BTreeMap<PublicKey, PublicKey>) {
        for participant in self.roster(channel) {
            let caller = persons.get(&participant.member).unwrap_or(&participant.member);
            self.caller_alerts.answered(caller);
        }
    }

    pub(super) fn roster(&self, channel: &str) -> Vec<Participant> {
        self.book.roster(channel, self.now())
    }

    pub(super) fn is_in_a_huddle(&self) -> bool {
        self.mine.is_some()
    }
}

/// What recomputing the audience found.
enum Audience {
    Updated,
    /// This device may no longer be in its session's huddle.
    Lost(SessionId),
}

struct MySession {
    channel: String,
    session: SessionId,
    seq: u64,
    visibility: Visibility,
    muted: bool,
    phase: HuddlePhase,
    mic: MicState,
    output: OutputState,
    links: BTreeMap<PublicKey, Link>,
    speaking: BTreeSet<PublicKey>,
    peers: watch::Sender<BTreeMap<PublicKey, String>>,
    task: tokio::task::AbortHandle,
    /// The person each allowed device belongs to, for naming peers without
    /// the store; refreshed with the audience, so a device linked during the
    /// call is named by its person within a few seconds.
    persons: BTreeMap<PublicKey, PublicKey>,
}

impl MySession {
    fn person_of(&self, device: &PublicKey) -> PublicKey {
        self.persons.get(device).copied().unwrap_or(*device)
    }

    fn is_person_speaking(&self, person: &PublicKey) -> bool {
        self.speaking.iter().any(|peer| self.person_of(peer) == *person)
    }

    fn speaking_persons(&self) -> BTreeSet<PublicKey> {
        self.speaking.iter().map(|peer| self.person_of(peer)).collect()
    }

    /// The people other than `me` that `peers` stand for.
    fn persons_among(&self, peers: &BTreeMap<PublicKey, String>, me: &PublicKey) -> BTreeSet<PublicKey> {
        peers
            .keys()
            .map(|peer| self.person_of(peer))
            .filter(|person| person != me)
            .collect()
    }
}

/// How well a link carries audio, to show the best of a person's devices.
fn link_rank(link: Link) -> u8 {
    match link {
        Link::Direct => 3,
        Link::Relayed => 2,
        Link::Reconnecting => 1,
        Link::Connecting => 0,
    }
}

/// Whether this device slept since the last tick, so a session it was in
/// must end rather than carry on with the microphone open. The monotonic
/// clock stops during sleep on most systems, so the wall clock running
/// ahead says so; a monotonic gap past expiry means the same (everyone else
/// already saw this device leave).
fn is_back_from_sleep(wall_elapsed: Duration, monotonic_elapsed: Duration) -> bool {
    has_slept(wall_elapsed, monotonic_elapsed) || monotonic_elapsed >= Duration::from_millis(EXPIRY_MS)
}

impl Workspace {
    pub(super) fn huddles(&self) -> std::sync::MutexGuard<'_, HuddleState> {
        self.inner
            .huddles
            .lock()
            .expect("huddle state lock poisoned by an earlier panic")
    }

    /// Who is in `channel`'s huddle, if this member may see the channel:
    /// each person once, however many of their devices are in it.
    pub fn huddle(&self, channel: &str) -> Result<Huddle> {
        let members = self.current_members()?;
        let (allowed, persons) = {
            let state = self.state();
            let allowed = huddle_members(&state.store, channel, &members)?
                .context("no such channel here")?
                .0;
            let persons = persons_of(&state.store, &allowed)?;
            (allowed, persons)
        };
        ensure!(
            allowed.contains(&self.me()),
            "you aren't a member of this channel"
        );
        let huddles = self.huddles();
        let now = huddles.now();
        let me = self.my_person();
        let am_in = huddles.mine.as_ref().is_some_and(|mine| mine.channel == channel);
        let mut participants: Vec<HuddleParticipant> = Vec::new();
        // The limit is on devices, since each one carries its own audio.
        let mut devices_in = usize::from(am_in);
        if am_in {
            participants.push(HuddleParticipant {
                member: member_id(&me),
                camera: false,
                screen: false,
                is_me: true,
                needs_update: false,
            });
        }
        for participant in huddles.book.roster(channel, now) {
            if !allowed.contains(&participant.member) || participant.member == self.me() {
                continue;
            }
            devices_in += 1;
            let person = persons
                .get(&participant.member)
                .copied()
                .unwrap_or(participant.member);
            let id = member_id(&person);
            match participants.iter_mut().find(|listed| listed.member == id) {
                // This device stands for me; my other devices add nothing.
                Some(listed) if listed.is_me => {}
                Some(listed) => {
                    listed.camera |= participant.camera;
                    listed.screen |= participant.screen;
                    listed.needs_update |= participant.media_wire != MEDIA_WIRE;
                }
                None => participants.push(HuddleParticipant {
                    member: id,
                    camera: participant.camera,
                    screen: participant.screen,
                    is_me: false,
                    needs_update: participant.media_wire != MEDIA_WIRE,
                }),
            }
        }
        Ok(Huddle {
            channel: channel.to_owned(),
            is_full: devices_in >= MAX_PARTICIPANTS,
            participants,
        })
    }

    /// This device's own huddle, if it is in one. Peers are named by person,
    /// once each, with the best link and speaking if any of their devices
    /// is; my own other devices aren't peers.
    pub fn my_huddle(&self) -> Option<MyHuddle> {
        let huddles = self.huddles();
        let mine = huddles.mine.as_ref()?;
        let me = self.my_person();
        let mut by_person: BTreeMap<PublicKey, HuddlePeer> = BTreeMap::new();
        for peer in mine.peers.borrow().keys() {
            let person = mine.person_of(peer);
            if person == me {
                continue;
            }
            let link = mine.links.get(peer).copied().unwrap_or(Link::Connecting);
            let speaking = mine.speaking.contains(peer);
            by_person
                .entry(person)
                .and_modify(|listed| {
                    listed.speaking |= speaking;
                    if link_rank(link) > link_rank(listed.link) {
                        listed.link = link;
                    }
                })
                .or_insert(HuddlePeer {
                    member: member_id(&person),
                    link,
                    speaking,
                });
        }
        Some(MyHuddle {
            channel: mine.channel.clone(),
            phase: mine.phase,
            muted: mine.muted,
            mic: mine.mic,
            output: mine.output,
            peers: by_person.into_values().collect(),
        })
    }

    /// Joins and leaves happen one at a time, so the audio and the state
    /// never disagree. Neither waits on the network while holding this.
    fn transition(&self) -> std::sync::MutexGuard<'_, ()> {
        self.inner
            .huddle_transition
            .lock()
            .expect("huddle transition lock poisoned by an earlier panic")
    }

    /// Joins `channel`'s huddle, leaving any other first.
    pub fn join_huddle(&self, channel: &str, muted: bool) -> Result<()> {
        ensure!(
            !self.is_reading_only(),
            "This device can join calls once your workspace adds it."
        );
        let media = self
            .inner
            .huddle_media
            .clone()
            .context("this build of shyspace can't join huddles: it has no audio")?;
        let _transition = self.transition();
        self.stop_ring();
        if let Some(ended) = self.end_current() {
            self.announce_left(ended)?;
        }
        let members = self.current_members()?;
        let (allowed, visibility, persons) = {
            let state = self.state();
            let (allowed, visibility) =
                huddle_members(&state.store, channel, &members)?.context("no such channel here")?;
            let persons = persons_of(&state.store, &allowed)?;
            (allowed, visibility, persons)
        };
        ensure!(
            allowed.contains(&self.me()),
            "you aren't a member of this channel"
        );
        self.huddles().answer(channel, &persons);
        ensure!(!self.huddle(channel)?.is_full, "this huddle is full");

        // As saved, unchecked: listing devices can take seconds, and a
        // device that's gone is the media layer's to report and replace.
        let chosen_devices = self.saved_devices()?;
        let session: SessionId = rand::random();
        let beacon = self.sign_beacon(channel, session, 0, joined())?;
        let (events, event_receiver) = mpsc::channel(64);
        let (peers, peer_receiver) = watch::channel(BTreeMap::new());
        let task = self
            .inner
            .runtime
            .spawn(self.clone().run_session(session, event_receiver))
            .abort_handle();
        self.huddles().mine = Some(MySession {
            channel: channel.to_owned(),
            session,
            seq: 0,
            visibility,
            muted,
            phase: HuddlePhase::Joining,
            mic: if muted { MicState::Off } else { MicState::Opening },
            output: OutputState::Playing,
            links: BTreeMap::new(),
            speaking: BTreeSet::new(),
            peers,
            task,
            persons,
        });
        let started = match self.refresh_audience() {
            Ok(Audience::Updated) => media
                .start(MediaCall {
                    my_path: media_path_name(&self.me(), &session),
                    peers: peer_receiver,
                    events,
                    muted,
                    devices: chosen_devices,
                })
                .context("couldn't start the huddle's audio"),
            Ok(Audience::Lost(_)) => Err(anyhow::anyhow!("you aren't a member of this channel")),
            Err(error) => Err(error),
        };
        if let Err(error) = started {
            if let Some(mine) = self.take_my_huddle() {
                mine.task.abort();
            }
            return Err(error);
        }
        if let Some(mine) = self.huddles().mine.as_mut() {
            mine.phase = HuddlePhase::In;
        }
        self.send_beacon(beacon, visibility, &allowed);
        self.play_cue(Cue::Joined);
        self.emit(Change::MyHuddle);
        self.emit(Change::Huddle {
            channel: channel.to_owned(),
        });
        Ok(())
    }

    /// Leaves this device's huddle, if any: the audio stops at once, and the
    /// others are told in the background.
    pub fn leave_huddle(&self) -> Result<()> {
        let _transition = self.transition();
        self.leave_current()
    }

    /// Leaves `session` if it's still this device's; a newer one stays.
    fn leave_session(&self, session: SessionId) -> Result<()> {
        let _transition = self.transition();
        if self
            .huddles()
            .mine
            .as_ref()
            .is_some_and(|mine| mine.session == session)
        {
            self.leave_current()?;
        }
        Ok(())
    }

    /// Only with the transition lock held.
    fn leave_current(&self) -> Result<()> {
        let Some(ended) = self.end_current() else {
            return Ok(());
        };
        self.play_cue(Cue::Left);
        self.announce_left(ended)
    }

    /// Ends this device's session here, if any, without telling the others.
    /// Only with the transition lock held.
    fn end_current(&self) -> Option<MySession> {
        let ended = self.take_my_huddle()?;
        ended.task.abort();
        self.emit(Change::MyHuddle);
        self.emit(Change::Huddle {
            channel: ended.channel.clone(),
        });
        Some(ended)
    }

    /// Tells the channel's members that `ended` is over.
    fn announce_left(&self, ended: MySession) -> Result<()> {
        let members = self.current_members()?;
        let recipients = {
            let state = self.state();
            huddle_members(&state.store, &ended.channel, &members)?.map(|(allowed, _)| allowed)
        };
        for repeat in 0..LEFT_REPEATS as u64 {
            let beacon = self.sign_beacon(
                &ended.channel,
                ended.session,
                ended.seq + 1 + repeat,
                BeaconState::Left,
            )?;
            self.send_beacon(
                beacon,
                ended.visibility,
                recipients.as_deref().unwrap_or_default(),
            );
        }
        Ok(())
    }

    /// Waits until the beacons already sent are on their way, so a `Left`
    /// isn't cut off by closing.
    pub(crate) async fn finish_huddle_sends(&self) {
        let sending = std::mem::take(&mut self.huddles().sending);
        for send in sending {
            if let Err(error) = send.await {
                warn!("a huddle beacon send failed: {error}");
            }
        }
    }

    /// Mutes or unmutes this device. Muting closes the microphone, so the
    /// system's indicator goes dark too.
    pub fn set_huddle_muted(&self, muted: bool) -> Result<()> {
        let media = self
            .inner
            .huddle_media
            .clone()
            .context("this build has no audio")?;
        ensure!(self.my_huddle().is_some(), "you aren't in a huddle");
        media.set_muted(muted)?;
        if let Some(mine) = self.huddles().mine.as_mut() {
            mine.muted = muted;
            mine.mic = if muted { MicState::Off } else { MicState::Opening };
        }
        self.emit(Change::MyHuddle);
        Ok(())
    }

    /// The microphones and speakers to pick from, and which this device uses.
    pub fn huddle_devices(&self) -> Result<Devices> {
        let offered = self
            .inner
            .huddle_media
            .as_ref()
            .context("this build has no audio")?
            .list_devices()?;
        let saved = self.saved_devices()?;
        let still_there = |chosen: Option<String>, devices: &[AudioDevice]| {
            chosen.filter(|id| devices.iter().any(|device| device.id == *id))
        };
        Ok(Devices {
            chosen: DeviceChoice {
                input: still_there(saved.input, &offered.inputs),
                output: still_there(saved.output, &offered.outputs),
            },
            inputs: offered.inputs,
            outputs: offered.outputs,
        })
    }

    /// Picks the microphone and speaker for calls on this device, now and
    /// after a restart.
    pub fn set_huddle_devices(&self, choice: DeviceChoice) -> Result<()> {
        let media = self
            .inner
            .huddle_media
            .as_ref()
            .context("this build has no audio")?;
        for id in [&choice.input, &choice.output].into_iter().flatten() {
            ensure!(id.len() <= MAX_DEVICE_ID_CHARS, "that isn't a device's id");
        }
        media.set_devices(choice.clone())?;
        match &self.inner.device_settings {
            Some(device_settings) => device_settings.set_huddle_devices(&choice)?,
            None => self
                .state()
                .store
                .set_meta(DEVICES_META, &serde_json::to_vec(&choice)?)?,
        }
        self.emit(Change::HuddleDevices);
        Ok(())
    }

    /// Whether huddles play join and leave sounds on this device: kept in
    /// its settings like the devices, and taken over from the workspace's
    /// own setting the first time the device has none.
    pub fn huddle_sounds(&self) -> Result<bool> {
        let Some(device_settings) = &self.inner.device_settings else {
            return Ok(self.own_huddle_sounds()?.unwrap_or(true));
        };
        if let Some(is_on) = device_settings.huddle_sounds()? {
            return Ok(is_on);
        }
        let Some(own) = self.own_huddle_sounds()? else {
            return Ok(true);
        };
        device_settings.set_huddle_sounds(own)?;
        Ok(own)
    }

    fn own_huddle_sounds(&self) -> Result<Option<bool>> {
        self.state()
            .store
            .meta(SOUNDS_META)?
            .map(|bytes| {
                serde_json::from_slice(&bytes).context("the saved huddle sounds setting can't be read")
            })
            .transpose()
    }

    pub fn set_huddle_sounds(&self, is_on: bool) -> Result<()> {
        match &self.inner.device_settings {
            Some(device_settings) => device_settings.set_huddle_sounds(is_on)?,
            None => self
                .state()
                .store
                .set_meta(SOUNDS_META, &serde_json::to_vec(&is_on)?)?,
        }
        self.emit(Change::HuddleSounds);
        Ok(())
    }

    /// Plays `cue` if this device wants huddle sounds. Never fails: a sound
    /// must not hold up or break a join or a leave.
    fn play_cue(&self, cue: Cue) {
        let Some(media) = &self.inner.huddle_media else {
            return;
        };
        match self.huddle_sounds() {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                warn!("couldn't tell whether huddle sounds are on: {error:#}");
                return;
            }
        }
        let is_allowed = {
            let mut huddles = self.huddles();
            let now = huddles.now();
            huddles.cue_limit.allows(cue, now)
        };
        if is_allowed {
            media.play_cue(cue);
        }
    }

    /// The devices are the device's, kept in its settings; a workspace opened
    /// on its own keeps them itself. A choice a workspace kept itself (as
    /// builds before device-wide choices did) becomes the device's the first
    /// time the device has none.
    fn saved_devices(&self) -> Result<DeviceChoice> {
        let Some(device_settings) = &self.inner.device_settings else {
            return self.own_saved_devices();
        };
        if let Some(choice) = device_settings.huddle_devices()? {
            return Ok(choice);
        }
        let own = self.own_saved_devices()?;
        if own != DeviceChoice::default() {
            device_settings.set_huddle_devices(&own)?;
        }
        Ok(own)
    }

    fn own_saved_devices(&self) -> Result<DeviceChoice> {
        match self.state().store.meta(DEVICES_META)? {
            Some(bytes) => serde_json::from_slice(&bytes).context("the saved huddle devices can't be read"),
            None => Ok(DeviceChoice::default()),
        }
    }

    /// Takes a beacon from gossip or straight from a device, after every check.
    pub fn receive_beacon(&self, beacon: &Beacon, via: Via) -> Result<()> {
        let body = &beacon.body;
        beacon.verify(&self.inner.config.workspace_id)?;
        if let Via::Direct(from) = via {
            ensure!(
                from == body.endpoint,
                "a beacon sent by another device than it names"
            );
        }
        if body.member == self.me() {
            return Ok(());
        }
        let members = self.current_members()?;
        let (allowed, visibility) = {
            let state = self.state();
            huddle_members(&state.store, &body.channel, &members)?
                .context("a beacon for a channel not here")?
        };
        ensure!(
            allowed.contains(&body.member),
            "a beacon from someone who may not be in this huddle"
        );
        // Each kind travels one way only, so a beacon sent straight to some
        // devices can't make them see a public huddle others don't.
        match (visibility, via) {
            (Visibility::Workspace, Via::Direct(_)) => bail!("a public huddle's beacon arrived directly"),
            (Visibility::Workspace, Via::Gossip) => {}
            (Visibility::Members, Via::Gossip) => bail!("a private huddle's beacon arrived over gossip"),
            (Visibility::Members, Via::Direct(_)) => {}
        }
        let wall_ms = now_ms()?;
        let (expired, received, is_start) = {
            let mut huddles = self.huddles();
            let now = huddles.now();
            let expired = huddles.book.forget_expired(now);
            let was_empty = huddles.book.roster(&body.channel, now).is_empty();
            let received = huddles.book.receive(beacon, wall_ms, now);
            let is_start = was_empty && !huddles.book.roster(&body.channel, now).is_empty();
            (expired, received, is_start)
        };
        self.after_roster_change(expired.channels)?;
        self.after_roster_change(received?.channels)?;
        self.note_if_answered_elsewhere(&body.channel, &body.member, &allowed)?;
        if is_start {
            self.ring_if_wanted(&body.channel, &body.member, body.session, body.seq == 0)?;
        }
        Ok(())
    }

    /// A beacon from `device`, one of this person's others, in a DM's call
    /// means the person took it: its callers may alert this device again.
    fn note_if_answered_elsewhere(
        &self,
        channel: &str,
        device: &PublicKey,
        allowed: &[PublicKey],
    ) -> Result<()> {
        if private_kind(channel) != Some(PrivateKind::Dm) {
            return Ok(());
        }
        let persons = persons_of(&self.state().store, allowed)?;
        if persons.get(device) != Some(&self.my_person()) {
            return Ok(());
        }
        self.huddles().answer(channel, &persons);
        Ok(())
    }

    /// Tells this member that `starter` began a huddle, if it's in a DM they
    /// aren't already in, and the DM may alert them; and rings, if it's new
    /// and they aren't in a huddle. A huddle one of their own devices began
    /// does neither, and the limit on alerts counts the caller's person.
    fn ring_if_wanted(
        &self,
        channel: &str,
        starter: &PublicKey,
        session: SessionId,
        is_first_beacon: bool,
    ) -> Result<()> {
        if private_kind(channel) != Some(PrivateKind::Dm) {
            return Ok(());
        }
        let my_person = self.my_person();
        let (starter_person, my_devices) = {
            let store = &self.state().store;
            (store.person_of(starter)?, store.devices_of(&my_person)?)
        };
        if starter_person == my_person {
            return Ok(());
        }
        {
            let huddles = self.huddles();
            if huddles.mine.as_ref().is_some_and(|mine| mine.channel == channel) {
                return Ok(());
            }
            if !huddles.caller_alerts.may_alert(&starter_person, huddles.now()) {
                return Ok(());
            }
        }
        let member_name = {
            let state = self.state();
            let my_status = state.store.member_status(my_person.as_bytes(), now_ms()?)?;
            let status_level = my_status.map_or(NotifyLevel::All, |status| status.alerts);
            if state.store.notify_level(channel)?.stricter(status_level) == NotifyLevel::Nothing {
                return Ok(());
            }
            let starter_id = member_id(&starter_person);
            state
                .store
                .members(&self.inner.config.admin)?
                .into_iter()
                .find(|member| member.id == starter_id)
                .map(|member| member.name)
                .unwrap_or_default()
        };
        {
            let mut huddles = self.huddles();
            let now = huddles.now();
            huddles.caller_alerts.alerted(starter_person, now);
        }
        self.emit(Change::HuddleStarted {
            channel: channel.to_owned(),
            member: member_id(&starter_person),
            member_name: member_name.clone(),
        });
        let am_in_a_huddle = self.huddles().is_in_a_huddle();
        self.ring_for(
            Call {
                channel: channel.to_owned(),
                caller: *starter,
                session,
            },
            &starter_person,
            &member_name,
            my_devices,
            IncomingHuddle {
                is_dm: true,
                is_first_beacon,
                am_in_a_huddle,
                may_alert: true,
            },
        );
        Ok(())
    }

    /// The beacons this device sent since the last call.
    #[cfg(test)]
    pub(crate) fn take_sent_beacons(&self) -> Vec<Beacon> {
        std::mem::take(&mut self.huddles().sent)
    }

    fn after_roster_change(&self, channels: Vec<String>) -> Result<()> {
        if channels.is_empty() {
            return Ok(());
        }
        let mine = self.huddles().mine.as_ref().map(|mine| mine.channel.clone());
        if mine.as_ref().is_some_and(|channel| channels.contains(channel)) {
            self.follow_membership()?;
            self.emit(Change::MyHuddle);
        }
        self.stop_ring_if_over(&channels);
        for channel in channels {
            self.emit(Change::Huddle { channel });
        }
        Ok(())
    }

    #[cfg(test)]
    fn pause_audience_refresh(&self) {
        let pause = self
            .inner
            .audience_pause
            .lock()
            .expect("audience pause lock")
            .take();
        if let Some((paused, resume)) = pause {
            let _ = paused.send(());
            let _ = resume.recv();
        }
    }

    /// Updates whom this device exchanges audio with, and leaves if it may
    /// no longer be in the huddle.
    pub(crate) fn follow_membership(&self) -> Result<()> {
        match self.refresh_audience()? {
            Audience::Updated => Ok(()),
            Audience::Lost(session) => self.leave_session(session),
        }
    }

    /// Recomputes whom this device exchanges audio with, from the roster
    /// and who may be in the huddle now. Someone removed drops out here.
    fn refresh_audience(&self) -> Result<Audience> {
        let _one_at_a_time = self
            .inner
            .audience_lock
            .lock()
            // Guards no data, so a panic elsewhere can't leave anything half done.
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some((channel, session)) = self
            .huddles()
            .mine
            .as_ref()
            .map(|mine| (mine.channel.clone(), mine.session))
        else {
            return Ok(Audience::Updated);
        };
        let members = self.current_members()?;
        let (allowed, persons) = {
            let state = self.state();
            let allowed = huddle_members(&state.store, &channel, &members)?.map(|(allowed, _)| allowed);
            let persons = match &allowed {
                Some(allowed) => persons_of(&state.store, allowed)?,
                None => BTreeMap::new(),
            };
            (allowed, persons)
        };
        #[cfg(test)]
        self.pause_audience_refresh();
        let me = self.me();
        let mut huddles = self.huddles();
        let now = huddles.now();
        let roster = huddles.book.roster(&channel, now);
        let Some(mine) = huddles.mine.as_mut().filter(|mine| mine.session == session) else {
            // A newer session took over meanwhile; it has its own audience.
            return Ok(Audience::Updated);
        };
        let Some(allowed) = allowed.filter(|allowed| allowed.contains(&me)) else {
            // Removed from the channel, or it's gone.
            return Ok(Audience::Lost(session));
        };
        let my_person = self.my_person();
        let my_devices: Vec<PublicKey> = persons
            .iter()
            .filter(|(_, person)| **person == my_person)
            .map(|(device, _)| *device)
            .chain([me])
            .collect();
        let heard = hearing_set(&roster, &my_devices, &allowed);
        let was_speaking = mine.speaking_persons();
        mine.links.retain(|peer, _| heard.contains_key(peer));
        mine.speaking.retain(|peer| heard.contains_key(peer));
        mine.persons = persons;
        // A speaking device that left while another of its person's stays
        // changes what the person is doing; nobody else would say so.
        let is_speaking = mine.speaking_persons();
        let speaking_changes: Vec<Change> = was_speaking
            .symmetric_difference(&is_speaking)
            .filter(|person| **person != my_person)
            .map(|person| Change::HuddleSpeaking {
                member: member_id(person),
                speaking: is_speaking.contains(person),
            })
            .collect();
        // The people already there when joining are covered by `Joined`.
        let cue = if mine.phase == HuddlePhase::In {
            let before = mine.persons_among(&mine.peers.borrow(), &my_person);
            arrival_cue(&before, &mine.persons_among(&heard, &my_person))
        } else {
            None
        };
        mine.peers.send_if_modified(|peers| {
            let is_changed = *peers != heard;
            *peers = heard;
            is_changed
        });
        drop(huddles);
        for change in speaking_changes {
            self.emit(change);
        }
        if let Some(cue) = cue {
            self.play_cue(cue);
        }
        Ok(Audience::Updated)
    }

    /// Ends this device's session locally: no state left, no audio.
    fn take_my_huddle(&self) -> Option<MySession> {
        let ended = self.huddles().mine.take()?;
        if let Some(media) = &self.inner.huddle_media {
            media.stop();
        }
        Some(ended)
    }

    fn sign_beacon(&self, channel: &str, session: SessionId, seq: u64, state: BeaconState) -> Result<Beacon> {
        Beacon::sign(
            &self.inner.identity,
            &self.inner.config.workspace_id,
            BeaconBody {
                member: self.me(),
                endpoint: self.me(),
                channel: channel.to_owned(),
                session,
                seq,
                sent_ms: now_ms()?,
                state,
                media_wire: MEDIA_WIRE,
            },
        )
    }

    /// Sends a beacon the way its channel's huddle requires: over gossip, or
    /// to each of the channel's members. Sending happens in the background,
    /// so nobody slow or offline holds anything up; a failure is logged, and
    /// the next refresh tries again. Beacons can arrive out of order: their
    /// counter puts them right.
    fn send_beacon(&self, beacon: Beacon, visibility: Visibility, allowed: &[PublicKey]) {
        let mut huddles = self.huddles();
        #[cfg(test)]
        huddles.sent.push(beacon.clone());
        if let Some(mine) = huddles.mine.as_mut()
            && mine.session == beacon.body.session
        {
            mine.seq = mine.seq.max(beacon.body.seq);
        }
        if self.net().is_none() {
            return;
        }
        let me = self.me();
        let recipients: Vec<PublicKey> = allowed.iter().filter(|member| **member != me).copied().collect();
        let workspace = self.clone();
        let send = self.inner.runtime.spawn(async move {
            let Some(net) = workspace.net() else { return };
            if visibility == Visibility::Workspace {
                if let Err(error) = net.broadcast_beacon(beacon).await {
                    warn!("couldn't send a huddle beacon: {error:#}");
                }
                return;
            }
            send_to_each(&workspace, DirectMessage::Huddle(beacon), recipients).await;
        });
        huddles.sending.retain(|send| !send.is_finished());
        huddles.sending.push(send);
    }

    /// Runs while this device is in a huddle: refreshes its beacon, follows
    /// membership, applies the media layer's reports, and leaves after a sleep.
    async fn run_session(self, session: SessionId, mut events: mpsc::Receiver<MediaEvent>) {
        let mut changes = self.subscribe();
        let mut tick = tokio::time::interval(TICK);
        let mut sleep_check = tokio::time::interval(SLEEP_CHECK);
        let mut last_check = Instant::now();
        let mut last_check_wall = SystemTime::now();
        let mut last_refresh = Instant::now();
        loop {
            tokio::select! {
                // Leaving after a sleep goes before anything else, a refresh included.
                biased;
                _ = sleep_check.tick() => {
                    let wall_elapsed = last_check_wall.elapsed().unwrap_or_default();
                    if is_back_from_sleep(wall_elapsed, last_check.elapsed()) {
                        info!("left the huddle: this device slept");
                        if let Err(error) = self.leave_session(session) {
                            warn!("couldn't leave a huddle after sleeping: {error:#}");
                        }
                        return;
                    }
                    last_check = Instant::now();
                    last_check_wall = SystemTime::now();
                }
                event = events.recv() => match event {
                    Some(event) => self.apply_media_event(event),
                    None => return,
                },
                change = changes.recv() => {
                    if matches!(change, Ok(Change::Members | Change::Channels) | Err(_))
                        && let Err(error) = self.follow_membership()
                    {
                        warn!("couldn't update a huddle's audience: {error:#}");
                    }
                }
                _ = tick.tick() => {
                    // Membership can change without a local event, like a
                    // removal learned from the bucket.
                    if let Err(error) = self.follow_membership() {
                        warn!("couldn't update a huddle's audience: {error:#}");
                    }
                    if last_refresh.elapsed() >= Duration::from_millis(REFRESH_MS) {
                        last_refresh = Instant::now();
                        if let Err(error) = self.refresh_beacon(session) {
                            warn!("couldn't refresh a huddle beacon: {error:#}");
                        }
                    }
                }
            }
        }
    }

    fn refresh_beacon(&self, session: SessionId) -> Result<()> {
        let Some((channel, seq, visibility)) = self
            .huddles()
            .mine
            .as_ref()
            .filter(|mine| mine.session == session)
            .map(|mine| (mine.channel.clone(), mine.seq, mine.visibility))
        else {
            return Ok(());
        };
        let members = self.current_members()?;
        let allowed = {
            let state = self.state();
            huddle_members(&state.store, &channel, &members)?.map(|(allowed, _)| allowed)
        };
        match allowed {
            Some(allowed) if allowed.contains(&self.me()) => {
                let beacon = self.sign_beacon(&channel, session, seq + 1, joined())?;
                self.send_beacon(beacon, visibility, &allowed);
                Ok(())
            }
            // Removed from the channel, or it's gone: nothing left to be in.
            _ => self.leave_session(session),
        }
    }

    /// Moves the huddle clock on, as if `by` passed with no refreshes.
    #[cfg(test)]
    pub(crate) fn age_huddles(&self, by: Duration) {
        let mut huddles = self.huddles();
        huddles.started = huddles
            .started
            .checked_sub(by)
            .expect("the test's clock goes back further than the system's");
    }

    /// Drops participants whose refreshes stopped, and says so. Runs while
    /// online, whether or not this device is in a huddle.
    pub(crate) fn expire_huddle_participants(&self) -> Result<()> {
        let expired = {
            let mut huddles = self.huddles();
            let now = huddles.now();
            huddles.book.forget_expired(now)
        };
        self.stop_ring_if_over(&[]);
        self.after_roster_change(expired.channels)
    }

    fn apply_media_event(&self, event: MediaEvent) {
        if event == MediaEvent::DevicesChanged {
            self.emit(Change::HuddleDevices);
            return;
        }
        let mut speaking_change = None;
        {
            let mut huddles = self.huddles();
            let Some(mine) = huddles.mine.as_mut() else { return };
            match event {
                MediaEvent::Link { peer, link } => {
                    if mine.peers.borrow().contains_key(&peer) {
                        mine.links.insert(peer, link);
                    }
                }
                MediaEvent::Speaking { peer, speaking } => {
                    if !mine.peers.borrow().contains_key(&peer) {
                        return;
                    }
                    let person = mine.person_of(&peer);
                    let was_speaking = mine.is_person_speaking(&person);
                    if speaking {
                        mine.speaking.insert(peer);
                    } else {
                        mine.speaking.remove(&peer);
                    }
                    let is_speaking = mine.is_person_speaking(&person);
                    // My own other devices aren't peers; a person speaks while
                    // any of their devices does.
                    if person == self.my_person() || is_speaking == was_speaking {
                        return;
                    }
                    speaking_change = Some((member_id(&person), is_speaking));
                }
                MediaEvent::MeSpeaking(speaking) => speaking_change = Some((self.my_id(), speaking)),
                MediaEvent::Mic(mic) => mine.mic = mic,
                MediaEvent::Output(output) => mine.output = output,
                MediaEvent::Incompatible { .. } | MediaEvent::DevicesChanged => {}
            }
        }
        match speaking_change {
            Some((member, speaking)) => self.emit(Change::HuddleSpeaking { member, speaking }),
            None => self.emit(Change::MyHuddle),
        }
    }
}

/// The one sound for how the people heard changed, if they did: anyone
/// leaving outweighs anyone arriving. A rejoin under a new path is neither.
/// By person: a person's second device, or another of mine, plays nothing.
fn arrival_cue(before: &BTreeSet<PublicKey>, after: &BTreeSet<PublicKey>) -> Option<Cue> {
    if before.iter().any(|person| !after.contains(person)) {
        return Some(Cue::PeerLeft);
    }
    if after.iter().any(|person| !before.contains(person)) {
        return Some(Cue::PeerJoined);
    }
    None
}

fn joined() -> BeaconState {
    BeaconState::Joined {
        camera: false,
        screen: false,
        reach: Reach::Direct,
    }
}

/// Sends `message` straight to each of `devices` at once. A device that's
/// offline misses it, and nothing here sends it again, so what's sent this
/// way must be safe to miss (beacons are refreshed, and a ring stops by
/// itself).
pub(super) async fn send_to_each(workspace: &Workspace, message: DirectMessage, devices: Vec<PublicKey>) {
    let mut sends = tokio::task::JoinSet::new();
    for device in devices {
        let (workspace, message) = (workspace.clone(), message.clone());
        sends.spawn(async move {
            let Some(net) = workspace.net() else {
                return Ok(());
            };
            net.send_direct(device, &message).await
        });
    }
    while let Some(sent) = sends.join_next().await {
        match sent {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::debug!("couldn't reach a device with a huddle message: {error:#}"),
            Err(error) => warn!("a huddle message send failed: {error}"),
        }
    }
}

/// The person each of `devices` belongs to.
fn persons_of(
    store: &crate::storage::Store,
    devices: &[PublicKey],
) -> Result<BTreeMap<PublicKey, PublicKey>> {
    devices
        .iter()
        .map(|device| Ok((*device, store.person_of(device)?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_ends_after_the_computer_slept() {
        let tick = Duration::from_secs(1);
        assert!(!is_back_from_sleep(tick, tick));
        // A lid closed for five minutes: the wall clock moved on, the monotonic one didn't.
        assert!(is_back_from_sleep(Duration::from_secs(300), tick));
        // A short nap, shorter than expiry, still ends it: the microphone shouldn't come back on its own.
        assert!(is_back_from_sleep(Duration::from_secs(45), tick));
        assert!(is_back_from_sleep(tick, Duration::from_millis(EXPIRY_MS)));
        // A wall clock set back isn't sleep.
        assert!(!is_back_from_sleep(Duration::ZERO, tick));
    }
}
