//! The testnet faucet: seed early hosters and validators with liquid stake.
//!
//! A network with no liquid OBOL cannot be joined — a fresh hoster has nothing
//! to stake, so it never clears [`argus_core::config::MIN_STAKE_PER_PEER_MICRO`]
//! and never earns. On a **testnet** the fix is a faucet: a pre-funded account
//! that hands out a fixed drip to any newcomer.
//!
//! It is deliberately **testnet-only**. [`Faucet::new`] takes both the network it
//! serves *and* the mainnet id, and refuses to build when they are equal — so a
//! faucet cannot be instantiated against mainnet, where liquid supply must come
//! from genesis + emission and a giveaway would be inflation.
//!
//! Two guards bound abuse, matching the plan's risk register: a **per-node
//! cooldown** (one drip per [`FaucetConfig::cooldown_epochs`]) rate-limits a
//! single claimant, and the faucet can only ever give away its own **reserve**,
//! which is itself bounded by the genesis [`crate::genesis::GenesisBucket::Faucet`]
//! bucket — it mints nothing.

use std::collections::BTreeMap;

use argus_core::ArgusError;
use argus_core::Result;
use argus_core::crypto::Hash;
use argus_core::ids::NodeId;
use argus_core::time::Epoch;

use crate::ledger::Ledger;
use crate::token::Obol;

/// A faucet drip, in micro-OBOL: exactly the per-peer stake floor, so one drip
/// makes a newcomer fundable as a staked peer.
pub const DEFAULT_DRIP_MICRO: i64 = argus_core::config::MIN_STAKE_PER_PEER_MICRO;

/// Epochs a node must wait between drips.
///
/// At the 600 s epoch this is roughly four hours — long enough that farming the
/// faucet across many identities costs more in wait time than the drip is worth,
/// short enough that an honest operator who lost a key is not locked out for a
/// day.
pub const DEFAULT_CLAIM_COOLDOWN_EPOCHS: u64 = 24;

/// Faucet parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaucetConfig {
    /// Amount handed out per successful claim.
    pub drip: Obol,
    /// Minimum epochs between two claims by the same node.
    pub cooldown_epochs: u64,
}

impl Default for FaucetConfig {
    fn default() -> Self {
        Self {
            drip: Obol(DEFAULT_DRIP_MICRO),
            cooldown_epochs: DEFAULT_CLAIM_COOLDOWN_EPOCHS,
        }
    }
}

/// A testnet faucet, funded from a genesis account.
#[derive(Clone, Debug)]
pub struct Faucet {
    network_id: Hash,
    account: NodeId,
    config: FaucetConfig,
    last_claim: BTreeMap<NodeId, Epoch>,
    dispensed: Obol,
}

impl Faucet {
    /// Build a faucet serving `network_id`, paying out of `account`.
    ///
    /// # Errors
    /// [`ArgusError::Invariant`] if `network_id == mainnet_id`. The faucet is
    /// testnet-only by construction — it cannot be created for mainnet at all,
    /// so a giveaway on the production network is unrepresentable rather than
    /// merely discouraged.
    pub fn new(
        network_id: Hash,
        mainnet_id: Hash,
        account: NodeId,
        config: FaucetConfig,
    ) -> Result<Self> {
        if network_id == mainnet_id {
            return Err(ArgusError::Invariant("faucet is testnet-only"));
        }
        Ok(Self {
            network_id,
            account,
            config,
            last_claim: BTreeMap::new(),
            dispensed: Obol::ZERO,
        })
    }

    /// The network this faucet serves.
    #[must_use]
    pub const fn network_id(&self) -> Hash {
        self.network_id
    }

    /// The account the drip is paid from.
    #[must_use]
    pub const fn account(&self) -> NodeId {
        self.account
    }

    /// The drip amount.
    #[must_use]
    pub const fn drip(&self) -> Obol {
        self.config.drip
    }

    /// Total dispensed so far.
    #[must_use]
    pub const fn dispensed(&self) -> Obol {
        self.dispensed
    }

    /// The earliest epoch `node` may claim again (its last claim + cooldown), if
    /// it has claimed before.
    #[must_use]
    pub fn next_claim_epoch(&self, node: &NodeId) -> Option<Epoch> {
        self.last_claim
            .get(node)
            .map(|last| last.advance(self.config.cooldown_epochs))
    }

