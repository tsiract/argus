//! The epoch loop: gather meters, settle OBOL, wire slashes, and fold one
//! settlement root into the epoch's [`SnapshotCommit`].
//!
//! One [`EpochLoop`] owns a node's view of the economy across epochs — the
//! [`Ledger`], the [`StakeTable`], and the current epoch's [`MeterBook`]. Each
//! epoch it:
//!
//! 1. slashes every **provably faulty** node (failed PoSt/PoR/PoC),
//! 2. converts accumulated [`Meter`]s into payouts ([`MeterBook::settle`]),
//! 3. mints the epoch's emission to those earners, capped by the supply, and
//! 4. folds the net credits and slashes into a `settlement_root`.
//!
//! The epoch's three roots are then co-signed into a [`SnapshotCommit`] (see
//! [`EpochLoop::commit`]). The economy never trusts an accusation — only a
//! deterministic proof check may produce a [`Fault`].

use std::collections::{BTreeMap, BTreeSet};

use argus_core::Result;
use argus_core::config::BootstrapPhase;
use argus_core::crypto::{Hash, Verifier};
use argus_core::ids::{NodeId, ShardId};
use argus_core::merkle::MerkleTree;
use argus_core::time::Epoch;
use argus_core::wire::{Meter, SnapshotCommit};
use argus_econ::meter::Rates;
use argus_econ::token::{Obol, epoch_emission};
use argus_econ::{Ledger, MeterBook, StakeTable};
use argus_index::EpochIndex;

use crate::{Committee, SnapshotBuilder};

/// The kind of provable fault that justifies slashing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultKind {
    /// Failed a PoSt sweep: could not prove it still holds the shard.
    PostFailed,
    /// Served a PoR response that failed verification against the committed root.
    PorFailed,
    /// A PoC submission contradicted the committed index.
    PocConflict,
}

/// A fault attributed to a node, ready for slashing.
///
/// A fault is only ever constructed from a **deterministic proof check**; the
/// penalty is applied objectively, never on an accusation alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    /// The node at fault.
    pub node: NodeId,
    /// What it is proven of.
    pub kind: FaultKind,
    /// Shard implicated, when the fault is shard-scoped (PoSt).
    pub shard: Option<ShardId>,
}

impl Fault {
    /// A failed PoSt sweep on `shard` by `node`.
    #[must_use]
    pub const fn post_failed(node: NodeId, shard: ShardId) -> Self {
        Self {
            node,
            kind: FaultKind::PostFailed,
            shard: Some(shard),
        }
    }

    /// A failed PoR response by `node`.
    #[must_use]
    pub const fn por_failed(node: NodeId) -> Self {
        Self {
            node,
            kind: FaultKind::PorFailed,
            shard: None,
        }
    }

    /// A PoC conflict by `node`.
    #[must_use]
    pub const fn poc_conflict(node: NodeId) -> Self {
        Self {
            node,
            kind: FaultKind::PocConflict,
            shard: None,
        }
    }
}

/// The outcome of settling one epoch.
#[derive(Clone, Debug)]
pub struct Settlement {
    epoch: Epoch,
    credits: BTreeMap<NodeId, Obol>,
    slashes: BTreeMap<NodeId, Obol>,
    issued: Obol,
}

impl Settlement {
    /// The epoch settled.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.epoch
    }

    /// Total emission actually issued this epoch.
    #[must_use]
    pub const fn issued(&self) -> Obol {
        self.issued
    }

    /// Net credit paid to `node`.
    #[must_use]
    pub fn credit(&self, node: &NodeId) -> Obol {
        self.credits.get(node).copied().unwrap_or(Obol::ZERO)
    }

    /// Amount slashed from `node`.
    #[must_use]
    pub fn slashed(&self, node: &NodeId) -> Obol {
        self.slashes.get(node).copied().unwrap_or(Obol::ZERO)
    }

    /// Every payout, in identity order.
    #[must_use]
    pub fn credits(&self) -> &BTreeMap<NodeId, Obol> {
        &self.credits
    }

    /// Every slash, in identity order.
    #[must_use]
    pub fn slashes(&self) -> &BTreeMap<NodeId, Obol> {
        &self.slashes
    }

    /// The Merkle leaf binding one node's credit and slash.
    #[must_use]
    pub fn leaf(node: &NodeId, credit: Obol, slash: Obol) -> Hash {
        let mut buf = Vec::with_capacity(48);
        buf.extend_from_slice(&node.0.0);
        buf.extend_from_slice(&credit.0.to_le_bytes());
        buf.extend_from_slice(&slash.0.to_le_bytes());
        Hash::of(&buf)
    }

    /// The settlement root: a Merkle fold over every affected node's leaf, so
    /// the epoch can bind all payouts and slashes in one hash.
    #[must_use]
    pub fn root(&self) -> Hash {
        let mut nodes: BTreeSet<NodeId> = self.credits.keys().copied().collect();
        nodes.extend(self.slashes.keys().copied());
        let leaves: Vec<Hash> = nodes
            .into_iter()
            .map(|node| Self::leaf(&node, self.credit(&node), self.slashed(&node)))
            .collect();
        MerkleTree::new(leaves).root()
    }
}

