//! Metering: accumulate proven work, then settle it into payouts per epoch.

use std::collections::BTreeMap;

use argus_core::ids::NodeId;
use argus_core::time::Epoch;
use argus_core::wire::Meter;
use serde::Serialize;

use crate::token::Obol;

/// The reward a node earned, broken down by work type.
#[derive(Clone, Copy, Debug, Default, Serialize)]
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
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Rates {
    /// Per byte held per epoch.
    pub storage_per_byte: i64,
    /// Per metered retrieval unit.
    pub retrieval_per_unit: i64,
    /// Flat reward per accepted document.
    pub crawl_per_doc: i64,
}

/// The **settled** v1 rate card.
///
/// This is where the storage-vs-retrieval fee split is decided (the open
/// question in `docs/economics.md §9`), and the decision is a *shape*, not a
/// single number:
///
/// - **Storage** pays `1 µOBOL/byte/epoch` — a continuous, per-byte floor. Held
///   content keeps earning every epoch it is proven present, so long-lived data
///   is never starved the moment demand pauses.
/// - **Retrieval** pays `10 µOBOL/unit` — bursty demand earns ~10× a byte's
///   epoch rent, because serving is what a consumer actually wants and the work
///   is per-request rather than per-byte-per-epoch.
/// - **Crawl** pays a flat `100 µOBOL` bounty per accepted document, priced to
///   make a fresh page worth submitting once, at roughly the cost of the proofs
///   that certify it.
///
/// The split is deliberately storage-favouring on *reach* (every stored byte
/// earns, every epoch) and retrieval-favouring on *rate* (a served byte earns
/// more, once) — which is why a consumer who wants a *specific* shard kept alive
/// tops it up through [`crate::subsidy`] rather than by retrieval alone. These
/// values are frozen; changing them is a governance act, and they are pinned by
/// the `frozen_params` test.
pub const V1_RATES: Rates = Rates {
    storage_per_byte: 1,
    retrieval_per_unit: 10,
    crawl_per_doc: 100,
};

impl Rates {
    /// The settled v1 rate card ([`V1_RATES`]).
    #[must_use]
    pub const fn v1() -> Self {
        V1_RATES
    }
}

impl Default for Rates {
    fn default() -> Self {
        V1_RATES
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_rates_are_the_settled_v1_card() {
        let default = Rates::default();
        assert_eq!(default.storage_per_byte, V1_RATES.storage_per_byte);
        assert_eq!(default.retrieval_per_unit, V1_RATES.retrieval_per_unit);
        assert_eq!(default.crawl_per_doc, V1_RATES.crawl_per_doc);
        assert_eq!(Rates::v1().storage_per_byte, 1);
    }
}
