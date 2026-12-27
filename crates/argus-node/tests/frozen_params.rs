//! Frozen v1 protocol parameters — the **pinning test** for `WHITEPAPER.md §15`.
//!
//! A protocol constant is only "frozen" if a silent change to it is a **hard
//! failure**, not a quiet fork. This test asserts every value in the frozen v1
//! set against the literal the white paper publishes, so changing a constant in
//! code without also amending the paper turns CI red — and vice versa, the paper
//! cannot drift from the shipped constants unnoticed.
//!
//! It lives in `argus-node` because that is the one crate that depends on the
//! whole workspace, so the whole set can be pinned from a single place. Each
//! value stays defined in the crate that owns it (no duplicated source of
//! truth); this file only pins the values.

use argus_consensus::{QUORUM_FRACTION, SEED_PRIVILEGE_STAKE};
use argus_core::config::{GROWTH_STABLE_EPOCHS, MATURE_STABLE_EPOCHS, MIN_STAKE_PER_PEER_MICRO};
use argus_core::time::EPOCH_SECS;
use argus_core::{
    BOOTSTRAP_MIN_COMMITTEE_SIZE, LOCAL_SHARD_COUNT, MAINNET_SHARD_COUNT, PROTOCOL_VERSION,
    REPUTATION_COMMITTEE_SIZE,
};
use argus_econ::faucet::{DEFAULT_CLAIM_COOLDOWN_EPOCHS, DEFAULT_DRIP_MICRO};
use argus_econ::genesis::{GENESIS_ALLOCATION_MICRO, GenesisAllocation, GenesisBucket};
use argus_econ::meter::V1_RATES;
use argus_econ::token::{
    GENESIS_EPOCH_SUBSIDY_MICRO, HALVING_INTERVAL_EPOCHS, MATURE_TAIL_DIVISOR, MICRO_PER_OBOL,
    TOTAL_SUPPLY_MICRO,
};
use argus_index::DEFAULT_REPLICAS_PER_SHARD;
use argus_net::GenesisSpec;
use argus_query::site::PAGE_WEIGHT;
use argus_reputation::DEFAULT_DECAY;
use argus_reputation::ticket::{DEFAULT_TICKET_DIFFICULTY_BITS, MIN_ANSWER_STAKE_MICRO};
use argus_storage::ErasureConfig;

/// Wire identity, committee ramp, shard space, and epoch window.
#[test]
fn core_protocol_parameters_are_frozen() {
    assert_eq!(PROTOCOL_VERSION, 1, "whitepaper §15: wire version");
    assert_eq!(
        REPUTATION_COMMITTEE_SIZE, 15,
        "whitepaper §14/§15: mature committee size"
    );
    assert_eq!(
        BOOTSTRAP_MIN_COMMITTEE_SIZE, 3,
        "whitepaper §14/§15: genesis committee size"
    );
    assert_eq!(
        MAINNET_SHARD_COUNT,
        1 << 16,
        "whitepaper §5.3/§15: S = 2^16 term shards"
    );
    assert_eq!(
        LOCAL_SHARD_COUNT, 16,
        "a throwaway local network is not part of the frozen set, but is pinned"
    );
    assert_eq!(EPOCH_SECS, 600, "whitepaper §15: 600 s commit window");
}

/// The genesis record must carry the frozen shard count and wire version.
#[test]
fn genesis_carries_the_frozen_parameters() {
    let mainnet = GenesisSpec::mainnet();
    assert_eq!(mainnet.protocol_version, PROTOCOL_VERSION);
    assert_eq!(mainnet.shard_count, MAINNET_SHARD_COUNT);
    assert_eq!(GenesisSpec::local("dev").shard_count, LOCAL_SHARD_COUNT);
}

/// Bootstrap ramp thresholds and the per-peer stake floor.
#[test]
fn bootstrap_ramp_parameters_are_frozen() {
    assert_eq!(
        MIN_STAKE_PER_PEER_MICRO,
        100 * 1_000_000,
        "100 OBOL per peer"
    );
    assert_eq!(GROWTH_STABLE_EPOCHS, 8, "Genesis → Growth stability window");
    assert_eq!(MATURE_STABLE_EPOCHS, 16, "Growth → Mature stability window");
}

