//! Node configuration.
//!
//! Configuration is a plain struct loaded from a single TOML/JSON file or the
//! environment (flat `ARGUS_*` variables, single-underscore separated — nested
//! double-underscore paths are deliberately avoided).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::{ArgusError, BOOTSTRAP_MIN_COMMITTEE_SIZE, REPUTATION_COMMITTEE_SIZE, Result};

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

    /// The next phase up the ramp, or `self` if already matured.
    ///
    /// The ramp is strictly monotone — `Genesis → Growth → Mature` — and
    /// **never shrinks the committee**, which is what keeps soundness from
    /// regressing as the network grows.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Genesis => Self::Growth,
            Self::Growth => Self::Mature,
            Self::Mature => Self::Mature,
        }
    }

    /// Advance one step if `state` meets the ramp's trigger for this phase.
    ///
    /// Transitions move **one step at a time**: a Genesis network that already
    /// looks mature still passes through Growth on a later epoch, so the
    /// quorum widening is observed and testable rather than skipped.
    ///
    /// A **hard floor** binds regardless of the configured [`PhaseRamp`]: the
    /// network may not advance to a phase whose committee it cannot staff
    /// (`target.committee_size()`, itself floored by
    /// [`BOOTSTRAP_MIN_COMMITTEE_SIZE`]).
    #[must_use]
    pub fn advance(self, state: &NetworkState, ramp: &PhaseRamp) -> Self {
        let (trigger, target) = match self {
            Self::Genesis => (ramp.genesis_to_growth, Self::Growth),
            Self::Growth => (ramp.growth_to_mature, Self::Mature),
            Self::Mature => return Self::Mature,
        };
        let floor = target.committee_size().max(BOOTSTRAP_MIN_COMMITTEE_SIZE);
        if state.independent_staked_peers >= floor && trigger.is_met(state) {
            target
        } else {
            self
        }
    }
}

/// Minimum stake (micro-OBOL) a single peer is expected to bring, used to turn
/// a peer-count threshold into a total-stake threshold. `100 OBOL`.
pub const MIN_STAKE_PER_PEER_MICRO: i64 = 100 * 1_000_000;

/// Consecutive stable epochs required before Genesis advances to Growth.
pub const GROWTH_STABLE_EPOCHS: u64 = 8;

/// Consecutive stable epochs required before Growth advances to Mature.
pub const MATURE_STABLE_EPOCHS: u64 = 16;

/// The observable network state a phase transition is judged against.
///
/// Deliberately uses **independent** staked peers (not a raw address count) so
/// one operator wearing many masks cannot trigger a transition, and a
/// **stability** window so a transient spike cannot either (see
/// `docs/bootstrap/cold-start.md §3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct NetworkState {
    /// Distinct, staked peers not believed to share an operator.
    pub independent_staked_peers: usize,
    /// Total stake across those peers, in micro-OBOL.
    pub total_stake_micro: i64,
    /// Consecutive epochs the thresholds have held.
    pub stable_epochs: u64,
}

/// The observable thresholds a single phase advance requires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhaseTrigger {
    /// Minimum independent staked peers.
    pub min_independent_peers: usize,
    /// Minimum total stake, in micro-OBOL.
    pub min_total_stake_micro: i64,
    /// Minimum consecutive stable epochs.
    pub min_stable_epochs: u64,
}

impl PhaseTrigger {
    /// Whether `state` clears every threshold in this trigger.
    #[must_use]
    pub fn is_met(&self, state: &NetworkState) -> bool {
        state.independent_staked_peers >= self.min_independent_peers
            && state.total_stake_micro >= self.min_total_stake_micro
            && state.stable_epochs >= self.min_stable_epochs
    }
}

/// The phase ramp's thresholds, one per transition.
///
/// These are governance parameters; [`Default`] encodes the proposed values
/// from `docs/bootstrap/cold-start.md §3`, while the hard floors live in
/// [`BootstrapPhase::advance`] as constants so a mis-set ramp cannot advance
/// the network into a committee it cannot staff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhaseRamp {
    /// Genesis → Growth thresholds.
    pub genesis_to_growth: PhaseTrigger,
    /// Growth → Mature thresholds.
    pub growth_to_mature: PhaseTrigger,
}

impl Default for PhaseRamp {
    fn default() -> Self {
        let growth_peers = BootstrapPhase::Growth.committee_size();
        let mature_peers = BootstrapPhase::Mature.committee_size();
        Self {
            genesis_to_growth: PhaseTrigger {
                min_independent_peers: growth_peers,
                min_total_stake_micro: growth_peers as i64 * MIN_STAKE_PER_PEER_MICRO,
                min_stable_epochs: GROWTH_STABLE_EPOCHS,
            },
            growth_to_mature: PhaseTrigger {
                min_independent_peers: mature_peers,
                min_total_stake_micro: mature_peers as i64 * MIN_STAKE_PER_PEER_MICRO,
                min_stable_epochs: MATURE_STABLE_EPOCHS,
            },
        }
    }
}

