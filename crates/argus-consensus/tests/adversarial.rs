//! Phase-06 adversarial simulation — the "Reputation & Bootstrap" definition of
//! done, exercised end to end.
//!
//! Three independent attacks, three assertions, each mapping onto a claim the
//! white paper makes about a *growing* network:
//!
//! 1. **Committee capture.** A Byzantine/Sybil coalition holding less than ⅓ of
//!    the selection weight is drawn into committees by
//!    [`select_committee`] over thousands of epochs. It never once reaches the ⅔
//!    committee share a commit needs, and its representation tracks its true
//!    weight rather than being amplified — the "sampling, not top-N" mitigation.
//! 2. **Link farm.** A farmer builds the cheapest rank-manipulation structure —
//!    pages that link to a target and among one another to inflate its
//!    authority. It may win the *trust* term outright and still cannot move the
//!    top result, because the consumer re-ranks on the verifiable text and
//!    quality axes the farm cannot fabricate.
//! 3. **Slashing nets out.** A hoster that serves and is then caught in a
//!    provable fault is slashed its whole stake; the emission it can extract is
//!    strictly less than the stake it loses, so cheating is net-negative — while
//!    an honest hoster keeps its stake and is paid (no false positive).
//!
//! The economy never trusts an accusation: every fault here comes from a
//! deterministic proof check the protocol already performs.

use std::collections::{BTreeMap, BTreeSet};

use argus_consensus::{Committee, EpochLoop, Fault, QUORUM_FRACTION, Validator};
use argus_core::config::BootstrapPhase;
use argus_core::crypto::Hash;
use argus_core::ids::{NodeId, ShardId};
use argus_core::time::Epoch;
use argus_core::wire::Meter;
use argus_econ::Obol;
use argus_econ::meter::Rates;
use argus_query::{RankConfig, TrustConfig, TrustGraph, combined_score};
use argus_reputation::{Candidate, select_committee};

/// A distinct identity per ordinal (used for the many-node Sybil swarm).
fn node(n: u16) -> NodeId {
    NodeId(Hash::of(&n.to_le_bytes()))
}

/// Byzantine stake share of a selected committee.
fn byz_share(byz: &BTreeSet<NodeId>, stakes: &BTreeMap<NodeId, u64>, picked: &[NodeId]) -> f64 {
    let mut byz_stake = 0_u64;
    let mut total = 0_u64;
    for n in picked {
        let stake = stakes.get(n).copied().unwrap_or(0);
        total += stake;
        if byz.contains(n) {
            byz_stake += stake;
        }
    }
    if total == 0 {
        0.0
    } else {
        byz_stake as f64 / total as f64
    }
}

#[test]
fn a_sub_third_coalition_never_captures_a_committee() {
    // 20 honest hosters at 1000 stake, and a 200-identity Sybil swarm at 10 stake
    // each. The coalition's total weight is ~9 % of the pool — comfortably under
    // the ⅓ assumption committee safety rests on.
    let mut stakes = BTreeMap::new();
    let mut byz = BTreeSet::new();
    let mut pool = Vec::new();

    for i in 0..20u16 {
        let id = node(i);
        stakes.insert(id, 1_000);
        pool.push(Candidate {
            node: id,
            score: 1.0,
            stake: 1_000,
        });
    }
    for i in 20..220u16 {
        let id = node(i);
        stakes.insert(id, 10);
        byz.insert(id);
        pool.push(Candidate {
            node: id,
            score: 1.0,
            stake: 10,
        });
    }

    let coalition_weight = 200.0 * 10.0;
    let total_weight: f64 = pool.iter().map(|c| c.stake as f64).sum();
    let weight_share = coalition_weight / total_weight;
    assert!(
        weight_share < 1.0 / 3.0,
        "scenario must stay below ⅓ by weight, is {weight_share:.3}"
    );

    // ⅔ of a 15-member committee is 10 seats: a "capture" is that many (or more)
    // coalition members landing on one committee.
    let k = 15_usize;
    let quorum = QUORUM_FRACTION;

    let trials = 2_000_u64;
    let mut captures = 0_u32;
    let mut share_sum = 0.0_f64;
    for seed in 0..trials {
        let picked = select_committee(&pool, k, seed);
        let share = byz_share(&byz, &stakes, &picked);
        share_sum += share;
        if share >= quorum {
            captures += 1;
        }
    }

    assert_eq!(
        captures, 0,
        "a sub-⅓ coalition must never reach a ⅔ committee share"
    );
    let mean = share_sum / trials as f64;
    assert!(
        mean < 0.3,
        "coalition share must track its true weight ({weight_share:.3}), got {mean:.3}"
    );
}

