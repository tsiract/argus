//! Node configuration.
//!
//! Configuration is a plain struct loaded from a single TOML/JSON file or the
//! environment (flat `ARGUS_*` variables, single-underscore separated — nested
//! double-underscore paths are deliberately avoided).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::REPUTATION_COMMITTEE_SIZE;

/// Which roles this process performs. A node may hold several.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Fetches and signs web documents, feeds the index.
    Crawler,
    /// Stores index shards and content, answers retrieval.
    Hoster,
    /// Answers queries by fanning out to hosters and re-ranking.
    Query,
    /// Votes on snapshots, slashing, and settlement.
    Validator,
}

impl Role {
    /// Parse a role from a config/user string.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Crawler => "crawler",
            Self::Hoster => "hoster",
            Self::Query => "query",
            Self::Validator => "validator",
        }
    }
}

/// How mature the network is, which changes quorum and incentive parameters.
///
/// This exists to answer the cold-start problem head-on: with few peers, a
/// 15-of-15 committee is impossible, so the network runs in a degraded-trust,
/// higher-subsidy mode until it reaches escape velocity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BootstrapPhase {
    /// Few peers; trusted seed validators, small quorums, heavy subsidies.
    #[default]
    Genesis,
    /// Growing; quorum ramps toward target, subsidies taper.
    Growth,
    /// Mature; full committee size, market-rate economics, no privileges.
    Mature,
}

impl BootstrapPhase {
    /// The committee size this phase targets.
    #[must_use]
    pub fn committee_size(self) -> usize {
        match self {
            Self::Genesis => crate::BOOTSTRAP_MIN_COMMITTEE_SIZE,
            Self::Growth => REPUTATION_COMMITTEE_SIZE / 2,
            Self::Mature => REPUTATION_COMMITTEE_SIZE,
        }
    }
}

/// Root configuration for any Argus process.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeConfig {
    /// Roles this node performs.
    pub roles: Vec<Role>,
    /// Where node data (shards, blobs, ledger, keys) lives.
    pub data_dir: PathBuf,
    /// P2P listen addresses (e.g. `/ip4/0.0.0.0/udp/4001/quic-v1`).
    pub listen: Vec<String>,
    /// Bootstrap/seed peers to dial on start.
    pub seeds: Vec<String>,
    /// Path to this node's signing key.
    pub key_path: PathBuf,
    /// Maximum bytes this hoster will store. `0` means "unlimited".
    pub storage_capacity_bytes: u64,
    /// Hard floor: refuse writes when free space drops below this (bytes).
    pub storage_reserve_bytes: u64,
    /// Target committee size override; `None` uses the phase default.
    pub committee_size: Option<usize>,
    /// Current network maturity phase.
    pub phase: BootstrapPhase,
    /// HTTP API bind address for AI-agent consumers (query role only).
    pub api_bind: Option<String>,
    /// Stake (in OBOL micro-units) this node commits as a hoster/validator.
    pub stake_micro: u64,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            roles: vec![Role::Hoster, Role::Query],
            data_dir: PathBuf::from("./argus-data"),
            listen: vec!["/ip4/0.0.0.0/udp/4001/quic-v1".into()],
            seeds: Vec::new(),
            key_path: PathBuf::from("./node.key"),
            storage_capacity_bytes: 64 * 1024 * 1024 * 1024,
            storage_reserve_bytes: 1024 * 1024 * 1024,
            committee_size: None,
            phase: BootstrapPhase::Genesis,
            api_bind: Some("127.0.0.1:8080".into()),
            stake_micro: 0,
        }
    }
}

impl NodeConfig {
    /// Effective committee size for this configuration.
    #[must_use]
    pub fn effective_committee_size(&self) -> usize {
        self.committee_size
            .unwrap_or_else(|| self.phase.committee_size())
    }

    /// Whether this node performs the given role.
    #[must_use]
    pub fn has_role(&self, role: Role) -> bool {
        self.roles.contains(&role)
    }
}