    /// Claim a drip for `node` at `epoch`.
    ///
    /// Transfers one drip from the reserve account to `node`. The claim is
    /// rejected while the node is inside its cooldown, or when the reserve can
    /// no longer cover a drip — the faucet never mints, so it can be exhausted
    /// but never over-issued.
    ///
    /// # Errors
    /// [`ArgusError::Invariant`] if the cooldown has not elapsed or the reserve
    /// is exhausted; propagates a [`Ledger::transfer`] failure.
    pub fn claim(&mut self, ledger: &mut Ledger, node: NodeId, epoch: Epoch) -> Result<Obol> {
        let next_allowed = self.next_claim_epoch(&node).map_or(0, |e| e.0);
        if epoch.0 < next_allowed {
            return Err(ArgusError::Invariant("faucet cooldown not elapsed"));
        }
        if ledger.balance(&self.account).0 < self.config.drip.0 {
            return Err(ArgusError::Invariant("faucet reserve exhausted"));
        }
        ledger.transfer(&self.account, &node, self.config.drip)?;
        self.last_claim.insert(node, epoch);
        self.dispensed = self
            .dispensed
            .checked_add(self.config.drip)
            .unwrap_or(self.dispensed);
        Ok(self.config.drip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::genesis::{GenesisAllocation, GenesisBucket};

    fn mainnet_id() -> Hash {
        Hash::of(b"argus-mainnet")
    }

    fn testnet_id() -> Hash {
        Hash::of(b"argus-testnet")
    }

    /// A faucet funded from the genesis Faucet bucket.
    fn funded_faucet() -> (Faucet, Ledger) {
        let mut ledger = Ledger::new();
        GenesisAllocation::standard().apply(&mut ledger).unwrap();
        let faucet = Faucet::new(
            testnet_id(),
            mainnet_id(),
            GenesisBucket::Faucet.account(),
            FaucetConfig::default(),
        )
        .unwrap();
        (faucet, ledger)
    }

    fn node(n: u8) -> NodeId {
        NodeId(Hash([n; 32]))
    }

    #[test]
    fn a_faucet_cannot_be_built_for_mainnet() {
        let err = Faucet::new(
            mainnet_id(),
            mainnet_id(),
            GenesisBucket::Faucet.account(),
            FaucetConfig::default(),
        );
        assert!(matches!(err, Err(ArgusError::Invariant(_))));
    }

    #[test]
    fn a_claim_funds_a_newcomer_and_debits_the_reserve() {
        let (mut faucet, mut ledger) = funded_faucet();
        let reserve_before = ledger.balance(&faucet.account());

        let drip = faucet.claim(&mut ledger, node(1), Epoch(0)).unwrap();
        assert_eq!(drip, Obol(DEFAULT_DRIP_MICRO));
        assert_eq!(ledger.balance(&node(1)), Obol(DEFAULT_DRIP_MICRO));
        assert_eq!(
            ledger.balance(&faucet.account()),
            reserve_before.checked_sub(drip).unwrap()
        );
        assert_eq!(faucet.dispensed(), drip);
        // The drip clears the per-peer stake floor.
        assert!(drip.0 >= argus_core::config::MIN_STAKE_PER_PEER_MICRO);
    }

    #[test]
    fn a_second_claim_is_blocked_until_the_cooldown_elapses() {
        let (mut faucet, mut ledger) = funded_faucet();
        faucet.claim(&mut ledger, node(1), Epoch(0)).unwrap();

        // Too soon: still inside the cooldown.
        assert!(faucet.claim(&mut ledger, node(1), Epoch(1)).is_err());
        assert_eq!(ledger.balance(&node(1)), Obol(DEFAULT_DRIP_MICRO));

        // Exactly at the cooldown boundary: allowed.
        let ok = faucet
            .claim(&mut ledger, node(1), Epoch(DEFAULT_CLAIM_COOLDOWN_EPOCHS))
            .unwrap();
        assert_eq!(ledger.balance(&node(1)), ok.checked_add(ok).unwrap());
    }

    #[test]
    fn a_different_node_is_not_limited_by_anothers_cooldown() {
        let (mut faucet, mut ledger) = funded_faucet();
        faucet.claim(&mut ledger, node(1), Epoch(5)).unwrap();
        // A distinct identity claiming in the same epoch is fine — it is a
        // per-node cooldown, not a global one.
        faucet.claim(&mut ledger, node(2), Epoch(5)).unwrap();
        assert_eq!(ledger.balance(&node(2)), Obol(DEFAULT_DRIP_MICRO));
    }

    #[test]
    fn an_exhausted_reserve_refuses_further_drips() {
        // A faucet with a tiny reserve hands out exactly one drip.
        let account = GenesisBucket::Faucet.account();
        let mut ledger = Ledger::new();
        ledger.mint(&account, Obol(DEFAULT_DRIP_MICRO)).unwrap();
        let mut faucet =
            Faucet::new(testnet_id(), mainnet_id(), account, FaucetConfig::default()).unwrap();

        assert!(faucet.claim(&mut ledger, node(1), Epoch(0)).is_ok());
        let err = faucet.claim(&mut ledger, node(2), Epoch(0));
        assert!(matches!(err, Err(ArgusError::Invariant(_))));
        assert_eq!(ledger.balance(&account), Obol::ZERO);
    }
}
