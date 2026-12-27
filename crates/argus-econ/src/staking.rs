//! Stakes and slashing — the economic teeth behind the proofs.

use std::collections::BTreeMap;

use argus_core::ids::NodeId;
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

    /// Total staked across all nodes.
    #[must_use]
    pub fn total(&self) -> Obol {
        self.stakes
            .values()
            .fold(Obol::ZERO, |acc, s| acc.checked_add(*s).unwrap_or(acc))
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
