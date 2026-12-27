//! # argus-net
//!
//! The peer-to-peer transport layer. This crate deliberately keeps the *shape*
//! of the network behind a trait ([`PeerNetwork`]) so the rest of Argus never
//! depends on a specific transport.
//!
//! Two implementations are envisioned:
//! - [`MockNetwork`] — in-process, for tests and single-box simulation.
//! - a libp2p backend (feature `libp2p`) — QUIC transport, gossipsub for
//!   snapshot/announcement broadcast, and Kademlia for peer discovery.
//!
//! What travels over the wire (the [`argus_core::wire`] types):
//! `Query`/`QueryResponse` (scatter-gather search), `Challenge`/`ChallengeResponse`
//! (storage proofs), `CrawledDoc` (index feed), `SnapshotCommit` (consensus).
//!
//! Bootstrapping starts in [`genesis`]: a node pins a [`genesis::NetworkId`]
//! and a [`genesis::GenesisSpec`] (seeds + DNS seeds + the first snapshot), then
//! [`discovery::DiscoveryService`] dials outward and grows the peer set.

use std::collections::BTreeMap;
use std::sync::Mutex;

use argus_core::Result;
use argus_core::ids::NodeId;

pub mod discovery;
pub mod genesis;
pub mod handshake;
pub mod signer;

pub use discovery::{DiscoveryConfig, DiscoveryService, PeerDirectory};
pub use genesis::{GenesisSpec, NetworkId};
pub use handshake::{HANDSHAKE_MAGIC, Handshake};
pub use signer::{ED25519_KEY_BYTES, ED25519_SIGNATURE_BYTES, Ed25519Signer, Ed25519Verifier};

/// A request/response + broadcast network abstraction.
///
/// Async by design: every method is `async` so a real transport can await
/// socket work. The mock implementation resolves immediately.
#[allow(async_fn_in_trait)]
pub trait PeerNetwork: Send + Sync {
    /// Dial and authenticate a peer by its multiaddr string.
    async fn dial(&self, multiaddr: &str) -> Result<NodeId>;

    /// Send a request to a specific peer and await its reply bytes.
    async fn request(&self, peer: NodeId, request: &[u8]) -> Result<Vec<u8>>;

    /// Broadcast a message on a named topic to all subscribed peers.
    async fn broadcast(&self, topic: &str, message: &[u8]) -> Result<()>;

    /// Currently connected peers.
    fn peers(&self) -> Vec<NodeId>;
}

/// An in-memory network used for tests and local simulation.
///
/// It records every broadcast per topic and lets tests install canned request
/// handlers keyed by peer, so query/scatter-gather logic can be exercised
/// without a real socket.
#[derive(Default)]
pub struct MockNetwork {
    peers: Mutex<Vec<NodeId>>,
    topics: Mutex<BTreeMap<String, Vec<Vec<u8>>>>,
    handlers: Mutex<BTreeMap<NodeId, Vec<u8>>>,
}

impl MockNetwork {
    /// Create an empty mock network.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a peer and a fixed reply for every request to it.
    pub fn add_peer(&self, peer: NodeId, reply: Vec<u8>) {
        self.peers.lock().expect("peers lock").push(peer);
        self.handlers
            .lock()
            .expect("handlers lock")
            .insert(peer, reply);
    }

    /// Every message broadcast on `topic`, in order.
    #[must_use]
    pub fn broadcasts(&self, topic: &str) -> Vec<Vec<u8>> {
        self.topics
            .lock()
            .expect("topics lock")
            .get(topic)
            .cloned()
            .unwrap_or_default()
    }
}

impl PeerNetwork for MockNetwork {
    async fn dial(&self, _multiaddr: &str) -> Result<NodeId> {
        Ok(NodeId(argus_core::Hash::of(_multiaddr.as_bytes())))
    }

    async fn request(&self, peer: NodeId, _request: &[u8]) -> Result<Vec<u8>> {
        self.handlers
            .lock()
            .expect("handlers lock")
            .get(&peer)
            .cloned()
            .ok_or(argus_core::ArgusError::UnknownPeer(peer))
    }

    async fn broadcast(&self, topic: &str, message: &[u8]) -> Result<()> {
        self.topics
            .lock()
            .expect("topics lock")
            .entry(topic.to_owned())
            .or_default()
            .push(message.to_vec());
        Ok(())
    }

    fn peers(&self) -> Vec<NodeId> {
        self.peers.lock().expect("peers lock").clone()
    }
}

// Placeholder for the real libp2p-backed transport.
//
// Enable the `libp2p` feature and flesh this out: build a `libp2p::Swarm` with a
// QUIC transport, `gossipsub`, and `kad`, then map the [`PeerNetwork`] methods
// onto swarm commands. Kept as a thin stub so the default workspace build stays
// fast and dependency-light.
#[cfg(feature = "libp2p")]
pub mod libp2p_transport {
    //! Real QUIC + gossipsub + Kademlia transport (implementation pending).
    //!
    //! The concrete libp2p building blocks are pinned here so the dependency is
    //! exercised and the integration surface is fixed before the swarm wiring
    //! lands (see `plans/02-phase-storage.md`).

    use libp2p::PeerId;

    /// Wrapper around a libp2p swarm implementing [`super::PeerNetwork`].
    #[derive(Debug, Default)]
    pub struct Libp2pNetwork {
        /// This node's libp2p identity, assigned when the swarm is built.
        pub peer_id: Option<PeerId>,
    }

    impl Libp2pNetwork {
        /// Construct a new libp2p-backed network (not yet implemented).
        ///
        /// # Errors
        /// Always returns [`argus_core::ArgusError::FeatureDisabled`] for now.
        pub fn new() -> argus_core::Result<Self> {
            Err(argus_core::ArgusError::FeatureDisabled(
                "libp2p transport implementation pending",
            ))
        }
    }
}
