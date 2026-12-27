//! Account balances and transfers.

use std::collections::BTreeMap;

use argus_core::ids::NodeId;
use argus_core::{ArgusError, Result};

use crate::token::Obol;

/// A simple in-memory balance ledger.
#[derive(Clone, Debug, Default)]
pub struct Ledger {
    balances: BTreeMap<NodeId, Obol>,
    /// Total minted (never exceeds the fixed supply).
    minted: Obol,
}

impl Ledger {
    /// Create an empty ledger.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Balance of `account`.
    #[must_use]
    pub fn balance(&self, account: &NodeId) -> Obol {
        self.balances.get(account).copied().unwrap_or(Obol::ZERO)
    }

    /// Total minted so far (never exceeds the fixed supply).
    #[must_use]
    pub fn minted(&self) -> Obol {
        self.minted
    }

    /// Sum of every account balance.
    #[must_use]
    pub fn total_balances(&self) -> Obol {
        self.balances
            .values()
            .fold(Obol::ZERO, |acc, b| acc.checked_add(*b).unwrap_or(acc))
    }

    /// Mint new units to `account`, capped by the fixed supply.
    ///
    /// # Errors
    /// [`ArgusError::Invariant`] if `amount` is negative, or if minting would
    /// exceed total supply.
    pub fn mint(&mut self, account: &NodeId, amount: Obol) -> Result<()> {
        if amount.0 < 0 {
            return Err(ArgusError::Invariant("mint amount must be non-negative"));
        }
        let cap = Obol(crate::token::TOTAL_SUPPLY_MICRO);
        let new_minted = self
            .minted
            .checked_add(amount)
            .ok_or(ArgusError::Invariant("supply overflow"))?;
        if new_minted > cap {
            return Err(ArgusError::Invariant("supply cap exceeded"));
        }
        self.minted = new_minted;
        self.credit(account, amount)
    }

    /// Credit `amount` to `account`.
    ///
    /// # Errors
    /// [`ArgusError::Invariant`] if `amount` is negative (which would let a
    /// caller drive a balance below zero), or on overflow.
    pub fn credit(&mut self, account: &NodeId, amount: Obol) -> Result<()> {
        if amount.0 < 0 {
            return Err(ArgusError::Invariant("credit amount must be non-negative"));
        }
        let entry = self.balances.entry(*account).or_default();
        *entry = entry
            .checked_add(amount)
            .ok_or(ArgusError::Invariant("balance overflow"))?;
        Ok(())
    }

    /// Transfer `amount` from `from` to `to`.
    ///
    /// # Errors
    /// [`ArgusError::Invariant`] if `from` lacks sufficient balance.
    pub fn transfer(&mut self, from: &NodeId, to: &NodeId, amount: Obol) -> Result<()> {
        let available = self.balance(from);
        if amount.0 < 0 || available.0 < amount.0 {
            return Err(ArgusError::Invariant("insufficient balance"));
        }
        self.balances.insert(*from, Obol(available.0 - amount.0));
        self.credit(to, amount)
    }

    /// Remove `amount` from `account` (burn).
    ///
    /// # Errors
    /// [`ArgusError::Invariant`] if `account` lacks sufficient balance.
    pub fn burn(&mut self, account: &NodeId, amount: Obol) -> Result<()> {
        let available = self.balance(account);
        if amount.0 < 0 || available.0 < amount.0 {
            return Err(ArgusError::Invariant("burn exceeds balance"));
        }
        self.balances.insert(*account, Obol(available.0 - amount.0));
        self.minted = Obol(self.minted.0 - amount.0);
        Ok(())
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
    fn transfer_moves_funds() {
        let mut ledger = Ledger::new();
        ledger.mint(&node(1), Obol::from_obol(100)).unwrap();
        ledger
            .transfer(&node(1), &node(2), Obol::from_obol(30))
            .unwrap();
        assert_eq!(ledger.balance(&node(1)), Obol::from_obol(70));
        assert_eq!(ledger.balance(&node(2)), Obol::from_obol(30));
    }

    #[test]
    fn overdraft_is_rejected() {
        let mut ledger = Ledger::new();
        ledger.mint(&node(1), Obol::from_obol(10)).unwrap();
        assert!(
            ledger
                .transfer(&node(1), &node(2), Obol::from_obol(11))
                .is_err()
        );
    }
}
