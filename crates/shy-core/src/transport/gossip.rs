//! Live delivery between online members over iroh gossip. Anything sent here
//! is already encrypted and signed; gossip only makes it arrive sooner than the
//! bucket would. Only current members may connect.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::Result;
use bytes::Bytes;
use futures_lite::StreamExt;
use iroh::{
    Endpoint, EndpointAddr, PublicKey, SecretKey,
    endpoint::{
        self, AfterHandshakeOutcome, BeforeConnectOutcome, Connection, EndpointHooks, VarInt,
        WeakConnectionHandle, presets,
    },
    protocol::{Router, RouterBuilder},
};
use iroh_gossip::{Event, Gossip, GossipSender, TopicId};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tracing::warn;

use super::{
    direct::{DIRECT_ALPN, Direct, DirectMessage},
    key_handoff::{KEY_HANDOFF_ALPN, KeyHandoff, KeyRequestIn},
};
use crate::{
    huddle::beacon::Beacon,
    ops::Envelope,
    sync::{
        Hint,
        key_handoff::{KeyAnswer, KeyRequest},
    },
    workspace::Heartbeat,
};

const MAX_MESSAGE_SIZE: usize = 256 * 1024;

#[derive(Debug, Serialize, Deserialize)]
pub enum Wire {
    Envelope(Envelope),
    /// "Something new is in the bucket": MLS changes, join requests, or ops
    /// too large for gossip. The nonce defeats gossip's duplicate filter.
    Nudge(u64),
    /// A signed "I'm here"; checked by the receiver, never stored.
    Presence(Heartbeat),
    /// A signed "my head is at this seq and version", sent after an upload.
    Hint(Hint),
    /// A public channel's huddle beacon; checked by the receiver, never stored.
    Huddle(Beacon),
}

/// What gossip hands the workspace: messages from peers, and local events a
/// peer can't fake.
#[derive(Debug)]
pub enum Incoming {
    Message(Wire),
    /// A peer connected: it may have written while we were apart, and it
    /// hasn't heard our presence yet.
    NeighborUp,
    /// Messages were missed; the bucket has them.
    Lagged,
    /// A message sent straight to us, and the device that sent it, as the
    /// connection proved.
    Direct {
        from: PublicKey,
        message: DirectMessage,
    },
    /// A member asks for the storage settings, as its key stopped working.
    KeyRequest(KeyRequestIn),
}

/// Who may be connected, and the connections they have open with us.
#[derive(Debug, Default)]
struct Admitted {
    members: HashSet<PublicKey>,
    connections: HashMap<PublicKey, Vec<WeakConnectionHandle>>,
}

impl Admitted {
    /// Closes the connections of anyone no longer a member and forgets those already closed.
    fn close_non_members(&mut self) {
        let members = &self.members;
        self.connections.retain(|peer, handles| {
            if members.contains(peer) {
                handles.retain(|handle| handle.upgrade().is_some());
                return !handles.is_empty();
            }
            for connection in handles.iter().filter_map(WeakConnectionHandle::upgrade) {
                connection.close(NOT_A_MEMBER, b"not a member of this workspace");
            }
            false
        });
    }
}

pub(super) const NOT_A_MEMBER: VarInt = VarInt::from_u32(403);

/// Only current members may be connected to us, in either direction, so
/// outsiders and removed members can't watch traffic or flood us with junk to
/// verify. Installed on the endpoint, so it sees every connection once its
/// handshake proves who the peer is.
#[derive(Debug, Clone, Default)]
struct MembersOnly(Arc<Mutex<Admitted>>);

impl MembersOnly {
    fn admitted(&self) -> MutexGuard<'_, Admitted> {
        self.0
            .lock()
            .expect("gossip members lock poisoned by an earlier panic")
    }

    fn is_member(&self, peer: &PublicKey) -> bool {
        self.admitted().members.contains(peer)
    }

    fn set_members(&self, members: &[PublicKey]) {
        let mut admitted = self.admitted();
        admitted.members = members.iter().copied().collect();
        admitted.close_non_members();
    }
}