#[test]
fn a_sub_third_coalition_cannot_carry_a_commit() {
    // The same coalition expressed as a validator set: ⅔ quorum is unreachable
    // for it alone, while the honest majority clears the bar.
    let mut validators = Vec::new();
    let mut honest_ids = Vec::new();
    let mut byz_ids = Vec::new();
    for i in 0..20u16 {
        let id = node(i);
        honest_ids.push(id);
        validators.push(Validator { id, stake: 1_000 });
    }
    for i in 20..28u16 {
        let id = node(i);
        byz_ids.push(id);
        validators.push(Validator { id, stake: 100 });
    }

    // 8 × 100 = 800 of a 20 800 total: far below the ceil(⅔ · total) quorum.
    let committee = Committee::new(validators, QUORUM_FRACTION);
    assert!(
        !committee.has_quorum(&byz_ids),
        "the coalition cannot finalize a commit on its own"
    );
    assert!(
        committee.has_quorum(&honest_ids),
        "the honest majority finalizes"
    );
}

/// The highest-scoring content hash under the client-side re-ranker.
fn top_result(sites: &[(Hash, f32, f32)], graph: &TrustGraph) -> Hash {
    let trust = graph.rank(&TrustConfig::default());
    let rank = RankConfig::default();
    sites
        .iter()
        .map(|(content, text, quality)| {
            (
                *content,
                combined_score(&rank, *text, trust.get(content), *quality),
            )
        })
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(content, _)| content)
        .expect("sites is non-empty")
}

#[test]
fn a_link_farm_cannot_move_the_top_result() {
    let good = Hash::of(b"authoritative-article");
    let farm_target = Hash::of(b"spam-landing");

    // The verifiable axes a farmer cannot fabricate: the honest page is both more
    // relevant to the query and better engineered. The (text + quality) gap of
    // 0.7 exceeds the entire possible trust swing (trust_weight · 1.0 = 0.5), so
    // no amount of link authority can overturn it.
    let sites = [(good, 1.0_f32, 1.0_f32), (farm_target, 0.75_f32, 0.25_f32)];

    // Baseline: three honest sites genuinely link to the good page.
    let mut graph = TrustGraph::new();
    graph.add_document(Hash::of(b"honest-1"), &[good]);
    graph.add_document(Hash::of(b"honest-2"), &[good]);
    graph.add_document(Hash::of(b"honest-3"), &[good]);
    assert_eq!(top_result(&sites, &graph), good);

    // The attack: a three-page farm linking to its target and to itself — the
    // cheapest way to inflate authority.
    let f1 = Hash::of(b"farm-1");
    let f2 = Hash::of(b"farm-2");
    let f3 = Hash::of(b"farm-3");
    graph.add_document(f1, &[farm_target, f2, f3]);
    graph.add_document(f2, &[farm_target, f1, f3]);
    graph.add_document(f3, &[farm_target, f1, f2]);

    // The farm may win the trust term; the top result is unmoved.
    assert_eq!(
        top_result(&sites, &graph),
        good,
        "a link farm must not change the top result"
    );
}

#[test]
fn slashing_nets_out_an_attack() {
    let honest = node(1);
    let byz = node(2);

    let mut economy = EpochLoop::new(Epoch(1), BootstrapPhase::Genesis, Rates::default());
    economy
        .stake(honest, Obol::from_obol(20_000))
        .expect("stake");
    economy.stake(byz, Obol::from_obol(20_000)).expect("stake");

    // Both serve this epoch, so both have a claim on the emission.
    let work = Meter::StorageProven {
        shard: ShardId(0),
        epoch: Epoch(1),
        bytes: 1_000_000,
    };
    economy.record(honest, &work);
    economy.record(byz, &work);

    // The Byzantine hoster is caught in a provable PoR fault.
    let settlement = economy.settle(&[Fault::por_failed(byz)]).expect("settle");

    // Its whole stake is seized, and even the emission it still extracts is far
    // less than the stake it loses: the attack nets strictly negative.
    assert_eq!(settlement.slashed(&byz), Obol::from_obol(20_000));
    assert_eq!(economy.stakes().of(&byz), Obol::ZERO);
    assert!(
        settlement.credit(&byz).0 < settlement.slashed(&byz).0,
        "cheating must cost more than it earns"
    );

    // No false positive: the honest hoster keeps its stake and is paid.
    assert_eq!(economy.stakes().of(&honest), Obol::from_obol(20_000));
    assert!(settlement.credit(&honest).0 > 0, "honest work is paid");
}