/// Drives one node's per-epoch economic loop across epochs.
#[derive(Clone, Debug)]
pub struct EpochLoop {
    phase: BootstrapPhase,
    rates: Rates,
    ledger: Ledger,
    stakes: StakeTable,
    book: MeterBook,
}

impl EpochLoop {
    /// Start a loop at `epoch` with the given phase and rate card.
    #[must_use]
    pub fn new(epoch: Epoch, phase: BootstrapPhase, rates: Rates) -> Self {
        Self {
            phase,
            rates,
            ledger: Ledger::new(),
            stakes: StakeTable::new(),
            book: MeterBook::new(epoch),
        }
    }

    /// The ledger.
    #[must_use]
    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// Mutable access to the ledger — the **funding side** of the loop.
    ///
    /// Epoch-0 funding happens before any meter is proven: the genesis
    /// allocation mints into the ledger and the testnet faucet drips from it, so
    /// a fresh hoster holds something to stake. Exposed so those funding paths
    /// (see [`argus_econ::genesis`] and [`argus_econ::faucet`]) compose with the
    /// loop instead of needing a parallel ledger.
    pub fn ledger_mut(&mut self) -> &mut Ledger {
        &mut self.ledger
    }

    /// The stake table.
    #[must_use]
    pub fn stakes(&self) -> &StakeTable {
        &self.stakes
    }

    /// The epoch currently accumulating meters.
    #[must_use]
    pub const fn epoch(&self) -> Epoch {
        self.book.epoch
    }

    /// Escrow a stake for `node` (funds are held in the ledger separately).
    ///
    /// # Errors
    /// Propagates a stake-table overflow.
    pub fn stake(&mut self, node: NodeId, amount: Obol) -> Result<()> {
        self.stakes.stake(node, amount)
    }

    /// Record a metered unit of work for this epoch.
    pub fn record(&mut self, node: NodeId, meter: &Meter) {
        self.book.record(node, meter, &self.rates);
    }

    /// Settle the current epoch: slash `faults`, pay meters from emission, and
    /// return the net settlement.
    ///
    /// A fault slashes the node's **whole stake** — a provable fault is met with
    /// the strongest deterrent. Payouts are minted in identity order and bounded
    /// by the epoch's emission (which is itself bounded by the supply cap).
    ///
    /// # Errors
    /// Propagates a ledger mint failure. In practice this cannot fire: minting
    /// is bounded by the emission, which never exceeds the un-minted supply.
    pub fn settle(&mut self, faults: &[Fault]) -> Result<Settlement> {
        let epoch = self.book.epoch;

        // 1. Slash provable faults, aggregating per node.
        let mut slashes: BTreeMap<NodeId, Obol> = BTreeMap::new();
        for fault in faults {
            let amount = self.stakes.of(&fault.node);
            let seized = self.stakes.slash(&fault.node, amount);
            if seized.0 > 0 {
                let entry = slashes.entry(fault.node).or_default();
                *entry = entry.checked_add(seized).unwrap_or(*entry);
            }
        }

        // 2. Convert the epoch's meters into a total owed per node.
        let owed = self.book.settle();

        // 3. Mint emission to earners, capped by the subsidy and the supply.
        let subsidy = epoch_emission(self.phase, epoch, self.ledger.minted());
        let mut remaining = subsidy;
        let mut credits: BTreeMap<NodeId, Obol> = BTreeMap::new();
        for (node, amount) in owed {
            if remaining.0 <= 0 {
                break;
            }
            if amount.0 <= 0 {
                continue;
            }
            let pay = if amount.0 <= remaining.0 {
                amount
            } else {
                remaining
            };
            self.ledger.mint(&node, pay)?;
            remaining = remaining.checked_sub(pay).unwrap_or(Obol::ZERO);
            credits.insert(node, pay);
        }
        let issued = subsidy.checked_sub(remaining).unwrap_or(Obol::ZERO);

        Ok(Settlement {
            epoch,
            credits,
            slashes,
            issued,
        })
    }

