//! Metering: accumulate proven work, then settle it into payouts per epoch.

use std::collections::BTreeMap;

use argus_core::ids::NodeId;
use argus_core::time::Epoch;
use argus_core::wire::Meter;

use crate::token::Obol;

/// The reward a node earned, broken down by work type.
#[derive(Clone, Copy, Debug, Default)]
pub struct Payout {
    /// Earned for proven storage-time (PoSt).
    pub storage: Obol,
    /// Earned for served retrievals (PoR).
    pub retrieval: Obol,
    /// Earned for accepted crawl contributions (PoC).
    pub crawl: Obol,
}

impl Payout {
    /// Total earned.
    #[must_use]
    pub fn total(self) -> Obol {
        self.storage
            .checked_add(self.retrieval)
            .and_then(|v| v.checked_add(self.crawl))
            .unwrap_or(Obol::ZERO)
    }
}

/// Rates (micro-OBOL per unit) applied when converting meters to payouts.
#[derive(Clone, Copy, Debug)]
pub struct Rates {
    /// Per byte held per epoch.
    pub storage_per_byte: i64,
    /// Per metered retrieval unit.
    pub retrieval_per_unit: i64,
    /// Flat reward per accepted document.
    pub crawl_per_doc: i64,
}

impl Default for Rates {
    fn default() -> Self {
        Self {
            storage_per_byte: 1,
            retrieval_per_unit: 10,
            crawl_per_doc: 100,
        }
    }
}

/// Collects meters for an epoch and settles them.
#[derive(Clone, Debug, Default)]
pub struct MeterBook {
    /// Epoch being accumulated.
    pub epoch: Epoch,
    payouts: BTreeMap<NodeId, Payout>,
}

impl MeterBook {
    /// Start a book for `epoch`.
    #[must_use]
    pub fn new(epoch: Epoch) -> Self {
        Self {
            epoch,
            payouts: BTreeMap::new(),
        }
    }

    /// Record a meter as earned by `node`.
    ///
    /// Self-dealing is filtered here: a retrieval whose responder and requester
    /// are the same identity earns nothing, so a node cannot pay itself to farm
    /// emission.
    pub fn record(&mut self, node: NodeId, meter: &Meter, rates: &Rates) {
        let payout = self.payouts.entry(node).or_default();
        match meter {
            Meter::StorageProven { bytes, .. } => {
                payout.storage = payout
                    .storage
                    .checked_add(Obol(*bytes as i64 * rates.storage_per_byte))
                    .unwrap_or(payout.storage);
            }
            Meter::RetrievalServed(receipt) => {
                if receipt.responder == receipt.requester {
                    return;
                }
                payout.retrieval = payout
                    .retrieval
                    .checked_add(Obol(receipt.units as i64 * rates.retrieval_per_unit))
                    .unwrap_or(payout.retrieval);
            }
            Meter::CrawlAccepted { .. } => {
                payout.crawl = payout
                    .crawl
                    .checked_add(Obol(rates.crawl_per_doc))
                    .unwrap_or(payout.crawl);
            }
        }
    }

    /// Finalize the epoch's meters into a total owed per node.
    #[must_use]
    pub fn settle(&self) -> BTreeMap<NodeId, Obol> {
        self.payouts
            .iter()
            .map(|(node, payout)| (*node, payout.total()))
            .collect()
    }

    /// The payout owed to `node` so far.
    #[must_use]
    pub fn payout(&self, node: &NodeId) -> Payout {
        self.payouts.get(node).copied().unwrap_or_default()
    }

    /// Every node's payout.
    #[must_use]
    pub fn all(&self) -> &BTreeMap<NodeId, Payout> {
        &self.payouts
    }
}
