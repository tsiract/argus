//! Cross-node determinism: for a fixed seed and a fixed candidate pool, every
//! independently-built node must select the byte-identical committee.
//!
//! This is the guard behind the design's claim that *every querier selects the
//! same committee for the same query*. A **committed test vector** locks the
//! current behaviour, so any change to the hash, the sampling math, or the
//! float formatting that would make two nodes disagree fails CI rather than
//! silently forking the network.

use argus_core::crypto::Hash;
use argus_core::ids::NodeId;
use argus_reputation::{Candidate, select_committee};

/// The seed the vectors below were frozen against.
const SEED: u64 = 0xA1B2_C3D4_E5F6_0718;

/// The committee `select_committee(pool(), 5, SEED)` returned when frozen.
/// Two nodes that agree on this list agree on who answers the query.
const GOLDEN_COMMITTEE: [&str; 5] = [
    "0606060606060606060606060606060606060606060606060606060606060606",
    "0404040404040404040404040404040404040404040404040404040404040404",
    "0202020202020202020202020202020202020202020202020202020202020202",
    "0707070707070707070707070707070707070707070707070707070707070707",
    "0505050505050505050505050505050505050505050505050505050505050505",
];

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// A fixed pool spanning a high-staker, a high-scorer, and a spread in between —
/// the shape a real candidate set takes when reputation and stake disagree.
fn pool() -> Vec<Candidate> {
    (0u8..8)
        .map(|n| Candidate {
            node: NodeId(Hash([n; 32])),
            score: 0.1 + f64::from(n) * 0.1,
            stake: 100 * (u64::from(n) + 1),
        })
        .collect()
}

#[test]
fn committee_is_identical_across_independent_nodes() {
    // Node A and node B each build their *own* pool from scratch; the output
    // must still be byte-identical, and must match the committed vector.
    let a = select_committee(&pool(), 5, SEED);
    let b = select_committee(&pool(), 5, SEED);
    assert_eq!(
        a, b,
        "two independently-built nodes disagreed on the committee"
    );

    let got: Vec<String> = a.iter().map(|n| hex(&n.0.0)).collect();
    assert_eq!(
        got, GOLDEN_COMMITTEE,
        "committee drifted from the frozen vector"
    );
}

#[test]
fn distinct_seeds_partition_the_pool() {
    // Determinism must not collapse into "always the same top-N": a different
    // seed yields a different committee for the same pool.
    let a = select_committee(&pool(), 5, SEED);
    let b = select_committee(&pool(), 5, SEED ^ 1);
    assert_ne!(a, b, "seed had no effect — selection is not seed-dependent");
}
