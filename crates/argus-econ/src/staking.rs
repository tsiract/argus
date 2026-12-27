//! Stakes and slashing — the economic teeth behind the proofs.

use std::collections::BTreeMap;

use argus_core::crypto::Hash;
use argus_core::ids::NodeId;
use argus_core::merkle::MerkleTree;
use argus_core::{ArgusError, Result};

use crate::token::Obol;

/// Tracks each node's staked amount.
#[derive(Clone, Debug, Default)]
pub struct StakeTable {
    stakes: BTreeMap<NodeId, Obol>,
}

impl StakeTable {
    /// Create an empty stake table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a stake (called after funds are escrowed in the [`crate::Ledger`]).
    pub fn stake(&mut self, node: NodeId, amount: Obol) -> Result<()> {
        let entry = self.stakes.entry(node).or_default();
        *entry = entry
            .checked_add(amount)
            .ok_or(ArgusError::Invariant("stake overflow"))?;
        Ok(())
    }

    /// Current stake of `node`.
    #[must_use]
    pub fn of(&self, node: &NodeId) -> Obol {
        self.stakes.get(node).copied().unwrap_or(Obol::ZERO)
    }

    /// Every node's stake, in identity order.
    #[must_use]
    pub fn all(&self) -> &BTreeMap<NodeId, Obol> {
        &self.stakes
    }

    /// Total staked across all nodes.
    #[must_use]
    pub fn total(&self) -> Obol {
        self.stakes
            .values()
            .fold(Obol::ZERO, |acc, s| acc.checked_add(*s).unwrap_or(acc))
    }

    /// The Merkle leaf committing one `(node, stake)` pair.
    #[must_use]
    pub fn leaf(node: &NodeId, stake: Obol) -> Hash {
        let mut buf = Vec::with_capacity(40);
        buf.extend_from_slice(&node.0.0);
        buf.extend_from_slice(&stake.0.to_le_bytes());
        Hash::of(&buf)
    }

    /// The stake root: a Merkle fold over every `(node, stake)` leaf, so the
    /// epoch commit can bind the whole stake table without shipping it.
    #[must_use]
    pub fn root(&self) -> Hash {
        let leaves: Vec<Hash> = self
            .stakes
            .iter()
            .map(|(node, stake)| Self::leaf(node, *stake))
            .collect();
        MerkleTree::new(leaves).root()
    }

    /// Slash `node` by `amount`, returning what was actually seized.
    ///
    /// Slashing is only ever invoked on a **provably verified** fault (failed
    /// PoR/PoSt, conflicting commit signatures), which the proofs make
    /// objectively detectable.
    #[must_use]
    pub fn slash(&mut self, node: &NodeId, amount: Obol) -> Obol {
        let current = self.of(node);
        let seized = if amount.0 >= current.0 {
            current
        } else {
            amount
        };
        let remaining = current.checked_sub(seized).unwrap_or(Obol::ZERO);
        self.stakes.insert(*node, remaining);
        seized
    }
}
