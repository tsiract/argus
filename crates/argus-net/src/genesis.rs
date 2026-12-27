//! Network identity and the genesis record.
//!
//! Before a node can exchange a single byte with anyone, it must answer two
//! questions: *which* network am I on, and *where* do I start? [`NetworkId`]
//! answers the first (a hash over the network name, the wire protocol version,
//! and the genesis seed, so a fork or a test net can never be confused with
//! mainnet), and [`GenesisSpec`] answers the second (the seed addresses, DNS
//! seeds, and the very first committed snapshot to sync from).
//!
//! This mirrors how a crypto node pins a chain id + genesis block hash: the
//! identity is *derived*, published out of band once, and then self-verifying
//! forever after.

use serde::{Deserialize, Serialize};

use argus_core::crypto::Hash;

/// A stable, self-certifying identity for a network (chain).
///
/// Two peers whose [`NetworkId`]s differ will refuse to talk, which is what
/// keeps a hostile fork from poisoning a node's peer set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NetworkId(pub Hash);

impl NetworkId {
    /// Derive a network id from its human name, the wire protocol version, and
    /// the genesis seed string. Any difference — even a typo in the name —
    /// yields a completely different identity.
    #[must_use]
    pub fn derive(name: &str, protocol_version: u32, genesis_seed: &str) -> Self {
        let mut buf = Vec::with_capacity(name.len() + genesis_seed.len() + 8);
        buf.extend_from_slice(name.as_bytes());
        buf.push(0);
        buf.extend_from_slice(&protocol_version.to_le_bytes());
        buf.push(0);
        buf.extend_from_slice(genesis_seed.as_bytes());
        Self(Hash::of(&buf))
    }

    /// Short human-readable form (first 8 bytes of the hash, hex).
    #[must_use]
    pub fn short(&self) -> String {
        hex::encode(&self.0.0[..8])
    }
}

impl std::fmt::Display for NetworkId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "net:{}", self.short())
    }
}

/// The published genesis record: everything a brand-new client needs to sync.
///
/// It is the single document a new node must obtain out of band (bundled with
/// the binary, pinned in DNS, or fetched from any seed). Once it has this, all
/// further trust is derived, not assumed.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GenesisSpec {
    /// Human-readable network name (`argus-mainnet`).
    pub name: String,
    /// Wire protocol version this network speaks.
    pub protocol_version: u32,
    /// Derived identity; must equal `NetworkId::derive(name, .., seed)`.
    pub network_id: NetworkId,
    /// Direct multiaddrs of the founding seed nodes.
    pub seeds: Vec<String>,
    /// DNS hostnames that resolve to seed multiaddrs (the DNS-seed mechanism,
    /// so seeds can rotate without shipping a new genesis file).
    pub dns_seeds: Vec<String>,
    /// Content hash of the first committed index snapshot — the starting point
    /// every sync begins from.
    pub root_snapshot: Hash,
    /// Hash of the genesis block (founding stake distribution + parameters).
    pub genesis_block: Hash,
    /// Shard count, fixed at genesis so term→shard placement is globally agreed.
    ///
    /// Frozen at [`argus_core::MAINNET_SHARD_COUNT`] for the canonical network;
    /// a `u32` so the `2^16` count is representable (shard ids stay `u16`).
    pub shard_count: u32,
}

impl GenesisSpec {
    /// The canonical mainnet genesis for this build of Argus.
    #[must_use]
    pub fn mainnet() -> Self {
        const NAME: &str = "argus-mainnet";
        const SEED: &str = "argus://genesis/2026-01-01";
        Self {
            name: NAME.to_owned(),
            protocol_version: argus_core::PROTOCOL_VERSION,
            network_id: NetworkId::derive(NAME, argus_core::PROTOCOL_VERSION, SEED),
            seeds: vec![
                "/dns4/seed1.argus.network/udp/4001/quic-v1".to_owned(),
                "/dns4/seed2.argus.network/udp/4001/quic-v1".to_owned(),
            ],
            dns_seeds: vec!["_argus._udp.seed.argus.network".to_owned()],
            root_snapshot: Hash::of(b"argus-mainnet:root-snapshot"),
            genesis_block: Hash::of(b"argus-mainnet:genesis-block"),
            shard_count: argus_core::MAINNET_SHARD_COUNT,
        }
    }

    /// A throwaway single-box network for local development and tests, with no
    /// seeds and a distinct identity.
    #[must_use]
    pub fn local(name: &str) -> Self {
        const SEED: &str = "argus://local";
        Self {
            name: name.to_owned(),
            protocol_version: argus_core::PROTOCOL_VERSION,
            network_id: NetworkId::derive(name, argus_core::PROTOCOL_VERSION, SEED),
            seeds: Vec::new(),
            dns_seeds: Vec::new(),
            root_snapshot: Hash::of(name.as_bytes()),
            genesis_block: Hash::of(name.as_bytes()),
            shard_count: argus_core::LOCAL_SHARD_COUNT,
        }
    }

    /// Whether a peer's advertised network id matches ours.
    #[must_use]
    pub fn accepts(&self, other: NetworkId) -> bool {
        self.network_id == other
    }

    /// Every seed address (direct seeds followed by DNS seeds).
    #[must_use]
    pub fn all_seeds(&self) -> Vec<String> {
        let mut all = self.seeds.clone();
        all.extend(self.dns_seeds.iter().cloned());
        all
    }
}

impl Default for GenesisSpec {
    fn default() -> Self {
        Self::mainnet()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_deterministic_and_sensitive() {
        let a = NetworkId::derive("argus-mainnet", 1, "seed-a");
        let b = NetworkId::derive("argus-mainnet", 1, "seed-a");
        let c = NetworkId::derive("argus-mainnet", 1, "seed-b");
        let d = NetworkId::derive("argus-mainnet", 2, "seed-a");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
        assert_eq!(a.short().len(), 16);
    }

    #[test]
    fn mainnet_rejects_foreign_networks() {
        let mainnet = GenesisSpec::mainnet();
        assert!(mainnet.accepts(mainnet.network_id));
        let local = GenesisSpec::local("dev");
        assert!(!mainnet.accepts(local.network_id));
        assert!(!mainnet.all_seeds().is_empty());
    }
}
