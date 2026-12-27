//! Peer discovery and the routing directory.
//!
//! Discovery has two jobs: find *any* peers (bootstrap) and find the peers
//! *responsible* for a given shard (routing). The second is a consistent-hash
//! ring over `ShardId`, so a querier can compute who should answer without a
//! global lookup.
//!
//! [`DiscoveryService`] ties the two together and adds the gate every peer must
//! pass first: proving it is on the *same* network (see [`crate::genesis`]).
//! The process is deliberately identical in spirit to a crypto node booting:
//! check the chain id, dial the seeds, then grow the peer set by exchanging
//! peers and provider records.

use std::collections::{BTreeMap, BTreeSet};

use argus_core::ids::{NodeId, ShardId};
use argus_core::{ArgusError, Result};

use crate::genesis::{GenesisSpec, NetworkId};

/// Maps shards to the set of hosters currently responsible for them.
///
/// In a real deployment this is populated from Kademlia provider records and
/// gossip announcements; here it is a plain table shared by the query engine
/// and the reputation selector.
#[derive(Clone, Debug, Default)]
pub struct PeerDirectory {
    by_shard: BTreeMap<ShardId, Vec<NodeId>>,
    all: Vec<NodeId>,
}

impl PeerDirectory {
    /// Create an empty directory.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `peer` as a provider for `shard`.
    pub fn announce(&mut self, shard: ShardId, peer: NodeId) {
        let entry = self.by_shard.entry(shard).or_default();
        if !entry.contains(&peer) {
            entry.push(peer);
        }
        if !self.all.contains(&peer) {
            self.all.push(peer);
        }
    }

    /// Peers known to provide `shard`.
    #[must_use]
    pub fn providers(&self, shard: ShardId) -> &[NodeId] {
        self.by_shard.get(&shard).map_or(&[], Vec::as_slice)
    }

    /// Every known peer.
    #[must_use]
    pub fn all(&self) -> &[NodeId] {
        &self.all
    }

    /// Number of distinct peers known.
    #[must_use]
    pub fn peer_count(&self) -> usize {
        self.all.len()
    }
}

/// Knobs for the discovery process.
#[derive(Clone, Debug)]
pub struct DiscoveryConfig {
    /// The network this node insists on joining.
    pub network_id: NetworkId,
    /// Upper bound on simultaneous peers.
    pub max_peers: usize,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            network_id: GenesisSpec::mainnet().network_id,
            max_peers: 64,
        }
    }
}

/// A local model of boot + ongoing discovery.
///
/// It is intentionally transport-agnostic: the caller feeds it the outcome of
/// dialing seeds, receiving provider records, and exchanging peer lists, and it
/// maintains the peer set and routing directory. The real libp2p backend drives
/// these same methods from swarm events.
#[derive(Clone, Debug)]
pub struct DiscoveryService {
    config: DiscoveryConfig,
    directory: PeerDirectory,
    connected: BTreeSet<NodeId>,
}

impl DiscoveryService {
    /// Create a discovery service for `config`.
    #[must_use]
    pub fn new(config: DiscoveryConfig) -> Self {
        Self {
            config,
            directory: PeerDirectory::new(),
            connected: BTreeSet::new(),
        }
    }

    /// The network this service belongs to.
    #[must_use]
    pub fn network_id(&self) -> NetworkId {
        self.config.network_id
    }

    /// Whether a peer's advertised identity is acceptable.
    #[must_use]
    pub fn accepts(&self, their: NetworkId) -> bool {
        their == self.config.network_id
    }

    /// Verify a peer's network id during the handshake.
    ///
    /// # Errors
    /// [`ArgusError::NotReady`] if the peer is on a different network — the
    /// connection must be dropped before any payload is trusted.
    pub fn verify_handshake(&self, their: NetworkId) -> Result<()> {
        if self.accepts(their) {
            Ok(())
        } else {
            Err(ArgusError::NotReady(format!(
                "network mismatch: local {} peer {}",
                self.network_id(),
                their
            )))
        }
    }

    /// Add a peer, honouring the peer cap. Returns `true` if it was new.
    pub fn connect(&mut self, peer: NodeId) -> bool {
        if self.connected.contains(&peer) || self.connected.len() >= self.config.max_peers {
            return false;
        }
        self.connected.insert(peer);
        true
    }

    /// Record that `peer` provides `shard` (from a provider record or gossip),
    /// and connect to it.
    pub fn learn_provider(&mut self, shard: ShardId, peer: NodeId) {
        self.directory.announce(shard, peer);
        self.connect(peer);
    }

    /// Grow the peer set from a peer-exchange list, skipping unknowns and
    /// enforcing the cap. Returns how many new peers were added.
    pub fn exchange_peers(&mut self, peers: &[NodeId]) -> usize {
        let mut added = 0;
        for peer in peers {
            if self.connect(*peer) {
                added += 1;
            }
        }
        added
    }

    /// The routing directory.
    #[must_use]
    pub fn directory(&self) -> &PeerDirectory {
        &self.directory
    }

    /// Currently connected peers.
    #[must_use]
    pub fn connected(&self) -> Vec<NodeId> {
        self.connected.iter().copied().collect()
    }

    /// Number of connected peers.
    #[must_use]
    pub fn peer_count(&self) -> usize {
        self.connected.len()
    }

    /// Whether any peer has been found (the network is usable).
    #[must_use]
    pub fn is_ready(&self) -> bool {
        !self.connected.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_core::crypto::Hash;

    fn node(n: u8) -> NodeId {
        NodeId(Hash([n; 32]))
    }

    #[test]
    fn rejects_foreign_networks() {
        let svc = DiscoveryService::new(DiscoveryConfig::default());
        let foreign = GenesisSpec::local("other-net").network_id;
        assert!(svc.verify_handshake(svc.network_id()).is_ok());
        assert!(svc.verify_handshake(foreign).is_err());
    }

    #[test]
    fn grows_peer_set_within_cap() {
        let mut svc = DiscoveryService::new(DiscoveryConfig {
            max_peers: 2,
            ..DiscoveryConfig::default()
        });
        assert!(!svc.is_ready());
        assert_eq!(svc.exchange_peers(&[node(1), node(2), node(3)]), 2);
        assert!(svc.is_ready());
        // Re-learning an existing peer is idempotent and does not exceed the cap.
        assert_eq!(svc.exchange_peers(&[node(1)]), 0);
        assert_eq!(svc.peer_count(), 2);

        svc.learn_provider(ShardId(7), node(1));
        assert_eq!(svc.directory().providers(ShardId(7)), &[node(1)]);
        assert_eq!(svc.directory().peer_count(), 1);
    }
}