/// Per-instance resource caps.
///
/// A hoster can size **disk** through `storage_capacity_bytes`; this is the other
/// half — the CPU and concurrency a single instance is allowed to consume, so one
/// operator running many hosters on one box can bound each one instead of letting
/// them compete for the whole machine.
///
/// Every cap is **enforced, not advisory**: `cpu_threads` sizes the node's runtime
/// worker pool and `max_concurrent_requests` bounds in-flight request handling.
/// `gpu` is a **toggle only** — there is no GPU compute in the tree yet; it records
/// intent so enabling it later is a config change, not a schema change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourceLimits {
    /// Worker threads for the node runtime. `0` means "all available cores".
    pub cpu_threads: usize,
    /// Ceiling on concurrently-served requests. `0` means "unlimited".
    pub max_concurrent_requests: usize,
    /// Whether GPU assistance is enabled. A toggle only today — no GPU compute
    /// ships yet, so a set flag changes nothing but the operator's stated intent.
    pub gpu: bool,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            // Unpinned CPU: use every core the box offers.
            cpu_threads: 0,
            // A real default ceiling, so a node is never unbounded by accident;
            // `0` opts into "unlimited" explicitly.
            max_concurrent_requests: 256,
            gpu: false,
        }
    }
}

impl ResourceLimits {
    /// Worker threads to give the runtime, or `None` to let tokio size it
    /// (one worker per available core).
    #[must_use]
    pub fn worker_threads(&self) -> Option<usize> {
        (self.cpu_threads > 0).then_some(self.cpu_threads)
    }

    /// The concurrency ceiling on in-flight requests, or `None` for unlimited.
    #[must_use]
    pub fn request_ceiling(&self) -> Option<usize> {
        (self.max_concurrent_requests > 0).then_some(self.max_concurrent_requests)
    }
}