    /// Begin the next epoch, clearing the accumulated meters.
    pub fn advance(&mut self, next: Epoch) {
        self.book = MeterBook::new(next);
    }

    /// The **unsigned** commit proposed for this epoch: the folded `index_root`
    /// paired with the current `stake_root` and the settled `settlement_root`,
    /// with no signatures yet.
    ///
    /// This is what co-signers sign: each validator signs the proposed commit's
    /// [`digest`](SnapshotCommit::digest), and the collected signatures go back
    /// into [`commit`](Self::commit).
    #[must_use]
    pub fn propose(&self, index: &EpochIndex, settlement: &Settlement) -> SnapshotCommit {
        let mut builder = SnapshotBuilder::new(settlement.epoch());
        builder.absorb(index);
        builder.finalize(self.stakes.root(), settlement.root(), Vec::new())
    }

    /// Co-sign and finalize the epoch's commit.
    ///
    /// Folds `index` into the `index_root`, pairs it with the current
    /// `stake_root` and the settled `settlement_root`, attaches `signatures`,
    /// then verifies that they carry committee quorum **and** verify
    /// cryptographically over the commit digest (against `verifiers`) before
    /// returning the commit.
    ///
    /// # Errors
    /// [`argus_core::ArgusError::InvalidProof`] if the signatures lack quorum or
    /// any signature fails to verify.
    pub fn commit(
        &self,
        committee: &Committee,
        index: &EpochIndex,
        settlement: &Settlement,
        signatures: Vec<(NodeId, Vec<u8>)>,
        verifiers: &[&dyn Verifier],
    ) -> Result<SnapshotCommit> {
        let mut commit = self.propose(index, settlement);
        commit.signatures = signatures;
        committee.verify_commit(&commit, verifiers)?;
        Ok(commit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_core::ids::{DocId, TermHash};
    use argus_core::wire::Receipt;
    use argus_econ::token::TOTAL_SUPPLY_MICRO;
    use argus_index::forward::DocRecord;
    use argus_index::{IndexUpdate, UpdateMode};

    fn node(n: u8) -> NodeId {
        NodeId(Hash([n; 32]))
    }

    fn storage(bytes: u64) -> Meter {
        Meter::StorageProven {
            shard: ShardId(0),
            epoch: Epoch(0),
            bytes,
        }
    }

    fn receipt(responder: NodeId, requester: NodeId, units: u64) -> Meter {
        Meter::RetrievalServed(Receipt {
            responder,
            requester,
            nonce: 1,
            epoch: Epoch(0),
            units,
            signature: Vec::new(),
        })
    }

    fn loop_for(epoch: u64) -> EpochLoop {
        EpochLoop::new(Epoch(epoch), BootstrapPhase::Genesis, Rates::default())
    }

    #[test]
    fn settle_pays_earners_from_emission() {
        let mut economy = loop_for(0);
        economy.record(node(1), &storage(1_000));
        economy.record(node(2), &receipt(node(2), node(9), 5));

        let settlement = economy.settle(&[]).unwrap();
        assert!(settlement.credit(&node(1)).0 > 0);
        assert!(settlement.credit(&node(2)).0 > 0);
        assert_eq!(
            economy.ledger().balance(&node(1)),
            settlement.credit(&node(1))
        );
        assert!(
            settlement.issued().0 <= settlement.credit(&node(1)).0 + settlement.credit(&node(2)).0
        );
        assert_eq!(economy.ledger().minted(), settlement.issued());
    }

    #[test]
    fn self_dealing_earns_nothing() {
        let mut economy = loop_for(0);
        let self_node = node(7);
        economy.record(self_node, &receipt(self_node, self_node, 100));
        let settlement = economy.settle(&[]).unwrap();
        assert_eq!(settlement.credit(&self_node), Obol::ZERO);
        assert_eq!(economy.ledger().balance(&self_node), Obol::ZERO);
    }

    #[test]
    fn faults_slash_the_full_stake_and_show_in_the_root() {
        let mut economy = loop_for(4);
        economy.stake(node(1), Obol::from_obol(100)).unwrap();
        economy.stake(node(2), Obol::from_obol(50)).unwrap();
        economy.record(node(3), &storage(1_000));

        let faults = [
            Fault::post_failed(node(1), ShardId(2)),
            Fault::por_failed(node(2)),
        ];
        let settlement = economy.settle(&faults).unwrap();

        assert_eq!(settlement.slashed(&node(1)), Obol::from_obol(100));
        assert_eq!(settlement.slashed(&node(2)), Obol::from_obol(50));
        assert_eq!(economy.stakes().of(&node(1)), Obol::ZERO);
        assert_eq!(economy.stakes().of(&node(2)), Obol::ZERO);

        // The root binds the slashes: a different slash set yields a new root.
        let other = loop_for(4).settle(&[]).unwrap();
        assert_ne!(settlement.root(), other.root());
    }

    #[test]
    fn ledger_invariants_hold_across_epochs() {
        let mut economy = loop_for(0);
        for epoch in 0..8u64 {
            economy.record(node(1), &storage(1_000_000));
            economy.record(node(2), &receipt(node(2), node(9), 1_000));
            let settlement = economy.settle(&[]).unwrap();
            economy.advance(Epoch(epoch + 1));

            let ledger = economy.ledger();
            assert!(
                ledger.total_balances().0 <= TOTAL_SUPPLY_MICRO,
                "balances must never exceed the supply"
            );
            assert!(ledger.minted().0 <= TOTAL_SUPPLY_MICRO);
            assert!(
                ledger.balance(&node(1)).0 >= 0 && ledger.balance(&node(2)).0 >= 0,
                "balances must never go negative"
            );
            assert!(settlement.issued().0 >= 0);
        }
    }

    fn index_with_docs() -> EpochIndex {
        let mut index = EpochIndex::new(Epoch(4), UpdateMode::Continuous, 4);
        let record = DocRecord {
            doc_id: DocId::new(),
            source_url: "https://a".to_owned(),
            content_hash: Hash::of(b"a"),
            fetched_at_unix: 0,
            terms: vec![(TermHash::of("rust"), vec![0])],
            links: Vec::new(),
        };
        index.stage(IndexUpdate::Put(Box::new(record)));
        index
    }

    #[test]
    fn commit_requires_quorum_and_binds_three_roots() {
        use argus_core::crypto::Signer as _;

        // Three committee members with real Ed25519 keys: a signer holds the
        // secret, a verifier checks a peer's signatures.
        let signers: Vec<argus_net::Ed25519Signer> = (1u8..=3)
            .map(|s| argus_net::Ed25519Signer::from_seed(&[s; 32]))
            .collect();
        let verifiers: Vec<argus_net::Ed25519Verifier> =
            signers.iter().map(|k| k.verifying_key()).collect();
        let ids: Vec<NodeId> = verifiers.iter().map(|v| v.node_id()).collect();
        let validators: Vec<crate::Validator> = ids
            .iter()
            .map(|id| crate::Validator {
                id: *id,
                stake: 100,
            })
            .collect();
        let committee = Committee::new(validators, crate::QUORUM_FRACTION);
        let verify_all: Vec<&dyn Verifier> = verifiers.iter().map(|v| v as &dyn Verifier).collect();

        let mut economy = loop_for(4);
        economy.record(node(1), &storage(1_000));
        let settlement = economy.settle(&[]).unwrap();
        let index = index_with_docs();

        // The digest every co-signer signs.
        let digest = economy.propose(&index, &settlement).digest().0;
        let sig = |i: usize| signers[i].sign(&digest);

        // Below quorum: rejected (one signer of three).
        let thin = vec![(ids[0], sig(0))];
        assert!(
            economy
                .commit(&committee, &index, &settlement, thin, &verify_all)
                .is_err()
        );

        // Quorum of ids, but one signature forged: rejected on the bytes.
        let mut forged = sig(1);
        forged[0] ^= 0xff;
        let bad = vec![(ids[0], sig(0)), (ids[1], forged)];
        assert!(
            economy
                .commit(&committee, &index, &settlement, bad, &verify_all)
                .is_err()
        );

        // Quorum, but a signature over the wrong message: rejected.
        let wrong = signers[1].sign(b"a different epoch entirely");
        let mis = vec![(ids[0], sig(0)), (ids[1], wrong)];
        assert!(
            economy
                .commit(&committee, &index, &settlement, mis, &verify_all)
                .is_err()
        );

        // Quorum, but a signer the caller has no verifier for: rejected.
        let quorum_two = vec![(ids[0], sig(0)), (ids[1], sig(1))];
        let only_first: Vec<&dyn Verifier> = vec![&verifiers[0]];
        assert!(
            economy
                .commit(
                    &committee,
                    &index,
                    &settlement,
                    quorum_two.clone(),
                    &only_first
                )
                .is_err()
        );

        // At quorum with real signatures: accepted, and all three roots are bound.
        let commit = economy
            .commit(&committee, &index, &settlement, quorum_two, &verify_all)
            .unwrap();
        assert_eq!(commit.epoch, Epoch(4));
        assert_eq!(commit.stake_root, economy.stakes().root());
        assert_eq!(commit.settlement_root, settlement.root());
        assert_eq!(commit.signatures.len(), 2);
    }
}