/// OBOL supply, denomination, and emission schedule.
#[test]
fn economic_parameters_are_frozen() {
    assert_eq!(MICRO_PER_OBOL, 1_000_000, "whitepaper §15: µ per OBOL");
    assert_eq!(
        TOTAL_SUPPLY_MICRO,
        1_000_000_000 * MICRO_PER_OBOL,
        "whitepaper §15: 1e9 OBOL total supply"
    );
    assert_eq!(GENESIS_EPOCH_SUBSIDY_MICRO, 5_000 * MICRO_PER_OBOL);
    assert_eq!(HALVING_INTERVAL_EPOCHS, 4_000_000);
    assert_eq!(MATURE_TAIL_DIVISOR, 1_000_000);
}

/// Erasure layout and shard replication.
#[test]
fn storage_and_placement_parameters_are_frozen() {
    let erasure = ErasureConfig::default();
    assert_eq!(erasure.data_shards, 10, "whitepaper §15: RS 10 data shards");
    assert_eq!(
        erasure.parity_shards, 4,
        "whitepaper §15: RS 4 parity shards"
    );
    assert_eq!(erasure.total(), 14);
    assert_eq!(DEFAULT_REPLICAS_PER_SHARD, 3);
}

/// Quorum, bootstrap seed weight, and Sybil pricing.
#[test]
fn consensus_and_identity_parameters_are_frozen() {
    assert_eq!(QUORUM_FRACTION, 2.0 / 3.0, "whitepaper §15: ⅔ stake quorum");
    assert_eq!(SEED_PRIVILEGE_STAKE, 1_000);
    assert_eq!(MIN_ANSWER_STAKE_MICRO, 10 * 1_000_000, "10 OBOL to answer");
    assert_eq!(
        DEFAULT_TICKET_DIFFICULTY_BITS, 16,
        "2^16 registration hashes"
    );
}

/// Ranking and reputation tuning.
#[test]
fn ranking_parameters_are_frozen() {
    assert_eq!(PAGE_WEIGHT, 0.65, "page-vs-site quality blend");
    assert_eq!(DEFAULT_DECAY, 0.9, "per-epoch reputation retention");
}

/// Economy-bootstrap parameters (P4): the genesis allocation, the testnet
/// faucet, and the settled rate card.
#[test]
fn economy_bootstrap_parameters_are_frozen() {
    // Genesis allocation: 20% of supply, spread over five buckets that sum to it.
    assert_eq!(
        GENESIS_ALLOCATION_MICRO,
        200_000_000 * MICRO_PER_OBOL,
        "whitepaper §15: 20% of supply minted at genesis"
    );
    let allocation = GenesisAllocation::standard();
    assert_eq!(allocation.total().0, GENESIS_ALLOCATION_MICRO);
    let bps: u32 = GenesisBucket::ALL.iter().map(|b| b.share_bps()).sum();
    assert_eq!(bps, 10_000, "bucket shares sum to 100%");
    assert_eq!(
        allocation.amount(GenesisBucket::Faucet).whole(),
        40_000_000,
        "the faucet bucket holds 20% of the genesis allocation"
    );

    // Faucet: one drip = the per-peer join floor; a 24-epoch cooldown.
    assert_eq!(DEFAULT_DRIP_MICRO, MIN_STAKE_PER_PEER_MICRO);
    assert_eq!(DEFAULT_CLAIM_COOLDOWN_EPOCHS, 24);

    // The settled storage-vs-retrieval rate card (P4).
    assert_eq!(V1_RATES.storage_per_byte, 1, "1 µOBOL per byte per epoch");
    assert_eq!(V1_RATES.retrieval_per_unit, 10, "10 µOBOL per served unit");
    assert_eq!(V1_RATES.crawl_per_doc, 100, "100 µOBOL per accepted crawl");
}