impl EndpointHooks for MembersOnly {
    async fn before_connect<'a>(&'a self, remote: &'a EndpointAddr, _alpn: &'a [u8]) -> BeforeConnectOutcome {
        if self.is_member(&remote.id) {
            BeforeConnectOutcome::Accept
        } else {
            BeforeConnectOutcome::Reject
        }
    }

    /// Checks and records under one lock, so a removal either refuses this
    /// connection or finds it to close.
    async fn after_handshake<'a>(&'a self, connection: &'a Connection) -> AfterHandshakeOutcome {
        let peer = connection.remote_id();
        let mut admitted = self.admitted();
        if !admitted.members.contains(&peer) {
            return AfterHandshakeOutcome::Reject {
                error_code: NOT_A_MEMBER,
                reason: b"not a member of this workspace".to_vec(),
            };
        }
        let handles = admitted.connections.entry(peer).or_default();
        handles.retain(|handle| handle.upgrade().is_some());
        handles.push(connection.weak_handle());
        AfterHandshakeOutcome::Accept
    }
}

/// Protocols an application serves on the workspace's endpoint next to
/// gossip, such as huddle media. They get the same members-only admission:
/// only current members can open them, and a removed member's connections
/// close.
#[derive(Clone)]
pub struct ExtraProtocols(Arc<MountProtocols>);

/// Adds protocols to the router being built for `Endpoint`.
type MountProtocols = dyn Fn(&Endpoint, RouterBuilder) -> RouterBuilder + Send + Sync;

impl ExtraProtocols {
    pub fn new(mount: impl Fn(&Endpoint, RouterBuilder) -> RouterBuilder + Send + Sync + 'static) -> Self {
        Self(Arc::new(mount))
    }
}

pub struct Net {
    router: Router,
    sender: GossipSender,
    neighbors: Arc<AtomicUsize>,
    members_only: MembersOnly,
    pub(super) gossip: Gossip,
    pub(super) page: Mutex<Option<super::page_gossip::OpenPage>>,
}

impl Net {
    pub async fn start(
        identity: SecretKey,
        topic: [u8; 32],
        incoming: mpsc::Sender<Incoming>,
        extra: Option<&ExtraProtocols>,
        members: &[PublicKey],
    ) -> Result<Self> {
        Self::start_with(
            Endpoint::builder(presets::N0).secret_key(identity),
            topic,
            incoming,
            extra,
            members,
        )
        .await
    }

