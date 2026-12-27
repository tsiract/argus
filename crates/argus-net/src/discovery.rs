//! Peer discovery and the routing directory.
//!
//! Discovery has two jobs: find *any* peers (bootstrap) and find the peers
//! *responsible* for a given shard (routing). The second is a consistent-hash
//! ring over `ShardId`, so a querier can compute who should answer without a
//! global lookup.
//!
//! [`DiscoveryService`] ties the two together and adds the gate every peer must
//! pass first: proving it is on the *same* network (see [`crate::genesis`]).
//! It also enforces an **anti-eclipse** diversity rule — no single [`SubnetId`]
//! may hold more than [`DiscoveryConfig::max_peers_per_subnet`] peers ([`Admit`])
//! — so one operator cannot fill the peer set and own our view of the network.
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

/// An anti-eclipse network bucket: peers sharing one are, by assumption,
/// controlled by a single operator — or share a single outage domain. The
/// transport derives it from a peer's address (IPv4 `/24`, IPv6 `/48`); callers
/// that hold no address (a bare DHT provider record) pass `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SubnetId(pub u64);

/// The outcome of trying to admit a peer under the diversity policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admit {
    /// The peer is now connected (it was new).
    Added,
    /// The peer was already connected.
    Known,
    /// Refused: the peer's subnet already holds
    /// [`DiscoveryConfig::max_peers_per_subnet`] peers — the anti-eclipse rule.
    SubnetFull,
    /// Refused: the peer set is at [`DiscoveryConfig::max_peers`].
    Full,
}

/// Knobs for the discovery process.
#[derive(Clone, Debug)]
pub struct DiscoveryConfig {
    /// The network this node insists on joining.
    pub network_id: NetworkId,
    /// Upper bound on simultaneous peers.
    pub max_peers: usize,
    /// Upper bound on peers sharing one [`SubnetId`] — the anti-eclipse cap.
    /// `0` disables the per-subnet cap.
    pub max_peers_per_subnet: usize,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            network_id: GenesisSpec::mainnet().network_id,
            max_peers: 64,
            max_peers_per_subnet: 8,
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
    subnet_of: BTreeMap<NodeId, SubnetId>,
    by_subnet: BTreeMap<SubnetId, usize>,
}

