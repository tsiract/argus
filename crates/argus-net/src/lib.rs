//! # argus-net
//!
//! The peer-to-peer transport layer. This crate deliberately keeps the *shape*
//! of the network behind a trait ([`PeerNetwork`]) so the rest of Argus never
//! depends on a specific transport.
//!
//! Two implementations exist:
//! - [`libp2p_transport::Libp2pNetwork`] (feature `libp2p`) — the real wire:
//!   QUIC transport, `request-response` for the handshake and payloads, and
//!   gossipsub for snapshot/announcement broadcast.
//! - [`MockNetwork`] (feature `testing`) — an in-process test double for tests
//!   and single-box simulation. It is not production.
//!
//! What travels over the wire (the [`argus_core::wire`] types):
//! `Query`/`QueryResponse` (scatter-gather search), `Challenge`/`ChallengeResponse`
//! (storage proofs), `CrawledDoc` (index feed), `SnapshotCommit` (consensus).
//!
//! Bootstrapping starts in [`genesis`]: a node pins a [`genesis::NetworkId`]
//! and a [`genesis::GenesisSpec`] (seeds + DNS seeds + the first snapshot), then
//! [`discovery::DiscoveryService`] dials outward and grows the peer set. The
//! real transport carries the same [`handshake::Handshake`] on every connection,
//! so the network-id gate is enforced before any payload is trusted.

use argus_core::Result;
use argus_core::ids::NodeId;

pub mod discovery;
pub mod genesis;
pub mod handshake;
pub mod keyfile;
pub mod seeds;
pub mod signer;

#[cfg(feature = "libp2p")]
pub mod libp2p_transport;

pub use discovery::{Admit, DiscoveryConfig, DiscoveryService, PeerDirectory, SubnetId};
pub use genesis::{GenesisSpec, NetworkId};
pub use handshake::{HANDSHAKE_BYTES, HANDSHAKE_MAGIC, Handshake};
pub use keyfile::load_or_create_signer;
#[cfg(feature = "libp2p")]
pub use libp2p_transport::{Libp2pConfig, Libp2pNetwork};
pub use seeds::dial_targets;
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
/// without a real socket. Gated behind the `testing` feature (or `cfg(test)`):
/// it is a test double, never production.
#[cfg(any(test, feature = "testing"))]
#[derive(Default)]
pub struct MockNetwork {
    peers: std::sync::Mutex<Vec<NodeId>>,
    topics: std::sync::Mutex<std::collections::BTreeMap<String, Vec<Vec<u8>>>>,
    handlers: std::sync::Mutex<std::collections::BTreeMap<NodeId, Vec<u8>>>,
}

#[cfg(any(test, feature = "testing"))]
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

#[cfg(any(test, feature = "testing"))]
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