    /// Binds `endpoint` and runs gossip on it, allowing `members` from the
    /// first connection on, and only over X25519MLKEM768.
    pub(crate) async fn start_with(
        endpoint: endpoint::Builder,
        topic: [u8; 32],
        incoming: mpsc::Sender<Incoming>,
        extra: Option<&ExtraProtocols>,
        members: &[PublicKey],
    ) -> Result<Self> {
        let members_only = MembersOnly::default();
        members_only.set_members(members);
        let endpoint = endpoint
            .crypto_provider(super::member_tls::crypto_provider())
            .hooks(members_only.clone())
            .bind()
            .await?;
        let gossip = Gossip::builder()
            .max_message_size(MAX_MESSAGE_SIZE)
            .spawn(endpoint.clone());
        let mut router = Router::builder(endpoint.clone())
            .accept(iroh_gossip::ALPN, gossip.clone())
            .accept(DIRECT_ALPN, Direct::new(incoming.clone()))
            .accept(KEY_HANDOFF_ALPN, KeyHandoff::new(incoming.clone()));
        if let Some(extra) = extra {
            router = (extra.0)(&endpoint, router);
        }
        let router = router.spawn();
        let (sender, mut receiver) = gossip
            .subscribe(TopicId::from_bytes(topic), Vec::new())
            .await?
            .split();

        let neighbors = Arc::new(AtomicUsize::new(0));
        let neighbor_count = neighbors.clone();
        tokio::spawn(async move {
            while let Some(event) = receiver.next().await {
                match event {
                    Ok(Event::Received(message)) => match postcard::from_bytes::<Wire>(&message.content) {
                        Ok(wire) => {
                            if incoming.send(Incoming::Message(wire)).await.is_err() {
                                break;
                            }
                        }
                        Err(error) => warn!("ignoring malformed gossip message: {error}"),
                    },
                    Ok(Event::NeighborUp(_)) => {
                        neighbor_count.fetch_add(1, Ordering::Relaxed);
                        if incoming.send(Incoming::NeighborUp).await.is_err() {
                            break;
                        }
                    }
                    Ok(Event::NeighborDown(_)) => {
                        neighbor_count.fetch_sub(1, Ordering::Relaxed);
                    }
                    Ok(Event::Lagged) => {
                        if incoming.send(Incoming::Lagged).await.is_err() {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        warn!("gossip stream ended: {error}");
                        break;
                    }
                }
            }
        });
        Ok(Self {
            router,
            sender,
            neighbors,
            members_only,
            gossip,
            page: Mutex::new(None),
        })
    }

    #[cfg(test)]
    pub(crate) fn admits(&self, peer: &PublicKey) -> bool {
        self.members_only.is_member(peer)
    }

    pub fn neighbors(&self) -> usize {
        self.neighbors.load(Ordering::Relaxed)
    }

    /// Replaces who may be connected to us, closing the connections of anyone left out.
    pub fn set_members(&self, members: &[PublicKey]) {
        self.members_only.set_members(members);
    }

    /// Connects to the given peers, skipping ourselves and non-members.
    pub async fn join(&self, peers: Vec<PublicKey>) -> Result<()> {
        let peers = self.dialable(peers);
        if !peers.is_empty() {
            self.sender.join_peers(peers).await?;
        }
        Ok(())
    }

    /// `peers` without ourselves and non-members.
    pub(super) fn dialable(&self, peers: Vec<PublicKey>) -> Vec<PublicKey> {
        let own_id = self.router.endpoint().id();
        peers
            .into_iter()
            .filter(|peer| *peer != own_id && self.members_only.is_member(peer))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn endpoint(&self) -> &Endpoint {
        self.router.endpoint()
    }

    /// Sends an envelope live, or a nudge when it is too large for gossip.
    pub async fn broadcast(&self, envelope: Envelope) -> Result<()> {
        match self.live_message(envelope)? {
            Some(message) => {
                self.sender.broadcast(Bytes::from(message)).await?;
                Ok(())
            }
            None => self.nudge().await,
        }
    }

    /// `envelope` as gossip sends it, or `None` when it is too large to go
    /// live and members must fetch it from the bucket.
    pub(crate) fn live_message(&self, envelope: Envelope) -> Result<Option<Vec<u8>>> {
        let encoded = postcard::to_stdvec(&Wire::Envelope(envelope))?;
        Ok((encoded.len() <= self.sender.max_content_size()).then_some(encoded))
    }

    pub async fn broadcast_presence(&self, heartbeat: Heartbeat) -> Result<()> {
        let encoded = postcard::to_stdvec(&Wire::Presence(heartbeat))?;
        self.sender.broadcast(Bytes::from(encoded)).await?;
        Ok(())
    }

    pub async fn broadcast_hint(&self, hint: Hint) -> Result<()> {
        let encoded = postcard::to_stdvec(&Wire::Hint(hint))?;
        self.sender.broadcast(Bytes::from(encoded)).await?;
        Ok(())
    }

    pub async fn broadcast_beacon(&self, beacon: Beacon) -> Result<()> {
        let encoded = postcard::to_stdvec(&Wire::Huddle(beacon))?;
        self.sender.broadcast(Bytes::from(encoded)).await?;
        Ok(())
    }

    /// Sends a message straight to one member's device.
    pub async fn send_direct(&self, to: PublicKey, message: &DirectMessage) -> Result<()> {
        super::direct::send_direct(self.router.endpoint(), to, message).await
    }

    /// Asks one member's device for the storage settings.
    pub async fn ask_for_storage_key(&self, member: PublicKey, request: &KeyRequest) -> Result<KeyAnswer> {
        super::key_handoff::ask_for_storage_key(self.router.endpoint(), member, request).await
    }

    pub async fn nudge(&self) -> Result<()> {
        let encoded = postcard::to_stdvec(&Wire::Nudge(rand::random()))?;
        self.sender.broadcast(Bytes::from(encoded)).await?;
        Ok(())
    }

    pub async fn shutdown(&self) {
        if let Err(error) = self.router.shutdown().await {
            warn!("network shutdown: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use iroh::address_lookup::memory::MemoryLookup;

    use super::*;
    use crate::transport::key_handoff::NotAMember;

    async fn local_net(lookup: &MemoryLookup) -> (PublicKey, Net, mpsc::Receiver<Incoming>) {
        let (sender, receiver) = mpsc::channel(16);
        let builder = Endpoint::builder(presets::Minimal).address_lookup(lookup.clone());
        let net = Net::start_with(builder, [7; 32], sender, None, &[])
            .await
            .unwrap();
        let endpoint = net.router.endpoint();
        lookup.add_endpoint_info(endpoint.addr());
        (endpoint.id(), net, receiver)
    }

    fn beacon_from(identity: &SecretKey) -> crate::huddle::beacon::Beacon {
        use crate::huddle::beacon::{Beacon, BeaconBody, BeaconState, MEDIA_WIRE};
        let body = BeaconBody {
            member: identity.public(),
            endpoint: identity.public(),
            channel: "c".into(),
            session: [1; 16],
            seq: 0,
            sent_ms: 0,
            state: BeaconState::Left,
            media_wire: MEDIA_WIRE,
        };
        Beacon::sign(identity, "w", body).unwrap()
    }

    async fn next_direct(receiver: &mut mpsc::Receiver<Incoming>, within: Duration) -> Option<PublicKey> {
        tokio::time::timeout(within, async {
            loop {
                match receiver.recv().await {
                    Some(Incoming::Direct { from, .. }) => return Some(from),
                    Some(_) => continue,
                    None => return None,
                }
            }
        })
        .await
        .ok()
        .flatten()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn direct_messages_arrive_one_after_another_with_their_sender() {
        let lookup = MemoryLookup::new();
        let (alice_id, alice, mut alice_inbox) = local_net(&lookup).await;
        let (bob_id, bob, _bob_inbox) = local_net(&lookup).await;
        alice.set_members(&[alice_id, bob_id]);
        bob.set_members(&[alice_id, bob_id]);
        let message = DirectMessage::Huddle(beacon_from(&SecretKey::generate()));
        for _ in 0..3 {
            bob.send_direct(alice_id, &message).await.unwrap();
            assert_eq!(
                next_direct(&mut alice_inbox, Duration::from_secs(5)).await,
                Some(bob_id)
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_envelope_too_large_for_gossip_goes_by_the_bucket() {
        let lookup = MemoryLookup::new();
        let (_, net, _inbox) = local_net(&lookup).await;
        let envelope = |size| Envelope {
            format: crate::crypto::OP_FORMAT,
            author: SecretKey::generate().public(),
            seq: 1,
            epoch: 1,
            nonce: [0; 24],
            ciphertext: vec![0; size],
        };
        assert!(net.live_message(envelope(1024)).unwrap().is_some());
        assert!(net.live_message(envelope(MAX_MESSAGE_SIZE)).unwrap().is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_outsider_cant_send_direct_messages() {
        let lookup = MemoryLookup::new();
        let (alice_id, alice, mut alice_inbox) = local_net(&lookup).await;
        let (outsider_id, outsider, _outsider_inbox) = local_net(&lookup).await;
        alice.set_members(&[alice_id]);
        outsider.set_members(&[alice_id, outsider_id]);
        let message = DirectMessage::Huddle(beacon_from(&SecretKey::generate()));
        assert!(outsider.send_direct(alice_id, &message).await.is_err());
        assert_eq!(next_direct(&mut alice_inbox, Duration::from_secs(2)).await, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_member_holding_connections_open_cant_block_the_others() {
        let lookup = MemoryLookup::new();
        let (alice_id, alice, mut alice_inbox) = local_net(&lookup).await;
        let (bob_id, bob, _bob_inbox) = local_net(&lookup).await;
        let (mallory_id, mallory, _mallory_inbox) = local_net(&lookup).await;
        for net in [&alice, &bob, &mallory] {
            net.set_members(&[alice_id, bob_id, mallory_id]);
        }
        // Mallory opens many connections and never finishes a message. Alice
        // refusing some of them, so they fail here, is the limit at work.
        let mut held = Vec::new();
        for _ in 0..100 {
            let connection = mallory
                .router
                .endpoint()
                .connect(alice_id, super::super::direct::DIRECT_ALPN)
                .await
                .unwrap();
            let Ok(mut stream) = connection.open_uni().await else {
                continue;
            };
            if stream.write_all(b"\x00").await.is_ok() {
                held.push((connection, stream));
            }
        }
        assert!(
            !held.is_empty(),
            "Mallory held no connection open, so nothing was tested"
        );
        let message = DirectMessage::Huddle(beacon_from(&SecretKey::generate()));
        bob.send_direct(alice_id, &message).await.unwrap();
        assert_eq!(
            next_direct(&mut alice_inbox, Duration::from_secs(5)).await,
            Some(bob_id)
        );
    }

    /// Echoes one message back: stands in for a protocol an app adds, like huddle media.
    #[derive(Debug, Clone)]
    struct Echo;

    const ECHO_ALPN: &[u8] = b"shyspace/test-echo/1";

    impl iroh::protocol::ProtocolHandler for Echo {
        async fn accept(&self, connection: Connection) -> Result<(), iroh::protocol::AcceptError> {
            let (mut send, mut recv) = connection.accept_bi().await?;
            let message = recv
                .read_to_end(64)
                .await
                .map_err(iroh::protocol::AcceptError::from_err)?;
            send.write_all(&message)
                .await
                .map_err(iroh::protocol::AcceptError::from_err)?;
            send.finish()?;
            connection.closed().await;
            Ok(())
        }
    }

    async fn echo_net(lookup: &MemoryLookup) -> (PublicKey, Net) {
        let (sender, _receiver) = mpsc::channel(16);
        let builder = Endpoint::builder(presets::Minimal).address_lookup(lookup.clone());
        let extra = ExtraProtocols::new(|_, router| router.accept(ECHO_ALPN, Echo));
        let net = Net::start_with(builder, [7; 32], sender, Some(&extra), &[])
            .await
            .unwrap();
        let endpoint = net.router.endpoint();
        lookup.add_endpoint_info(endpoint.addr());
        (endpoint.id(), net)
    }

    async fn echo_through(from: &Net, to: PublicKey) -> anyhow::Result<Vec<u8>> {
        echo_from(from.router.endpoint(), to).await
    }

    async fn echo_from(from: &Endpoint, to: PublicKey) -> anyhow::Result<Vec<u8>> {
        let connection = from.connect(to, ECHO_ALPN).await?;
        let (mut send, mut recv) = connection.open_bi().await?;
        send.write_all(b"hello").await?;
        send.finish()?;
        Ok(recv.read_to_end(64).await?)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_added_protocol_is_open_to_members_only() {
        let lookup = MemoryLookup::new();
        let (alice_id, alice) = echo_net(&lookup).await;
        let (bob_id, bob) = echo_net(&lookup).await;
        let (outsider_id, outsider) = echo_net(&lookup).await;
        alice.set_members(&[alice_id, bob_id]);
        bob.set_members(&[alice_id, bob_id]);
        outsider.set_members(&[alice_id, outsider_id]);

        let echoed = tokio::time::timeout(Duration::from_secs(10), echo_through(&bob, alice_id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(echoed, b"hello");
        let refused = tokio::time::timeout(Duration::from_secs(10), echo_through(&outsider, alice_id))
            .await
            .unwrap();
        assert!(
            refused.is_err(),
            "someone who isn't a member opened the added protocol"
        );
    }

    /// An endpoint that isn't one of our apps, offering `kx_groups` in this
    /// order: a member's changed app, or a relay.
    async fn endpoint_offering(
        kx_groups: Vec<&'static dyn rustls::crypto::SupportedKxGroup>,
        lookup: &MemoryLookup,
    ) -> Endpoint {
        let provider = rustls::crypto::CryptoProvider {
            kx_groups,
            ..rustls::crypto::aws_lc_rs::default_provider()
        };
        let endpoint = Endpoint::builder(presets::Minimal)
            .crypto_provider(Arc::new(provider))
            .address_lookup(lookup.clone())
            .bind()
            .await
            .unwrap();
        lookup.add_endpoint_info(endpoint.addr());
        endpoint
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_member_that_wont_agree_keys_with_ml_kem_is_refused() {
        use rustls::crypto::aws_lc_rs::kx_group::{X25519, X25519MLKEM768};
        let lookup = MemoryLookup::new();
        let (alice_id, alice) = echo_net(&lookup).await;
        let hybrid = endpoint_offering(vec![X25519MLKEM768], &lookup).await;
        let classical = endpoint_offering(vec![X25519], &lookup).await;
        let classical_first = endpoint_offering(vec![X25519, X25519MLKEM768], &lookup).await;
        alice.set_members(&[alice_id, hybrid.id(), classical.id(), classical_first.id()]);

        let echoed = tokio::time::timeout(Duration::from_secs(10), echo_from(&hybrid, alice_id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(echoed, b"hello");
        for refused in [classical, classical_first] {
            let echoed = tokio::time::timeout(Duration::from_secs(10), echo_from(&refused, alice_id))
                .await
                .unwrap();
            assert!(echoed.is_err(), "a member connected without ML-KEM");
        }
    }

    /// Relay and DNS servers may lack ML-KEM: connecting out still falls
    /// back to X25519, the second time too, when it starts from the group
    /// the first agreed.
    #[tokio::test(flavor = "multi_thread")]
    async fn connecting_out_reaches_a_server_without_ml_kem() {
        use rustls::crypto::aws_lc_rs::kx_group::X25519;
        let lookup = MemoryLookup::new();
        let (alice_id, alice) = echo_net(&lookup).await;
        let server = endpoint_offering(vec![X25519], &lookup).await;
        let _router = Router::builder(server.clone()).accept(ECHO_ALPN, Echo).spawn();
        alice.set_members(&[alice_id, server.id()]);

        for _ in 0..2 {
            let echoed = tokio::time::timeout(Duration::from_secs(10), echo_through(&alice, server.id()))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(echoed, b"hello");
        }
    }

    async fn next_nonce(receiver: &mut mpsc::Receiver<Incoming>, within: Duration) -> Option<u64> {
        tokio::time::timeout(within, async {
            loop {
                match receiver.recv().await {
                    Some(Incoming::Message(Wire::Nudge(nonce))) => return Some(nonce),
                    Some(_) => continue,
                    None => return None,
                }
            }
        })
        .await
        .ok()
        .flatten()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn members_hear_each_other_and_outsiders_are_refused() {
        let lookup = MemoryLookup::new();
        let (alice_id, alice, _alice_inbox) = local_net(&lookup).await;
        let (bob_id, bob, mut bob_inbox) = local_net(&lookup).await;
        let (outsider_id, outsider, mut outsider_inbox) = local_net(&lookup).await;
        alice.set_members(&[alice_id, bob_id]);
        bob.set_members(&[alice_id, bob_id]);
        outsider.set_members(&[alice_id, bob_id, outsider_id]);

        bob.join(vec![alice_id]).await.unwrap();
        outsider.join(vec![alice_id, bob_id]).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        alice.nudge().await.unwrap();

        assert!(
            next_nonce(&mut bob_inbox, Duration::from_secs(10))
                .await
                .is_some()
        );
        assert!(
            next_nonce(&mut outsider_inbox, Duration::from_secs(3))
                .await
                .is_none()
        );
        assert_eq!(alice.neighbors(), 1, "only Bob should be connected to Alice");
    }

    async fn wait_for_neighbors(net: &Net, expected: usize, within: Duration) -> bool {
        tokio::time::timeout(within, async {
            while net.neighbors() != expected {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .is_ok()
    }

    enum Dialer {
        Alice,
        Bob,
    }

    /// Alice removes Bob once they're connected; Carol stays. Carol never knew
    /// Bob, so anything Bob hears can only come through Alice.
    async fn removed_member_is_cut_off(dialer: Dialer) {
        let lookup = MemoryLookup::new();
        let (alice_id, alice, _alice_inbox) = local_net(&lookup).await;
        let (bob_id, bob, mut bob_inbox) = local_net(&lookup).await;
        let (carol_id, carol, mut carol_inbox) = local_net(&lookup).await;
        alice.set_members(&[alice_id, bob_id, carol_id]);
        bob.set_members(&[alice_id, bob_id]);
        carol.set_members(&[alice_id, carol_id]);
        match dialer {
            Dialer::Alice => alice.join(vec![bob_id]).await.unwrap(),
            Dialer::Bob => bob.join(vec![alice_id]).await.unwrap(),
        }
        carol.join(vec![alice_id]).await.unwrap();
        assert!(wait_for_neighbors(&alice, 2, Duration::from_secs(10)).await);

        alice.set_members(&[alice_id, carol_id]);

        assert!(
            wait_for_neighbors(&alice, 1, Duration::from_secs(5)).await,
            "only the removed member's connection should be closed"
        );
        alice.nudge().await.unwrap();
        assert!(
            next_nonce(&mut carol_inbox, Duration::from_secs(10))
                .await
                .is_some(),
            "members who stay must keep hearing each other"
        );
        assert!(
            next_nonce(&mut bob_inbox, Duration::from_secs(3)).await.is_none(),
            "a removed member must not hear live traffic"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_removed_member_who_connected_to_us_is_cut_off() {
        removed_member_is_cut_off(Dialer::Bob).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_removed_member_we_connected_to_is_cut_off() {
        removed_member_is_cut_off(Dialer::Alice).await;
    }

    const ASKED: KeyRequest = KeyRequest {
        epoch: 3,
        settings_lamport: 40,
    };

    /// Answers every request for the storage settings with `answer`, and
    /// passes on who asked what.
    fn answer_key_requests(
        mut inbox: mpsc::Receiver<Incoming>,
        answer: Option<KeyAnswer>,
    ) -> mpsc::UnboundedReceiver<(PublicKey, KeyRequest)> {
        let (asked, asks) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(incoming) = inbox.recv().await {
                if let Incoming::KeyRequest(request) = incoming {
                    let _ = asked.send((request.from, request.request));
                    let _ = request.reply.send(answer.clone());
                }
            }
        });
        asks
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_member_asking_for_the_storage_settings_gets_the_answer() {
        let lookup = MemoryLookup::new();
        let (alice_id, alice, alice_inbox) = local_net(&lookup).await;
        let (bob_id, bob, _bob_inbox) = local_net(&lookup).await;
        alice.set_members(&[alice_id, bob_id]);
        bob.set_members(&[alice_id, bob_id]);
        let mut asks = answer_key_requests(alice_inbox, Some(KeyAnswer::TooFarBehind));

        let answer = bob.ask_for_storage_key(alice_id, &ASKED).await.unwrap();

        assert_eq!(answer, KeyAnswer::TooFarBehind);
        assert_eq!(asks.recv().await, Some((bob_id, ASKED)));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_outsider_cant_ask_for_the_storage_settings() {
        let lookup = MemoryLookup::new();
        let (alice_id, alice, alice_inbox) = local_net(&lookup).await;
        let (outsider_id, outsider, _outsider_inbox) = local_net(&lookup).await;
        alice.set_members(&[alice_id]);
        outsider.set_members(&[alice_id, outsider_id]);
        let mut asks = answer_key_requests(alice_inbox, Some(KeyAnswer::TooFarBehind));

        let error = outsider
            .ask_for_storage_key(alice_id, &ASKED)
            .await
            .expect_err("an outsider gets no answer");

        assert!(error.downcast_ref::<NotAMember>().is_some(), "{error:#}");
        assert!(asks.try_recv().is_err(), "the workspace never saw the request");
    }

    /// A member that won't answer refuses for other reasons than membership,
    /// and one that can't be reached refuses nothing: neither says the asker
    /// is no longer a member.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_refusing_a_non_member_says_the_asker_isnt_a_member() {
        let lookup = MemoryLookup::new();
        let (alice_id, alice, alice_inbox) = local_net(&lookup).await;
        let (bob_id, bob, _bob_inbox) = local_net(&lookup).await;
        let (gone_id, gone, _gone_inbox) = local_net(&lookup).await;
        alice.set_members(&[alice_id, bob_id]);
        bob.set_members(&[alice_id, bob_id, gone_id]);
        let _asks = answer_key_requests(alice_inbox, None);
        gone.shutdown().await;

        let declined = bob
            .ask_for_storage_key(alice_id, &ASKED)
            .await
            .expect_err("declined");
        let unreachable = bob
            .ask_for_storage_key(gone_id, &ASKED)
            .await
            .expect_err("unreachable");

        assert!(declined.downcast_ref::<NotAMember>().is_none(), "{declined:#}");
        assert!(
            unreachable.downcast_ref::<NotAMember>().is_none(),
            "{unreachable:#}"
        );
    }

    /// A device starting up admits its members from the first connection,
    /// so it never refuses one of them as not a member.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_net_admits_the_members_it_starts_with_at_once() {
        let lookup = MemoryLookup::new();
        let (bob_id, bob, _bob_inbox) = local_net(&lookup).await;
        let alice_key = SecretKey::generate();
        let alice_id = alice_key.public();
        bob.set_members(&[alice_id, bob_id]);
        let (sender, alice_inbox) = mpsc::channel(16);
        let builder = Endpoint::builder(presets::Minimal)
            .address_lookup(lookup.clone())
            .secret_key(alice_key);
        let alice = Net::start_with(builder, [7; 32], sender, None, &[alice_id, bob_id])
            .await
            .unwrap();
        lookup.add_endpoint_info(alice.router.endpoint().addr());
        let _asks = answer_key_requests(alice_inbox, Some(KeyAnswer::TooFarBehind));

        let answer = bob.ask_for_storage_key(alice_id, &ASKED).await;

        assert_eq!(answer.unwrap(), KeyAnswer::TooFarBehind);
    }

    /// A member removed while connected is cut off with the same refusal.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_member_removed_while_asking_is_told_it_isnt_a_member() {
        let lookup = MemoryLookup::new();
        let (alice_id, alice, mut alice_inbox) = local_net(&lookup).await;
        let (bob_id, bob, _bob_inbox) = local_net(&lookup).await;
        alice.set_members(&[alice_id, bob_id]);
        bob.set_members(&[alice_id, bob_id]);
        let alice = Arc::new(alice);
        let removing = alice.clone();
        tokio::spawn(async move {
            while let Some(incoming) = alice_inbox.recv().await {
                if let Incoming::KeyRequest(request) = incoming {
                    removing.set_members(&[alice_id]);
                    drop(request);
                }
            }
        });

        let error = bob
            .ask_for_storage_key(alice_id, &ASKED)
            .await
            .expect_err("removed while asking");

        assert!(error.downcast_ref::<NotAMember>().is_some(), "{error:#}");
    }

    /// The answering side reset the stream or closed the connection as refused.
    fn is_refusal(error: &anyhow::Error) -> bool {
        use iroh::endpoint::{ConnectionError, ReadError, ReadToEndError};
        match error.downcast_ref::<ReadToEndError>() {
            Some(ReadToEndError::Read(ReadError::Reset(code))) => {
                *code == crate::transport::key_handoff::REFUSED
            }
            Some(ReadToEndError::Read(ReadError::ConnectionLost(ConnectionError::ApplicationClosed(
                close,
            )))) => close.error_code == crate::transport::key_handoff::REFUSED,
            _ => false,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_oversized_request_for_the_storage_settings_is_refused_unread() {
        let lookup = MemoryLookup::new();
        let (alice_id, alice, alice_inbox) = local_net(&lookup).await;
        let (bob_id, bob, _bob_inbox) = local_net(&lookup).await;
        alice.set_members(&[alice_id, bob_id]);
        bob.set_members(&[alice_id, bob_id]);
        let mut asks = answer_key_requests(alice_inbox, Some(KeyAnswer::TooFarBehind));

        let asking = async {
            let connection = bob.router.endpoint().connect(alice_id, KEY_HANDOFF_ALPN).await?;
            let (mut send, mut receive) = connection.open_bi().await?;
            send.write_all(&[0; 64]).await?;
            send.finish()?;
            anyhow::Ok(receive.read_to_end(1024).await?)
        };
        let answered = tokio::time::timeout(Duration::from_secs(10), asking)
            .await
            .unwrap();

        let error = answered.expect_err("an oversized request gets no answer");
        assert!(is_refusal(&error), "expected a refusal, got: {error:#}");
        assert!(asks.try_recv().is_err(), "the workspace never saw the request");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_the_workspace_declines_gets_no_answer() {
        let lookup = MemoryLookup::new();
        let (alice_id, alice, alice_inbox) = local_net(&lookup).await;
        let (bob_id, bob, _bob_inbox) = local_net(&lookup).await;
        alice.set_members(&[alice_id, bob_id]);
        bob.set_members(&[alice_id, bob_id]);
        let _asks = answer_key_requests(alice_inbox, None);

        assert!(bob.ask_for_storage_key(alice_id, &ASKED).await.is_err());
    }
}
