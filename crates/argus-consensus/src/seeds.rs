//! The founding seed set and its **expiring** bootstrap privilege.
//!
//! A trustless committee of 15 cannot exist on day one, so Genesis runs on a
//! small, disclosed, accountable seed set (see
//! `docs/bootstrap/cold-start.md §2`). The seed privilege is a deliberate,
//! temporary crutch: it must **lapse automatically** as the network grows, or
//! it would become exactly the "one operator wearing fifteen masks" the design
//! warns against.
//!
//! This module makes that liveness explicit. [`SeedSet::admit`] grants seeds a
//! bootstrap weight so a tiny set can form a functioning quorum *only while the
//! network is still [`BootstrapPhase::Genesis`]*. From [`BootstrapPhase::Growth`]
//! onward the privilege is gone and seeds are ordinary staked validators.

use std::collections::BTreeSet;

use argus_core::config::BootstrapPhase;
use argus_core::ids::NodeId;

use crate::Validator;

/// Bootstrap weight granted to a seed while its privilege is in force.
///
/// Small enough that one seed cannot unilaterally reach a ⅔ quorum on its own
/// (two of three still must agree), large enough that a few seeds can form a
/// working Genesis committee before external stake arrives.
pub const SEED_PRIVILEGE_STAKE: u64 = 1_000;

/// The set of founding seed validators.
#[derive(Clone, Debug, Default)]
pub struct SeedSet {
    seeds: BTreeSet<NodeId>,
    privilege_stake: u64,
}

impl SeedSet {
    /// Build a seed set whose members carry [`SEED_PRIVILEGE_STAKE`] in Genesis.
    #[must_use]
    pub fn new(seeds: impl IntoIterator<Item = NodeId>) -> Self {
        Self {
            seeds: seeds.into_iter().collect(),
            privilege_stake: SEED_PRIVILEGE_STAKE,
        }
    }

    /// Build a seed set with an explicit bootstrap weight (for tests/governance).
    #[must_use]
    pub fn with_privilege_stake(
        seeds: impl IntoIterator<Item = NodeId>,
        privilege_stake: u64,
    ) -> Self {
        Self {
            seeds: seeds.into_iter().collect(),
            privilege_stake,
        }
    }

    /// Whether `node` is a founding seed.
    #[must_use]
    pub fn is_seed(&self, node: &NodeId) -> bool {
        self.seeds.contains(node)
    }

    /// Number of seeds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.seeds.len()
    }

    /// Whether there are no seeds.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.seeds.is_empty()
    }

    /// Whether the seed privilege is still in force for `phase`.
    ///
    /// Privilege exists *only* in [`BootstrapPhase::Genesis`]; it expires the
    /// moment the network advances. This single predicate is the whole
    /// privilege-expiry rule — there is no separate "revoke" step to forget.
    #[must_use]
    pub fn privileged(&self, phase: BootstrapPhase) -> bool {
        matches!(phase, BootstrapPhase::Genesis)
    }

    /// Whether `node` is a seed **currently exercising** its privilege.
    #[must_use]
    pub fn is_privileged(&self, node: &NodeId, phase: BootstrapPhase) -> bool {
        self.privileged(phase) && self.is_seed(node)
    }

    /// The effective validator set for `phase`, given the staked `base` set.
    ///
    /// While privileged, every seed not already staked is admitted with the
    /// bootstrap weight; a seed that has staked keeps its real (larger) stake
    /// rather than being downgraded. Once the privilege lapses, `base` is
    /// returned untouched — the seeds must qualify on stake like anyone else.
    #[must_use]
    pub fn admit(&self, phase: BootstrapPhase, mut base: Vec<Validator>) -> Vec<Validator> {
        if !self.privileged(phase) {
            return base;
        }
        let present: BTreeSet<NodeId> = base.iter().map(|v| v.id).collect();
        for seed in &self.seeds {
            if !present.contains(seed) {
                base.push(Validator {
                    id: *seed,
                    stake: self.privilege_stake,
                });
            }
        }
        base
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
    fn genesis_admits_a_zero_stake_seed() {
        let seeds = SeedSet::new([node(1)]);
        let committee = seeds.admit(BootstrapPhase::Genesis, Vec::new());
        assert_eq!(committee.len(), 1);
        assert_eq!(committee[0].id, node(1));
        assert_eq!(committee[0].stake, SEED_PRIVILEGE_STAKE);
    }

    #[test]
    fn privilege_lapses_at_growth() {
        let seeds = SeedSet::new([node(1), node(2)]);
        // Genesis: seeds admitted with bootstrap weight.
        assert_eq!(seeds.admit(BootstrapPhase::Genesis, Vec::new()).len(), 2);
        // Growth: the seed privilege is gone — no base, no committee.
        assert!(seeds.admit(BootstrapPhase::Growth, Vec::new()).is_empty());
        assert!(!seeds.privileged(BootstrapPhase::Growth));
        assert!(!seeds.is_privileged(&node(1), BootstrapPhase::Growth));
        assert!(!seeds.privileged(BootstrapPhase::Mature));
    }

    #[test]
    fn a_staked_seed_keeps_its_real_stake() {
        let seeds = SeedSet::new([node(1)]);
        let base = vec![Validator {
            id: node(1),
            stake: 9_999,
        }];
        let committee = seeds.admit(BootstrapPhase::Genesis, base);
        assert_eq!(committee.len(), 1, "seed must not be duplicated");
        assert_eq!(committee[0].stake, 9_999, "real stake is not downgraded");
    }

    #[test]
    fn non_seed_stake_is_untouched_in_genesis() {
        let seeds = SeedSet::new([node(1)]);
        let base = vec![Validator {
            id: node(7),
            stake: 42,
        }];
        let committee = seeds.admit(BootstrapPhase::Genesis, base);
        assert!(committee.iter().any(|v| v.id == node(7) && v.stake == 42));
        assert!(committee.iter().any(|v| v.id == node(1)));
    }

    #[test]
    fn one_privileged_seed_cannot_alone_reach_two_thirds() {
        // With three seeds at the bootstrap weight, ⅔ needs two of them: no
        // single seed can finalize a commit on its own.
        let seeds = SeedSet::new([node(1), node(2), node(3)]);
        let base = seeds.admit(BootstrapPhase::Genesis, Vec::new());
        let committee = crate::Committee::new(base, crate::QUORUM_FRACTION);
        assert!(!committee.has_quorum(&[node(1)]));
        assert!(committee.has_quorum(&[node(1), node(2)]));
    }
}