impl DiscoveryService {
    /// Create a discovery service for `config`.
    #[must_use]
    pub fn new(config: DiscoveryConfig) -> Self {
        Self {
            config,
            directory: PeerDirectory::new(),
            connected: BTreeSet::new(),
            subnet_of: BTreeMap::new(),
            by_subnet: BTreeMap::new(),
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

    /// Add a peer, honouring the peer cap only. Returns `true` if it was new.
    ///
    /// Use this when the peer's address (and so its [`SubnetId`]) is unknown;
    /// [`admit`](Self::admit) is the diversity-aware form.
    pub fn connect(&mut self, peer: NodeId) -> bool {
        matches!(self.admit(peer, None), Admit::Added)
    }

    /// Admit `peer`, optionally placing it in `subnet`, under both the global
    /// peer cap and the per-subnet cap.
    ///
    /// Refusing a peer whose subnet is already saturated is the **anti-eclipse**
    /// rule: it stops one operator — or one routing accident — from filling the
    /// peer set and grooming our entire view of the network. A peer with no
    /// known subnet (`None`) is subject only to the global cap.
    ///
    /// A refusal is deliberate and non-fatal: callers keep the peer *known* in
    /// [`directory`](Self::directory) for routing, they just do not hold an open
    /// connection to it.
    pub fn admit(&mut self, peer: NodeId, subnet: Option<SubnetId>) -> Admit {
        if self.connected.contains(&peer) {
            return Admit::Known;
        }
        if let Some(subnet) = subnet {
            let held = self.by_subnet.get(&subnet).copied().unwrap_or(0);
            if self.config.max_peers_per_subnet != 0 && held >= self.config.max_peers_per_subnet {
                return Admit::SubnetFull;
            }
        }
        if self.connected.len() >= self.config.max_peers {
            return Admit::Full;
        }
        self.connected.insert(peer);
        if let Some(subnet) = subnet {
            self.subnet_of.insert(peer, subnet);
            *self.by_subnet.entry(subnet).or_default() += 1;
        }
        Admit::Added
    }

    /// Evict `peer` from the connected set (peer eviction). Returns whether it
    /// was connected, and frees a slot in both the global and per-subnet caps so
    /// a more diverse peer can take its place.
    pub fn disconnect(&mut self, peer: NodeId) -> bool {
        if !self.connected.remove(&peer) {
            return false;
        }
        if let Some(subnet) = self.subnet_of.remove(&peer) {
            if let Some(held) = self.by_subnet.get_mut(&subnet) {
                *held = held.saturating_sub(1);
                if *held == 0 {
                    self.by_subnet.remove(&subnet);
                }
            }
        }
        true
    }

    /// The subnet `peer` was admitted into, if known.
    #[must_use]
    pub fn subnet_of(&self, peer: NodeId) -> Option<SubnetId> {
        self.subnet_of.get(&peer).copied()
    }

    /// How many connected peers currently share `subnet`.
    #[must_use]
    pub fn subnet_peers(&self, subnet: SubnetId) -> usize {
        self.by_subnet.get(&subnet).copied().unwrap_or(0)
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
    fn the_per_subnet_cap_refuses_an_eclipse() {
        let mut svc = DiscoveryService::new(DiscoveryConfig {
            max_peers: 64,
            max_peers_per_subnet: 2,
            ..DiscoveryConfig::default()
        });
        let subnet = SubnetId(0x7f000001);

        // Two peers from one subnet are admitted; the third is refused.
        assert_eq!(svc.admit(node(1), Some(subnet)), Admit::Added);
        assert_eq!(svc.admit(node(2), Some(subnet)), Admit::Added);
        assert_eq!(svc.admit(node(3), Some(subnet)), Admit::SubnetFull);
        assert_eq!(svc.peer_count(), 2);
        assert_eq!(svc.subnet_peers(subnet), 2);
        assert_eq!(svc.subnet_of(node(1)), Some(subnet));

        // A peer from a different subnet still gets in — diversity is the point.
        assert_eq!(svc.admit(node(4), Some(SubnetId(0x7f000002))), Admit::Added);
        assert_eq!(svc.peer_count(), 3);
    }

    #[test]
    fn a_disconnect_frees_both_caps() {
        let mut svc = DiscoveryService::new(DiscoveryConfig {
            max_peers: 1,
            max_peers_per_subnet: 1,
            ..DiscoveryConfig::default()
        });
        let subnet = SubnetId(7);
        assert_eq!(svc.admit(node(1), Some(subnet)), Admit::Added);
        // Global cap of 1 is now full for a peer in another subnet...
        assert_eq!(svc.admit(node(2), Some(SubnetId(8))), Admit::Full);

        // ...until we evict node(1), which frees its slot and its subnet count.
        assert!(svc.disconnect(node(1)));
        assert!(!svc.disconnect(node(1)));
        assert_eq!(svc.subnet_peers(subnet), 0);
        assert_eq!(svc.subnet_of(node(1)), None);
        assert_eq!(svc.admit(node(2), Some(SubnetId(8))), Admit::Added);
    }

    #[test]
    fn a_peer_with_no_subnet_is_gated_only_by_the_global_cap() {
        let mut svc = DiscoveryService::new(DiscoveryConfig {
            max_peers: 2,
            max_peers_per_subnet: 1,
            ..DiscoveryConfig::default()
        });
        // `connect` (and so the unknown-subnet path) ignores the per-subnet cap.
        assert!(svc.connect(node(1)));
        assert!(svc.connect(node(2)));
        assert!(!svc.connect(node(3)));
        assert_eq!(svc.peer_count(), 2);

        // Re-admitting a connected peer is idempotent.
        assert_eq!(svc.admit(node(1), None), Admit::Known);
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