/// Root configuration for any Argus process.
///
/// `#[serde(default)]` lets a config file supply only the keys it wants to
/// override — every omitted field falls back to [`Default`] — so a small
/// partial TOML/JSON file is valid and merges cleanly with the defaults.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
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
    /// Per-instance CPU / concurrency / GPU caps.
    pub resources: ResourceLimits,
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
            resources: ResourceLimits::default(),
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

    /// Parse a [`NodeConfig`] from a TOML document.
    ///
    /// Omitted fields fall back to [`Default`], so a partial document is valid
    /// — the caller overlays flags/environment over whatever it returns.
    ///
    /// # Errors
    /// [`ArgusError::Codec`] if the document is not valid TOML or does not
    /// match the schema.
    pub fn from_toml(document: &str) -> Result<Self> {
        toml::from_str(document).map_err(|e| ArgusError::Codec(format!("toml: {e}")))
    }

    /// Parse a [`NodeConfig`] from a JSON document.
    ///
    /// Omitted fields fall back to [`Default`], so a partial document is valid.
    ///
    /// # Errors
    /// [`ArgusError::Codec`] if the document is not valid JSON or does not
    /// match the schema.
    pub fn from_json(document: &str) -> Result<Self> {
        serde_json::from_str(document).map_err(|e| ArgusError::Codec(format!("json: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mature_ready() -> NetworkState {
        let ramp = PhaseRamp::default();
        NetworkState {
            independent_staked_peers: ramp.growth_to_mature.min_independent_peers,
            total_stake_micro: ramp.growth_to_mature.min_total_stake_micro,
            stable_epochs: ramp.growth_to_mature.min_stable_epochs,
        }
    }

    #[test]
    fn genesis_cannot_skip_a_phase() {
        let ramp = PhaseRamp::default();
        // A state that would satisfy even the Mature trigger still only moves
        // one rung: Genesis → Growth.
        let state = mature_ready();
        assert_eq!(
            BootstrapPhase::Genesis.advance(&state, &ramp),
            BootstrapPhase::Growth
        );
        assert_eq!(
            BootstrapPhase::Growth.advance(&state, &ramp),
            BootstrapPhase::Mature
        );
        // Mature is absorbing.
        assert_eq!(
            BootstrapPhase::Mature.advance(&state, &ramp),
            BootstrapPhase::Mature
        );
    }

    #[test]
    fn below_thresholds_the_phase_holds() {
        let ramp = PhaseRamp::default();
        let thin = NetworkState {
            independent_staked_peers: 2,
            total_stake_micro: 1,
            stable_epochs: 0,
        };
        assert_eq!(
            BootstrapPhase::Genesis.advance(&thin, &ramp),
            BootstrapPhase::Genesis
        );

        // Right peers and stake, but not yet stable long enough.
        let jumpy = NetworkState {
            independent_staked_peers: ramp.genesis_to_growth.min_independent_peers,
            total_stake_micro: ramp.genesis_to_growth.min_total_stake_micro,
            stable_epochs: ramp.genesis_to_growth.min_stable_epochs - 1,
        };
        assert_eq!(
            BootstrapPhase::Genesis.advance(&jumpy, &ramp),
            BootstrapPhase::Genesis
        );
    }

    #[test]
    fn the_hard_floor_binds_even_a_permissive_ramp() {
        // A ramp that asks for a single peer and no stake still cannot advance
        // Growth → Mature without enough peers to staff a 15-member committee.
        let lax = PhaseRamp {
            genesis_to_growth: PhaseTrigger {
                min_independent_peers: 1,
                min_total_stake_micro: 0,
                min_stable_epochs: 0,
            },
            growth_to_mature: PhaseTrigger {
                min_independent_peers: 1,
                min_total_stake_micro: 0,
                min_stable_epochs: 0,
            },
        };
        let understaffed = NetworkState {
            independent_staked_peers: BootstrapPhase::Mature.committee_size() - 1,
            total_stake_micro: i64::MAX,
            stable_epochs: u64::MAX,
        };
        assert_eq!(
            BootstrapPhase::Growth.advance(&understaffed, &lax),
            BootstrapPhase::Growth,
            "the committee-size floor outranks a permissive ramp"
        );
    }

    #[test]
    fn a_partial_toml_document_fills_from_defaults() {
        let config = NodeConfig::from_toml("phase = \"growth\"\nstorage_capacity_bytes = 1024\n")
            .expect("valid partial toml");
        assert_eq!(config.phase, BootstrapPhase::Growth);
        assert_eq!(config.storage_capacity_bytes, 1024);
        // Untouched fields equal the defaults.
        assert_eq!(config.roles, NodeConfig::default().roles);
        assert_eq!(config.data_dir, NodeConfig::default().data_dir);
        assert_eq!(config.effective_committee_size(), 7);
    }

    #[test]
    fn a_partial_json_document_fills_from_defaults() {
        let config = NodeConfig::from_json(r#"{ "phase": "mature", "stake_micro": 500 }"#)
            .expect("valid partial json");
        assert_eq!(config.phase, BootstrapPhase::Mature);
        assert_eq!(config.stake_micro, 500);
        assert_eq!(config.effective_committee_size(), 15);
    }

    #[test]
    fn a_malformed_document_is_a_codec_error() {
        assert!(NodeConfig::from_toml("this is not = = toml").is_err());
        assert!(NodeConfig::from_json("{ not json }").is_err());
    }

    #[test]
    fn a_partial_resources_section_merges_with_defaults() {
        let config = NodeConfig::from_toml(
            "storage_capacity_bytes = 1024\n\n[resources]\ncpu_threads = 2\ngpu = true\n",
        )
        .expect("valid partial toml");
        assert_eq!(config.resources.cpu_threads, 2);
        assert!(config.resources.gpu);
        // The omitted key falls back to the default ceiling.
        assert_eq!(
            config.resources.max_concurrent_requests,
            ResourceLimits::default().max_concurrent_requests
        );
        assert_eq!(
            config.resources,
            ResourceLimits {
                cpu_threads: 2,
                max_concurrent_requests: ResourceLimits::default().max_concurrent_requests,
                gpu: true,
            }
        );
    }

    #[test]
    fn an_omitted_resources_section_fills_from_defaults() {
        let config = NodeConfig::from_json(r#"{ "phase": "growth" }"#).expect("valid partial json");
        assert_eq!(config.resources, ResourceLimits::default());
    }

    #[test]
    fn zero_means_dont_pin_the_cap() {
        let unpinned = ResourceLimits {
            cpu_threads: 0,
            max_concurrent_requests: 0,
            gpu: false,
        };
        assert_eq!(unpinned.worker_threads(), None);
        assert_eq!(unpinned.request_ceiling(), None);

        let pinned = ResourceLimits {
            cpu_threads: 4,
            max_concurrent_requests: 64,
            gpu: true,
        };
        assert_eq!(pinned.worker_threads(), Some(4));
        assert_eq!(pinned.request_ceiling(), Some(64));
    }

    #[test]
    fn json_round_trips_through_serde() {
        let original = NodeConfig::default();
        let encoded = serde_json::to_string(&original).expect("serialize");
        let decoded = NodeConfig::from_json(&encoded).expect("deserialize");
        assert_eq!(decoded.phase, original.phase);
        assert_eq!(decoded.roles, original.roles);
        assert_eq!(decoded.data_dir, original.data_dir);
    }
}
